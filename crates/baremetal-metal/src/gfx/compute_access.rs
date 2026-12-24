//! Compute buffer spans compared by memory, independent of Metal.

use super::alias_ranges;

pub(super) const RAW: u16 = 1 << 0;
pub(super) const WAW: u16 = 1 << 1;
pub(super) const WAR: u16 = 1 << 2;
pub(super) const IDENTICAL: u16 = 1 << 3;
pub(super) const PARTIAL: u16 = 1 << 4;
pub(super) const WHOLE_BUFFER: u16 = 1 << 5;
pub(super) const HEAP_UNKNOWN: u16 = 1 << 6;
pub(super) const ALL_WRITES: u16 = 1 << 7;
pub(super) const RAW_BINDLESS: u16 = 1 << 8;
pub(super) const SAME_PIPELINE: u16 = 1 << 9;
pub(super) const COVERED_SYNTHETIC: u16 = 1 << 10;
pub(super) const COVERED_TITLE: u16 = 1 << 11;
pub(super) const EXACT: u16 = 1 << 12;
pub(super) const CONSERVATIVE: u16 = 1 << 13;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Access {
    pub(super) start: u64,
    pub(super) end: u64,
    pub(super) writes: bool,
    pub(super) pool_pairs: bool,
}

impl Access {
    pub(super) fn conflicts(self, next: Self) -> bool {
        (self.writes || next.writes) && self.start < next.end && next.start < self.end
    }

    pub(super) fn classify(self, next: Self) -> u16 {
        if !self.conflicts(next) {
            return 0;
        }
        let hazard = match (self.writes, next.writes) {
            (true, true) => WAW,
            (true, false) => RAW,
            _ => WAR,
        };
        let shape = if self.start == next.start && self.end == next.end {
            IDENTICAL
        } else {
            PARTIAL
        };
        let broad = if self.pool_pairs || next.pool_pairs {
            WHOLE_BUFFER | CONSERVATIVE
        } else {
            0
        };
        hazard | shape | broad
    }
}

#[inline]
pub(super) fn conflicts(prior: &[Access], next: &[Access]) -> bool {
    // A wave can name an entire pool. Compare read-only spans only with
    // writers, but keep the immediate conflict and small-list paths cheap.
    if prior.len() >= 8 && next.len() >= 8 {
        if prior[0].conflicts(next[0]) {
            return true;
        }
        let reads_against = |reads: &[Access], other: &[Access]| {
            other
                .iter()
                .any(|w| w.writes && reads.iter().any(|r| r.conflicts(*w)))
        };
        let Some(first) = prior.iter().find(|p| p.writes) else {
            return reads_against(prior, next);
        };
        // Don't scan a long next list up front for a short prior wave.
        if next.len() <= prior.len() {
            let Some(other) = next.iter().find(|n| n.writes) else {
                return reads_against(next, prior);
            };
            // These two writers alone suffice to prove a conflict, never its absence.
            if first.conflicts(*other) {
                return true;
            }
        }
        if long_lists(prior, next) {
            return sparse_conflicts(prior, next);
        }
    }
    next.iter().any(|n| prior.iter().any(|p| p.conflicts(*n)))
}

fn long_lists(prior: &[Access], next: &[Access]) -> bool {
    prior.len() >= 32 && next.len() >= 16
}

// In a mixed wave (#681) a read can only conflict with a prior writer.
// Index a few writers on the stack after address translation. On overflow
// use the complete lists, never a truncated subset. Nothing outlives the scan.
struct Writers<'a> {
    entries: [&'a Access; 4],
    len: usize,
}

impl<'a> Writers<'a> {
    fn of(prior: &'a [Access]) -> Option<Self> {
        let mut entries = [prior.first()?; 4];
        let mut len = 0;
        for p in prior.iter().filter(|p| p.writes) {
            *entries.get_mut(len)? = p;
            len += 1;
        }
        Some(Self { entries, len })
    }

    fn spans(&self) -> &[&Access] {
        &self.entries[..self.len]
    }
}

