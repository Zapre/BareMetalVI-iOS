//! The title's pages are Windows' 4 KiB pages; the host's can be larger (16 KiB on Apple silicon). A
//! `VirtualFree(MEM_DECOMMIT)` takes back the title's 4 KiB pages that hold a byte of the range it names, and
//! nothing else: bytes of a host page outside them may be live (a heap block next to the one given back). So a
//! decommit gives the host whole host pages only, and in a host page it covers in part it zeroes the title's own
//! pages and keeps the host page committed. [`decommit_range`] and [`host_split`] compute that; the system layer
//! applies it.

/// A Windows page.
pub const TITLE_PAGE: usize = 0x1000;

/// The title's pages a `VirtualFree(MEM_DECOMMIT)` of `size` bytes at `at` takes back, in the region
/// `[region, region + region_len)`: every 4 KiB page holding a byte of the range, or with `size` 0 every page from
/// the one holding `at` to the region's end (Windows decommits the rest of the region only from its base; the
/// caller checks that). `None` if that runs out of the region.
pub fn decommit_range(at: usize, size: usize, region: usize, region_len: usize) -> Option<(usize, usize)> {
    let region_end = region.checked_add(region_len)?;
    let start = at & !(TITLE_PAGE - 1);
    let end = match size {
        0 => region_end,
        _ => at.checked_add(size)?.checked_next_multiple_of(TITLE_PAGE)?,
    };
    (start >= region && end <= region_end && start < end).then_some((start, end))
}

/// A range of the title's pages against the host's: the host pages wholly inside it, which the host can take
/// back, and the parts of host pages at its ends, which stay committed because the rest of their host page is
/// not the title's to give back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostSplit {
    /// Whole host pages inside the range.
    pub whole: Option<(usize, usize)>,
    /// Parts of host pages at the range's start and end (at most one each; one if the range lies in one host page).
    pub parts: [Option<(usize, usize)>; 2],
}

impl HostSplit {
    /// The parts, in address order.
    pub fn parts(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.parts.iter().flatten().copied()
    }
}

/// Splits `[start, end)` at the host's pages of `host_page` bytes (a power of two).
pub fn host_split(start: usize, end: usize, host_page: usize) -> HostSplit {
    debug_assert!(host_page.is_power_of_two());
    if start >= end {
        return HostSplit::default();
    }
    let inner = start.next_multiple_of(host_page);
    let inner_end = end / host_page * host_page;
    if inner >= inner_end {
        // No whole host page inside: one part (the range lies in one host page or straddles two).
        let mid = inner.min(end);
        let first = (start, mid);
        let second = (mid < end).then_some((mid, end));
        return HostSplit { whole: None, parts: [Some(first), second] };
    }
    HostSplit {
        whole: Some((inner, inner_end)),
        parts: [(start < inner).then_some((start, inner)), (inner_end < end).then_some((inner_end, end))],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: usize = 0x4000;

    /// Applies a decommit to a byte image of memory as the system layer does: the whole host pages are given back
    /// (they read as zeros again, as a page committed again does) and the parts are zeroed. Every byte outside
    /// the title's pages must keep its value.
    fn decommit(mem: &mut [u8], base: usize, at: usize, size: usize) -> (usize, usize) {
        let (start, end) = decommit_range(at, size, base, mem.len()).expect("in the region");
        let split = host_split(start, end, HOST);
        if let Some((a, b)) = split.whole {
            assert!(a.is_multiple_of(HOST) && b.is_multiple_of(HOST), "only whole host pages go to the host");
            mem[a - base..b - base].fill(0);
        }
        for (a, b) in split.parts() {
            assert_eq!(a / HOST, (b - 1) / HOST, "a part lies in one host page");
            mem[a - base..b - base].fill(0);
        }
        (start, end)
    }

    #[test]
    fn a_decommit_never_touches_bytes_outside_the_titles_own_pages() {
        let base = 0x7822_8000_0000usize;
        for (at, size) in [
            (0x1000, 0x1000),   // one 4 KiB page inside a host page
            (0x3000, 0x2000),   // straddles two host pages
            (0x1234, 0x10),     // a few bytes: their whole 4 KiB page
            (0x2000, 0x6000),   // a part, a whole host page, nothing after
            (0x1000, 0xa000),   // a part, a whole host page, a part
            (0x4000, 0x4000),   // exactly one host page
            (0x0, 0x10000),     // whole host pages only
            (0xf000, 0),        // to the region's end
        ] {
            let mut mem: Vec<u8> = (0..0x10000).map(|i| (i % 251) as u8 + 1).collect();
            let before = mem.clone();
            let (start, end) = decommit(&mut mem, base, base + at, size);
            assert_eq!(start % TITLE_PAGE, 0);
            assert_eq!(end % TITLE_PAGE, 0);
            for (i, (&now, &was)) in mem.iter().zip(&before).enumerate() {
                let addr = base + i;
                if (start..end).contains(&addr) {
                    assert_eq!(now, 0, "{at:#x}+{size:#x}: byte {i:#x} of a decommitted page");
                } else {
                    assert_eq!(now, was, "{at:#x}+{size:#x}: byte {i:#x} outside the title's pages changed");
                }
            }
        }
    }

    #[test]
    fn the_titles_range_is_its_4k_pages() {
        let b = 0x10_0000;
        assert_eq!(decommit_range(b + 0x1234, 0x10, b, 0x10000), Some((b + 0x1000, b + 0x2000)));
        assert_eq!(decommit_range(b + 0x1fff, 2, b, 0x10000), Some((b + 0x1000, b + 0x3000)));
        assert_eq!(decommit_range(b + 0x3000, 0, b, 0x10000), Some((b + 0x3000, b + 0x10000)));
        assert_eq!(decommit_range(b + 0xf000, 0x2000, b, 0x10000), None, "runs out of the region");
        assert_eq!(host_split(b + 0x1000, b + 0x2000, HOST), HostSplit { whole: None, parts: [Some((b + 0x1000, b + 0x2000)), None] });
        assert_eq!(host_split(b + 0x3000, b + 0x5000, HOST).parts().collect::<Vec<_>>(), vec![(b + 0x3000, b + 0x4000), (b + 0x4000, b + 0x5000)]);
        assert_eq!(
            host_split(b + 0x1000, b + 0xb000, HOST),
            HostSplit { whole: Some((b + 0x4000, b + 0x8000)), parts: [Some((b + 0x1000, b + 0x4000)), Some((b + 0x8000, b + 0xb000))] }
        );
        // With 4 KiB host pages nothing is split.
        assert_eq!(host_split(b + 0x1000, b + 0xb000, 0x1000), HostSplit { whole: Some((b + 0x1000, b + 0xb000)), parts: [None, None] });
    }
}
