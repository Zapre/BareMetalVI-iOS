//! `BAREMETAL_POOL_RUNS_VIEWED`: the title pages the title's buffer views lie over, which the pool
//! runs' policy ([`super::runs_idle`]) then never takes for idle.
//!
//! A shader that takes a view at a heap index it computes reads the view's title address (the host's
//! table of them, `NativeHost::view_addresses`) and looks that address up in the page table. A page
//! let go because no lookup came for `frames` frames reads zeros there until a sweep finds the mark:
//! a model that comes into view is black or missing for some pictures. But the title wrote the view
//! into its heap before the work that may look it up, and the host mirrors every such record: in two
//! phone traces (0237 and 0147, 1,309 pages looked up with no run) 98 % of the pages lay under a
//! buffer view the heaps held then, and every one of the stream pool's.
//!
//! So a page under a buffer view of at most [`LONGEST`] bytes counts as used: once when the view is
//! written ([`ViewPages::take_fresh`], before the page table is given to the next command), and again
//! every half of the policy's frames ([`ViewPages::refresh`]) for as long as a heap holds the view.
//!
//! What the heaps hold is read a slice at a time ([`ViewPages::add`], [`ViewPages::passed`]): a page
//! goes on counting for up to two passes after its last view went, which costs memory and shows
//! nothing wrong.

use super::regions::PAGE;
use super::runs_idle::RunsIdle;
use baremetal_core::fast_hash::FxHashMap;

/// The longest view that keeps its pages: longer ones show whole areas of the title's own pools,
/// of which lookups reach little. With 4 MiB no lookup of the traces was lost, and they are 230 MiB
/// fewer than under all views.
pub(crate) const LONGEST: u64 = 4 << 20;

/// Pages by the 4 MiB of title addresses they lie in, a bit a page.
type Bits = FxHashMap<u64, u64>;

/// See the module.
#[derive(Default)]
pub(crate) struct ViewPages {
    /// Pages found under a view in the pass under way, and views written since it began.
    now: Bits,
    /// Pages found in the last whole pass.
    before: Bits,
    /// Title ranges no view lay over before, not yet given to the policy.
    fresh: Vec<(u64, u64)>,
    /// The policy's time at the last refresh.
    refreshed: Option<u64>,
}

impl ViewPages {
    /// A view of `[addr, addr + len)`; `fresh`: just written, so its pages may have no run yet.
    pub fn add(&mut self, addr: u64, len: u64, fresh: bool) {
        if addr == 0 || len == 0 || len > LONGEST {
            return;
        }
        let (mut page, end) = (addr / PAGE, addr.saturating_add(len).div_ceil(PAGE));
        while page < end {
            let (word, bit) = (page / 64, page % 64);
            let n = (64 - bit).min(end - page);
            let mask = (u64::MAX >> (64 - n)) << bit;
            let had = self.now.entry(word).or_default();
            let new = mask & !*had;
            *had |= mask;
            if fresh && new != 0 && new & !self.before.get(&word).copied().unwrap_or(0) != 0 {
                self.fresh.push((page * PAGE, n * PAGE));
            }
            page += n;
        }
    }

    /// Every view the heaps hold was added since the last call: pages under none of them go.
    pub fn passed(&mut self) {
        self.before = std::mem::take(&mut self.now);
    }

    pub fn has_fresh(&self) -> bool {
        !self.fresh.is_empty()
    }

    /// Whether the page of title address `addr` lies under a view the heaps hold, as far as the
    /// passes over them have seen (a view of at most [`LONGEST`] bytes).
    pub fn has(&self, addr: u64) -> bool {
        let (word, bit) = (addr / PAGE / 64, addr / PAGE % 64);
        [&self.now, &self.before].iter().any(|bits| bits.get(&word).is_some_and(|b| b >> bit & 1 != 0))
    }

    /// The pages of views written since the last call count as used in frame `frame`
    /// (`pool_ranges`: the pool ranges under a title range; `only`: of one pool). Those the policy had let go get their
    /// run at the next follow, which this asks for: returns how many there were.
    pub fn take_fresh(&mut self, idle: &mut RunsIdle, frame: u64, only: Option<usize>, pool_ranges: &dyn Fn(u64, u64) -> Vec<(usize, u64, u64)>) -> u64 {
        let mut back = 0;
        for (at, len) in self.fresh.drain(..) {
            for (pool, offset, n) in pool_ranges(at, len).into_iter().filter(|r| only.is_none_or(|p| p == r.0)) {
                back += idle.viewed(pool, offset, n, frame);
            }
        }
        if back != 0 {
            idle.follow_again();
        }
        back
    }

    /// Whether the pages under views are to count as used again before the policy looks.
    pub fn due(&self, idle: &RunsIdle, frame: u64) -> bool {
        idle.on() && self.refreshed.is_none_or(|at| idle.time(frame) >= at + idle.frames() / 2)
    }

