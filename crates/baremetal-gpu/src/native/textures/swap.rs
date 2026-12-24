//! `BAREMETAL_TEXTURE_SWAP_WAIT=1`: a heap entry gets another host texture only when the work the GPU
//! still has to do cannot meet it.
//!
//! The GPU reads heap entries while it runs. `incoming.rs` fills a new host texture and then writes
//! the entries at once, so work committed before went on with a texture that was not resident for it:
//! one part of a picture showed a wall as it is and the rest showed it black. With the switch
//! ([`Title::show_in_turn`]):
//!
//! - A texture of the same picture with other levels (finer ones mapped, shrunk, whole again) waits
//!   for its turn. As soon as it is filled it is made resident for all work committed from then on
//!   ([`DescriptorBackend::reside_ahead`]) and the work mark of that moment is kept. Once the work
//!   before that mark has finished, whatever is running has it resident, and the entries are written:
//!   that takes about a picture and cannot starve, however busy the GPU is. Until then the old copy
//!   is shown, which is right and only less sharp. Where the backend has no room for it, it is asked
//!   again at each sync; where it never can, the turn comes when no work is running at all. [`LIMIT`]
//!   ends every wait without a mark, and [`MARKED`] times as long one with it.
//! - One that is whole again because the submission being made names it is shown at once if nothing in
//!   flight read its small copy: that is known ([`Title::restore_for_work`]).
//! - A copy whose own levels are not what memory holds any more never waits, since it would show the
//!   last texture's picture to work that wants the next one, and work may read a small table only
//!   once. The new contents go into the host texture that is shown, as on the console
//!   ([`Title::goes_in_place`]): the title has finished with the last texture, or it would not have
//!   written over it, and work in flight that named the next one before the host had read it finds it.
//!   No entry changes, so nothing is missing for any work; finer levels than the copy has wait for
//!   their turn. Where the copy cannot take the contents (there are fewer levels now, or some are all
//!   zeros) the entries are written at once, with the new texture resident first. Levels written into
//!   the copy that is shown put one that waits behind it: it keeps its turn and is filled again when
//!   that comes.
//! - A texture given all its levels for a GPU copy into it is shown at once: the copy is encoded next.
//! - An entry is emptied (a covered copy given up) only when the work committed before that was first
//!   wanted has finished ([`Title::may_clear`]).
//!
//! What is shown at once under work in flight is counted, and the log says how much of it that work
//! had named ([`Tally`]).
//!
//! Work that was held back is committed after the mark, so it has the new texture resident like any
//! other. Textures that wait are held twice; past [`MOST`] bytes of them nothing more is read for one
//! that would wait.
//!
//! [`DescriptorBackend::reside_ahead`]: crate::native::host::DescriptorBackend::reside_ahead

use super::*;
use std::time::{Duration, Instant};

/// The longest wait for a turn that has no mark: nobody knows when it comes. One that has a mark ends
/// by itself when that work is done, which three pictures in flight at three a second take this long
/// for, so it goes on [`MARKED`] times as long; every [`LIMIT`] the backend is asked to keep the texture
/// resident, which it does for twice that and a commit of a heap's own set (`baremetal_metal`'s
/// `ahead.rs`).
const LIMIT: Duration = Duration::from_secs(1);
const MARKED: u32 = 4;
/// Host bytes of the textures that wait, at most (or a single larger one). They are held twice: the sum
/// at `viewed_pages.rs`'s `WIRED_MOST` counts them.
const MOST: u64 = 32 << 20;
/// Levels of at most this many texels a side say whether two copies are of one texture.
const COARSE: usize = 32;
/// Of an array of more slices than this nothing is compared: it counts as another texture.
const COARSE_SLICES: u32 = 16;

/// What stands in the books once a waiting texture is shown.
enum After {
    /// What the read that filled it found.
    Read(Box<Ready>),
    /// It was filled out of the old copy ([`Title::cut_from_copy`]): the levels it has, and what the
    /// old one was read from.
    Cut(u32, Option<Hash>),
}

/// When a filled texture may be shown.
#[derive(Clone, Copy)]
struct Turn {
    /// The mark after which all work has it resident; `None` as long as nothing made it so, and the
    /// backend is asked again at each sync.
    mark: Option<u64>,
    /// Since when it, or one of the same levels it took the place of, has waited.
    since: Instant,
    /// When the backend was last asked for it.
    asked: Instant,
}

