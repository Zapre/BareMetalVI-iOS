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

use std::collections::BTreeMap;
use std::ops::Range;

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

#[cfg(test)]
mod tests {
    use super::*;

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
