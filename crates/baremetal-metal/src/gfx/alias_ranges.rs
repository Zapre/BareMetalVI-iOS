//! Where a GPU address range lies in title memory, so that two buffers over the same pages count as
//! the same bytes.
//!
//! The host shows a pool to the GPU through several no-copy buffers over its pages: a run, the
//! extra run a range across runs gets, a pair's view, a window (`baremetal_gpu::native::regions`).
//! Each has a GPU address of its own, so the same title bytes have as many GPU addresses as there
//! are buffers over them. The compute hazard tracker (#526) put a barrier between two dispatches
//! where their buffer ranges overlapped by GPU address, and so saw none between a dispatch that
//! wrote through one buffer and a later one that read the same bytes through another: Metal let
//! them run together and the reader took what was not written yet. With runs cut at 4 MiB
//! (`BAREMETAL_POOL_RUNS_LONGEST_MB=4`) a range across a cut has an extra run beside the run, and
//! the title and loading screens flickered with rainbow static from the first frames (build 2314,
//! run 1797429432; not with the runs whole, run 1797430571). So each range a pool's buffer holds is
//! compared where it lies in the pool's memory (its CPU address), and only what no pool's buffer
//! holds by its GPU address.
//!
//! Plain data, so a test on any host replays it.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::ops::{Bound, Range};

/// The pools' buffers by GPU address: start -> (end, the CPU address the start shows).
pub(crate) type Backing = BTreeMap<u64, (u64, u64)>;

/// Where `[gpu, gpu + len)` lies in the memory a pool's buffer shows, if one buffer holds all of it.
pub(crate) fn backing_of(backing: &Backing, gpu: u64, len: u64) -> Option<Range<u64>> {
    if len == 0 {
        return None;
    }
    let (&base, &(end, cpu)) = backing.range(..=gpu).next_back()?;
    if gpu.checked_add(len)? > end {
        return None;
    }
    let start = cpu.checked_add(gpu - base)?;
    Some(start..start.checked_add(len)?)
}

/// `[start, end)` by GPU address as the hazard tracker compares it: where a pool's buffer holds it,
/// the memory it shows; else as it is (a buffer of the host's own has one GPU address only). A
/// GPU address that happens to equal a pool's CPU address only adds a barrier.
pub(crate) fn compared(backing: &Backing, start: u64, end: u64) -> (u64, u64) {
    match backing_of(backing, start, end.saturating_sub(start)) {
        Some(r) => (r.start, r.end),
        None => (start, end),
    }
}

/// The pools' buffers, and what a plan's ranges are looked up in.
///
/// A town picture asks ~100,000 times where a range lies, among ~10,000 buffers, and keeps asking
/// about the same thousand: each dispatch goes over the pairs of the heap it reads. What was found
/// for a start holds for every start up to the next buffer, until a buffer comes or goes there: the
/// title's loader moves some before nearly every submission, and what is known of the others stays.
#[derive(Default)]
pub(crate) struct Pools {
    map: Backing,
    /// The intervals asked for lately, each as the map has it now or a part of that.
    near: Vec<Cell<Near>>,
}

/// `[from, until)` runs from a buffer's start to at most the next one's, so that buffer is the nearest
/// at or below every address in it. `end` 0: no buffer starts at or below. A line of nothing holds no
/// address.
#[derive(Clone, Copy, Default)]
struct Near {
    from: u64,
    until: u64,
    end: u64,
    cpu: u64,
}

impl Near {
    fn holds(&self, at: u64) -> bool {
        self.from <= at && at < self.until
    }
}

/// A town's thousand buffers in use are asked for at some five pages each, a line a page: with half as
/// many lines the pages drove each other out. 512 KiB.
const LINES: usize = 1 << 14;

/// Buffers are over whole pages: neighbours differ from this bit on.
const PAGE_BITS: u32 = 14;

fn line_of(page: u64) -> usize {
    (page.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - LINES.trailing_zeros())) as usize
}

impl Pools {
    pub(crate) fn insert(&mut self, gpu: u64, value: (u64, u64)) {
        self.forget(gpu);
        self.map.insert(gpu, value);
    }

    pub(crate) fn remove(&mut self, gpu: &u64) {
        self.forget(*gpu);
        self.map.remove(gpu);
    }

    pub(crate) fn map(&self) -> &Backing {
        &self.map
    }