/// A filled host texture whose turn has not come.
struct Waiting<T> {
    tex: Rc<T>,
    desc: TextureDesc,
    why: Why,
    dropped: usize,
    /// The copy it takes the place of ([`Tracked::serial`]).
    serial: u64,
    /// Uploads that copy had had. After a later one this texture is behind it: it is filled again
    /// when its turn comes, and shown then.
    uploads: u64,
    turn: Turn,
    after: After,
    bytes: u64,
    /// Host bytes less than the copy that is shown has.
    frees: u64,
    /// Its memory was written or mapped anew since it was read.
    stale: bool,
}

/// Since the last line.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(in crate::native) struct Tally {
    /// Shown as soon as filled, no work being in flight.
    pub at_once: u64,
    /// Shown when their turn came.
    pub waited: u64,
    /// Shown before it: when the wait was too long ([`Swap::is_long`]), or past [`MOST`] bytes.
    pub at_limit: u64,
    pub longest_ms: u64,
    pub twice_most: u64,
    /// Shown at once under work in flight because the old copy was of another texture, and those of
    /// them that work in flight had named.
    pub other: u64,
    pub other_named: u64,
    /// New contents and finer levels written into the texture shown.
    pub in_place: u64,
    /// Whole again at once under work in flight, none of which read the small copy.
    pub unread: u64,
    /// Given all their levels at once under work in flight, for the GPU copy that comes next.
    pub for_copy: u64,
    /// Entries not emptied yet.
    pub clears_held: u64,
    /// Textures made resident ahead, those shown though the backend had no room for them, and the
    /// time it took.
    pub resident: u64,
    pub not_resident: u64,
    pub resident_us: u64,
}

pub(in crate::native) struct Swap<T> {
    pub(in crate::native) on: bool,
    pub(super) limit: Duration,
    pub(super) most: u64,
    waiting: FastMap<usize, Waiting<T>>,
    /// Host bytes of `waiting`.
    bytes: u64,
    /// What the textures shown will have less once those that are smaller are shown.
    frees: u64,
    /// Keys whose entries are to be emptied, and the work mark when that was first wanted.
    clears: FastMap<usize, u64>,
    /// Shown since the last sync without the backend being asked.
    fresh: Vec<std::rc::Weak<T>>,
    /// Copies a wish's contents go into at this sync, and whether the scanner or a probe found them.
    in_place: Vec<(usize, bool)>,
    pub(super) tally: Tally,
    said: Option<Instant>,
}

impl<T> Swap<T> {
    pub(super) fn new(on: bool) -> Self {
        Self {
            on,
            limit: LIMIT,
            most: MOST,
            waiting: FastMap::default(),
            bytes: 0,
            frees: 0,
            clears: FastMap::default(),
            fresh: Vec::new(),
            in_place: Vec::new(),
            tally: Tally::default(),
            said: None,
        }
    }

    pub(super) fn contains(&self, key: usize) -> bool {
        self.waiting.contains_key(&key)
    }

    /// Whether the texture that waits for `key` holds what was last heard of its memory.
    pub(in crate::native::textures) fn is_current(&self, key: usize) -> bool {
        self.waiting.get(&key).is_some_and(|w| !w.stale)
    }

    /// The memory of texture `key` past what its copy shows was written or mapped anew.
    pub(in crate::native) fn heard(&mut self, key: usize) {
        if let Some(w) = self.waiting.get_mut(&key) {
            w.stale = true;
        }
    }

    /// Texture `key` is gone, or has another copy.
    pub(super) fn forget(&mut self, key: usize) {
        self.take(key);
        self.no_clear(key);
    }

    /// Texture `key` keeps its entries after all.
    pub(in crate::native) fn no_clear(&mut self, key: usize) {
        if !self.clears.is_empty() {
            self.clears.remove(&key);
        }
    }

    fn take(&mut self, key: usize) -> Option<Waiting<T>> {
        if self.waiting.is_empty() {
            return None;
        }
        let w = self.waiting.remove(&key)?;
        self.bytes -= w.bytes;
        self.frees -= w.frees;
        Some(w)
    }

