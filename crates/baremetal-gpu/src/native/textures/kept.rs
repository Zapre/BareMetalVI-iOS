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
//! [`Title::covered`]: super::super::title::Title

use super::super::host::DescriptorBackend;
use super::*;

/// Kept copies one sync looks at, round robin.
const LOOKS: usize = 32;
/// Host bytes of the kept copies at most: past it a covered copy goes as without the switch. About
/// 9,000 were seen covered and in use at once, all sizes counted: 141 MiB if all were 16 KiB.
const MOST: u64 = 160 << 20;

/// The small covered copies that heap entries still show.
#[derive(Default)]
pub(in crate::native) struct Kept {
    /// The title bytes of a texture, at most, that is kept (0: none is).
    size: usize,
    /// The placement over each, and the host bytes of its copy.
    copies: FastMap<usize, (usize, u64)>,
    bytes: u64,
    /// Those this round has still to look at.
    round: Vec<usize>,
    /// Given up since [`Kept::take_let_go`] was last asked.
    let_go: u64,
}

impl Kept {
    pub(in crate::native) fn from_env() -> Self {
        let kib = baremetal_core::switches::COVERED_KEEP_KIB.var().ok().and_then(|v| v.trim().parse::<usize>().ok());
        Self::new(kib.unwrap_or(0).saturating_mul(1 << 10))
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

    /// Whether `key` is kept; the placement over it is `by` from now on.
    pub(super) fn covered_by(&mut self, key: usize, by: usize) -> bool {
        self.copies.get_mut(&key).map(|c| c.0 = by).is_some()
    }

    fn keep(&mut self, key: usize, by: usize, bytes: u64) {
        self.forget(key);
        self.copies.insert(key, (by, bytes));
        self.bytes += bytes;
    }

    /// `key` is gone or not covered any more. The placement that was over it.
    fn forget(&mut self, key: usize) -> Option<usize> {
        if self.copies.is_empty() {
            return None;
        }
        let (by, bytes) = self.copies.remove(&key)?;
        self.bytes -= bytes;
        Some(by)
    }

    fn looks(&mut self) -> Vec<usize> {
        if self.round.is_empty() {
            self.round = self.copies.keys().copied().collect();
        }
        self.round.split_off(self.round.len().saturating_sub(LOOKS))
    }
}

impl<B: PresentBackend + DescriptorBackend> Title<B> {
    /// Whether another placement covers placed copy `key`, to be given up or kept.
    pub(super) fn is_covered(&self, key: usize) -> bool {
        self.covered.contains_key(&key) || self.kept.contains(key)
    }

    /// `key` is gone or not covered any more. The placement that covered it.
    pub(super) fn uncover(&mut self, key: usize) -> Option<usize> {
        let kept = self.kept.forget(key);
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
        if self.kept.size == 0 || !self.covered_clear {
            return false;
        }
        let Some(t) = self.textures.get(&key).filter(|t| t.info.size <= self.kept.size) else { return false };
        let bytes = t.host_bytes;
        // One that work in flight holds is looked at again; one whose copy another texture shares
        // stays covered, as without the switch.
        if self.kept.bytes + bytes > MOST
            || Rc::strong_count(&t.texture) > 2
            || !self.holds_only_memory(key, t)
            || !self.host.texture_in_use(key)
        {
            return false;
        }
        self.covered.remove(&key);
        if self.covered_history.may_cover(by, key) {
            self.kept.keep(key, by, bytes);
        }
        true
    }

    /// Gives up the kept copies no entry shows any more, looking at [`LOOKS`] of them.
    pub(super) fn give_up_kept(&mut self) {
        for key in self.kept.looks() {
            let Some(&(by, _)) = self.kept.copies.get(&key) else { continue };
            let Some(t) = self.textures.get(&key).filter(|_| self.covered_history.may_cover(by, key)) else {
                self.kept.forget(key);
                continue;
            };
            if self.is_named(key)
                || self.heap_read_lately(key)
                || Rc::strong_count(&t.texture) > 2
                || !self.holds_only_memory(key, t)
                || self.host.texture_in_use(key)
            {
                continue;
            }
            let info = t.info.clone();
            self.covered_history.record(by, key);
            self.host.evict_texture(key);
            self.texture_released(key);
            self.pending.insert(key, info);
            self.kept.let_go += 1;
        }
    }

    /// The probes go round the marks: of what they found changed (`dirty` without `marked`), kept
    /// copies are read as the marks say, never into the texture that is shown.
    pub(super) fn leave_kept(&mut self, dirty: &mut FastSet<usize>, marked: &FastSet<usize>) {
        if self.kept.is_empty() || !self.marks.on {
            return;
        }
        let found: Vec<usize> = dirty.iter().copied().filter(|k| self.kept.contains(*k) && !marked.contains(k)).collect();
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