    /// Before the buffer at `gpu` comes or goes: the lines that hold `gpu`. Each is a part of the
    /// interval the map has there, and is kept for a page of it.
    fn forget(&mut self, gpu: u64) {
        /// Longer intervals (between far buffers) are looked for in every line.
        const PAGES: u64 = 256;
        if self.near.is_empty() {
            self.near.resize(LINES, Cell::default());
            return;
        }
        let Near { from, until, .. } = self.interval(gpu);
        let (first, last) = (from >> PAGE_BITS, until.saturating_sub(1) >> PAGE_BITS);
        let clear = |line: &Cell<Near>| {
            if line.get().holds(gpu) {
                line.set(Near::default());
            }
        };
        if last - first < PAGES {
            (first..=last).for_each(|page| clear(&self.near[line_of(page)]));
        } else {
            self.near.iter().for_each(clear);
        }
    }

    /// [`compared`], from the interval `start` is in.
    #[inline]
    pub(crate) fn compared_near(&self, start: u64, end: u64) -> (u64, u64) {
        let Some(line) = self.near.get(line_of(start >> PAGE_BITS)) else {
            // No buffer ever came.
            return (start, end);
        };
        let mut near = line.get();
        if !near.holds(start) {
            near = self.interval(start);
            line.set(near);
        }
        if end <= start || end > near.end {
            return (start, end);
        }
        // As `backing_of`, which finds nothing where the memory's address would pass the last one.
        match near.cpu.checked_add(start - near.from).and_then(|at| Some((at, at.checked_add(end - start)?))) {
            Some(memory) => memory,
            None => (start, end),
        }
    }