    /// Every page under a view counts as used in frame `frame`.
    pub fn refresh(&mut self, idle: &mut RunsIdle, frame: u64, only: Option<usize>, pool_ranges: &dyn Fn(u64, u64) -> Vec<(usize, u64, u64)>) {
        self.refreshed = Some(idle.time(frame));
        for (at, len) in self.ranges() {
            for (pool, offset, n) in pool_ranges(at, len).into_iter().filter(|r| only.is_none_or(|p| p == r.0)) {
                idle.viewed(pool, offset, n, frame);
            }
        }
    }

    /// The title ranges under views, in address order, neighbours as one.
    fn ranges(&self) -> Vec<(u64, u64)> {
        let mut words: Vec<(u64, u64)> = self.now.iter().map(|(&w, &b)| (w, b | self.before.get(&w).copied().unwrap_or(0))).collect();
        words.extend(self.before.iter().filter(|(w, _)| !self.now.contains_key(w)).map(|(&w, &b)| (w, b)));
        words.sort_unstable();
        let mut out: Vec<(u64, u64)> = Vec::new();
        for (word, mut bits) in words {
            while bits != 0 {
                let first = bits.trailing_zeros();
                let n = (!(bits >> first)).trailing_zeros().min(64 - first);
                bits &= if n == 64 { 0 } else { !(((1u64 << n) - 1) << first) };
                let at = (word * 64 + u64::from(first)) * PAGE;
                match out.last_mut() {
                    Some((a, len)) if *a + *len == at => *len += u64::from(n) * PAGE,
                    _ => out.push((at, u64::from(n) * PAGE)),
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: u64 = 0x75_0000_0000;
    const POOL: (usize, usize, u64) = (7, 0x1000_0000, 256 * PAGE);

    /// The title's addresses from [`AT`] are pool 7 from its start.
    fn straight(at: u64, len: u64) -> Vec<(usize, u64, u64)> {
        vec![(7, at - AT, len)]
    }

    fn look(idle: &mut RunsIdle, frame: u64) -> Vec<u64> {
        idle.begin(frame, 0, PAGE, &[POOL]);
        let keeper = idle.pool(POOL, &[u64::MAX; 4], None, &|_| true, frame);
        (0..256).filter(|&p| keeper.keeps(p)).collect()
    }

    #[test]
    fn ranges_are_whole_pages_in_order_with_neighbours_joined() {
        let mut v = ViewPages::default();
        v.add(AT + 63 * PAGE + 5, 3 * PAGE, false);
        v.passed();
        v.add(AT + 10, 1, false);
        v.add(AT + 67 * PAGE, PAGE, false);
        v.add(0, PAGE, true);
        v.add(AT + 200 * PAGE, LONGEST + 1, true);
        assert_eq!(v.ranges(), [(AT, PAGE), (AT + 63 * PAGE, 5 * PAGE)]);
        assert!(!v.has_fresh());
        v.add(AT + 128 * PAGE, 64 * PAGE, true);
        assert_eq!(v.ranges().last(), Some(&(AT + 128 * PAGE, 64 * PAGE)));
        assert!(v.has_fresh());
    }

    /// For the policy's line: a page is under a view while the pass under way or the last whole
    /// one saw a view over it.
    #[test]
    fn a_page_is_under_a_view_while_a_pass_saw_one_over_it() {
        let mut v = ViewPages::default();
        assert!(!v.has(AT));
        v.add(AT + 63 * PAGE + 5, 3 * PAGE, false);
        assert!(v.has(AT + 63 * PAGE) && v.has(AT + 66 * PAGE + 9));
        assert!(!v.has(AT + 62 * PAGE) && !v.has(AT + 67 * PAGE));
        v.passed();
        assert!(v.has(AT + 64 * PAGE), "the last whole pass saw it");
        v.passed();
        assert!(!v.has(AT + 64 * PAGE), "two passes without it");
        v.add(AT, LONGEST + 1, false);
        assert!(!v.has(AT), "a longer view keeps no pages");
    }

    /// A page no lookup came to for longer than the policy waits has its run all the same while a
    /// heap holds a view of it, and goes as any other once the view is gone.
    #[test]
    fn a_page_under_a_view_is_never_idle() {
        let mut idle = RunsIdle::new(Some(32));
        let mut v = ViewPages::default();
        assert_eq!(look(&mut idle, 1).len(), 256);
        v.add(AT + 8 * PAGE, 2 * PAGE, true);
        for frame in 2..200 {
            v.take_fresh(&mut idle, frame, None, &straight);
            if v.due(&idle, frame) {
                v.refresh(&mut idle, frame, None, &straight);
            }
            let kept = look(&mut idle, frame);
            assert!(kept.contains(&8) && kept.contains(&9), "frame {frame}");
            assert_eq!(kept.len() == 2, frame > 33, "frame {frame}: the others go as before");
        }
        // The view went: two passes without it.
        v.passed();
        v.passed();
        for frame in 200..240 {
            if v.due(&idle, frame) {
                v.refresh(&mut idle, frame, None, &straight);
            }
            look(&mut idle, frame);
        }
        assert!(look(&mut idle, 240).is_empty());
    }

    /// A view written over a page that was let go asks for the runs to be followed at once, so the
    /// page has its run before the work that reads it is given the table.
    #[test]
    fn a_new_view_over_a_page_let_go_asks_for_its_run_at_once() {
        let mut idle = RunsIdle::new(Some(32));
        let mut v = ViewPages::default();
        look(&mut idle, 1);
        assert!(look(&mut idle, 100).is_empty());
        let stamp = idle.stamp();
        v.add(AT + 20 * PAGE, PAGE, true);
        assert_eq!(v.take_fresh(&mut idle, 100, None, &straight), 1);
        assert_ne!(idle.stamp(), stamp, "the page table is made again for the next command");
        assert_eq!(look(&mut idle, 100), [20]);
        // Another pool's pages, where only one's count.
        v.add(AT + 30 * PAGE, PAGE, true);
        assert_eq!(v.take_fresh(&mut idle, 100, Some(8), &straight), 0);
        // Written again, or a page that has its run: nothing to do.
        let stamp = idle.stamp();
        v.add(AT + 20 * PAGE, PAGE, true);
        assert_eq!(v.take_fresh(&mut idle, 101, None, &straight), 0);
        assert_eq!(idle.stamp(), stamp);
    }

    /// What a picture costs: 22,000 views written, a 64th of 800,000 held gone through, and the
    /// refresh of 700 MiB under views (one picture in 16); and the marks of a table of 96 blocks
    /// with 2,000 pages marked, read every picture.
    #[test]
    #[ignore = "CPU benchmark: run --release --ignored --nocapture"]
    fn a_pictures_cost() {
        use std::time::Instant;
        let pool = (7, 0x1000_0000usize, 60_000 * PAGE);
        let mut idle = RunsIdle::new(Some(32));
        idle.begin(1, 0, PAGE, &[pool]);
        idle.pool(pool, &vec![u64::MAX; 60_000 / 64 + 1], None, &|_| true, 1);
        // Mappings of 1 to 8 pages, spread as the title's are.
        let mut maps = Vec::new();
        let (mut at, mut offset, mut n) = (AT, 0, 1u64);
        while offset < pool.2 {
            n = n.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let len = (n >> 60).clamp(1, 8) * PAGE;
            maps.push((at, len, offset));
            (at, offset) = (at + len + (n >> 40 & 3) * PAGE, offset + len);
        }
        let under = |at: u64, len: u64| -> Vec<(usize, u64, u64)> {
            let first = maps.partition_point(|m| m.0 + m.1 <= at);
            maps[first..].iter().take_while(|m| m.0 < at + len).map(|m| {
                let (lo, hi) = (m.0.max(at), (m.0 + m.1).min(at + len));
                (7, m.2 + lo - m.0, hi - lo)
            }).collect()
        };
        let held: Vec<(u64, u64)> = (0..800_000u64)
            .map(|i| {
                let m = maps[(i.wrapping_mul(2_654_435_761) % 6_000) as usize];
                (m.0 + i % 4096 * 16, 4096)
            })
            .collect();
        let mut v = ViewPages::default();
        let (mut written, mut walked, mut refreshed, mut looked) = (vec![], vec![], vec![], vec![]);
        let mut marks = vec![0u32; 96 * 4096 * 2];
        for frame in 2..258u64 {
            let t = Instant::now();
            (0..22_000).for_each(|i| {
                let (at, len) = held[(frame as usize * 22_013 + i) % held.len()];
                v.add(at, len, true);
            });
            v.take_fresh(&mut idle, frame, Some(7), &under);
            written.push(t.elapsed());
            let (t, step) = (Instant::now(), (frame % 64) as usize);
            held[held.len() * step / 64..held.len() * (step + 1) / 64].iter().for_each(|&(at, len)| v.add(at, len, false));
            if step == 63 {
                v.passed();
            }
            walked.push(t.elapsed());
            if v.due(&idle, frame) {
                let t = Instant::now();
                v.refresh(&mut idle, frame, Some(7), &under);
                refreshed.push(t.elapsed());
            }
            (0..2_000).for_each(|i| marks[(i * 379 + frame as usize) % (96 * 4096) * 2] = 1);
            let t = Instant::now();
            assert_eq!(crate::native::use_marks::take_marked(&mut marks).len(), 2_000);
            looked.push(t.elapsed());
        }
        let median = |mut d: Vec<std::time::Duration>| {
            d.sort_unstable();
            d[d.len() / 2].as_secs_f64() * 1e6
        };
        println!(
            "a picture, median us: views written {:.0}, views gone through {:.0}, refresh {:.0} (one in 16), marks read {:.0}",
            median(written), median(walked), median(refreshed), median(looked)
        );
    }
}
