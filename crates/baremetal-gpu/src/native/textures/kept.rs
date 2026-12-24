//! `BAREMETAL_COVERED_KEEP_KIB=<n>`: a covered texture of at most that many KiB keeps its entries.
//!
//! The host takes a placed view for stale once another placement overlaps its memory, and clears
//! the entries that show it ([`Title::give_up_covered`]). A shader that still reads one through an
//! index the host does not see then reads nothing: a character's colour tables are about 8 KiB
//! each, and cloth drawn without its table came out dark. Waiting for the entries of all of them
//! instead (`BAREMETAL_COVERED_CLEAR=0`) kept about 3 GiB more copies on a Mac, and three runs with
//! it had GPU hangs, whose cause is not known. With this switch only small ones wait: one is kept
//! until no entry shows it, then given up like one the budget evicts, and made again when a record
//! names it. Larger ones go as before.
//!
//! A kept copy is out of [`Title::covered`]: the sweep over the covered ones does not meet it
//! again, and submissions are not walked for names on its account. A few kept ones are looked at
//! per sync ([`LOOKS`]). The pair it makes with the placement over it is remembered as before, for
//! the other one's sake ([`CoveredHistory`]).
//!
//! Its block belongs to the placement over it. The copy goes on showing the bytes its own placement
//! had: nothing reads its memory for it, whatever is written there, until work the host sees names
//! it. Then the block is what the title reads, and the copy is made again from all of it
//! (`marks.rs`), in a new host texture that is shown once it is filled. The budget leaves a kept
//! copy its levels, which could not be read back.
//!
//! That has two limits. It is the marks' work (`BAREMETAL_TEXTURE_MARKS=1`): without them the scanner
//! and the probes read the other texture's bytes into the copy, so none is kept then. And it lasts
//! until the title makes the covered view once more: both of the pair count as in use from then on,
//! as without this switch, and the copy is neither cleared nor kept under that placement again, but
//! follows its memory, whoever's bytes are there.
//!
//! The kept copies have [`MOST`] bytes together. An entry the title never writes again shows its copy
//! for good, so past that the one kept longest goes as without the switch, and the new one is kept.
//!
//! Tables are apart ([`Title::is_table`]: at most [`SMALL_HELD`] bytes, never made small): a colour
//! table is read through indices the host does not see and cannot be shown smaller, and cloth without
//! it is black. A test on the phone with 1,024 KiB instead of 16 made clothes black: larger copies
//! filled the [`MOST`] bytes in seconds, and the tables, kept longest, were cleared for them. So a
//! table is cleared only where tables alone pass [`MOST`], and larger copies have what tables leave.
//!
//! `BAREMETAL_COVERED_HOLD_MIB=<n>`: covered textures do not go black. The rule above emptied 31,000
//! textures in three minutes of a walk on the phone, up to 5,900 in ten seconds: one nobody named for
//! 64 submissions, some four pictures, was emptied though its model came into view again a moment
//! later, and one read only through an index the host does not see was emptied at once. With this
//! switch covered copies of every size are kept, `n` MiB of them. Past that the one unused longest is
//! made again small, [`shrink::HELD_SIDE`] texels a side, out of the copy itself
//! ([`Title::cut_from_copy`]): its entries go on showing a picture, a blurry one, in about a hundredth
//! of the bytes. Work that names it has it whole again before it runs, as one the budget had shrunk,
//! and it is then taken for one in use, as a cleared one that was named again is without the switch.
//! With `BAREMETAL_TEXTURE_SWAP_WAIT=1` it is whole once the work in flight is done, about a picture
//! later (`swap.rs`): that work may read it at such an index.
//!
//! Every copy counts as a page at least. An entry is cleared in two cases only: the small ones and
//! those without smaller levels pass three quarters of the `n` MiB (6,144 small ones at 128), and it
//! is the one of them unused longest; or more than [`CUTS`] would have to be made small in one sync
//! and the bound is passed by a quarter. While wired memory is past its ceiling a quarter of the `n`
//! MiB is kept, reached [`CUTS`] small ones a sync, not by clearing; only one without smaller levels
//! is cleared for that quarter, never one of a page, of which thousands would go black together for
//! the memory of a few large ones. Those work has named in the last
//! 64 submissions are left alone, so with many of them the bytes pass the bound for that long: they
//! are what the picture is drawn with.
//!
//! Tables count for none of this: they have [`MOST`] bytes of their own (10,240 of them) whatever `n`
//! and wired memory are. Past those they take the room of the others, and one is cleared only when
//! they have all of it.
//!
//! [`Title::covered`]: super::super::title::Title