    #[inline(never)]
    fn interval(&self, start: u64) -> Near {
        let after = (Bound::Excluded(start), Bound::Unbounded);
        let until = self.map.range(after).next().map_or(u64::MAX, |(&at, _)| at);
        match self.map.range(..=start).next_back() {
            Some((&from, &(end, cpu))) => Near { from, until, end, cpu },
            None => Near { from: 0, until, end: 0, cpu: 0 },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every start and end around the buffers' edges, asked in an order that finds lines of other
    /// intervals and of buffers that have gone, says what the tree says.
    #[test]
    fn near_intervals_say_what_the_tree_says_as_buffers_come_and_go() {
        let mut seed = 0x9d2c_5680_1234_5671u64;
        let mut rand = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed >> 8
        };
        let mut pools = Pools::default();
        let mut placed = 0;
        assert_eq!(pools.compared_near(3, 9), (3, 9));
        // One far from the others: between them lie more pages than are looked for one by one.
        pools.insert(0x9000_0000, (0x9000_4000, 0x1000));
        for round in 0..600u64 {
            // One at a time, a few, and now and then many.
            for _ in 0..[1, 1, 4, 300][(round % 16 / 5) as usize] {
                // Buffers a page apart, touching and overlapping; one whose memory ends the address space.
                let gpu = 0x4_0000 + (rand() % 64) * 0x4000;
                if rand() % 3 == 0 {
                    pools.remove(&gpu);
                } else {
                    let cpu = if rand() % 9 == 0 { u64::MAX - rand() % 0x6000 } else { 0x9000_0000 + rand() % 8 * 0x4000 };
                    pools.insert(gpu, (gpu + (1 + rand() % 5) * 0x4000, cpu));
                }
                assert_eq!(pools.compared_near(gpu, gpu + 9), compared(pools.map(), gpu, gpu + 9));
            }
            for _ in 0..200 {
                let start = (0x3_c000 + (rand() % 70) * 0x4000).wrapping_add([0, 1, 0x3fff, 0x2000, u64::MAX][rand() as usize % 5]);
                let end = [start, start + 1, start + 0x4000, start - 1, start + 0x3_0000][rand() as usize % 5];
                let reference = compared(pools.map(), start, end);
                assert_eq!(pools.compared_near(start, end), reference, "round {round} {start:x}..{end:x}");
                placed += usize::from(reference != (start, end));
            }
            for (start, end) in [(0, 0), (0, 9), (u64::MAX, u64::MAX), (u64::MAX - 1, u64::MAX)] {
                assert_eq!(pools.compared_near(start, end), compared(pools.map(), start, end));
            }
        }
        assert!(placed > 20_000, "ranges some buffer holds: {placed}");
    }

    /// What the tree is asked for: once for an interval, not once for a range.
    #[test]
    fn a_repeated_range_is_found_without_the_tree() {
        let mut pools = Pools::default();
        pools.insert(0x8000, (0x1_0000, 0x5000_0000));
        pools.insert(0x1_8000, (0x1_c000, 0x5500_0000));
        assert_eq!(pools.compared_near(0x8000, 0x8010), (0x5000_0000, 0x5000_0010));
        // The map loses the buffer behind the line's back: only the line can still say this.
        let shown = pools.map.remove(&0x8000).unwrap();
        assert_eq!(pools.compared_near(0x8000, 0x8010), (0x5000_0000, 0x5000_0010));
        // Buffers elsewhere come and go and leave the line.
        pools.insert(0x1_c000, (0x2_0000, 0x6000_0000));
        pools.remove(&0x1_8000);
        assert_eq!(pools.compared_near(0x8000, 0x8010), (0x5000_0000, 0x5000_0010));
        pools.map.insert(0x8000, shown);
        // One inside it takes it.
        pools.insert(0xc000, (0x1_0000, 0x7000_0000));
        assert_eq!(pools.compared_near(0xc000, 0xc010), (0x7000_0000, 0x7000_0010));
        assert_eq!(pools.compared_near(0x8000, 0x8010), (0x5000_0000, 0x5000_0010));
        // A buffer that goes takes the line with it.
        pools.remove(&0x8000);
        assert_eq!(pools.compared_near(0x8000, 0x8010), (0x8000, 0x8010));
        assert_eq!(pools.compared_near(0x8000, 0x8010), (0x8000, 0x8010));
    }

    /// Two buffers over the same 8 MiB of a pool at unrelated GPU addresses: the run and an extra
    /// run beside it.
    fn two_buffers_over_one_pool() -> (Backing, u64, u64, u64) {
        let pool_cpu = 0x1_2000_0000;
        let (run_gpu, extra_gpu) = (0x40_0000_0000, 0x77_0000_0000);
        let mut b = Backing::new();
        b.insert(run_gpu, (run_gpu + (4 << 20), pool_cpu));
        b.insert(extra_gpu, (extra_gpu + (8 << 20), pool_cpu));
        (b, pool_cpu, run_gpu, extra_gpu)
    }

    #[test]
    fn the_same_bytes_through_two_buffers_are_one_range() {
        let (b, cpu, run, extra) = two_buffers_over_one_pool();
        assert_eq!(compared(&b, run + 0x100, run + 0x200), (cpu + 0x100, cpu + 0x200));
        assert_eq!(compared(&b, extra + 0x100, extra + 0x200), (cpu + 0x100, cpu + 0x200));
    }

    /// The flicker's pattern, as runs cut at 4 MiB lay a pool out: a dispatch writes a range across the
    /// cut at 4 MiB, through the extra run made for it ([0, 8 MiB)); the next reads part of it that
    /// lies in the first run ([0, 4 MiB)). By GPU address the two never meet, so no barrier went
    /// between them; by memory they do.
    #[test]
    fn a_write_through_an_extra_run_meets_a_read_through_the_run() {
        let (b, _, run, extra) = two_buffers_over_one_pool();
        let meet = |a: (u64, u64), b: (u64, u64)| a.0 < b.1 && b.0 < a.1;
        let write = (extra + (4 << 20) - 0x4000, extra + (4 << 20) + 0x4000);
        let read = (run + (4 << 20) - 0x2000, run + (4 << 20) - 0x1000);
        assert!(!meet(write, read), "by GPU address: no barrier, the flicker");
        assert!(meet(compared(&b, write.0, write.1), compared(&b, read.0, read.1)), "by memory: a barrier");
    }

    #[test]
    fn a_range_no_pool_buffer_holds_keeps_its_gpu_address() {
        let (b, _, run, _) = two_buffers_over_one_pool();
        assert_eq!(compared(&b, 0x10_0000, 0x10_0100), (0x10_0000, 0x10_0100), "a host buffer");
        assert_eq!(compared(&b, run + (4 << 20) - 8, run + (4 << 20) + 8), (run + (4 << 20) - 8, run + (4 << 20) + 8), "past the buffer's end");
        assert_eq!(backing_of(&b, run, 0), None);
    }
}