// Keep this scan out of the short-list and immediate-conflict paths.
#[inline(never)]
fn sparse_conflicts(prior: &[Access], next: &[Access]) -> bool {
    // A conflict in the first two spans needs no index.
    let (head, rest) = next.split_at(2);
    if head.iter().any(|n| prior.iter().any(|p| p.conflicts(*n))) {
        return true;
    }
    let Some(writers) = Writers::of(prior) else {
        return rest.iter().any(|n| prior.iter().any(|p| p.conflicts(*n)));
    };
    rest.iter().any(|n| {
        if n.writes {
            prior.iter().any(|p| p.conflicts(*n))
        } else {
            writers.spans().iter().any(|p| p.conflicts(*n))
        }
    })
}

pub(super) fn conflict_flags(prior: &[Access], next: &[Access]) -> u16 {
    let mut flags = 0;
    // A read/read pair contributes no flags. Keep the direction of every
    // remaining comparison so the read-after-write and write-after-read bits agree.
    if long_lists(prior, next)
        && let Some(writers) = Writers::of(prior)
    {
        for b in next {
            if b.writes {
                for a in prior {
                    flags |= a.classify(*b);
                }
            } else {
                for a in writers.spans() {
                    flags |= a.classify(*b);
                }
            }
        }
        return flags;
    }
    for a in prior {
        for b in next {
            flags |= a.classify(*b);
        }
    }
    flags
}

/// A compute plan often visits the same pool pairs on consecutive dispatches.
/// The backing map is immutably borrowed for this plan. Neither its results nor
/// heap contents are retained into a later plan. Always read both descriptors
/// again and key by the full range, never by the slot or the heap alone.
pub(super) struct PairLookups<'a> {
    pools: &'a alias_ranges::Backing,
    // (GPU start, GPU end, compared start). Translation preserves the length.
    slots: Vec<(u64, u64, u64)>,
    miss_run: usize,
}

impl<'a> PairLookups<'a> {
    pub(super) fn new(pools: &'a alias_ranges::Backing) -> Self {
        Self { pools, slots: Vec::new(), miss_run: 0 }
    }

    // Stop indexing a changing list after 64 consecutive failed comparisons.
    // First visits to new positions are not comparisons.
    pub(super) fn active(&self) -> bool {
        self.miss_run < 64
    }

    fn resolve(&mut self, slot: usize, start: u64, end: u64) -> (u64, u64) {
        if end <= start || slot >= 16_384 {
            return alias_ranges::compared(self.pools, start, end);
        }
        if let Some(&(s, e, base)) = self.slots.get(slot)
            && (s, e) == (start, end)
        {
            // backing_of already checked the addition, or this is the original interval.
            self.miss_run = 0;
            return (base, base + (end - start));
        }
        let result = alias_ranges::compared(self.pools, start, end);
        let entry = (start, end, result.0);
        if slot == self.slots.len() {
            self.slots.push(entry);
        } else if let Some(old) = self.slots.get_mut(slot) {
            self.miss_run += 1;
            *old = entry;
        }
        result
    }

    pub(super) fn collect<'b>(&'b mut self, out: &'b mut Vec<Access>) -> impl FnMut(u64, u64, bool, bool) + 'b {
        let mut position = 0;
        collect_using(out, move |start, end, pair| {
            if !pair {
                return alias_ranges::compared(self.pools, start, end);
            }
            let slot = position;
            position += 1;
            self.resolve(slot, start, end)
        })
    }
}

/// NativeHost::write_pairs writes two consecutive descriptors over the same bytes.
/// Read both, including any guest resolution, but pay for one alias lookup and
/// one span when they agree. Duplicates affect neither the existence of a
/// conflict nor the union of its diagnostic flags. Forget the last input at
/// each dispatch: no result survives a change in the borrowed alias map.
pub(super) fn collector(
    out: &mut Vec<Access>,
    pools: Option<&alias_ranges::Backing>,
) -> impl FnMut(u64, u64, bool, bool) {
    collect_using(out, move |start, end, _| match pools {
        Some(b) => alias_ranges::compared(b, start, end),
        None => (start, end),
    })
}

