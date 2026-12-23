//! The texture budget as a cap: a texture a heap entry shows is shrunk to its mip tail, not given up.
//!
//! Over the budget, copies nothing shows go first ([`Title::evictable`]). Before this module the
//! budget then stopped (a texture a heap entry shows was kept, so the budget was no cap) or, with
//! `BAREMETAL_COLD_HEAP_EVICT=1`, gave up idle ones whole and cleared their entries. A shader that
//! reaches a texture through an index the host's scan of draw constants does not see then sampled
//! the null view until the title wrote that descriptor again, which it does not for a material
//! that stays: surfaces drew black (build 2314: 62,138 of 96,233 entries cleared by frame 3840),
//! and auto-exposure brightened the rest. Without cold eviction the copies passed the budget and
//! the GPU ran out of memory (build 2358: 2.3 GB of copies, 9.2 GB wired, 37 command buffers failed).
//!
//! Now, past the copies nothing shows, the least recently named textures that entries show are
//! made again as their mip tail ([`TAIL_SIDE`] texels a side at most, filled from title memory):
//! their entries show a texture, blurry, not nothing. One is made whole again when a draw the scan
//! sees or a submission's tables name it, or when the budget has room again. The last resort,
//! still under `BAREMETAL_COLD_HEAP_EVICT=1` and logged, and where a wired ceiling is set (a phone)
//! only while wired memory is past it, makes idle shown textures again as their last levels
//! ([`DEEP_SIDE`] texels a side at most): about what giving them up frees, but their entries
//! still show a texture, of about the right colour. Entries are never cleared: in the run that got
//! into the world (0337, wired past the ceiling), giving shown textures up cleared about 34,000
//! entries, and surfaces, foliage, fences and decals drew black or not at all. A texture of one
//! level, which no level can be left off, stays whole. On a phone the budget also comes down by what the system's wired
//! memory is past `BAREMETAL_TEXTURE_WIRED_CEILING_MB`: what the GPU holds is wired, and the system
//! ends the app when it runs short, whatever the app's own figures say.
//!
//! The budget is for the copies it can give up or shrink: sampled textures filled only from title
//! memory. Targets, depth, GPU-written textures and those viewed for unordered access stay
//! whatever the budget, so counting them only left it less room for the rest: in build 0043 they
//! were 1,640 of 1,806 MiB of copies, the budget 1,792 MiB, and the last resort cleared entries
//! with the phone's wired memory at 3.3 GB.

use super::super::host::DescriptorBackend;
use super::super::title::Title;
use super::patience::Wired;
use super::unmapped_leading_mips;
use baremetal_backend::resources::PresentBackend;
use std::rc::Rc;

/// The largest side of a shrunk copy: the levels above it are left off.
pub(super) const TAIL_SIDE: u32 = 256;

/// The least the budget comes down to for wired memory: below it, giving up copies costs more in
/// uploads than it saves.
pub(super) const WIRED_FLOOR: u64 = 64 << 20;

/// Shrunk textures made whole again at one check while the budget has room.
const RESTORE_PER_CHECK: usize = 8;

/// The largest side of what the last resort leaves of a shown texture: one block of a compressed
/// format.
pub(super) const DEEP_SIDE: u32 = 4;

/// Of a texture of `mips` levels whose largest side is `side`, the top levels to leave off so its
/// largest side is at most `most`; one level is always kept.
fn levels_off(mips: usize, side: u32, most: u32) -> usize {
    let mut n = 0;
    while n + 1 < mips && (side >> n) > most {
        n += 1;
    }
    n
}

/// [`levels_off`] down to [`TAIL_SIDE`]: a shrunk texture's.
pub(super) fn tail_levels(mips: usize, side: u32) -> usize {
    levels_off(mips, side, TAIL_SIDE)
}

/// [`levels_off`] down to [`DEEP_SIDE`]: what the last resort leaves.
pub(super) fn deep_levels(mips: usize, side: u32) -> usize {
    levels_off(mips, side, DEEP_SIDE)
}

/// The budget a check keeps to: `limit` (0: none), less what wired memory is past its ceiling
/// (`excess`), never below [`WIRED_FLOOR`] for that reason. 0: no budget.
pub(super) fn effective_limit(limit: u64, live: u64, excess: u64) -> u64 {
    if excess == 0 {
        return limit;
    }
    let wired = live.saturating_sub(excess).max(WIRED_FLOOR);
    if limit == 0 { wired } else { limit.min(wired) }
}

