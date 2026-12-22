//! Reuse the visibility contributions of unchanged groups of address mappings.
//! Mapping and protection histories cover the interval from the previous view
//! through the exact snapshot being classified. A cut inside a long mapping
//! invalidates its entire group, including both ends of the cut. Pager changes,
//! missing history and missed generations invalidate every group.
//!
//! Each contribution stores the three masks used by regions::reachable.
//! Combine masks across groups BEFORE hiding pages. A CPU alias in one group
//! can hide a long mapping in a different group, but never a short one.

use super::super::{
    give_back,
    regions::{PAGE, SPECIFIC},
};
use super::{Mapping, PageView};
use baremetal_core::fast_hash::FxHashMap;
use std::{ops::Range, rc::Rc};

const GROUP: usize = 1024;
const MAX_WORDS: usize = 65536;

#[derive(Default)]
pub(super) struct Cache {
    groups: Vec<Group>,
    skip: usize,
}

struct Group {
    first: u64,
    end: u64,
    count: usize,
    filtered: Range<usize>,
    paged: Vec<usize>,
    masks: Vec<(usize, usize, [u64; 3])>,
}

impl Group {
    fn build(
        maps: &[Mapping],
        cpu: &[bool],
        views: &[(u64, u64)],
        filtered: &mut Vec<Mapping>,
        remaining: usize,
    ) -> Option<Self> {
        let start = filtered.len();
        let mut paged = Vec::new();
        let mut masks = FxHashMap::<(usize, usize), [u64; 3]>::default();
        for (m, &hidden) in maps.iter().zip(cpu) {
            if give_back::in_a_view(views, m.at) {
                if paged.last() != Some(&m.pool) {
                    paged.push(m.pool);
                }
                continue;
            }
            if !hidden {
                filtered.push(*m);
            }
            if m.len == 0 {
                return None;
            }
            let first = m.offset / PAGE;
            let last = m.offset.checked_add(m.len - 1)? / PAGE;
            // Multi-page CPU pieces require the general minimum-length walk.
            if hidden && first != last {
                return None;
            }
            let slot = if hidden {
                2
            } else {
                usize::from(last - first + 1 >= SPECIFIC)
            };
            let (lo, hi) = ((first / 64) as usize, (last / 64) as usize);
            if hi >= MAX_WORDS || hi - lo >= remaining {
                return None;
            }
            let left = u64::MAX << (first % 64);
            let right = u64::MAX >> (63 - last % 64);
            for w in lo..=hi {
                let bits = if w == lo { left } else { u64::MAX };
                let bits = if w == hi { bits & right } else { bits };
                masks.entry((m.pool, w)).or_default()[slot] |= bits;
            }
            if masks.len() > remaining {
                return None;
            }
        }
        let last = maps.last()?;
        Some(Self {
            first: maps[0].at,
            end: last.at.checked_add(last.len)?,
            count: maps.len(),
            filtered: start..filtered.len(),
            paged,
            masks: masks
                .into_iter()
                .map(|((pool, w), bits)| (pool, w, bits))
                .collect(),
        })
    }
}

type Previous<'a> = (&'a PageView, Vec<(usize, usize)>, u64);

