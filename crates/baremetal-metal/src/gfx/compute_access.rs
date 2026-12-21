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

pub(super) fn conflicts(prior: &[Access], next: &[Access]) -> bool {
    next.iter().any(|n| prior.iter().any(|p| p.conflicts(*n)))
}

pub(super) fn conflict_flags(prior: &[Access], next: &[Access]) -> u16 {
    let mut flags = 0;
    for a in prior {
        for b in next {
            flags |= a.classify(*b);
        }
    }
    flags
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
        let (start, end) = match pools {
            Some(b) => alias_ranges::compared(b, start, end),
            None => (start, end),
        };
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