/// `BAREMETAL_TEXTURE_WIRED_CEILING_MB`: bytes of wired memory past which the texture budget comes
/// down (0: off). Unset: 8,192 MiB on a phone (build 2358 ran out at 9,204 MiB wired with 87 MB
/// free; 2314 ran at 8,615 MiB with 124 MB free), off elsewhere.
pub(super) fn wired_ceiling(var: Option<&str>, phone: bool) -> u64 {
    match var.map(str::trim) {
        Some(v) => v.parse::<u64>().map_or(0, |mb| mb << 20),
        None if phone => 8192 << 20,
        None => 0,
    }
}

/// Whether the last resort may act (its deep shrinks): where a wired ceiling is set, only while
/// wired memory is past it (with room, a material made blurry costs more than the memory it
/// frees); where none is, as the switch says.
pub(super) fn clear_allowed(watched: bool, excess: u64) -> bool {
    !watched || excess > 0
}

/// The wired ceiling in bytes (0: none).
#[cfg(target_vendor = "apple")]
pub(crate) fn ceiling() -> u64 {
    static CEILING: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *CEILING.get_or_init(|| {
        wired_ceiling(
            baremetal_core::switches::TEXTURE_WIRED_CEILING_MB.var().ok().as_deref(),
            cfg!(target_os = "ios"),
        )
    })
}

#[cfg(not(target_vendor = "apple"))]
pub(crate) fn ceiling() -> u64 {
    0
}

/// Whether the phone's wired memory is past `BAREMETAL_TEXTURE_WIRED_CEILING_MB` (read at most twice a
/// second): the pool runs' idle policy gives no grace then (`runs_idle`, `,wired`).
pub(crate) fn wired_past_ceiling() -> bool {
    wired_excess() > 0
}

/// Bytes of wired memory past the ceiling, read at most twice a second.
fn wired_excess() -> u64 {
    wired().excess()
}

/// Wired memory and its ceiling, read at most twice a second.
#[cfg(target_vendor = "apple")]
pub(super) fn wired() -> Wired {
    use std::sync::Mutex;
    let ceiling = ceiling();
    if ceiling == 0 {
        return Wired::default();
    }
    static LAST: Mutex<Option<(std::time::Instant, Wired)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, wired)) = *last
        && at.elapsed() < std::time::Duration::from_millis(500)
    {
        return wired;
    }
    let wired = Wired { ceiling, now: baremetal_metal::memory_trace::wired_mib().map(|mib| mib << 20) };
    *last = Some((std::time::Instant::now(), wired));
    wired
}

#[cfg(not(target_vendor = "apple"))]
pub(super) fn wired() -> Wired {
    Wired { ceiling: ceiling(), now: None }
}

/// guess: with `BAREMETAL_TEXTURE_SHRINK_FAR_OVER`, the submissions a shown texture goes unnamed
/// before a check far over the budget shrinks it (a frame or two at the phone's pace, against 128
/// otherwise), and the most submissions between such checks. Build 1534 went from 837 to 1,648
/// MiB of these copies in 12 s at about 8 submissions a second, a new scene's materials, and iOS
/// warned before 128 had passed; of the 4,687 the warning shrank, about 75 were named in 20 s.
pub(super) const FAR_IDLE: u64 = 16;
pub(super) const FAR_RECHECK: u64 = 8;

/// Whether copies of `counted` bytes are more than `percent` over a budget of `limit` (0 for
/// either: never).
pub(super) fn far_over(limit: u64, counted: u64, percent: u64) -> bool {
    percent != 0 && limit != 0 && u128::from(counted) * 100 > u128::from(limit).saturating_mul(100 + u128::from(percent))
}

/// What the budget did with shown textures since the last line: shrunk (count, bytes freed),
/// made whole again, shrunk to their last levels by the last resort (count, bytes freed), the
/// checks made far over the budget (`BAREMETAL_TEXTURE_SHRINK_FAR_OVER`), those the last resort cut
/// that got back the size they had, and the checks it was due at and waited (`patience.rs`).
static SHRINK_TRACE: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];