/// How a plan finds where a range lies (`BAREMETAL_HAZARD_NEAR`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NearMode {
    Off,
    On,
    Verify,
}

impl NearMode {
    pub(super) fn of(value: &str) -> Self {
        match value {
            "0" | "off" => Self::Off,
            "verify" => Self::Verify,
            _ => Self::On,
        }
    }
}

/// [`collector`] from the intervals looked up lately ([`alias_ranges::Pools`]), which outlive a
/// plan and go when a buffer comes or goes there. `VERIFY`: from the tree, with what the
/// intervals say beside it.
pub(super) fn near_collector<const VERIFY: bool>(
    out: &mut Vec<Access>,
    pools: &alias_ranges::Pools,
) -> impl FnMut(u64, u64, bool, bool) {
    collect_using(out, move |start, end, _| {
        let near = pools.compared_near(start, end);
        if VERIFY {
            return checked(near, alias_ranges::compared(pools.map(), start, end));
        }
        near
    })
}

/// The tree's answer, said when the interval's was another.
fn checked(near: (u64, u64), tree: (u64, u64)) -> (u64, u64) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static ASKED: AtomicU64 = AtomicU64::new(0);
    static WRONG: AtomicU64 = AtomicU64::new(0);
    let asked = ASKED.fetch_add(1, Relaxed) + 1;
    if near != tree {
        let wrong = WRONG.fetch_add(1, Relaxed) + 1;
        if wrong <= 64 {
            tracing::warn!(wrong, ?near, ?tree, "hazard intervals: a range lies elsewhere than the tree says");
        }
    }
    if asked.is_power_of_two() && asked >= 1 << 20 {
        tracing::info!(asked, wrong = WRONG.load(Relaxed), "hazard intervals checked against the tree");
    }
    tree
}

