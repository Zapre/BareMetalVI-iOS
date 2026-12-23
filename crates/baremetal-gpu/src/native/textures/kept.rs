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
//! [`Title::covered`]: super::super::title::Title

use super::super::host::DescriptorBackend;
use super::*;

/// Kept copies one sync looks at, round robin, and those looked at to make room for one more.
const LOOKS: usize = 32;
/// Host bytes of the kept copies at most. About 9,000 were seen covered and in use at once, all sizes
/// counted: 141 MiB if all were 16 KiB.
const MOST: u64 = 160 << 20;

/// A small covered copy that is kept.
struct KeptCopy {
    /// The placement over it.
    by: usize,
    /// Host bytes.
    bytes: u64,
    /// The number of its entry in [`Kept::order`].
    number: u64,
}

/// The title bytes of a texture, at most, that is kept: `kib` KiB, and none without the `marks`
/// (module docs).
fn most_kept(kib: Option<&str>, marks: bool) -> usize {
    let kib = kib.and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0);
    if marks { kib.saturating_mul(1 << 10) } else { 0 }
}

/// The small covered copies that heap entries still show.
#[derive(Default)]
pub(in crate::native) struct Kept {
    /// The title bytes of a texture, at most, that is kept (0: none is).
    size: usize,
    copies: FastMap<usize, KeptCopy>,
    /// The copies as they were kept, the one kept longest first. Those let go of since are among them.
    order: std::collections::VecDeque<(usize, u64)>,
    /// How often one was kept.
    number: u64,
    bytes: u64,
    /// Those this round has still to look at.
    round: Vec<usize>,
    /// Given up since [`Kept::take_let_go`] was last asked.
    let_go: u64,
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
        Self::new(size)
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
        self.copies.get_mut(&key).map(|c| c.by = by).is_some()
    }

    fn keep(&mut self, key: usize, by: usize, bytes: u64) {
        self.forget(key);
        self.number += 1;
        self.copies.insert(key, KeptCopy { by, bytes, number: self.number });
        self.bytes += bytes;
        self.order.push_back((key, self.number));
        if self.order.len() > 2 * self.copies.len() + LOOKS {
            let copies = &self.copies;
            self.order.retain(|(key, number)| copies.get(key).is_some_and(|c| c.number == *number));
        }
    }

    /// `key` is gone or not covered any more. The placement that was over it.
    fn forget(&mut self, key: usize) -> Option<usize> {
        if self.copies.is_empty() {
            return None;
        }
        let copy = self.copies.remove(&key)?;
        self.bytes -= copy.bytes;
        Some(copy.by)
    }

    /// The copy kept longest.
    fn oldest(&mut self) -> Option<usize> {
        while let Some(&(key, number)) = self.order.front() {
            if self.copies.get(&key).is_some_and(|c| c.number == number) {
                return Some(key);
            }
            self.order.pop_front();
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
        if Rc::strong_count(&t.texture) > 2 || !self.holds_only_memory(key, t) || !self.host.texture_in_use(key) {
            return false;
        }
        if self.covered_history.may_cover(by, key) {
            if !self.make_room(bytes) {
                return false;
            }
            self.kept.keep(key, by, bytes);
        }
        self.covered.remove(&key);
        true
    }

    /// Whether `bytes` more fit under [`MOST`]: the copies kept longest go for that, their entries
    /// cleared as without the switch. One that work uses counts as kept just now instead.
    fn make_room(&mut self, bytes: u64) -> bool {
        for _ in 0..LOOKS {
            if self.kept.bytes + bytes <= MOST {
                break;
            }
            let Some(key) = self.kept.oldest() else { break };
            if !self.give_up(key, true) {
                let KeptCopy { by, bytes: held, .. } = self.kept.copies[&key];
                self.kept.keep(key, by, held);
            }
        }
        self.kept.bytes + bytes <= MOST
    }

    /// Gives up the kept copies no entry shows any more, looking at [`LOOKS`] of them.
    pub(super) fn give_up_kept(&mut self) {
        for key in self.kept.looks() {
            self.give_up(key, false);
        }
    }

    /// Gives up kept copy `key` unless work uses it, or an entry shows it and is not to be cleared
    /// (`clear`). Whether it is kept no more.
    fn give_up(&mut self, key: usize, clear: bool) -> bool {
        let Some(&KeptCopy { by, .. }) = self.kept.copies.get(&key) else { return true };
        let Some(t) = self.textures.get(&key).filter(|_| self.covered_history.may_cover(by, key)) else {
            self.kept.forget(key);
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
        let info = t.info.clone();
        self.covered_history.record(by, key);
        if shown {
            OVERLAP_TRACE[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            OVERLAP_TRACE[3].fetch_add(info.size as u64, std::sync::atomic::Ordering::Relaxed);
            self.host.cover_texture(key);
        } else {
            self.host.evict_texture(key);
        }
        self.texture_released(key);
        self.pending.insert(key, info);
        self.kept.let_go += 1;
        true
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