    /// Whether `turn` has lasted as long as it may.
    fn is_long(&self, turn: Turn) -> bool {
        turn.since.elapsed() >= if turn.mark.is_some() { self.limit * MARKED } else { self.limit }
    }

    fn add(&mut self, key: usize, w: Waiting<T>) {
        self.take(key);
        self.bytes += w.bytes;
        self.frees += w.frees;
        self.tally.twice_most = self.tally.twice_most.max(self.bytes);
        self.waiting.insert(key, w);
    }

    /// Host bytes the textures that wait free when they are shown: the budget counts them as freed.
    pub(in crate::native) fn frees(&self) -> u64 {
        self.frees
    }

    /// `tex` is shown by entries from now on, whether work in flight has it resident or not.
    pub(in crate::native) fn shown_now(&mut self, tex: &Rc<T>) {
        if self.on {
            self.fresh.push(Rc::downgrade(tex));
        }
    }

    #[cfg(test)]
    pub(in crate::native) fn held(&self) -> (usize, u64) {
        assert_eq!(self.bytes, self.waiting.values().map(|w| w.bytes).sum::<u64>());
        (self.waiting.len(), self.bytes)
    }

    fn say(&mut self) {
        if self.said.is_some_and(|t| t.elapsed().as_secs() < 10) {
            return;
        }
        self.said = Some(Instant::now());
        let t = std::mem::take(&mut self.tally);
        if t == Tally::default() && self.waiting.is_empty() {
            return;
        }
        tracing::info!(
            at_once = t.at_once,
            after_waiting = t.waited,
            at_the_limit = t.at_limit,
            longest_ms = t.longest_ms,
            held_twice_kib = t.twice_most >> 10,
            waiting = self.waiting.len(),
            other_picture = t.other,
            other_picture_named = t.other_named,
            levels_in_place = t.in_place,
            whole_unread = t.unread,
            whole_for_a_copy = t.for_copy,
            clears_held = t.clears_held,
            resident = t.resident,
            shown_not_resident = t.not_resident,
            resident_us = t.resident_us,
            "entries given another texture under work in flight, since the last line"
        );
    }
}

impl<B: PresentBackend + DescriptorBackend> Title<B> {
    /// Whether committed work may still be running, as far as the backend can tell.
    pub(in crate::native::textures) fn work_runs(&self) -> bool {
        self.host.backend.work_mark().is_some_and(|mark| !self.host.backend.work_done(mark))
    }

    /// Makes `textures` resident for all work committed from here on: whether each is. `waits`: entries
    /// show them only once it is.
    fn reside(&mut self, textures: &[Rc<B::Texture>], waits: bool) -> Vec<bool> {
        if textures.is_empty() {
            return Vec::new();
        }
        let started = Instant::now();
        let has = self.host.backend.reside_ahead(textures, waits);
        let had = has.iter().filter(|&&has| has).count();
        let tally = &mut self.incoming.swap.tally;
        tally.resident_us += started.elapsed().as_micros() as u64;
        tally.resident += had as u64;
        tally.not_resident += if waits { 0 } else { (has.len() - had) as u64 };
        has
    }

    /// The host textures made for the wishes that read `reads` are filled, and resident from here on.
    /// Those shown now come back as the reads of the copies there are now. The turn of others has not
    /// come, and a later sync shows them ([`Self::show_turns`]); and some title textures went meanwhile.
    pub(super) fn show_in_turn(&mut self, mut reads: Vec<Ready>) -> Vec<Ready> {
        let made = |t: &Self, r: &Ready| Some(t.incoming.wishes.get(&r.key)?.made.as_ref()?.0.clone());
        reads.retain(|r| made(self, r).is_some());
        let (wait, now): (Vec<_>, Vec<_>) = reads.into_iter().partition(|r| self.may_wait(r));
        let textures = |t: &Self, reads: &[Ready]| reads.iter().filter_map(|r| made(t, r)).collect::<Vec<_>>();
        let has = self.reside(&textures(self, &wait), true);
        self.reside(&textures(self, &now), false);
        // After the backend's answer: work begun meanwhile is waited for as well.
        let (mark, since) = (self.host.backend.work_mark(), Instant::now());
        let marks = has.into_iter().map(|has| mark.filter(|_| has)).chain(std::iter::repeat(None));
        let mut shown = Vec::new();
        for (mut r, mark) in wait.into_iter().chain(now).zip(marks) {
            if let Some(turn) = self.must_wait(&r, Turn { mark, since, asked: since }) {
                self.let_wait(r, turn);
            } else if let Some(serial) = self.show_wished(r.key) {
                r.serial = serial;
                shown.push(r);
            }
        }
        shown
    }