fn collect_using(
    out: &mut Vec<Access>,
    mut compare: impl FnMut(u64, u64, bool) -> (u64, u64),
) -> impl FnMut(u64, u64, bool, bool) {
    let mut previous = None;
    move |start, end, writes, pool_pairs| {
        let raw = Access {
            start,
            end,
            writes,
            pool_pairs,
        };
        if previous == Some(raw) {
            return;
        }
        previous = Some(raw);
        let (start, end) = compare(start, end, pool_pairs);
        out.push(Access { start, end, ..raw });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alias_ranges::Backing;

    fn span(start: u64, end: u64, writes: bool, pool_pairs: bool) -> Access {
        Access {
            start,
            end,
            writes,
            pool_pairs,
        }
    }

    fn all_pairs(prior: &[Access], next: &[Access]) -> bool {
        next.iter().any(|n| prior.iter().any(|p| p.conflicts(*n)))
    }

    #[test]
    fn sparse_waves_check_last_writer_overflow_and_prior_readers() {
        let mut prior = [span(0, 16, false, false); 32];
        let mut next = [span(32, 64, false, false); 16];
        next[2] = span(80, 96, true, false);
        for (i, p) in prior[28..].iter_mut().enumerate() {
            let at = 128 + 32 * i as u64;
            *p = span(at, at + 16, true, false);
        }
        assert_eq!(Writers::of(&prior).unwrap().spans().len(), 4);
        assert!(!conflicts(&prior, &next));
        next[15] = span(239, 240, false, true);
        assert!(conflicts(&prior, &next));
        assert_eq!(
            conflict_flags(&prior, &next),
            RAW | PARTIAL | WHOLE_BUFFER | CONSERVATIVE
        );
        next[15] = span(0, 16, true, false);
        assert!(conflicts(&prior, &next));
        assert_eq!(conflict_flags(&prior, &next), WAR | IDENTICAL);
        prior[27] = span(320, 336, true, false);
        assert!(Writers::of(&prior).is_none());
        next[15] = prior[31];
        assert!(conflicts(&prior, &next));
        assert_eq!(conflict_flags(&prior, &next), WAW | IDENTICAL);
    }

    #[test]
    fn sparse_decisions_and_flags_match_exhaustive_pairs_in_both_directions() {
        let mut seed = 0x61ce_99acu32;
        let mut rand = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            u64::from(seed >> 8)
        };
        let mut list = |len: usize, writers: usize, base: u64| {
            let mut spans = (0..len)
                .map(|i| {
                    let start = base + rand() % 4096;
                    span(start, start.saturating_add(rand() % 32), i < writers, rand() % 2 == 0)
                })
                .collect::<Vec<_>>();
            // Shuffle without changing the count of writers.
            for i in (1..len).rev() {
                spans.swap(i, rand() as usize % (i + 1));
            }
            spans
        };
        for case in 0..4096 {
            let base = if case & 1 == 0 { 0 } else { u64::MAX - 4095 };
            let m = [31, 32, 33, 80, 127][(case / 4) % 5];
            let n = [15, 16, 17, 32, 80][(case / 20) % 5];
            let a = list(m, (case / 100) % 7, base);
            let b = list(n, [0, 1, 4, 5, n][(case / 700) % 5], if case & 2 == 0 { base } else { 8192 });
            for (prior, next) in [(&a, &b), (&b, &a)] {
                let mut flags = 0;
                for p in prior {
                    for n in next {
                        flags |= p.classify(*n);
                    }
                }
                assert_eq!(conflicts(prior, next), all_pairs(prior, next), "case {case}");
                assert_eq!(conflict_flags(prior, next), flags, "case {case}");
            }
        }
    }

    #[test]
    fn long_reads_find_first_and_last_writers_in_either_list() {
        let read = span(100, 200, false, true);
        let reads = [read; 80];
        let mut mixed = reads;
        assert!(!conflicts(&reads, &mixed));
        for at in [0, 1, 79] {
            for (start, end, hit) in [(0, 100, false), (200, 201, false), (199, 201, true)] {
                mixed[at] = span(start, end, true, false);
                assert_eq!(conflicts(&reads, &mixed), hit);
                assert_eq!(conflicts(&mixed, &reads), hit);
                assert_eq!(conflicts(&mixed[..8], &reads), hit && at < 8);
            }
            mixed[at] = read;
        }
        mixed[0].writes = true;
        assert!(conflicts(&mixed, &mixed));
    }

    #[test]
    fn two_writers_prove_conflict_but_disjoint_writers_do_not_prove_safety() {
        let mut prior = [span(0, 8, false, false); 80];
        let mut next = [span(8, 16, false, true); 24];
        prior[79] = span(100, 200, true, true);
        next[20] = span(199, 201, true, false);
        assert!(conflicts(&prior, &next));
        assert!(conflicts(&next, &prior));
        assert_eq!(
            conflict_flags(&prior, &next),
            WAW | PARTIAL | WHOLE_BUFFER | CONSERVATIVE
        );

        next[20].start = 200;
        assert!(!conflicts(&prior, &next));
        assert!(!conflicts(&next, &prior));
        for write in [false, true] {
            next[23] = span(100, 200, write, false);
            assert!(conflicts(&prior, &next));
            assert!(conflicts(&next, &prior));
            let hazard = if write { WAW } else { RAW };
            assert_eq!(
                conflict_flags(&prior, &next),
                hazard | IDENTICAL | WHOLE_BUFFER | CONSERVATIVE
            );
        }
    }

    #[test]
    fn read_filter_matches_all_pairs_across_wave_sizes() {
        let mut seed = 0x1048_b41cu32;
        let mut rand = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            u64::from(seed >> 8)
        };
        let mut wave = |read_only: bool, base: u64| {
            let len = [0, 1, 7, 8, 9, 32, 80, 160][rand() as usize % 8];
            (0..len)
                .map(|_| {
                    let start = base + rand() % 4096;
                    let end = start.saturating_add(rand() % 48);
                    span(start, end, !read_only && rand() % 8 == 0, rand() % 2 == 0)
                })
                .collect::<Vec<_>>()
        };
        for case in 0..4096 {
            let base = if case & 4 == 0 { 0 } else { u64::MAX - 4095 };
            let a = wave(case & 1 != 0, base);
            let b = wave(case & 2 != 0, if case & 8 == 0 { base } else { 8192 });
            let expected = all_pairs(&a, &b);
            assert_eq!(conflicts(&a, &b), expected, "case {case}");
            assert_eq!(conflicts(&b, &a), expected, "reversed case {case}");
        }
    }

    #[test]
    #[ignore = "CPU time of synthetic span comparisons, without Metal"]
    fn measure_read_filter() {
        use std::hint::black_box;
        use std::time::Instant;

        fn time(
            a: &[Access],
            b: &[Access],
            iterations: usize,
            check: impl Fn(&[Access], &[Access]) -> bool,
        ) -> f64 {
            let start = Instant::now();
            for _ in 0..iterations {
                black_box(check(black_box(a), black_box(b)));
            }
            start.elapsed().as_nanos() as f64 / iterations as f64
        }

        for (m, n) in [(2, 4), (8, 8), (80, 80), (640, 80)] {
            for case in ["reads", "waw", "late", "sparse", "mixed"] {
                let list = |len: usize, right: bool| {
                    (0..len)
                        .map(|i| {
                            let disjoint = right && matches!(case, "sparse" | "mixed");
                            let start = i as u64 * 128 + if disjoint { 1_000_000 } else { 0 };
                            let writes = match case {
                                "waw" => true,
                                "late" => right && i + 1 == len,
                                "sparse" => right && i % 16 == 0,
                                "mixed" => i % 3 == 2,
                                _ => false,
                            };
                            span(start, start + 80, writes, true)
                        })
                        .collect::<Vec<_>>()
                };
                let (a, b) = (list(m, false), list(n, true));
                assert_eq!(conflicts(&a, &b), all_pairs(&a, &b));
                let ns = time(&a, &b, 400, all_pairs);
                let count = ((750_000.0 / ns) as usize).clamp(64, 300_000);
                let mut times = [[0.0; 11]; 2];
                for i in 0..11 {
                    for which in [i % 2, 1 - i % 2] {
                        times[which][i] = if which == 0 {
                            time(&a, &b, count, all_pairs)
                        } else {
                            time(&a, &b, count, conflicts)
                        };
                    }
                }
                for row in &mut times {
                    row.sort_by(f64::total_cmp);
                }
                println!(
                    "{m}x{n} {case} all={:.1}ns filtered={:.1}ns",
                    times[0][5], times[1][5]
                );
            }
        }
    }

    // The original tracker translated and kept every span, including both halves of a pair.
    fn collect<const COMPACT: bool>(
        out: &mut Vec<Access>,
        pools: Option<&Backing>,
        raw: &[Access],
    ) {
        out.clear();
        if COMPACT {
            let mut visit = collector(out, pools);
            for a in raw {
                visit(a.start, a.end, a.writes, a.pool_pairs);
            }
        } else {
            for &a in raw {
                let (start, end) = match pools {
                    Some(b) => alias_ranges::compared(b, a.start, a.end),
                    None => (a.start, a.end),
                };
                out.push(Access { start, end, ..a });
            }
        }
    }

    #[test]
    fn fresh_pairs_do_not_disable_reuse_but_churn_does() {
        let backing = Backing::new();
        let mut cache = PairLookups::new(&backing);
        for i in 0..128 {
            cache.resolve(i, 1, 8);
        }
        assert!(cache.active());
        for i in 0..63 {
            cache.resolve(i, 2, 8);
        }
        cache.resolve(63, 1, 8);
        assert!(cache.active());
        for i in 64..128 {
            cache.resolve(i, 3, 8);
        }
        assert!(!cache.active());
    }

    #[test]
    fn repeated_pool_lookups_match_every_dispatch_and_reset_between_plans() {
        let mut pools = Backing::from([
            (8, (256, 1_000)),
            (400, (512, 1_000)),
            (768, (1024, u64::MAX - 3)),
        ]);
        for mapped in [Some(1000), Some(2000), None] {
            match mapped {
                Some(base) => { pools.insert(8, (256, base)); }
                None => { pools.remove(&8); }
            }
            let mut cache = PairLookups::new(&pools);
            let mut expected = vec![];
            let mut actual = vec![];
            for i in 0..128 {
                let first = span(8, 32 + i / 8, i % 2 == 0, true);
                let mut raw = vec![
                    first, first, span(400, 428, false, false),
                    span(400, 428, true, true), span(768, 801, true, true),
                    span(500, 500, false, true), span(u64::MAX-2, u64::MAX, true, true),
                ];
                if i % 7 == 0 { raw.reverse(); }
                if i % 5 == 0 { raw.truncate(2); }
                collect::<true>(&mut expected, Some(&pools), &raw);
                actual.clear();
                {
                    let mut push = cache.collect(&mut actual);
                    for a in raw { push(a.start, a.end, a.writes, a.pool_pairs); }
                }
                assert_eq!(actual, expected);
            }
            assert_eq!(cache.resolve(16_384, 8, 10), alias_ranges::compared(&pools, 8, 10));
        }
    }

    /// The spans of a plan's dispatches are the same three ways, and stay so when a buffer goes
    /// between two plans.
    #[test]
    fn near_spans_match_the_tree_and_follow_buffers_that_go() {
        let mut pools = alias_ranges::Pools::default();
        for i in 0..40u64 {
            pools.insert(0x10_0000 + i * 0x4000, (0x10_0000 + (i + 1) * 0x4000, 0x7000_0000 + (i % 7) * 0x4000));
        }
        let raw: Vec<Access> = (0..400u64)
            .map(|i| {
                let start = 0x0f_c000 + (i * 13 % 44) * 0x4000 + i % 3;
                span(start, start + 0x3ffe, i % 5 == 0, i % 2 == 0)
            })
            .collect();
        for gone in 0..40u64 {
            let (mut tree, mut near, mut verify) = (vec![], vec![], vec![]);
            collect::<true>(&mut tree, Some(pools.map()), &raw);
            for a in &raw {
                // One range at a time too: a collector keeps no more than the last one.
                near_collector::<false>(&mut near, &pools)(a.start, a.end, a.writes, a.pool_pairs);
            }
            let mut check = near_collector::<true>(&mut verify, &pools);
            raw.iter().for_each(|a| check(a.start, a.end, a.writes, a.pool_pairs));
            drop(check);
            assert_eq!(near, tree);
            assert_eq!(verify, tree);
            pools.remove(&(0x10_0000 + gone * 0x4000));
        }
        assert_eq!(["0", "1", "", "verify"].map(NearMode::of), [NearMode::Off, NearMode::On, NearMode::On, NearMode::Verify]);
    }

    /// A town picture's dispatches (phone recordings of 24 December: 1,294 dispatches in ~150 plans,
    /// 9,713 pool buffers of which ~1,300 are in use): the old way (tree with the memo of
    /// repeated pairs) against the intervals.
    #[test]
    #[ignore = "CPU benchmark: run --release --ignored --nocapture"]
    fn measure_a_town_picture_of_range_lookups() {
        use std::{hint::black_box, time::Instant};
        let mut seed = 0x5bd1_e995u64;
        let mut rand = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed >> 8
        };
        let mut pools = alias_ranges::Pools::default();
        let mut bases = Vec::new();
        let mut at = 0x11_0000_0000u64;
        for _ in 0..9713 {
            let len = 0x4000 * (1 + rand() % 16);
            pools.insert(at, (at + len, 0x7_0000_0000 + rand() % (1 << 32)));
            bases.push((at, len));
            at += len + 0x4000 * (rand() % 2);
        }
        let used: Vec<_> = (0..1300).map(|_| bases[rand() as usize % bases.len()]).collect();
        for (pairs, views) in [(96usize, 14), (64, 14), (32, 48), (8, 80)] {
            // Each plan's heap holds one run of pairs, written twice; a dispatch adds its own views.
            let plans: Vec<Vec<Vec<Access>>> = (0..150)
                .map(|_| {
                    let first = rand() as usize % (used.len() - pairs);
                    (0..9)
                        .map(|_| {
                            let mut raw = Vec::new();
                            for &(s, l) in &used[first..first + pairs] {
                                raw.extend([span(s, s + l, false, true); 2]);
                            }
                            for _ in 0..views {
                                let (s, l) = used[rand() as usize % used.len()];
                                let s = s + rand() % (l / 2);
                                raw.push(span(s, s + 256, rand() % 4 == 0, false));
                            }
                            raw
                        })
                        .collect()
                })
                .collect();
            let mut out = Vec::new();
            let mut times = [[0.0f64; 9]; 3];
            for i in 0..9 {
                let t = Instant::now();
                for plan in &plans {
                    let mut memo = PairLookups::new(pools.map());
                    for raw in plan {
                        out.clear();
                        if memo.active() {
                            let mut f = memo.collect(&mut out);
                            raw.iter().for_each(|a| f(a.start, a.end, a.writes, a.pool_pairs));
                        } else {
                            let mut f = collector(&mut out, Some(pools.map()));
                            raw.iter().for_each(|a| f(a.start, a.end, a.writes, a.pool_pairs));
                        }
                        black_box(&out);
                    }
                }
                times[0][i] = t.elapsed().as_secs_f64() * 1e3;
                // The loader's mappings: runs come or go ~6 times a picture, or before every submission.
                for (n, every, runs) in [(1, 25, 1), (2, 5, 12)] {
                let t = Instant::now();
                for (p, plan) in plans.iter().enumerate() {
                    if p % every == 0 {
                        for k in 0..runs {
                            let (at, shown) = pools.map().range(bases[(p * 97 + k * 31) % bases.len()].0..).next().map(|(&at, &shown)| (at, shown)).unwrap();
                            pools.remove(&at);
                            pools.insert(at, shown);
                        }
                    }
                    for raw in plan {
                        out.clear();
                        let mut f = near_collector::<false>(&mut out, &pools);
                        raw.iter().for_each(|a| f(a.start, a.end, a.writes, a.pool_pairs));
                        drop(f);
                        black_box(&out);
                    }
                }
                times[n][i] = t.elapsed().as_secs_f64() * 1e3;
                }
            }
            times.iter_mut().for_each(|t| t.sort_by(f64::total_cmp));
            println!("{pairs} pairs and {views} views a dispatch, ms a picture: before {:.2}, after {:.2}, with buffers moving before each submission {:.2}", times[0][4], times[1][4], times[2][4]);
        }
    }

    #[test]
    fn only_exact_repeats_are_skipped_and_aliases_are_fresh_each_dispatch() {
        let a = span(110, 150, true, true);
        let b = span(110, 151, true, true);
        let c = span(111, 151, true, true);
        let d = span(111, 151, false, true);
        let e = span(111, 151, false, false);
        let mut out = vec![];
        collect::<true>(&mut out, None, &[a, a, a, b, c, d, d, e, a]);
        assert_eq!(out, [a, b, c, d, e, a]);

        let mut pools = Backing::from([(100, (200, 1000)), (400, (500, 1000))]);
        let reader = span(430, 460, false, true);
        let mut prior = vec![];
        collect::<true>(&mut prior, Some(&pools), &[a, a]);
        collect::<true>(&mut out, Some(&pools), &[reader, reader]);
        assert_eq!(prior, [span(1010, 1050, true, true)]);
        assert_eq!(
            conflict_flags(&prior, &out),
            RAW | PARTIAL | WHOLE_BUFFER | CONSERVATIVE
        );
        pools.insert(400, (500, 2000));
        collect::<true>(&mut out, Some(&pools), &[reader, reader]);
        assert!(!conflicts(&prior, &out));
        pools.remove(&400);
        collect::<true>(&mut out, Some(&pools), &[reader, reader]);
        assert_eq!(out, [reader]);
    }

    #[test]
    fn mixed_waves_keep_every_boundary_and_diagnostic_bit() {
        let pools = Backing::from([
            (100, (200, 1000)),
            (400, (500, 1000)),
            (600, (700, u64::MAX - 3)),
        ]);
        let mut seed = 0x7830_49abu32;
        let mut rand = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            u64::from(seed >> 8)
        };
        let (mut old, mut compact, mut wave, mut wave_compact) = (vec![], vec![], vec![], vec![]);
        for _ in 0..4096 {
            let mut raw = Vec::new();
            for _ in 0..rand() % 12 {
                let start = [100, 400, 600, u64::MAX - 120][rand() as usize % 4] + rand() % 100;
                let end = start.saturating_add(1 + rand() % 40);
                let a = span(start, end, rand() % 3 == 0, rand() % 2 == 0);
                raw.push(a);
                if a.pool_pairs || rand() % 3 == 0 {
                    raw.push(a);
                }
            }
            let backing = (rand() % 4 != 0).then_some(&pools);
            collect::<false>(&mut old, backing, &raw);
            collect::<true>(&mut compact, backing, &raw);
            let barrier = conflicts(&wave, &old);
            assert_eq!(barrier, conflicts(&wave_compact, &compact));
            assert_eq!(
                conflict_flags(&wave, &old),
                conflict_flags(&wave_compact, &compact)
            );
            if barrier || rand() % 5 == 0 {
                wave.clear();
                wave_compact.clear();
            }
            wave.append(&mut old);
            wave_compact.append(&mut compact);
        }
    }

    // cargo test -p baremetal-metal --release --test host_logic measure_paired_spans -- --ignored --nocapture
    #[test]
    #[ignore = "CPU time of synthetic dispatches, without Metal"]
    fn measure_paired_spans() {
        use std::hint::black_box;
        use std::time::Instant;

        fn run<const COMPACT: bool>(
            pools: &Backing,
            raw: &[Access],
            trace: bool,
        ) -> (usize, usize) {
            let (mut wave, mut next) = (vec![], vec![]);
            let (mut boundaries, mut flags) = (0, 0);
            // A sequence of 437 writes has 436 WAW barriers.
            for _ in 0..437 {
                collect::<COMPACT>(&mut next, Some(pools), black_box(raw));
                if conflicts(&wave, &next) {
                    boundaries += 1;
                    if trace {
                        flags += usize::from(conflict_flags(&wave, &next));
                    }
                    wave.clear();
                }
                wave.extend_from_slice(&next);
            }
            (boundaries, flags)
        }

        let mut pools = Backing::new();
        for i in 0..256 {
            let base = 0x1000_0000 + i * 0x20000;
            pools.insert(base, (base + 0x10000, base + 0x8000_0000));
        }
        for (count, paired) in [(8, false), (64, false), (16, true), (80, true), (160, true)] {
            let mut raw = vec![];
            for (&base, &(end, _)) in pools.iter().take(count) {
                let a = span(base, end, true, paired);
                raw.push(a);
                if paired {
                    raw.push(a);
                }
            }
            for trace in [false, true] {
                let expected = run::<false>(&pools, &raw, trace);
                assert_eq!(expected.0, 436);
                assert_eq!(expected, run::<true>(&pools, &raw, trace));
                let mut times = [Vec::with_capacity(11), Vec::with_capacity(11)];
                for trial in 0..11 {
                    for which in [trial % 2, 1 - trial % 2] {
                        let start = Instant::now();
                        let result = if which == 0 {
                            run::<false>(&pools, &raw, trace)
                        } else {
                            run::<true>(&pools, &raw, trace)
                        };
                        times[which].push(start.elapsed().as_secs_f64() * 1000.0);
                        assert_eq!(result, expected);
                    }
                }
                for row in &mut times {
                    row.sort_by(f64::total_cmp);
                }
                println!(
                    "{count} paired={paired} trace={trace} baseline={:.3}ms compact={:.3}ms",
                    times[0][5], times[1][5]
                );
            }
        }
    }
}
