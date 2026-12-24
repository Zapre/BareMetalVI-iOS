//! Reuse the visibility contributions of unchanged groups of address mappings.
//! Mapping and protection histories cover the interval from the previous view
//! through the exact snapshot being classified. A cut inside a long mapping
//! invalidates its entire group, including both ends of the cut. Pager changes,
//! missing history and missed generations invalidate every group.
//!
//! Each contribution stores the pages of its short pieces as masks and the few
//! others whole, as regions::reachable takes them. Combine them across groups
//! BEFORE hiding pages. A CPU alias in one group can hide a long mapping in a
//! different group, but never a short one.
//!
//! The title maps a few pieces of several pages for the CPU only, from its
//! start on: while a layout with one was refused, every picture walked all
//! 60,000 mappings (`BAREMETAL_PAGE_VIEW_GROUPS=0`).

use super::super::{
    give_back,
    regions::{ONE_HIDDEN, PAGE, Piece, SHORT, Span, shown_of},
};
use super::{Mapping, PageView};
use baremetal_core::fast_hash::{FxHashMap, FxHashSet};
use std::{ops::Range, rc::Rc};

const GROUP: usize = 1024;
const MAX_WORDS: usize = 65536;

/// `BAREMETAL_PAGE_VIEW_GROUPS`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Mode {
    /// Layouts with a CPU-only piece of several pages are walked whole.
    Old,
    #[default]
    On,
    /// As `On`, and walked whole too: the caller compares and takes that one.
    Verify,
}

impl Mode {
    pub(super) fn read() -> Self {
        static MODE: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();
        *MODE.get_or_init(|| match baremetal_core::switches::PAGE_VIEW_GROUPS.value().as_str() {
            "0" | "off" => Mode::Old,
            "verify" => Mode::Verify,
            _ => Mode::On,
        })
    }
}

/// `verify`: whether the groups said what the whole walk did, and how often not.
pub(super) fn same(groups: &PageView, whole: &PageView) -> bool {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static ASKED: AtomicU64 = AtomicU64::new(0);
    static WRONG: AtomicU64 = AtomicU64::new(0);
    let same = groups.reach == whole.reach && groups.paged == whole.paged && *groups.for_gpu == *whole.for_gpu;
    let asked = ASKED.fetch_add(1, Relaxed) + 1;
    if !same || asked.is_multiple_of(1024) {
        let wrong = WRONG.fetch_add(u64::from(!same), Relaxed) + u64::from(!same);
        tracing::info!(asked, wrong, "page views by groups of mappings checked against the whole walk");
    }
    same
}

#[derive(Default)]
pub(super) struct Cache {
    pub(super) mode: Mode,
    groups: Vec<Group>,
    skip: usize,
}

struct Group {
    first: u64,
    end: u64,
    count: usize,
    filtered: Range<usize>,
    paged: Vec<usize>,
    /// Pool, word of its pages, and the pages of short pieces and of CPU-only ones of a page.
    masks: Vec<(usize, usize, [u64; 2])>,
    /// Pool and pages of every other piece, and the words those are in.
    rest: Vec<(usize, Span)>,
    rest_words: usize,
}