    /// What entries have come to show without a turn is resident from the next work on, and so are
    /// the textures that wait and are not yet: those made small out of the old copy, and those there
    /// was no room for. The others that wait stay so.
    pub(in crate::native) fn reside_fresh(&mut self) {
        let swap = &mut self.incoming.swap;
        let fresh: Vec<_> = std::mem::take(&mut swap.fresh).iter().filter_map(std::rc::Weak::upgrade).collect();
        let ask = |t: &Turn| t.mark.is_none() || t.asked.elapsed() >= LIMIT;
        let (keys, textures): (Vec<usize>, Vec<_>) = swap.waiting.iter().filter(|(_, w)| ask(&w.turn)).map(|(&k, w)| (k, w.tex.clone())).unzip();
        let has = self.reside(&textures, true);
        let (mark, asked) = (self.host.backend.work_mark(), Instant::now());
        for (key, _) in keys.iter().zip(has).filter(|(_, has)| *has) {
            let turn = &mut self.incoming.swap.waiting.get_mut(key).expect("listed above").turn;
            (turn.mark, turn.asked) = (turn.mark.or(mark), asked);
        }
        self.reside(&fresh, false);
    }

    /// Every entry of a texture is about to show `tex`, its copy with all its levels, for a GPU copy
    /// that is encoded next. It cannot wait: that copy names the new texture, and work after it reads
    /// what it wrote there. Work in flight may meet it, unlike the new work.
    #[cfg(any(test, target_vendor = "apple"))]
    pub(in crate::native) fn shown_for_copy(&mut self, tex: &Rc<B::Texture>) {
        self.incoming.swap.shown_now(tex);
        self.incoming.swap.tally.for_copy += u64::from(self.incoming.swap.on && self.work_runs());
        self.reside_fresh();
    }

    /// [`Title::restore_shrunk`] for the submission being made, which names shrunk texture `key`; `last`
    /// is the sync at which work last read it through an index the host saw, before this submission.
    /// Its work is to have it whole (`shrink.rs`), and that takes nothing from the work in flight if none
    /// of it read the small copy: the budget shrinks only what nothing has read for longer than work is
    /// in flight. A covered copy that is held waits: it is held for work the host does not see (`kept.rs`).
    pub(in crate::native) fn restore_for_work(&mut self, key: usize, last: Option<u64>) {
        #[cfg(any(test, target_vendor = "apple"))]
        self.read_before(key, last);
        if !self.shrunk.contains(&key) {
            return;
        }
        let new = !self.incoming.is_coming(key) && !self.kept.contains(key);
        self.restore_shrunk(key);
        let unread = new
            && self.incoming.swap.on
            // Whether the names of work in flight are kept at all.
            && self.gpu_epoch > 0
            && last.is_none_or(|last| self.sync_serial.saturating_sub(last) >= marks::PAUSE)
            && self.textures.get(&key).is_some_and(|t| t.last_named_epoch <= self.retired_epoch);
        if unread && let Some(w) = self.incoming.wishes.get_mut(&key) {
            w.unread = true;
        }
    }

    /// Whether wish `w` was made for the submission being made, and nothing in flight read the copy it
    /// takes the place of. The submissions after it do. One it reads and no other will (`once.rs`)
    /// does not wait either.
    fn is_unread(&self, key: usize, w: &Wish<B::Texture>) -> bool {
        w.unread && self.sync_serial <= w.asked + 1 || self.once.reads(key, self.sync_serial)
    }