/// `copies` that the last resort had cut are on their way back.
pub(super) fn count_undone(copies: u64) {
    SHRINK_TRACE[6].fetch_add(copies, std::sync::atomic::Ordering::Relaxed);
}

/// Bytes of copies made or given up since the last count that make the next one due early.
const RECOUNT_MOVED: u64 = 32 << 20;

/// `BAREMETAL_BUDGET_RECOUNT`, read once.
fn recount_every() -> u64 {
    static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *EVERY.get_or_init(|| {
        let set = baremetal_core::switches::BUDGET_RECOUNT.var();
        set.ok().and_then(|v| v.trim().parse().ok()).unwrap_or(256)
    })
}

/// Whether the copies that cannot be given up are counted again, `since` submissions after the
/// last count, with `moved` bytes of copies made or given up in between.
pub(super) fn recount_due(since: u64, moved: u64, every: u64) -> bool {
    since >= super::RECHECK && (since >= every || moved >= RECOUNT_MOVED)
}

impl super::Budget {
    /// Work that names texture `owner` went to its queue: one of the `shrunk` is made whole again at
    /// the next sync ([`Title::restore_named_shrunk`]).
    pub(in crate::native) fn note_shrunk(&mut self, shrunk: &super::FastSet<usize>, owner: usize) {
        if !shrunk.is_empty() && shrunk.contains(&owner) {
            self.named_shrunk.insert(owner);
        }
    }
}

impl<B: PresentBackend + DescriptorBackend> Title<B> {
    /// Makes the shrunk textures whole again that work named since the last sync. Over the budget the
    /// submissions of a picture go by the names of its first one (`names.rs`), so without this one
    /// that only a later submission reads through a table stayed coarse until a check happened to
    /// fall on that submission. Its use is fresh: the budget does not shrink it again for it.
    pub(super) fn restore_named_shrunk(&mut self) {
        for key in std::mem::take(&mut self.budget.named_shrunk) {
            self.restore_shrunk(key);
        }
    }