use super::super::host::DescriptorBackend;
use super::*;

/// Kept copies one sync looks at, round robin, and those looked at to make room for one more.
const LOOKS: usize = 32;
/// Host bytes of the kept copies at most. About 9,000 were seen covered and in use at once, all sizes
/// counted: 141 MiB if all were 16 KiB.
const MOST: u64 = 160 << 20;
/// Held copies made small at one sync at most: each reads a few levels back and makes a texture, under
/// the title's lock. A walk brings one or two a sync, the loading of a world about 15.
const CUTS: usize = 32;
/// Held copies in use that one sync passes over on the way to one that is not.
const PASSES: usize = 64;
/// Every held copy counts as at least this much, a page of the phone's memory: how small textures
/// share pages is Metal's matter. One of at most this many bytes is not made small, and is a table
/// ([`Title::is_table`]) unless it was made small before.
const SMALL_HELD: u64 = 16 << 10;

/// A small covered copy that is kept.
struct KeptCopy {
    /// The placement over it.
    by: usize,
    /// Host bytes.
    bytes: u64,
    /// The number of its entry in [`Kept::order`] or [`Kept::last`].
    number: u64,
    /// Made small to be held.
    cut: bool,
    /// In [`Kept::last`].
    last: bool,
    /// In [`Kept::tables`].
    table: bool,
    /// When work had last used it as it was kept, or passed over ([`Title::used_at`]).
    used: (u64, u64),
}

/// The title bytes of a texture, at most, that is kept: `kib` KiB, and none without the `marks`
/// (module docs).
fn most_kept(kib: Option<&str>, marks: bool) -> usize {
    let kib = kib.and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0);
    if marks { kib.saturating_mul(1 << 10) } else { 0 }
}

/// Host bytes of covered copies of every size that are held (`BAREMETAL_COVERED_HOLD_MIB`), and none
/// without the `marks`, for the same reason.
fn most_held(mib: Option<&str>, marks: bool) -> u64 {
    let mib = mib.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0);
    if marks { mib.saturating_mul(1 << 20) } else { 0 }
}

/// The small covered copies that heap entries still show; with a bound to hold, all of them.
#[derive(Default)]
pub(in crate::native) struct Kept {
    /// The title bytes of a texture, at most, that is kept (0: none is).
    size: usize,
    /// Host bytes of the covered copies of every size that are held (0: only small ones are kept).
    pub(super) hold: u64,
    copies: FastMap<usize, KeptCopy>,
    /// The copies as they were kept, the one kept longest first. Those let go of since are among them.
    order: std::collections::VecDeque<(usize, u64)>,
    /// The same of the held ones that cannot be made smaller: they go after all of `order`.
    last: std::collections::VecDeque<(usize, u64)>,
    /// What those of [`Kept::last`] have of `bytes`.
    last_bytes: u64,
    /// The same of the tables ([`Title::is_table`]), which go after all others.
    tables: std::collections::VecDeque<(usize, u64)>,
    /// What the tables have of `bytes`.
    table_bytes: u64,
    /// Tables whose entries were cleared for room since the log took them.
    tables_cleared: u64,
    /// The sync before a covered texture was last placed over, with a bound to hold.
    since: FastMap<usize, u64>,
    /// How often one was kept.
    number: u64,
    bytes: u64,
    /// Those this round has still to look at.
    round: Vec<usize>,
    /// Given up since [`Kept::take_let_go`] was last asked.
    let_go: u64,
    /// Held copies that are small now; made small, and named by work while small, since the log took them.
    cuts: usize,
    made_small: u64,
    small_used: u64,
}