    /// The keys with a wish whose memory this sync reads: while textures wait, only as many more as
    /// [`MOST`] has room for, the ones that free memory first and then the oldest. New contents never
    /// wait here, nor does what is shown at once or fills a texture there is already.
    pub(super) fn wishes_to_read(&self) -> Vec<usize> {
        let unmade = self.incoming.wishes.iter().filter(|(_, w)| w.made.is_none());
        if !self.incoming.swap.on || !self.work_runs() {
            return unmade.map(|(&k, _)| k).collect();
        }
        let waits = |k: &usize, w: &Wish<_>| self.incoming.swap.waiting.get(k).is_some_and(|x| x.dropped == w.dropped);
        let mut keys: Vec<_> = unmade
            .map(|(&k, w)| (w.why != Why::Changed && !w.rewritten && !self.is_unread(k, w) && !waits(&k, w), w.why != Why::Shrunk, w.asked, k))
            .collect();
        keys.sort_unstable();
        let mut held = self.incoming.swap.bytes;
        keys.retain(|&(may_wait, _, _, key)| {
            if !may_wait {
                return true;
            }
            let dropped = self.incoming.wishes[&key].dropped;
            let bytes = self.textures[&key].info.host_desc_without(dropped).map_or(0, |d| host_texture_bytes(&d));
            let fits = held == 0 || held + bytes <= self.incoming.swap.most;
            held += if fits { bytes } else { 0 };
            fits
        });
        keys.into_iter().map(|k| k.3).collect()
    }

    /// The texture made for the wish that read `r` waits for `turn`.
    fn let_wait(&mut self, r: Ready, turn: Turn) {
        let key = r.key;
        let Some(w) = self.incoming.wishes.remove(&key) else { return };
        let (Some((tex, desc)), Some(t)) = (w.made, self.textures.get(&key)) else { return };
        let bytes = self.bytes_of(&tex, &desc);
        let (uploads, frees) = (t.uploads, t.host_bytes.saturating_sub(bytes));
        let (why, dropped, serial, after) = (w.why, w.dropped, w.serial, After::Read(Box::new(r)));
        self.incoming.swap.add(key, Waiting { tex, desc, why, dropped, serial, uploads, turn, after, bytes, frees, stale: false });
    }

    fn bytes_of(&self, tex: &B::Texture, desc: &TextureDesc) -> u64 {
        match self.host.backend.texture_bytes(tex) {
            0 => host_texture_bytes(desc),
            b => b,
        }
    }

    /// Whether work in flight may read the copy that the texture made for the wish that read `r` takes
    /// the place of, and that copy is good enough for the work that comes.
    fn may_wait(&self, r: &Ready) -> bool {
        let (Some(w), Some(t)) = (self.incoming.wishes.get(&r.key), self.textures.get(&r.key)) else { return false };
        r.same_levels && t.uploads > 0 && !t.blank && !self.is_unread(r.key, w) && self.work_runs()
    }

    /// The turn the texture made for the wish that read `r` has to wait for, if any.
    fn must_wait(&mut self, r: &Ready, turn: Turn) -> Option<Turn> {
        let w = self.incoming.wishes.get(&r.key)?;
        let t = self.textures.get(&r.key).filter(|t| t.serial == w.serial && !t.kept_from_memory())?;
        // One filled before goes on with the turn it had.
        let turn = Turn { mark: w.named.or(turn.mark), since: w.since.unwrap_or(turn.since), ..turn };
        let bytes = w.made.as_ref().map_or(0, |(tex, desc)| self.bytes_of(tex, desc));
        let (waits, runs, unread) = (self.may_wait(r), self.work_runs(), self.is_unread(r.key, w) && r.same_levels);
        let named = t.last_named_epoch > self.retired_epoch;
        let swap = &mut self.incoming.swap;
        if !waits {
            swap.tally.at_once += u64::from(!runs);
            swap.tally.unread += u64::from(runs && unread);
            swap.tally.other += u64::from(runs && !unread);
            swap.tally.other_named += u64::from(runs && !unread && named);
            return None;
        }
        if turn.mark.is_some_and(|mark| self.host.backend.work_done(mark)) {
            swap.tally.note_wait(turn.since);
            return None;
        }
        if swap.is_long(turn) || swap.bytes != 0 && swap.bytes + bytes > swap.most {
            swap.tally.at_limit += 1;
            // The backend had no room for it a moment ago.
            swap.tally.not_resident += u64::from(turn.mark.is_none());
            return None;
        }
        Some(turn)
    }

