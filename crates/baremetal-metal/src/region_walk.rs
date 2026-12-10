//! The walk over a task's memory regions behind the memory trace's "by VM tag" figures.

/// Words of `vm_region_submap_info_64` (`VM_REGION_SUBMAP_INFO_COUNT_64`).
pub(crate) const WORDS: usize = 19;

/// Pages by VM tag: (resident, swapped out, dirtied).
pub(crate) type Tags = std::collections::HashMap<u32, (u64, u64, u64)>;

/// Sums what `next` gives by tag. `next(address)` is the first region at or past `address`: its
/// start, its size and its `vm_region_submap_info_64`, packed to 4 (user_tag at word 5, pages
/// resident 6, swapped out 8, dirtied 9; is_submap is word 12 and the access hint `madvise`
/// leaves on a region is word 13).
///
/// Every region counts once and the walk goes on past its end, whatever its words hold: a walk
/// that asked again for a region whose word 13 was set never ended, and a phone's process has
/// such regions. A submap (the shared cache, which every process shares) counts as the one entry
/// it is and is not entered. A region that does not end past where the walk stands ends the walk.
pub(crate) fn by_tag(mut next: impl FnMut(u64) -> Option<(u64, u64, [i32; WORDS])>) -> Tags {
    let mut tags = Tags::new();
    let mut address = 0u64;
    while let Some((start, size, region)) = next(address) {
        let Some(end) = start.checked_add(size).filter(|&end| end > address) else { break };
        let e = tags.entry(region[5] as u32).or_default();
        e.0 += u64::from(region[6] as u32);
        e.1 += u64::from(region[8] as u32);
        e.2 += u64::from(region[9] as u32);
        address = end;
    }
    tags
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A map of `(start, size, info)` regions, as the kernel answers: the first one that ends past
    /// the address asked for. Panics when asked more often than a walk that moves on would.
    fn map(regions: Vec<(u64, u64, [i32; WORDS])>) -> impl FnMut(u64) -> Option<(u64, u64, [i32; WORDS])> {
        let mut asked = 0;
        move |address| {
            asked += 1;
            assert!(asked <= regions.len() + 1, "the walk asked {asked} times for {} regions", regions.len());
            regions.iter().find(|&&(start, size, _)| start + size > address).copied()
        }
    }

    fn region(tag: i32, resident: i32, swapped: i32, dirtied: i32) -> [i32; WORDS] {
        let mut r = [0; WORDS];
        (r[5], r[6], r[8], r[9]) = (tag, resident, swapped, dirtied);
        r
    }

    #[test]
    fn a_region_with_an_access_hint_or_a_submap_counts_once_and_the_walk_ends() {
        let mut hinted = region(7, 10, 1, 2);
        hinted[13] = 2;
        let mut submap = region(0, 0, 0, 0);
        submap[12] = 1;
        let tags = by_tag(map(vec![
            (0x1000, 0x4000, region(7, 3, 0, 1)),
            (0x8000, 0x4000, hinted),
            (0x10000, 0x100000, submap),
            (0x200000, 0x4000, region(21, 5, 0, 5)),
        ]));
        assert_eq!(tags[&7], (13, 1, 3));
        assert_eq!(tags[&21], (5, 0, 5));
        assert_eq!(tags[&0], (0, 0, 0));
        assert_eq!(tags.len(), 3);
    }

    #[test]
    fn a_region_that_does_not_move_the_walk_on_ends_it() {
        let mut asked = 0;
        let tags = by_tag(|_| {
            asked += 1;
            assert!(asked < 3);
            Some((0x1000, if asked == 1 { 0x1000 } else { 0 }, region(1, 1, 0, 0)))
        });
        assert_eq!(tags[&1], (1, 0, 0));
        let tags = by_tag(|_| Some((u64::MAX - 1, 16, region(1, 1, 0, 0))));
        assert!(tags.is_empty(), "a region past the end of the address space");
    }

    #[test]
    fn no_region_is_an_empty_answer() {
        assert!(by_tag(|_| None).is_empty());
    }
}