impl Group {
    fn build(
        maps: &[Mapping],
        cpu: &[bool],
        views: &[(u64, u64)],
        filtered: &mut Vec<Mapping>,
        remaining: usize,
        mode: Mode,
    ) -> Option<Self> {
        let start = filtered.len();
        let mut paged = Vec::new();
        let mut masks = FxHashMap::<(usize, usize), [u64; 2]>::default();
        let (mut rest, mut rest_words) = (Vec::new(), 0);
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
            if m.offset.checked_add(m.len - 1)? / PAGE / 64 >= MAX_WORDS as u64 {
                return None;
            }
            let span = Span::of(0, &Piece { pool: m.pool, offset: m.offset, len: m.len, cpu_only: hidden });
            let slot = match span.order() {
                SHORT => 0,
                ONE_HIDDEN => 1,
                _ => {
                    if hidden && mode == Mode::Old {
                        return None;
                    }
                    rest_words += span.word_range().count();
                    if rest_words > remaining {
                        return None;
                    }
                    rest.push((m.pool, span));
                    continue;
                }
            };
            for (w, bits) in span.words() {
                masks.entry((m.pool, w)).or_default()[slot] |= bits;
            }
            if masks.len() + rest_words > remaining {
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
            rest,
            rest_words,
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
        let mode = self.mode;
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
                let group = Group::build(rows, &cpu[pos..end], views, &mut filtered, remaining, mode)?;
                remaining = remaining.checked_sub(group.masks.len() + group.rest_words)?;
                groups.push(group);
                pos = end;
            }
            let Some((first, mut group)) = clean.next() else {
                break;
            };
            let start = filtered.len();
            filtered.extend_from_slice(previous.get(group.filtered)?);
            group.filtered = start..filtered.len();
            remaining = remaining.checked_sub(group.masks.len() + group.rest_words)?;
            from = first + group.count;
            groups.push(group);
        }
        if filtered.len() < filtered.capacity() / 2 {
            filtered.shrink_to_fit();
        }
        // Bound the combined mask lengths independently. A single mask at
        // a high offset otherwise requires a dense prefix in each pool.
        let mut dense = MAX_WORDS;
        let mut combined = FxHashMap::<usize, (Vec<[u64; 2]>, Vec<Span>)>::default();
        let mut paged = FxHashSet::default();
        for group in &groups {
            paged.extend(group.paged.iter().copied());
            for &(pool, span) in &group.rest {
                combined.entry(pool).or_default().1.push(span);
            }
            for &(pool, word, [short, hidden]) in &group.masks {
                let (words, _) = combined.entry(pool).or_default();
                if words.len() <= word {
                    dense = dense.checked_sub(word + 1 - words.len())?;
                    words.resize(word + 1, [0; 2]);
                }
                let dst = &mut words[word];
                dst[0] |= short;
                dst[1] |= hidden;
            }
        }
        for (words, rest) in combined.values() {
            let len = rest.iter().map(|s| *s.word_range().end() + 1).max().unwrap_or(0);
            dense = dense.checked_sub(len.saturating_sub(words.len()))?;
        }
        let reach = combined
            .into_iter()
            .map(|(id, (words, mut rest))| (id, shown_of(words, &mut rest)))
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
        let mut paged = FxHashSet::default();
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
        cache.mode = Mode::Old;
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
        cache.mode = Mode::On;
        let w = cache.update(&maps, &[], None, |a| (9, vec![true; a.len()])).unwrap();
        check(&w, &maps, &[], |_| true);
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