    /// Whether what the read `r` found from `dropped` down, where its copy begins or finer, goes into that
    /// copy: every level holds texels (one of zeros is not among those read, and would keep the texels
    /// it has).
    pub(super) fn goes_in_place(&self, r: &Ready, dropped: usize) -> bool {
        self.incoming.swap.on
            && !r.blank
            // What it shows is not what its memory holds.
            && !self.kept.contains(r.key)
            && self.textures.get(&r.key).is_some_and(|t| t.uploads > 0 && !t.blank && all_levels(t, r, dropped) && !(r.unreadable && lost(t, r.filled)))
    }

    /// Whether the coarse levels of the read `r` (from `dropped` down) are those its copy shows: it is
    /// the same texture then, whatever was written to finer ones. `None` where there is none to
    /// compare. The finest level read counts only for a `small` copy, all of whose levels the shown one
    /// has.
    pub(super) fn same_texture(&self, r: &Ready, dropped: usize, small: bool) -> Option<bool> {
        if !self.incoming.swap.on || !self.work_runs() {
            return None;
        }
        let (Some(t), Some((levels, mips, Ok(())))) = (self.textures.get(&r.key), &r.levels) else { return None };
        let layout = &t.info.layout;
        if t.uploads == 0 || t.blank || t.info.dimension == Dimension::Tex3d || layout.slices > COARSE_SLICES {
            return None;
        }
        let all = layout.mips.len();
        let side = |m: usize| (t.info.width.max(t.info.height) as usize >> m).max(1);
        let coarse = (dropped + 1..all).find(|&m| m >= t.dropped && side(m) <= COARSE);
        let coarse = coarse.or((small && side(dropped) <= COARSE).then_some(dropped))?;
        let there = (coarse..all).all(|m| m < 32 && mips & (1 << m) != 0);
        Some(there && levels.iter().filter(|l| l.mip + dropped >= coarse).all(|l| {
            let mut had = vec![0u8; l.texels.len()];
            self.host.backend.read_texture(&t.texture, l.mip + dropped - t.dropped, l.slice, &mut had, l.row, l.slice_pitch);
            l.rows.is_none() && had == l.texels
        }))
    }

    /// The read `r` (from `dropped` down) found finer levels than its copy has, and other contents, or
    /// some of the levels it has written: these go into it, and only the finer ones wait.
    pub(super) fn write_levels_it_has(&self, r: &Ready, dropped: usize) {
        let (Some(t), Some((levels, ..))) = (self.textures.get(&r.key), &r.levels) else { return };
        if self.kept.contains(r.key) {
            return;
        }
        let finer = t.dropped - dropped;
        let has = levels.iter().filter(|l| l.mip >= finer && l.rows.is_none());
        let has: Vec<Level> = has
            .map(|l| Level { rows: None, mip: l.mip - finer, slice: l.slice, texels: l.texels.clone(), row: l.row, slice_pitch: l.slice_pitch })
            .collect();
        upload_levels(&self.host.backend, &t.texture, &has);
    }

    /// What a read found for texture `key` goes into the copy it has. One that waits is behind that
    /// copy then ([`Waiting::uploads`]).
    pub(super) fn written_in_place(&mut self, key: usize) {
        self.incoming.swap.tally.in_place += 1;
        self.marks.shown(key, self.sync_serial);
        let found = self.marks.take_found(key);
        self.incoming.swap.in_place.push((key, found));
    }

    /// Those uploads are made. They count as a new copy's first: the title is not known to write the
    /// texture all the time, so its next contents are read for a wish too, which keeps zeros out for a
    /// while ([`Title::read_anew`]), and it is probed only if nobody hears of what is written there.
    pub(in crate::native) fn count_in_place(&mut self) {
        for (key, found) in std::mem::take(&mut self.incoming.swap.in_place) {
            let Some(t) = self.textures.get_mut(&key) else { continue };
            t.first_uploads = t.uploads;
            if !found {
                t.hot_until = 0;
                self.hot_keys.retain(|&k| k != key);
            }
        }
    }

