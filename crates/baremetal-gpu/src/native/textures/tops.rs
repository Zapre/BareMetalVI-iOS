//! `BAREMETAL_TEXTURE_TOPS_WHEN_NAMED=1`: a sampled texture made without its finest mips (their
//! pages unmapped when it was made, `trimmed`) gets them only once work names it. While the
//! title streams, it maps those mips for textures that no draw has read yet, and each is made
//! again with them: part of the 0.4-0.55 GB the copies grew by during a phone's loading (builds
//! 202612161817 and 202612161835), when draws named no streamed texture. Until named, such a
//! texture is as it was before its mips were mapped: coarser, never black.

/// The switch.
pub(crate) fn on() -> bool {
    baremetal_core::switch_on!(baremetal_core::switches::TEXTURE_TOPS_WHEN_NAMED)
}

/// Whether a submission's textures are given the epoch they were named in (`last_named_epoch`),
/// which the budget's shrink and this switch go by: with a budget and either.
pub(crate) fn epochs_tracked(budget_limit: u64, cold_heap_evict: bool, tops_when_named: bool) -> bool {
    budget_limit > 0 && (cold_heap_evict || tops_when_named)
}

/// Whether a trimmed texture waits for its finest mips: with the switch on, until submitted work
/// named it (`last_named_epoch`, 0 for never), a heap-indexed draw the scan saw read it, or the
/// submission being made names it.
pub(super) fn waits(on: bool, last_named_epoch: u64, heap_read: bool, named_now: bool) -> bool {
    on && last_named_epoch == 0 && !heap_read && !named_now
}

/// Whether the trimmed textures are gone through again: the pool table changed since the last
/// round (mips may have been mapped), or a texture was first named since (one that waited may
/// go now).
pub(super) fn round_due(pool_gen: u64, round_gen: u64, firsts: u64, round_firsts: u64) -> bool {
    pool_gen != round_gen || firsts != round_firsts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trimmed_texture_waits_only_with_the_switch_and_until_named() {
        assert!(!waits(false, 0, false, false), "off: as before");
        assert!(waits(true, 0, false, false));
        assert!(!waits(true, 7, false, false), "named by submitted work");
        assert!(!waits(true, 0, true, false), "read by a draw the scan saw");
        assert!(!waits(true, 0, false, true), "named by the submission being made");
    }

    #[test]
    fn epochs_are_kept_with_a_budget_for_either_user() {
        assert!(!epochs_tracked(1024, false, false), "neither: not paid for");
        assert!(epochs_tracked(1024, true, false));
        assert!(epochs_tracked(1024, false, true));
        assert!(!epochs_tracked(0, true, true), "no budget");
    }

    /// A texture first named once the streamer stopped mapping still gets its mips: the round
    /// comes again for a first name as for a mapping.
    #[test]
    fn a_first_name_brings_the_round_again() {
        assert!(!round_due(5, 5, 9, 9));
        assert!(round_due(6, 5, 9, 9));
        assert!(round_due(5, 5, 10, 9));
    }
}
