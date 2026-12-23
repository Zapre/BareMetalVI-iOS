//! `BAREMETAL_TABLE_AHEAD=<entries>`: while a table is checked, the memory the entries after it will
//! need is asked for.
//!
//! The title writes nearly every draw a table of its own, one after another in a ring, and each entry
//! names a view that lies anywhere among some hundred thousand: its word, then its description, are
//! two loads from memory, one after the other, for each of 65,000 entries a frame. The table
//! checked next mostly starts where this one ends, so its records are read now and the lines of the
//! views they name are asked for. A wrong guess (the next table is elsewhere, or its bytes are no
//! records) costs a few cycles: nothing here decides anything, and nothing is written.
use super::host::{DescriptorBackend, NativeHost};
use super::list::NativeHeap;

/// Asks for the cache line at `p`; any address will do.
#[inline(always)]
pub(crate) fn touch<T>(p: *const T) {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: a hint: it reads nothing the program can see and does not fault.
    unsafe {
        std::arch::asm!("prfm pldl1keep, [{0}]", in(reg) p, options(nostack, preserves_flags, readonly));
    }
    #[cfg(target_arch = "x86_64")]
    // SAFETY: as above.
    unsafe {
        use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
        _mm_prefetch::<_MM_HINT_T0>(p.cast());
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    let _ = p;
}

/// Asks for the lines of the `len` bytes at `p`.
#[inline(always)]
pub(crate) fn touch_all<T>(p: *const T, len: usize) {
    let line = if cfg!(target_arch = "aarch64") { 128 } else { 64 };
    let first = p as usize & !(line - 1);
    let mut at = first;
    while at < p as usize + len {
        touch(at as *const u8);
        at += line;
    }
}

/// How far [`NativeHost::look_ahead`] goes, and whether the heap's own state is asked for too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Ahead {
    pub entries: usize,
    pub slots: bool,
}

impl Ahead {
    /// `<entries>` or `<entries>,slots`; anything else, and nothing: off.
    pub(super) fn of(text: Option<&str>) -> Self {
        let text = text.unwrap_or("").trim();
        let (n, slots) = text.strip_suffix(",slots").map_or((text, false), |n| (n, true));
        Self { entries: n.trim().parse::<usize>().unwrap_or(0).min(256), slots }
    }

    pub(super) fn read() -> Self {
        Self::of(baremetal_core::switches::TABLE_AHEAD.var().ok().as_deref())
    }
}

/// The entries to look at when `[at, end)` of a heap of `count` is checked and the last look, in the
/// same heap, went to `done` (`None`: in another): up to `ahead` past the end, none of them twice.
fn window(at: usize, end: usize, done: Option<usize>, ahead: usize, count: usize) -> std::ops::Range<usize> {
    let to = end.saturating_add(ahead).min(count);
    let from = match done {
        Some(done) if at <= done && done <= to + ahead => done.min(to),
        _ => at.min(to),
    };
    from..to
}

impl<B: DescriptorBackend> NativeHost<B> {
    /// Entries `[at, end)` of `heap` are about to be checked. The caller found every record of the
    /// heap readable with plain loads (`NativeHost::records_readable`).
    #[inline]
    pub(super) fn look_ahead(&self, heap: &NativeHeap<B>, at: usize, end: usize) {
        let Ahead { entries: ahead, slots } = self.table_ahead;
        let (start, done) = self.looked.get();
        let range = window(at, end, (start == heap.start).then_some(done), ahead, heap.count);
        self.looked.set((heap.start, range.end.max(if start == heap.start && range.is_empty() { done } else { 0 })));
        #[cfg(test)]
        self.looked_at.set(self.looked_at.get() + range.len());
        let step = Self::step(heap.kind) as usize;
        for index in range.clone() {
            // SAFETY: a record of the heap, all of which can be read.
            let record = unsafe { super::host::record_loaded(heap.start + (index * step) as u64) };
            crate::descriptor::touch_view(&record);
        }
        // The records of the look after this one.
        touch_all((heap.start + (range.end * step) as u64) as *const u8, range.len() * step);
        if slots && !range.is_empty() {
            heap.mirrored.borrow().touch(range.clone());
            heap.title_views.borrow().touch(range.clone());
            heap.pending_mirror.borrow().touch(range.clone());
            if let Some(pages) = &*heap.addresses.borrow() {
                touch_all(pages.ptr().wrapping_add(range.start * 32), range.len() * 32);
            }
            if let Some(pages) = &*heap.strides.borrow() {
                touch_all(pages.ptr().wrapping_add(range.start * 4), range.len() * 4);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ring_of_tables_is_looked_at_once_and_ahead_of_its_checks() {
        const COUNT: usize = 1000;
        let mut done = None;
        let mut seen = vec![0u8; COUNT];
        let mut at = 0;
        // Tables of 7 checked 16 wide: each check but the first finds its entries looked at before.
        while at + 16 <= COUNT {
            let (from, end) = if at == 0 { (0, 16) } else { (at + 9, at + 16) };
            if at != 0 {
                assert!(seen[from..end].iter().all(|&n| n == 1), "at {at}");
            }
            let look = window(from, end, done, 16, COUNT);
            look.clone().for_each(|i| seen[i] += 1);
            done = Some(look.end);
            at += 7;
        }
        assert!(seen.iter().all(|&n| n <= 1));
        // A table elsewhere starts over; the heap's end is the end.
        assert_eq!(window(500, 510, Some(40), 16, COUNT), 500..526);
        assert_eq!(window(40, 50, Some(900), 16, COUNT), 40..66);
        assert_eq!(window(990, 1000, None, 16, COUNT), 990..1000);
        assert_eq!(window(40, 50, None, 16, COUNT), 40..66);
        assert_eq!(window(1000, 1000, Some(1000), 16, COUNT), 1000..1000);
    }

    #[test]
    fn the_switch_reads_a_number_and_slots() {
        assert_eq!(Ahead::of(None), Ahead { entries: 0, slots: false });
        assert_eq!(Ahead::of(Some("16")), Ahead { entries: 16, slots: false });
        assert_eq!(Ahead::of(Some(" 24,slots ")), Ahead { entries: 24, slots: true });
        assert_eq!(Ahead::of(Some("on")).entries, 0);
    }
}