    /// The texture that waited for `key`, for a read that found every level of one without the top
    /// `dropped`: nothing shows it, so it can be filled again and keeps its turn. Any other one is
    /// let go; the new one waits no longer than that one would have, unless it is finer: it has a turn
    /// of its own then, and there are only so many levels.
    pub(super) fn waited_for(&mut self, key: usize, dropped: usize, r: &Ready) -> (Option<Rc<B::Texture>>, Option<u64>, Option<Instant>) {
        let Some(w) = self.incoming.swap.take(key) else { return (None, None, None) };
        let Some(t) = self.textures.get(&key).filter(|t| t.serial == w.serial) else { return (None, None, None) };
        if w.dropped == dropped && all_levels(t, r, dropped) {
            return (Some(w.tex), w.turn.mark, Some(w.turn.since));
        }
        // Neither small nor uncut now, unless the new one is for that too.
        let why = self.incoming.wishes.get(&key).map(|w| w.why);
        if why != Some(w.why) {
            self.over(key, w.why);
        }
        (None, None, (dropped >= w.dropped).then_some(w.turn.since))
    }

    /// Nothing came of the read for texture `key`. One that waited to be filled again waits no longer:
    /// the copy that is shown is newer.
    pub(super) fn drop_behind(&mut self, key: usize) {
        if let (Some(w), Some(t)) = (self.incoming.swap.waiting.get(&key), self.textures.get(&key))
            && t.uploads != w.uploads
        {
            self.drop_waiting(key);
        }
    }

    /// The memory of texture `key` holds again what its copy shows: other contents that waited to take
    /// its place are not there any more.
    pub(super) fn drop_changed(&mut self, key: usize) {
        if self.incoming.swap.waiting.get(&key).is_some_and(|w| w.why == Why::Changed) {
            self.drop_waiting(key);
        }
    }

    /// The texture that waits for `key` comes to nothing: it keeps the copy it has.
    pub(in crate::native::textures) fn drop_waiting(&mut self, key: usize) {
        let Some(w) = self.incoming.swap.take(key) else { return };
        if let Some(t) = self.textures.get(&key) {
            self.kept.resize(key, t.host_bytes);
        }
        self.over(key, w.why);
    }

    /// What was made for `why` is not shown for texture `key`.
    fn over(&mut self, key: usize, why: Why) {
        match why {
            Why::Shrunk if self.incoming.is_wished_small(key) => {}
            Why::Shrunk => {
                self.shrunk.remove(&key);
                self.trim_if_coarser(key);
            }
            Why::Uncut => self.patience.cut_again(key),
            // Asked for again by the next sync.
            _ if self.trimmed.contains(&key) => self.marks.finer.push(key),
            _ => {}
        }
    }

    /// Whether the texture that waits for `key` would shrink it.
    pub(super) fn waits_small(&self, key: usize) -> bool {
        self.incoming.swap.waiting.get(&key).is_some_and(|w| w.why == Why::Shrunk)
    }

    /// Whether the texture that waits for `key` gives it back what the last resort cut.
    pub(super) fn waits_uncut(&self, key: usize) -> bool {
        self.incoming.swap.waiting.get(&key).is_some_and(|w| w.why == Why::Uncut)
    }

    /// Texture `key` was made again as `tex` (of `desc`, without its top `dropped` levels) out of the
    /// copy it has: whether that waits for its turn. There is always room for one: it is a hundredth of
    /// the held copy it is made of, and `kept.rs` bounds those.
    pub(super) fn cut_waits(&mut self, key: usize, tex: &Rc<B::Texture>, dropped: usize, desc: &TextureDesc, mips: u32) -> bool {
        if !self.incoming.swap.on || !self.work_runs() {
            return false;
        }
        let bytes = self.bytes_of(tex, desc);
        let Some(t) = self.textures.get(&key) else { return false };
        let turn = Turn { mark: None, since: Instant::now(), asked: Instant::now() };
        let (serial, uploads, after) = (t.serial, t.uploads, After::Cut(mips, t.last));
        let frees = t.host_bytes.saturating_sub(bytes);
        self.incoming.swap.add(key, Waiting { tex: tex.clone(), desc: *desc, why: Why::Shrunk, dropped, serial, uploads, turn, after, bytes, frees, stale: false });
        // The bounds of `kept.rs` count what it is about to be.
        self.kept.resize(key, bytes);
        true
    }

    /// Shows the textures whose turn has come. At every sync, before it reads anything.
    pub(super) fn show_turns(&mut self) {
        if !self.incoming.swap.on {
            return;
        }
        if !self.incoming.swap.waiting.is_empty() {
            self.show_due();
        }
        self.reside_fresh();
        self.incoming.swap.say();
    }

