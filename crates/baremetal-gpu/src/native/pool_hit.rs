//! Whether the pool buffer remembered for a title mapping may show a view inside that mapping.
//!
//! The host remembers the mappings it resolved last, each with the buffer the resolution gave
//! (`NativeHost::last_pool`), so that the next view in the same mapping needs no search. That holds
//! while a pool is shown through one buffer. Where it is shown through several (a window, or the
//! runs of pages of `BAREMETAL_POOL_PAIRS=pages`, hundreds for one mapping once runs are cut at
//! 4 MiB), the buffer remembered is the one that held the *last* view: another view of the mapping
//! may lie in another run. Given the remembered buffer all the same, its heap entry's GPU address is
//! that buffer's plus the offset from its first byte, an address outside the buffer: loads read
//! another buffer's bytes or zeros, stores land in memory that is not the view's, and an address
//! under no buffer faults the GPU. The quick descriptor path did that on the phone (builds up to
//! 202612170033: static and flicker from the title screens with the cap on, the ordered path
//! refusing the same hit since 72cbf04f).
//!
//! So a remembered buffer shows a view only if its own range holds the view; where the backend
//! does not say a buffer's range, only where the pool is one buffer. Plain data, so a test on any
//! host replays it.

use super::addr::{Mapping, PAGE};

/// A second chance after the four recent buffers. The mapping and its
/// signature share a generation. A run's extent has its own generation.
/// Neither cache owns a buffer: the window must still exist at lookup.
#[derive(Default)]
pub(super) struct Index {
    pages: Box<[Option<Indexed>]>,
}

#[derive(Clone)]
pub(super) struct Indexed {
    generation: u64,
    pub mapping: Mapping,
    pub signature: Option<u64>,
    /// Main run (generation, pool offset, bytes) at the last resolution.
    pub run: Option<(u64, u64, u64)>,
}

impl Index {
    /// 7,000 views a frame of the recorded scene found no entry with 128.
    const SLOTS: usize = 1024;

    #[inline]
    fn slot(addr: u64) -> usize {
        let page = (addr / PAGE) as usize;
        (page ^ (page >> 8) ^ (page >> 16)) & (Self::SLOTS - 1)
    }

    #[inline]
    pub(super) fn put(&mut self, generation: u64, addr: u64, mapping: Mapping, signature: Option<u64>, run: Option<(u64, u64, u64)>) {
        if self.pages.is_empty() {
            self.pages = vec![None; Self::SLOTS].into_boxed_slice();
        }
        self.pages[Self::slot(addr)] = Some(Indexed { generation, mapping, signature, run });
    }

    #[inline]
    pub(super) fn get(&self, generation: u64, addr: u64, end: u64) -> Option<&Indexed> {
        self.holding(addr, end).filter(|cached| cached.generation == generation)
    }

    #[inline]
    fn holding(&self, addr: u64, end: u64) -> Option<&Indexed> {
        let cached = self.pages.get(Self::slot(addr))?.as_ref()?;
        let m = cached.mapping;
        (m.at <= addr && addr < end && end <= m.at.saturating_add(m.len)).then_some(cached)
    }

    /// Makes the entry for `addr` current for `generation` if it is of an earlier one and
    /// `unchanged(its generation, from, to)` says no mapping over its own changed since: the
    /// title edits its pool table before most submissions, seldom under these views.
    #[inline]
    pub(super) fn carry(&mut self, generation: u64, addr: u64, end: u64, unchanged: impl FnOnce(u64, usize, usize) -> bool) {
        let Some(&Indexed { generation: from, mapping: m, .. }) = self.holding(addr, end) else { return };
        if from < generation && unchanged(from, m.at as usize, m.at.saturating_add(m.len) as usize) {
            self.pages[Self::slot(addr)].as_mut().expect("held above").generation = generation;
        }
    }
}

/// Whether a buffer that shows `held` (`(first byte, length)` in the host's address space; `None`:
/// the backend does not say) may show the `len` bytes at `ptr`; `one_buffer`: the pool the mapping
/// lies in is shown through one buffer, which then holds every view of it.
pub(crate) fn holds(held: Option<(usize, usize)>, one_buffer: bool, ptr: usize, len: usize) -> bool {
    match held {
        Some((at, bytes)) => at <= ptr && ptr.checked_add(len.max(1)).is_some_and(|end| end <= at.saturating_add(bytes)),
        None => one_buffer,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: usize = 1 << 20;

    /// The phone's case: one 16 MiB mapping at `BASE` shown through runs of 4 MiB. The run
    /// remembered is the first; a constant buffer at +0x100 lies in it, one at +0x800100 in the
    /// third run.
    #[test]
    fn a_view_in_another_run_of_the_mapping_is_not_the_remembered_buffers() {
        const BASE: usize = 0x1_2000_0000;
        let first_run = Some((BASE, 4 * MIB));
        assert!(holds(first_run, false, BASE + 0x100, 0x60));
        assert!(!holds(first_run, false, BASE + 0x80_0100, 0x60), "it would get an address 8 MiB past the run");
        // The run that holds it does serve it.
        assert!(holds(Some((BASE + 8 * MIB, 4 * MIB)), false, BASE + 0x80_0100, 0x60));
    }

    #[test]
    fn a_view_must_lie_wholly_in_the_buffer() {
        let run = Some((0x4000, 0x1000));
        assert!(holds(run, false, 0x4000, 0x1000), "all of it");
        assert!(!holds(run, false, 0x4fff, 2), "across its end");
        assert!(!holds(run, false, 0x3fff, 2), "across its start");
        assert!(holds(run, false, 0x4fff, 0), "an empty view counts as one byte");
        assert!(!holds(run, false, 0x5000, 0));
        assert!(!holds(run, false, usize::MAX, 16), "no wrap");
    }

    /// A backend that does not say what a buffer shows: as before, only a pool in one buffer.
    #[test]
    fn without_a_range_only_a_pool_in_one_buffer_is_trusted() {
        assert!(holds(None, true, 0x1234, 8));
        assert!(!holds(None, false, 0x1234, 8));
        // A known range decides alone: a pool in one buffer has no view outside it.
        assert!(!holds(Some((0x4000, 0x1000)), true, 0x9000, 8));
    }
}