impl Kept {
    pub(in crate::native) fn from_env() -> Self {
        let kib = baremetal_core::switches::COVERED_KEEP_KIB.var().ok();
        let size = most_kept(kib.as_deref(), baremetal_core::switches::TEXTURE_MARKS.on());
        if size == 0 && most_kept(kib.as_deref(), true) != 0 {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!("BAREMETAL_COVERED_KEEP_KIB is not used: it needs BAREMETAL_TEXTURE_MARKS=1, or a covered texture would show the bytes of the one over it");
            });
        }
        let mib = baremetal_core::switches::COVERED_HOLD_MIB.var().ok();
        Self { hold: most_held(mib.as_deref(), baremetal_core::switches::TEXTURE_MARKS.on()), ..Self::new(size) }
    }

    pub(super) fn new(size: usize) -> Self {
        Self { size, ..Self::default() }
    }

    pub(super) fn contains(&self, key: usize) -> bool {
        !self.copies.is_empty() && self.copies.contains_key(&key)
    }

    pub(super) fn len(&self) -> usize {
        self.copies.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.copies.is_empty()
    }

    /// Host bytes of the kept copies.
    pub(super) fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Kept copies given up since the last call, for the log.
    pub(super) fn take_let_go(&mut self) -> u64 {
        std::mem::take(&mut self.let_go)
    }

    /// Whether sync `named` was not after the last placement over texture `key`: the work of that time
    /// read its picture, and says nothing of who reads its memory now.
    pub(super) fn covered_after(&self, key: usize, named: u64) -> bool {
        self.since.get(&key).is_some_and(|&at| named <= at)
    }

    /// Whether `key` is kept; the placement over it is `by` from now on.
    pub(super) fn covered_by(&mut self, key: usize, by: usize) -> bool {
        self.copies.get_mut(&key).map(|c| c.by = by).is_some()
    }

    fn keep(&mut self, key: usize, by: usize, bytes: u64) {
        self.forget(key);
        self.number += 1;
        let bytes = self.counted(bytes);
        self.copies.insert(key, KeptCopy { by, bytes, number: self.number, cut: false, last: false, table: false, used: (0, 0) });
        self.bytes += bytes;
        self.order.push_back((key, self.number));
        Self::shorten(&mut self.order, &self.copies);
    }

    /// [`Self::keep`] for a table.
    fn keep_table(&mut self, key: usize, by: usize, bytes: u64, used: (u64, u64)) {
        self.keep(key, by, bytes);
        let copy = self.copies.get_mut(&key).expect("just kept");
        copy.table = true;
        self.table_bytes += copy.bytes;
        self.move_to_back(key, false, used);
    }

    /// Host bytes of the kept copies that are no tables.
    fn other_bytes(&self) -> u64 {
        self.bytes - self.table_bytes
    }

    /// The tables kept now.
    pub(super) fn tables(&self) -> usize {
        self.copies.values().filter(|c| c.table).count()
    }

    /// Tables cleared for room since the last call, for the log.
    pub(super) fn take_tables_cleared(&mut self) -> u64 {
        std::mem::take(&mut self.tables_cleared)
    }

    /// What a copy of `bytes` counts as.
    fn counted(&self, bytes: u64) -> u64 {
        if self.hold > 0 { bytes.max(SMALL_HELD) } else { bytes }
    }

    /// Drops the entries of a list that stand for nothing any more, once they are most of it.
    fn shorten(list: &mut std::collections::VecDeque<(usize, u64)>, copies: &FastMap<usize, KeptCopy>) {
        if list.len() > 2 * copies.len() + LOOKS {
            list.retain(|(key, number)| copies.get(key).is_some_and(|c| c.number == *number));
        }
    }

    /// Kept copy `key` is the one used last of those that can be made smaller, or of those that cannot
    /// (`last`), or of the tables if it is one, its use being `used` now.
    fn move_to_back(&mut self, key: usize, last: bool, used: (u64, u64)) {
        let Some(copy) = self.copies.get_mut(&key) else { return };
        let last = last && !copy.table;
        self.number += 1;
        self.last_bytes = self.last_bytes - if copy.last { copy.bytes } else { 0 } + if last { copy.bytes } else { 0 };
        (copy.number, copy.used, copy.last) = (self.number, used, last);
        let list = if copy.table { &mut self.tables } else if last { &mut self.last } else { &mut self.order };
        list.push_back((key, self.number));
        Self::shorten(list, &self.copies);
    }

    /// Texture `key` has another host texture of `bytes` now.
    pub(super) fn resize(&mut self, key: usize, bytes: u64) {
        if self.copies.is_empty() {
            return;
        }
        let bytes = self.counted(bytes);
        let Some(copy) = self.copies.get_mut(&key) else { return };
        let grown = bytes > copy.bytes;
        self.bytes = self.bytes - copy.bytes + bytes;
        if copy.last {
            self.last_bytes = self.last_bytes - copy.bytes + bytes;
        }
        if copy.table {
            self.table_bytes = self.table_bytes - copy.bytes + bytes;
        }
        copy.bytes = bytes;
        if grown && self.hold > 0 {
            self.cuts -= usize::from(std::mem::take(&mut copy.cut));
            let used = copy.used;
            self.move_to_back(key, false, used);
        }
    }

    /// Held copies that are small now, each of which counts as shrunk ([`Title::cut_from_copy`]).
    pub(super) fn cuts(&self) -> usize {
        self.cuts
    }

    /// Held copies made small since the last call, for the log.
    pub(super) fn take_made_small(&mut self) -> u64 {
        std::mem::take(&mut self.made_small)
    }

    /// Those that work named while they were small since the last call, for the log: without the switch
    /// their entries were empty until then.
    pub(super) fn take_small_used(&mut self) -> u64 {
        std::mem::take(&mut self.small_used)
    }

    /// `key` is gone or not covered any more. The placement that was over it.
    fn forget(&mut self, key: usize) -> Option<usize> {
        if self.copies.is_empty() {
            return None;
        }
        let copy = self.copies.remove(&key)?;
        self.bytes -= copy.bytes;
        self.cuts -= usize::from(copy.cut);
        self.last_bytes -= if copy.last { copy.bytes } else { 0 };
        self.table_bytes -= if copy.table { copy.bytes } else { 0 };
        Some(copy.by)
    }

    /// The copy kept longest that is no table.
    fn oldest(&mut self) -> Option<usize> {
        Self::front(&mut self.order, &self.copies)
    }

    /// The same of the tables.
    fn oldest_table(&mut self) -> Option<usize> {
        Self::front(&mut self.tables, &self.copies)
    }

    fn front(list: &mut std::collections::VecDeque<(usize, u64)>, copies: &FastMap<usize, KeptCopy>) -> Option<usize> {
        while let Some(&(key, number)) = list.front() {
            if copies.get(&key).is_some_and(|c| c.number == number) {
                return Some(key);
            }
            list.pop_front();
        }
        None
    }

    fn looks(&mut self) -> Vec<usize> {
        if self.round.is_empty() {
            self.round = self.copies.keys().copied().collect();
        }
        self.round.split_off(self.round.len().saturating_sub(LOOKS))
    }
}