    fn show_due(&mut self) {
        let backend = &self.host.backend;
        let idle = !self.work_runs();
        let (mut due, mut over, mut refill) = (Vec::new(), Vec::new(), Vec::new());
        for (&key, w) in &self.incoming.swap.waiting {
            let t = self.textures.get(&key).filter(|t| t.serial == w.serial && !t.kept_from_memory());
            let behind = t.is_some_and(|t| t.uploads != w.uploads);
            if t.is_none() || behind && matches!(w.after, After::Cut(..)) {
                over.push(key);
                continue;
            }
            // Its memory is read again at this sync: what that finds is shown instead.
            let why = self.incoming.wishes.get(&key).map(|w| w.why);
            let wished = why.is_some();
            // Not even at the limit the last contents, when the next are read now.
            let limit = self.incoming.swap.is_long(w.turn) && why != Some(Why::Changed);
            let turn = idle || w.turn.mark.is_some_and(|mark| backend.work_done(mark));
            if behind && (turn || limit) && !wished {
                refill.push((key, w.why, w.dropped));
            } else if !behind && (limit || turn && !wished) {
                due.push((key, turn));
            }
        }
        for key in over {
            self.drop_waiting(key);
        }
        for (key, why, dropped) in refill {
            self.wish(key, why, dropped);
        }
        let mut ready = Vec::new();
        for (key, turn) in due {
            let Some(w) = self.incoming.swap.take(key) else { continue };
            // A wish for the copy that goes now: what it was made for is read for the next one.
            let again = self.incoming.wishes.remove(&key).is_some() || w.stale;
            if turn {
                self.incoming.swap.tally.note_wait(w.turn.since);
            } else {
                self.incoming.swap.tally.at_limit += 1;
                if w.turn.mark.is_none() {
                    self.reside(std::slice::from_ref(&w.tex), false);
                }
            }
            let wish = Wish { made: Some((w.tex, w.desc)), ..Wish::new(w.why, w.dropped, w.serial, self.sync_serial) };
            self.incoming.wishes.insert(key, wish);
            let Some(serial) = self.show_wished(key) else { continue };
            match w.after {
                After::Read(r) => ready.push(Ready { serial, ..*r }),
                After::Cut(mips, last) => self.note_cut(key, mips, last),
            }
            if again && !self.keeps_picture(key) {
                watch(|w| w.dirty.insert(key));
            }
        }
        if !ready.is_empty() {
            self.sync_apply(Prepared { ready, took: Duration::ZERO });
        }
    }

    /// Whether the entries of texture `key`, which nothing seems to use, may be emptied: the work
    /// committed when that was first wanted has finished, and so has all that named the texture.
    /// Work that reads it through an index the host does not see, and never stops, would read nothing
    /// from then on whenever the entry goes: no wait helps that (`kept.rs`).
    pub(in crate::native) fn may_clear(&mut self, key: usize) -> bool {
        self.wants_clear(key);
        let named = self.textures.get(&key).is_some_and(|t| t.last_named_epoch > self.retired_epoch) && self.work_runs();
        let swap = &mut self.incoming.swap;
        let held = swap.clears.get(&key).is_some_and(|&mark| named || !self.host.backend.work_done(mark));
        swap.tally.clears_held += u64::from(held);
        !held
    }

    /// The entries of texture `key` are to be emptied some time.
    pub(in crate::native) fn wants_clear(&mut self, key: usize) {
        if self.incoming.swap.on
            && let Some(mark) = self.host.backend.work_mark()
        {
            self.incoming.swap.clears.entry(key).or_insert(mark);
        }
    }
}

/// Whether the read `r` found texels in every level of `t` from `dropped` down.
fn all_levels<B: ResourceBackend>(t: &Tracked<B>, r: &Ready, dropped: usize) -> bool {
    let there = |mips: u32| (dropped..t.info.layout.mips.len()).all(|m| m < 32 && mips & (1 << m) != 0);
    matches!(&r.levels, Some((_, mips, Ok(()))) if there(*mips))
}

impl Tally {
    fn note_wait(&mut self, since: Instant) {
        self.waited += 1;
        self.longest_ms = self.longest_ms.max(since.elapsed().as_millis() as u64);
    }
}

#[cfg(test)]
#[path = "swap_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "swap_order_tests.rs"]
mod order_tests;