    /// Pieces of every length, for the CPU only and not, over each other in different groups: as
    /// the title maps them. Each walk by groups says what the whole walk does.
    #[test]
    fn cpu_only_pieces_of_several_pages_match_a_complete_walk_and_keep_clean_groups() {
        let mut seed = 0x51_7cc1_b727_220a_95u128 as u64;
        let mut rand = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 9) % n
        };
        for case in 0..24 {
            let mut at = PAGE;
            let mut maps = Vec::new();
            for _ in 0..GROUP * 4 {
                let pages = [1, 1, 1, 1, 2, 3, 63, 64, 65, 130, 400][rand(if case % 3 == 0 { 11 } else { 6 }) as usize];
                let offset = rand(900) * PAGE + if rand(9) == 0 { 4096 } else { 0 };
                maps.push(Mapping { at, len: pages * PAGE, pool: rand(5) as usize, base: 9, pool_len: 1400 * PAGE, offset });
                at += (pages + rand(2)) * PAGE;
            }
            let hidden = |salt: u64| move |at: u64| (at / PAGE).wrapping_mul(0x9E37_79B9 + salt) >> 7 & 3 == 0;
            let mut cache = Cache::default();
            let classify = |a: &[u64]| (1, a.iter().map(|&k| hidden(0)(k)).collect::<Vec<_>>());
            let first = cache.update(&maps, &[], None, classify).expect("no layout of these is refused");
            check(&first, &maps, &[], hidden(0));
            // One mapping goes: only its group is classified again.
            let gone = maps.remove(GROUP * 2 + 5);
            let mut asked = 0;
            let next = cache
                .update(&maps, &[], Some((&first, vec![(gone.at as usize, (gone.at + gone.len) as usize)], 1)), |a| {
                    asked = a.len();
                    classify(a)
                })
                .unwrap();
            assert_eq!(asked, GROUP - 1);
            check(&next, &maps, &[], hidden(0));
        }
    }

    /// A trace's mappings (`BAREMETAL_POOL_REPLAY=<trace>`), followed once a frame from
    /// `BAREMETAL_POOL_REPLAY_FROM` on: the groups against the whole walk, and the time of both.
    #[test]
    #[ignore]
    fn groups_follow_a_trace() {
        use super::super::super::{memory::*, pool_trace::Record};
        let Ok(path) = std::env::var("BAREMETAL_POOL_REPLAY") else { return };
        let from: u64 = std::env::var("BAREMETAL_POOL_REPLAY_FROM").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
        let file = std::io::BufReader::new(std::fs::File::open(path).unwrap());
        let (_, records, _) = super::super::super::pool_trace::read_cut(file, true).unwrap();
        let table = PoolTable::default();
        let mut kinds = std::collections::HashMap::new();
        let mut cache = Cache::default();
        let mut prior: Option<(u64, PageView)> = None;
        let (mut times, mut seen) = ([Vec::new(), Vec::new()], 0);
        for r in records {
            let frame = match r {
                Record::Map { frame, .. } | Record::Unmap { frame, .. } => frame,
                _ => continue,
            };
            if frame != seen && seen >= from {
                let (generation, maps) = table.gpu_mappings();
                let cpu = |at: u64| kinds.get(&at).copied().unwrap_or(false);
                let t = std::time::Instant::now();
                let edits = prior.as_ref().and_then(|(g, _)| table.idle_edits(*g, generation));
                let known = prior.as_ref().zip(edits).map(|((_, v), e)| (v, e, 0));
                let view = cache.update(&maps, &[], known, |a| (0, a.iter().map(|&k| cpu(k)).collect()));
                times[0].push(t.elapsed().as_secs_f64() * 1e3);
                let t = std::time::Instant::now();
                let (mut pieces, mut filtered) = (Vec::with_capacity(maps.len()), Vec::with_capacity(maps.len()));
                for m in &maps {
                    let cpu_only = cpu(m.at);
                    pieces.push(Piece { pool: m.pool, offset: m.offset, len: m.len, cpu_only });
                    if !cpu_only { filtered.push(*m); }
                }
                let reach = reachable(&pieces);
                times[1].push(t.elapsed().as_secs_f64() * 1e3);
                let view = view.expect("no layout is refused");
                assert_eq!(view.reach, reach, "frame {seen}");
                assert_eq!(&*view.for_gpu, &filtered);
                prior = Some((generation, view));
            }
            seen = frame;
            match r {
                Record::Map { title_at, len, pool: Some(id), offset, gpu, .. } => {
                    let id = id as usize;
                    // The trace says nothing of the pieces of several pages: every fifth is hidden.
                    let hidden = if len > PAGE && len < 64 * PAGE { title_at / PAGE % 5 == 0 } else { !gpu };
                    kinds.insert(title_at, hidden);
                    let info = PoolInfo { id, base: 0x1000 * id, len: 1 << 40, memory_entry: None };
                    table.mapped(title_at as usize, len as usize, &info, offset as usize);
                }
                Record::Unmap { title_at, len, .. } => table.unmapped(title_at as usize, len as usize),
                _ => {}
            }
        }
        for (name, t) in ["groups", "whole walk"].iter().zip(&mut times) {
            t.sort_by(f64::total_cmp);
            println!("{name}: {} follows, median {:.2} ms, 90 % {:.2}", t.len(), t[t.len() / 2], t[t.len() * 9 / 10]);
        }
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