impl<B: PresentBackend + DescriptorBackend> Title<B> {
    /// Placement `by` covers placed copy `key` from now on.
    pub(super) fn cover(&mut self, key: usize, by: usize) {
        if self.kept.hold > 0 {
            self.kept.since.insert(key, self.sync_serial);
        }
        if !self.kept.covered_by(key, by) {
            self.covered.insert(key, by);
        }
    }

    /// Whether another placement covers placed copy `key`, to be given up or kept.
    pub(super) fn is_covered(&self, key: usize) -> bool {
        self.covered.contains_key(&key) || self.kept.contains(key)
    }

    /// Whether covered copies are held and the memory of texture `key` is that of another one placed
    /// over it, as far as the host sees, whether `key` is held already or not yet: what is read there
    /// is the other's picture, and entries still show this one. The other's pages, mapped for it, look
    /// like the finer levels of this one.
    pub(super) fn is_anothers(&self, key: usize) -> bool {
        self.kept.hold > 0 && self.is_covered(key) && !self.named_now(key)
    }

    /// `key` is gone or not covered any more. The placement that covered it.
    pub(super) fn uncover(&mut self, key: usize) -> Option<usize> {
        let kept = self.kept.forget(key);
        self.kept.since.remove(&key);
        self.incoming.swap.no_clear(key);
        self.covered.remove(&key).or(kept)
    }