impl Cache {
    /// `prior` must name the view last returned here and cover all edits to it.
    /// The caller passes None if that proof is unavailable. Returning None
    /// drops the cache and delegates to the full builder.
    pub(super) fn update(
        &mut self,
        maps: &[Mapping],
        views: &[(u64, u64)],
        prior: Option<Previous<'_>>,
        classify: impl FnOnce(&[u64]) -> (u64, Vec<bool>),
    ) -> Option<PageView> {
        if self.skip != 0 {
            self.skip -= 1;
            return None;
        }
        let old = std::mem::take(&mut self.groups);
        let mut clean = Vec::with_capacity(old.len());
        let mut addresses = Vec::new();
        let mut from = 0;
        let expected = prior.as_ref().map(|p| p.2);
        let mut previous: &[Mapping] = &[];
        if let Some((view, mut edits, _)) = prior {
            previous = &view.for_gpu;
            edits.sort_unstable();
            let mut edits = edits.into_iter().peekable();
            for group in old {
                while edits.peek().is_some_and(|&(_, b)| b as u64 <= group.first) {
                    edits.next();
                }
                if edits.peek().is_some_and(|&(a, _)| (a as u64) < group.end) {
                    continue;
                }
                let first = from + maps[from..].partition_point(|m| m.at < group.first);
                let end = first.checked_add(group.count)?;
                if maps.get(first)?.at != group.first
                    || maps.get(end - 1)?.at.checked_add(maps[end - 1].len)? != group.end
                {
                    return None;
                }
                addresses.extend(maps[from..first].iter().map(|m| m.at));
                clean.push((first, group));
                from = end;
            }
        }
        addresses.extend(maps[from..].iter().map(|m| m.at));
        let (visibility, cpu) = classify(&addresses);
        if expected.is_some_and(|r| r != visibility) || cpu.len() != addresses.len() {
            return None;
        }
        // Unsupported layouts tend to persist. Avoid redoing the partial
        // classification on every follow until another trial is due.
        self.skip = 32;
        let mut groups = Vec::with_capacity(clean.len() + cpu.len().div_ceil(GROUP));
        let mut filtered = Vec::with_capacity(maps.len().min(previous.len() + cpu.len()));
        let mut remaining = MAX_WORDS;
        let mut pos = 0;
        from = 0;
        let mut clean = clean.into_iter().peekable();
        loop {
            let stop = clean.peek().map_or(maps.len(), |(i, _)| *i);
            for rows in maps[from..stop].chunks(GROUP) {
                let end = pos + rows.len();
                let group = Group::build(rows, &cpu[pos..end], views, &mut filtered, remaining)?;
                remaining = remaining.checked_sub(group.masks.len())?;
                groups.push(group);
                pos = end;
            }
            let Some((first, mut group)) = clean.next() else {
                break;
            };
            let start = filtered.len();
            filtered.extend_from_slice(previous.get(group.filtered)?);
            group.filtered = start..filtered.len();
            remaining = remaining.checked_sub(group.masks.len())?;
            from = first + group.count;
            groups.push(group);
        }
        if filtered.len() < filtered.capacity() / 2 {
            filtered.shrink_to_fit();
        }
        // Bound the combined mask lengths independently. A single mask at
        // a high offset otherwise requires a dense prefix in each pool.
        let mut dense = MAX_WORDS;
        let mut combined = FxHashMap::<usize, Vec<[u64; 3]>>::default();
        let mut paged = std::collections::HashSet::new();
        for group in &groups {
            paged.extend(group.paged.iter().copied());
            for &(pool, word, [short, long, cpu]) in &group.masks {
                let words = combined.entry(pool).or_default();
                if words.len() <= word {
                    dense = dense.checked_sub(word + 1 - words.len())?;
                    words.resize(word + 1, [0; 3]);
                }
                let dst = &mut words[word];
                dst[0] |= short;
                dst[1] |= long;
                dst[2] |= cpu;
            }
        }
        let reach = combined
            .into_iter()
            .map(|(id, words)| {
                (
                    id,
                    words
                        .into_iter()
                        .map(|[short, long, cpu]| short | (long & !cpu))
                        .collect(),
                )
            })
            .collect();
        // Repartition on the next pass if repeated single inserts have left
        // many short groups. This cache never retains an old page view.
        if groups.len() <= maps.len().div_ceil(GROUP) * 2 + 4 {
            self.groups = groups;
        }
        self.skip = 0;
        Some(PageView {
            visibility,
            reach,
            for_gpu: Rc::new(filtered),
            paged,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::regions::{Piece, reachable};
    use super::*;

    fn mapping(i: usize) -> Mapping {
        Mapping {
            at: (i as u64 + 1) * PAGE * 4,
            len: PAGE,
            pool: i % 7,
            base: 1000 + i % 7,
            pool_len: PAGE * 512,
            offset: i as u64 % 497 * PAGE,
        }
    }

    fn check(view: &PageView, maps: &[Mapping], views: &[(u64, u64)], cpu: impl Fn(u64) -> bool) {
        let mut filtered = Vec::new();
        let mut pieces = Vec::new();
        let mut paged = std::collections::HashSet::new();
        for m in maps {
            if give_back::in_a_view(views, m.at) {
                paged.insert(m.pool);
                continue;
            }
            let cpu_only = cpu(m.at);
            if !cpu_only {
                filtered.push(*m);
            }
            pieces.push(Piece {
                pool: m.pool,
                offset: m.offset,
                len: m.len,
                cpu_only,
            });
        }
        assert_eq!(view.paged, paged);
        assert_eq!(view.reach, reachable(&pieces));
        assert_eq!(&*view.for_gpu, &filtered);
    }

    #[test]
    fn a_cpu_alias_can_hide_only_the_long_contribution_in_another_group() {
        let mut cache = Cache::default();
        let mut maps: Vec<_> = (0..GROUP * 3).map(mapping).collect();
        let long = &mut maps[GROUP - 1];
        long.len = 80 * PAGE;
        long.pool = 77;
        long.offset = PAGE * 60;
        for m in &mut maps[GROUP..] {
            m.at += 80 * PAGE;
        }
        maps[GROUP].pool = 77;
        maps[GROUP].offset = 75 * PAGE;
        let addr = maps[GROUP].at;
        let v = cache
            .update(&maps, &[], None, |a| (0, vec![false; a.len()]))
            .unwrap();
        let hidden = |at| at == addr;
        let w = cache
            .update(
                &maps,
                &[],
                Some((&v, vec![(addr as usize, (addr + PAGE) as usize)], 1)),
                |a| {
                    assert_eq!(a.len(), GROUP);
                    (1, a.iter().copied().map(hidden).collect())
                },
            )
            .unwrap();
        check(&w, &maps, &[], hidden);
        assert_ne!(w.reach[&77], v.reach[&77]);
        // Cut an interior page. Both fragments must be reclassified, including the old start.
        let old = maps[GROUP - 1];
        maps[GROUP - 1].len = 8 * PAGE;
        let cut = old.at + 8 * PAGE;
        maps.insert(
            GROUP,
            Mapping {
                at: cut + PAGE,
                offset: old.offset + 9 * PAGE,
                len: 71 * PAGE,
                ..old
            },
        );
        let x = cache
            .update(
                &maps,
                &[],
                Some((&w, vec![(cut as usize, (cut + PAGE) as usize)], 1)),
                |a| {
                    assert!(a.contains(&old.at) && a.contains(&(cut + PAGE)));
                    (1, a.iter().copied().map(hidden).collect())
                },
            )
            .unwrap();
        check(&x, &maps, &[], hidden);
        check(&v, &v.for_gpu, &[], |_| false);
    }

    #[test]
    fn missing_proof_changed_pager_concurrent_protection_or_general_lengths() {
        let mut cache = Cache::default();
        let mut maps: Vec<_> = (0..GROUP * 2).map(mapping).collect();
        let visible = |a: &[u64]| (7, vec![false; a.len()]);
        let v = cache.update(&maps, &[], None, visible).unwrap();
        maps[12].base += 7;
        let views = [(maps[0].at, 5 * PAGE)];
        let w = cache
            .update(&maps, &views, None, |a| {
                assert_eq!(a.len(), maps.len());
                visible(a)
            })
            .unwrap();
        check(&w, &maps, &views, |_| false);
        assert_ne!(v.paged, w.paged);
        assert!(
            cache
                .update(&maps, &views, Some((&w, vec![], 7)), |a| (
                    8,
                    vec![false; a.len()]
                ))
                .is_none()
        );
        assert!(cache.groups.is_empty());
        maps[6].offset += 1;
        assert!(
            cache
                .update(&maps, &[], None, |a| (9, vec![true; a.len()]))
                .is_none()
        );
        assert!(cache.groups.is_empty());
        for _ in 0..32 {
            assert!(
                cache
                    .update(&maps, &[], None, |_| panic!(
                        "unsupported layout retried too soon"
                    ))
                    .is_none()
            );
        }
        assert!(cache.update(&maps, &[], None, visible).is_some());
        maps[6].offset = MAX_WORDS as u64 * 64 * PAGE;
        assert!(cache.update(&maps, &[], None, visible).is_none());
    }

    #[test]
    fn sparse_pool_masks_count_the_dense_prefix_too() {
        let mut maps = [mapping(1), mapping(2)];
        for m in &mut maps {
            m.offset = MAX_WORDS as u64 * 32 * PAGE;
            m.pool_len = m.offset + PAGE;
        }
        let mut cache = Cache::default();
        assert!(
            cache
                .update(&maps, &[], None, |a| (0, vec![false; a.len()]))
                .is_none()
        );
        assert!(cache.groups.is_empty());
    }

    #[test]
    fn edited_groups_match_a_complete_walk_after_insert_remove_remap_and_protection() {
        let mut cache = Cache::default();
        let mut maps: Vec<_> = (0..GROUP * 9).map(mapping).collect();
        let mut hidden = std::collections::HashSet::new();
        let mut prior = cache
            .update(&maps, &[], None, |a| (0, vec![false; a.len()]))
            .unwrap();
        let mut seed = 191u64;
        for pass in 1..=160 {
            let mut edits = Vec::new();
            for n in 0..1 + pass % 9 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let i = (seed >> 20) as usize % maps.len();
                let mut at = maps[i].at;
                match (pass + n) % 4 {
                    0 => {
                        maps.remove(i);
                    }
                    1 if i + 1 == maps.len() || maps[i + 1].at - at >= 2 * PAGE => {
                        at += PAGE;
                        maps.insert(
                            i + 1,
                            Mapping {
                                at,
                                ..mapping(i + 4)
                            },
                        );
                    }
                    2 => {
                        maps[i].offset = (maps[i].offset + PAGE) % (500 * PAGE);
                    }
                    _ => {
                        if !hidden.insert(at) {
                            hidden.remove(&at);
                        }
                    }
                }
                edits.push((at as usize, (at + PAGE) as usize));
            }
            let view = cache
                .update(&maps, &[], Some((&prior, edits, pass)), |a| {
                    (pass, a.iter().map(|k| hidden.contains(k)).collect())
                })
                .unwrap();
            check(&view, &maps, &[], |at| hidden.contains(&at));
            prior = view;
        }
    }
}