    /// The idle submissions a check asks of a shown texture it shrinks, and whether a check over
    /// the budget is due at this submission: far over it (`shrink_far_over`), [`FAR_IDLE`] and at
    /// most every [`FAR_RECHECK`] submissions; else `idle` and every `RECHECK`. With
    /// `BAREMETAL_TEXTURE_PATIENCE=1` as many submissions as took some seconds, if those are more.
    pub(super) fn shrink_pace(&self, idle: u64, limit: u64, counted: u64) -> (u64, bool) {
        let serial = self.budget.serial;
        if !far_over(limit, counted, self.shrink_far_over) {
            return (self.patience.idle(idle, serial, false), serial >= self.budget.next_check);
        }
        let due = serial + (super::RECHECK - FAR_RECHECK) >= self.budget.next_check;
        if due {
            SHRINK_TRACE[5].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        (self.patience.idle(idle.min(FAR_IDLE), serial, true), due)
    }

    /// The budget this check keeps to ([`effective_limit`]), for [`Self::budget_counted`].
    pub(super) fn budget_limit(&self) -> u64 {
        effective_limit(self.budget.limit, self.budget_counted(), self.wired().excess())
    }

    /// Bytes of the copies the budget is for: those it can give up or shrink.
    pub(super) fn budget_counted(&self) -> u64 {
        self.budget.live.saturating_sub(self.budget.fixed)
    }

    /// Counts again, every `RECHECK` submissions while copies come and go and every
    /// `BAREMETAL_BUDGET_RECOUNT` otherwise, the copies the budget can neither give up nor
    /// shrink ([`Title::holds_only_memory`] does not hold for them). A count visits every
    /// texture: tens of ms in one submission of a dense scene.
    pub(super) fn count_fixed(&mut self) {
        let serial = self.budget.serial;
        let since = serial.saturating_sub(self.budget.fixed_at);
        let moved = self.budget.live.abs_diff(self.budget.fixed_live);
        if self.budget.fixed_at != 0 && !recount_due(since, moved, recount_every()) {
            return;
        }
        self.budget.fixed_at = serial.max(1);
        self.budget.fixed_live = self.budget.live;
        self.budget.fixed = self
            .textures
            .iter()
            .filter(|&(&key, t)| !self.holds_only_memory(key, t))
            .map(|(_, t)| t.host_bytes)
            .sum();
    }

    /// [`clear_allowed`] now, and past a ceiling only as `patience.rs` says.
    pub(super) fn may_clear_entries(&self) -> bool {
        let wired = self.wired();
        if !clear_allowed(wired.ceiling != 0, wired.excess()) {
            return false;
        }
        let acts = wired.ceiling == 0 || self.patience.acts(wired.excess());
        if !acts {
            SHRINK_TRACE[7].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        acts
    }

    /// Whether texture `key`, which a heap entry shows, may be made again as its mip tail: filled
    /// only from title memory, held by nothing but the host, not read by a draw the scan saw nor
    /// named lately, no work in flight that named it, idle `idle` submissions, not one a GPU copy
    /// needs whole, and larger than its tail.
    pub(super) fn shrinkable(&self, key: usize, idle: u64) -> bool {
        let Some(t) = self.textures.get(&key) else { return false };
        self.holds_only_memory(key, t)
            && Rc::strong_count(&t.texture) <= 2
            && !self.is_named(key)
            && !self.heap_read_lately(key)
            && self.retired_epoch > 0
            && t.last_named_epoch < self.retired_epoch
            && self.budget.serial.saturating_sub(t.used) >= idle
            && !self.full.contains(&key)
            && !self.shrunk.contains(&key)
            && tail_levels(t.info.layout.mips.len(), t.info.width.max(t.info.height)) > t.dropped
    }

    /// Makes texture `key` again as its mip tail. The bytes it frees (0: not made).
    pub(super) fn shrink(&mut self, key: usize) -> u64 {
        let Some(t) = self.textures.get(&key) else { return 0 };
        let levels = tail_levels(t.info.layout.mips.len(), t.info.width.max(t.info.height));
        let freed = self.shrink_by(key, levels);
        if freed != 0 {
            SHRINK_TRACE[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            SHRINK_TRACE[1].fetch_add(freed, std::sync::atomic::Ordering::Relaxed);
        }
        freed
    }

    /// The last resort for texture `key`, which a heap entry shows: made again as its last levels
    /// ([`DEEP_SIDE`] texels a side at most), its entries still showing it. Not one a GPU copy
    /// needs whole, nor one that has nothing more to leave off. The bytes it frees (0: not made).
    pub(super) fn shrink_deep(&mut self, key: usize) -> u64 {
        let Some(t) = self.textures.get(&key) else { return 0 };
        let levels = deep_levels(t.info.layout.mips.len(), t.info.width.max(t.info.height));
        if self.full.contains(&key) || levels <= t.dropped {
            return 0;
        }
        self.shrink_by(key, levels)
    }

    /// Texture `key` made again without its top `levels` levels. The bytes it frees (0: not made).
    /// Not a kept covered copy: its memory holds another texture's bytes by now (`kept.rs`).
    fn shrink_by(&mut self, key: usize, levels: usize) -> u64 {
        if self.kept.contains(key) {
            return 0;
        }
        if self.fills_first(key) {
            return self.wish_smaller(key, levels);
        }
        let Some(t) = self.textures.get(&key) else { return 0 };
        let floor = t.info.dropped_levels();
        let Some(desc) = t.info.host_desc_without(levels) else { return 0 };
        let Some((old, new)) = self.replace_levels(key, levels, &desc, floor) else { return 0 };
        // Not one whose missing levels come back when their pages are mapped: it is smaller on
        // purpose until it is named.
        self.trimmed.remove(&key);
        self.trimmed_queue.retain(|&k| k != key);
        self.shrunk.insert(key);
        old.saturating_sub(new)
    }

    /// Makes a shrunk texture whole again (with the levels its pages hold): a draw the scan saw or
    /// a submission's tables named it, or the budget has room. Filled from title memory before the
    /// submission's work runs (it is `unloaded` again). Nothing for a texture that is not shrunk.
    pub(in crate::native) fn restore_shrunk(&mut self, key: usize) {
        if !self.shrunk.contains(&key) {
            return;
        }
        if self.fills_first(key) {
            self.wish_whole(key);
            return;
        }
        self.shrunk.remove(&key);
        let pools = self.host.memory();
        let Some(t) = self.textures.get(&key) else { return };
        let (floor, info) = (t.info.dropped_levels(), t.info.clone());
        let levels = if self.full.contains(&key) { 0 } else { unmapped_leading_mips(&info, &pools) };
        let Some(desc) = info.host_desc_without(levels) else { return };
        if self.replace_levels(key, levels, &desc, floor).is_none() {
            self.shrunk.insert(key);
            return;
        }
        if levels > floor {
            self.trimmed.insert(key);
        }
        SHRINK_TRACE[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Shrinks `candidates` (key, host bytes, last used), least recently used first, until `want`
    /// bytes are freed. The bytes freed.
    pub(super) fn shrink_to(&mut self, mut candidates: Vec<(usize, u64, u64)>, want: u64) -> u64 {
        candidates.sort_by_key(|&(key, _, used)| (used, key));
        let mut freed = 0;
        for (key, _, _) in candidates {
            if freed >= want {
                break;
            }
            freed += self.shrink(key);
        }
        freed
    }

    /// The last resort (`cold_heap`: idle textures heap entries show): the least recently named are
    /// shrunk to their last levels ([`Self::shrink_deep`]) until `want` bytes are freed, and logged.
    /// No entry is cleared. The bytes freed.
    pub(super) fn shrink_deep_to(&mut self, mut candidates: Vec<(usize, u64, u64)>, want: u64) -> u64 {
        candidates.sort_by_key(|&(key, _, used)| (used, key));
        let mut freed = 0;
        let mut cut = Vec::new();
        for (key, _, _) in candidates {
            if freed >= want {
                break;
            }
            let bytes = self.shrink_deep(key);
            if bytes != 0 {
                freed += bytes;
                cut.push(key);
            }
        }
        if cut.is_empty() {
            return 0;
        }
        let copies = cut.len() as u64;
        self.note_cuts(cut);
        SHRINK_TRACE[3].fetch_add(copies, std::sync::atomic::Ordering::Relaxed);
        SHRINK_TRACE[4].fetch_add(freed, std::sync::atomic::Ordering::Relaxed);
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n <= 16 || n.is_power_of_two() {
            tracing::warn!(
                times = n,
                copies,
                mib = freed >> 20,
                short_mib = want.saturating_sub(freed) >> 20,
                live_mib = self.budget.live >> 20,
                past_ceiling_mib = self.wired().excess() >> 20,
                past_ceiling_s = self.patience.past_for().as_secs(),
                "texture budget: shrinking to mip tails freed too little; made idle textures heap entries show again as their last levels, at most 4 texels a side (BAREMETAL_COLD_HEAP_EVICT): their entries still show them, nothing is cleared"
            );
        }
        freed
    }

    /// While the budget has room (a quarter of it free after the restore), makes up to
    /// [`RESTORE_PER_CHECK`] shrunk textures whole again. With no budget and no wired excess, all.
    pub(super) fn restore_with_room(&mut self) {
        if self.shrunk.is_empty() || !self.budget.serial.is_multiple_of(super::RECHECK) {
            return;
        }
        let limit = self.budget_limit();
        // A texture waiting for CPU ownership, or for its pages, must not monopolize a slot on
        // every check.
        let keys: Vec<usize> = self.shrunk.iter().copied()
            .filter(|&k| self.textures.get(&k).is_none_or(|t| !t.kept_from_memory()) && !self.kept.contains(k))
            .filter(|&k| !self.fills_first(k) || self.may_wish(k))
            .take(RESTORE_PER_CHECK).collect();
        // Restores that count once they are filled (`incoming.rs`).
        let mut coming = 0;
        for key in keys {
            let Some(t) = self.textures.get(&key) else {
                self.shrunk.remove(&key);
                continue;
            };
            let whole = t.info.host_desc_without(t.info.dropped_levels()).map_or(0, |d| super::host_texture_bytes(&d));
            if limit != 0 && self.budget_counted() + coming + whole > limit / 4 * 3 {
                break;
            }
            coming += if self.fills_first(key) { whole } else { 0 };
            self.restore_shrunk(key);
        }
    }

    /// Every ten seconds, while anything was shrunk, restored or cleared: one line of it.
    pub(super) fn trace_shrink(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        static LOGGED: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
        let mut logged = LOGGED.lock().unwrap_or_else(|e| e.into_inner());
        if logged.is_some_and(|t| t.elapsed().as_secs() < 10) || SHRINK_TRACE.iter().all(|c| c.load(Relaxed) == 0) {
            return;
        }
        *logged = Some(std::time::Instant::now());
        let take = |i: usize| SHRINK_TRACE[i].swap(0, Relaxed);
        tracing::info!(
            shrunk = take(0),
            freed_mib = take(1) >> 20,
            restored = take(2),
            deep = take(3),
            deep_mib = take(4) >> 20,
            far_checks = take(5),
            shrunk_now = self.shrunk.len(),
            live_mib = self.budget.live >> 20,
            limit_mib = self.budget_limit() >> 20,
            deep_undone = take(6),
            deep_now = self.cut_now(),
            deep_waited = take(7),
            "texture budget: shown textures made again as their mip tails, made whole again, and made again as their last levels by the last resort (deep), in the last ten seconds"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    #[test]
    fn a_tail_is_at_most_256_texels_a_side_and_keeps_one_level() {
        assert_eq!(tail_levels(11, 1024), 2, "1024 -> 256");
        assert_eq!(tail_levels(13, 4096), 4);
        assert_eq!(tail_levels(10, 300), 1, "300 -> 150");
        assert_eq!(tail_levels(9, 256), 0, "already a tail");
        assert_eq!(tail_levels(1, 4096), 0, "one level: nothing to leave off");
        assert_eq!(tail_levels(3, 4096), 2, "the last level stays");
    }

    #[test]
    fn the_last_resort_leaves_at_most_4_texels_a_side_and_keeps_one_level() {
        assert_eq!(deep_levels(11, 1024), 8, "1024 -> 4");
        assert_eq!(deep_levels(9, 256), 6, "a tail already: 256 -> 4");
        assert_eq!(deep_levels(3, 4096), 2, "the last level stays, whatever its size");
        assert_eq!(deep_levels(1, 64), 0, "one level: nothing to leave off");
        assert_eq!(deep_levels(4, 6), 1, "6 -> 3");
    }

    #[test]
    fn far_over_is_past_the_percent_over_a_set_budget() {
        assert!(!far_over(1024 * MIB, 1536 * MIB, 50), "exactly 50% over: not past it");
        assert!(far_over(1024 * MIB, 1536 * MIB + 1, 50));
        assert!(far_over(1024 * MIB, 1648 * MIB, 50), "build 1534 at its third warning");
        assert!(!far_over(1024 * MIB, 1648 * MIB, 0), "0: off");
        assert!(!far_over(0, 1648 * MIB, 50), "no budget: never");
        assert!(!far_over(u64::MAX, u64::MAX, u64::MAX), "no overflow");
    }

    #[test]
    fn wired_memory_past_its_ceiling_lowers_the_budget() {
        assert_eq!(effective_limit(2048 * MIB, 1800 * MIB, 0), 2048 * MIB, "no excess: the budget set");
        assert_eq!(effective_limit(0, 1800 * MIB, 0), 0, "no budget, no excess: none");
        assert_eq!(effective_limit(2048 * MIB, 1800 * MIB, 500 * MIB), 1300 * MIB, "the copies less the excess");
        assert_eq!(effective_limit(1024 * MIB, 1800 * MIB, 500 * MIB), 1024 * MIB, "a lower budget stays");
        assert_eq!(effective_limit(0, 1800 * MIB, 500 * MIB), 1300 * MIB, "an excess makes a budget");
        assert_eq!(effective_limit(0, 300 * MIB, 500 * MIB), WIRED_FLOOR, "not below the floor");
    }

    #[test]
    fn the_last_resort_acts_only_past_a_set_wired_ceiling() {
        assert!(!clear_allowed(true, 0), "a phone with room: never");
        assert!(clear_allowed(true, 300 * MIB), "a phone past its ceiling: the last resort");
        assert!(clear_allowed(false, 0), "no ceiling (a Mac): as the switch says");
    }

    #[test]
    fn the_wired_ceiling_is_8_gib_on_a_phone_unless_set() {
        assert_eq!(wired_ceiling(None, true), 8192 * MIB);
        assert_eq!(wired_ceiling(None, false), 0, "off elsewhere");
        assert_eq!(wired_ceiling(Some("7680"), false), 7680 * MIB);
        assert_eq!(wired_ceiling(Some("0"), true), 0, "0: off");
        assert_eq!(wired_ceiling(Some("lots"), true), 0, "not a number: off");
    }
}