    /// Whether `key` is kept and no work the host sees names it: its picture is not to be read
    /// again.
    pub(super) fn keeps_picture(&self, key: usize) -> bool {
        self.kept.contains(key) && !self.named_now(key)
    }

    /// Keeps covered copy `key`, which placement `by` covers, if it is small and an entry shows
    /// it. Whether the sweep is done with it.
    pub(super) fn keep_covered(&mut self, key: usize, by: usize) -> bool {
        let hold = self.kept.hold > 0;
        if !hold && self.kept.size == 0 || !self.covered_clear {
            return false;
        }
        let Some(t) = self.textures.get(&key).filter(|t| hold || t.info.size <= self.kept.size) else { return false };
        let bytes = t.host_bytes;
        // One that work in flight holds is looked at again; one whose copy another texture shares
        // stays covered, as without the switch.
        if Rc::strong_count(&t.texture) > 2 || !self.holds_only_memory(key, t) || !self.host.texture_in_use(key) {
            return false;
        }
        if self.covered_history.may_cover(by, key) {
            self.wants_clear(key);
            if hold {
                // [`Self::trim_held`] makes the room, at the end of the sweep.
                self.hold(key, by, bytes);
            } else {
                let table = self.is_table(key);
                if !self.make_room(bytes, table) {
                    return false;
                }
                if table {
                    self.kept.keep_table(key, by, bytes, (0, 0));
                } else {
                    self.kept.keep(key, by, bytes);
                }
            }
        }
        self.covered.remove(&key);
        true
    }

    /// Whether covered copy `key` is one of the small textures work is read wrong without, a colour
    /// table say: at most [`SMALL_HELD`] bytes, in title memory or on the host, all its levels there.
    fn is_table(&self, key: usize) -> bool {
        self.textures
            .get(&key)
            .is_some_and(|t| t.host_bytes.min(t.info.size as u64) <= SMALL_HELD && t.dropped == 0 && !self.shrunk.contains(&key))
    }

    /// Whether `bytes` more fit under [`MOST`], a `table`'s beside the other tables: the copies kept
    /// longest go for that, their entries cleared as without the switch, and a table only for a table
    /// that has no room among them. One that work uses counts as kept just now instead.
    fn make_room(&mut self, bytes: u64, table: bool) -> bool {
        for _ in 0..LOOKS {
            if self.kept.bytes + bytes <= MOST {
                return true;
            }
            let Some(key) = self.kept.oldest() else { break };
            if !self.give_up(key, true) {
                self.kept.move_to_back(key, false, (0, 0));
            }
        }
        for _ in 0..LOOKS {
            if !table || self.kept.table_bytes + bytes <= MOST {
                break;
            }
            let Some(key) = self.kept.oldest_table() else { break };
            if !self.give_up(key, true) {
                self.kept.move_to_back(key, false, (0, 0));
            }
        }
        (if table { self.kept.table_bytes } else { self.kept.bytes }) + bytes <= MOST
    }

    /// Gives up the kept copies no entry shows any more, looking at [`LOOKS`] of them.
    pub(super) fn give_up_kept(&mut self) {
        for key in self.kept.looks() {
            self.give_up(key, false);
        }
        self.trim_held();
    }

    /// When work last used the copy of texture `key`, as far as the host saw.
    fn used_at(&self, key: usize) -> (u64, u64) {
        self.textures.get(&key).map_or((0, 0), |t| (t.used, t.last_named_epoch))
    }

    /// The top levels to leave off texture `key` for a small copy of it, if it can be made one.
    fn small_levels(&self, key: usize) -> Option<usize> {
        let t = self.textures.get(&key)?;
        let levels = shrink::held_levels(t.info.layout.mips.len(), t.info.width.max(t.info.height));
        let smaller = t.host_bytes > SMALL_HELD && levels > t.dropped && t.uploads > 0 && !t.blank;
        (smaller && t.info.dimension != Dimension::Tex3d && !self.full.contains(&key)).then_some(levels)
    }

    /// Covered copy `key` is held, of whatever size.
    fn hold(&mut self, key: usize, by: usize, bytes: u64) {
        if self.is_table(key) {
            let used = self.used_at(key);
            self.kept.keep_table(key, by, bytes, used);
            return;
        }
        // One that cannot be made small is found out when its turn comes: it may not be filled yet.
        let (used, last) = (self.used_at(key), bytes <= SMALL_HELD);
        self.kept.keep(key, by, bytes);
        self.kept.move_to_back(key, last, used);
        // Small since it was held under another placement.
        let cut = last && self.shrunk.contains(&key);
        self.kept.copies.get_mut(&key).expect("just kept").cut = cut;
        self.kept.cuts += usize::from(cut);
    }

    /// Whether held copy `key` is to be left as it is for now.
    fn is_busy(&self, key: usize) -> bool {
        self.used_at(key) != self.kept.copies[&key].used
            || self.is_named(key)
            || self.heap_read_lately(key)
            || self.incoming.is_coming(key)
            || self.textures.get(&key).is_some_and(|t| Rc::strong_count(&t.texture) > 2)
    }

    /// Brings the held copies under their bound: those unused longest are made small, and only where
    /// that is not possible entries are cleared (module docs).
    fn trim_held(&mut self) {
        if self.kept.hold == 0 {
            return;
        }
        let bound = if self.wired().excess() > 0 { self.kept.hold / 4 } else { self.kept.hold };
        // Tables past their own bytes take the room of the others, which go first: what is left for
        // those now, and without the pressure.
        let over = self.kept.table_bytes.saturating_sub(MOST);
        let [most, unpressed] = [bound, self.kept.hold].map(|b| b.saturating_sub(over));
        let (mut cuts, mut passed) = (0, 0);
        while self.kept.other_bytes() > most && passed < PASSES {
            let Some(key) = self.kept.oldest() else { break };
            let used = self.used_at(key);
            if self.textures.get(&key).is_some_and(|t| !self.holds_only_memory(key, t)) {
                // The GPU has written it since: not a picture of its memory, and in use.
                self.uncover(key);
            } else if self.is_busy(key) {
                passed += 1;
                self.kept.move_to_back(key, false, used);
            } else if !self.host.texture_in_use(key) || cuts == CUTS {
                // The whole bound's quarter: with the bound itself cut under pressure, what is past
                // it is not a burst, and goes small over the next syncs instead of empty in this one.
                if cuts == CUTS && self.kept.other_bytes() <= self.kept.hold + self.kept.hold / 4 {
                    break;
                }
                if !self.give_up(key, true) {
                    passed += 1;
                    self.kept.move_to_back(key, false, used);
                }
            } else {
                let cut = self.small_levels(key).is_some_and(|levels| self.cut_from_copy(key, levels));
                let used = self.used_at(key);
                self.kept.move_to_back(key, true, used);
                if cut {
                    cuts += 1;
                    let copy = self.kept.copies.get_mut(&key).expect("held");
                    copy.cut = true;
                    let by = copy.by;
                    self.kept.cuts += 1;
                    self.kept.made_small += 1;
                    self.covered_history.record(by, key);
                }
            }
        }
        // Clearing those frees little while larger ones are in use: they have a bound of their own,
        // which for those of a page does not come down under pressure.
        passed = 0;
        while self.kept.last_bytes > most / 4 * 3 && passed < PASSES {
            let Some(key) = Kept::front(&mut self.kept.last, &self.kept.copies) else { break };
            let stays = self.kept.last_bytes <= unpressed / 4 * 3 && self.kept.copies[&key].bytes <= SMALL_HELD;
            if stays || self.is_busy(key) || !self.give_up(key, true) {
                passed += 1;
                let used = self.used_at(key);
                self.kept.move_to_back(key, true, used);
            }
        }
        // Pressure is none of the tables' business.
        passed = 0;
        while self.kept.table_bytes > MOST + self.kept.hold && passed < PASSES {
            let Some(key) = self.kept.oldest_table() else { break };
            if self.is_busy(key) || !self.give_up(key, true) {
                passed += 1;
                let used = self.used_at(key);
                self.kept.move_to_back(key, false, used);
            }
        }
    }

    /// Work names texture `key`, or the title does: if it was held and made small, it is in use, and
    /// the placement over it does not cover it again (as one cleared and named again, `bake.rs`).
    pub(super) fn cut_is_used(&mut self, key: usize) {
        if self.kept.copies.get(&key).is_some_and(|c| c.cut)
            && let Some(by) = self.uncover(key)
        {
            self.covered_history.exempt(by, key);
            self.kept.small_used += 1;
        }
    }

    /// [`Self::uncover`] for one the title uses: whole again if it was held and made small.
    pub(super) fn uncover_used(&mut self, key: usize) -> Option<usize> {
        let cut = self.kept.copies.get(&key).is_some_and(|c| c.cut);
        let by = self.uncover(key);
        if cut {
            self.kept.small_used += 1;
            self.restore_shrunk(key);
        }
        by
    }

    /// Gives up kept copy `key` unless work uses it, or an entry shows it and is not to be cleared
    /// (`clear`). Whether it is kept no more.
    fn give_up(&mut self, key: usize, clear: bool) -> bool {
        let Some(&KeptCopy { by, table, .. }) = self.kept.copies.get(&key) else { return true };
        let Some(t) = self.textures.get(&key).filter(|_| self.covered_history.may_cover(by, key)) else {
            // Gone, or in use beside the placement over it.
            self.uncover_used(key);
            return true;
        };
        let shown = self.host.texture_in_use(key);
        if shown && !clear
            || self.is_named(key)
            || self.heap_read_lately(key)
            || Rc::strong_count(&t.texture) > 2
            || !self.holds_only_memory(key, t)
        {
            return false;
        }
        if shown && !self.may_clear(key) {
            return false;
        }
        let Some(t) = self.textures.get(&key) else { return true };
        let info = t.info.clone();
        self.covered_history.record(by, key);
        if shown {
            OVERLAP_TRACE[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            OVERLAP_TRACE[3].fetch_add(info.size as u64, std::sync::atomic::Ordering::Relaxed);
            self.host.cover_texture(key);
            self.kept.tables_cleared += u64::from(table);
        } else {
            self.host.evict_texture(key);
        }
        self.texture_released(key);
        self.pending.insert(key, info);
        self.kept.let_go += 1;
        true
    }

    /// The probes go round the marks: of what they found changed (`dirty` without `marked`), kept
    /// copies, and those that are to be held once nothing keeps them from it, are read as the marks
    /// say, never into the texture that is shown.
    pub(super) fn leave_kept(&mut self, dirty: &mut FastSet<usize>, marked: &FastSet<usize>) {
        let covered = self.kept.hold > 0 && !self.covered.is_empty();
        if self.kept.is_empty() && !covered || !self.marks.on {
            return;
        }
        let kept = |k: &usize| self.kept.contains(*k) || covered && self.covered.contains_key(k);
        let found: Vec<usize> = dirty.iter().copied().filter(|k| kept(k) && !marked.contains(k)).collect();
        for key in found {
            if self.read_anew(key) {
                dirty.remove(&key);
            }
        }
    }
}

#[cfg(test)]
#[path = "kept_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "held_tests.rs"]
mod held_tests;
