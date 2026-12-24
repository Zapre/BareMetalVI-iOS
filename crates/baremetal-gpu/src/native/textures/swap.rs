//! `BAREMETAL_TEXTURE_SWAP_WAIT=1`: a heap entry gets another host texture only when the work the GPU
//! still has to do cannot meet it.
//!
//! The GPU reads heap entries while it runs. `incoming.rs` fills a new host texture and then writes
//! the entries at once, so work committed before went on with a texture that was not resident for it:
//! one part of a picture showed a wall as it is and the rest showed it black. With the switch
//! ([`Title::show_or_wait`]):
//!
//! - A texture of the same picture with other levels (finer ones mapped, shrunk, whole again) waits
//!   for its turn. As soon as it is filled it is made resident for all work committed from then on
//!   ([`DescriptorBackend::reside_ahead`]) and the work mark of that moment is kept. Once the work
//!   before that mark has finished, whatever is running has it resident, and the entries are written:
//!   that takes about a picture and cannot starve, however busy the GPU is. Until then the old copy
//!   is shown, which is right and only less sharp. Where the backend cannot do that, the turn comes
//!   when no work is running at all. [`LIMIT`] ends every wait.
//! - A copy whose own levels are not what memory holds any more never waits, since it would show the
//!   last texture's picture to work that wants the next one, and work may read a small table only
//!   once. If it is the same texture with a finer level written (its coarse levels are the same), the
//!   levels go into the host texture that is shown, as on the console: work in flight does not read
//!   a level the title is writing, and no entry changes. If it is another texture, the title has
//!   finished with the last one, or it would not have written over it: the entries are written at
//!   once, with the new texture resident first.
//! - An entry is emptied (a covered copy given up) only when the work committed before that was first
//!   wanted has finished ([`Title::may_clear`]).
//!
//! Work that was held back is committed after the mark, so it has the new texture resident like any
//! other. Textures that wait are held twice, [`MOST`] bytes of them at most.
//!
//! [`DescriptorBackend::reside_ahead`]: crate::native::host::DescriptorBackend::reside_ahead

use super::*;
use std::time::{Duration, Instant};

/// The longest wait for a turn. The backend keeps what it made resident ahead for longer than this
/// and a commit of a heap's own set after it (`baremetal_metal`'s `ahead.rs`).
const LIMIT: Duration = Duration::from_secs(1);
/// Host bytes of the textures that wait, at most (or a single larger one).
const MOST: u64 = 64 << 20;
/// Levels of at most this many texels a side say whether two copies are of one texture.
const COARSE: usize = 32;
/// Of an array of more slices than this nothing is compared: it counts as another texture.
const COARSE_SLICES: u32 = 16;

/// What stands in the books once a waiting texture is shown.
enum After {
    /// What the read that filled it found.
    Read(Ready),
    /// It was filled out of the old copy ([`Title::cut_from_copy`]): the levels it has, and what the
    /// old one was read from.
    Cut(u32, Option<Hash>),
}

/// When a filled texture may be shown.
#[derive(Clone, Copy)]
pub(super) struct Turn {
    /// The mark after which all work has it resident; `None` where nothing made it so.
    mark: Option<u64>,
    /// Since when it, or one it took the place of, has waited.
    since: Instant,
}

/// A filled host texture whose turn has not come.
struct Waiting<T> {
    tex: Rc<T>,
    desc: TextureDesc,
    why: Why,
    dropped: usize,
    /// The copy it takes the place of ([`Tracked::serial`]).
    serial: u64,
    /// Uploads that copy had had: a later one is newer than this texture.
    uploads: u64,
    turn: Turn,
    /// Made without asking the backend yet ([`Title::reside_fresh`]).
    unasked: bool,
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
    /// Shown before it: after [`LIMIT`], or past [`MOST`] bytes.
    pub at_limit: u64,
    pub longest_ms: u64,
    pub twice_most: u64,
    /// Shown at once under work in flight because the old copy was of another texture, and those of
    /// them that work in flight had named.
    pub other: u64,
    pub other_named: u64,
    /// Finer levels written into the texture shown.
    pub in_place: u64,
    /// Entries not emptied yet.
    pub clears_held: u64,
    /// Textures made resident ahead, those the backend had no room for, and the time it took.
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
            tally: Tally::default(),
            said: None,
        }
    }

    pub(super) fn contains(&self, key: usize) -> bool {
        self.waiting.contains_key(&key)
    }

    /// Whether the texture that waits for `key` holds what was last heard of its memory.
    pub(super) fn is_current(&self, key: usize) -> bool {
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
            clears_held = t.clears_held,
            resident = t.resident,
            not_resident = t.not_resident,
            resident_us = t.resident_us,
            "entries given another texture under work in flight, since the last line"
        );
    }
}

impl<B: PresentBackend + DescriptorBackend> Title<B> {
    /// Whether committed work may still be running, as far as the backend can tell.
    fn work_runs(&self) -> bool {
        self.host.backend.work_mark().is_some_and(|mark| !self.host.backend.work_done(mark))
    }

    /// Makes `textures` resident for all work committed from here on. The mark that work comes after.
    fn reside(&mut self, textures: &[Rc<B::Texture>]) -> Option<u64> {
        if textures.is_empty() {
            return None;
        }
        let started = Instant::now();
        let ahead = self.host.backend.reside_ahead(textures);
        let tally = &mut self.incoming.swap.tally;
        tally.resident_us += started.elapsed().as_micros() as u64;
        *(if ahead { &mut tally.resident } else { &mut tally.not_resident }) += textures.len() as u64;
        // After the backend's answer: work begun meanwhile is waited for as well.
        ahead.then(|| self.host.backend.work_mark()).flatten()
    }

    /// The textures of the wishes for `keys`, filled just now, are resident from here on: when their
    /// turn comes.
    pub(super) fn turn_of(&mut self, keys: impl Iterator<Item = usize>) -> Option<Turn> {
        if !self.incoming.swap.on {
            return None;
        }
        let made = |k| self.incoming.wishes.get(&k)?.made.as_ref().map(|(tex, _)| tex.clone());
        let textures: Vec<_> = keys.filter_map(made).collect();
        let mark = self.reside(&textures);
        Some(Turn { mark, since: Instant::now() })
    }

    /// What entries have come to show without a turn is resident from the next work on, and so are
    /// the textures that were made small out of the old copy, whose turn comes after it.
    pub(in crate::native) fn reside_fresh(&mut self) {
        let swap = &mut self.incoming.swap;
        let mut textures: Vec<_> = std::mem::take(&mut swap.fresh).iter().filter_map(std::rc::Weak::upgrade).collect();
        let unasked: Vec<usize> = swap.waiting.iter().filter(|(_, w)| w.unasked).map(|(&k, _)| k).collect();
        if !unasked.is_empty() {
            let small: Vec<_> = unasked.iter().map(|k| swap.waiting[k].tex.clone()).collect();
            let mark = self.reside(&small);
            for key in unasked {
                let w = self.incoming.swap.waiting.get_mut(&key).expect("listed above");
                (w.turn.mark, w.unasked) = (mark, false);
            }
        }
        // Of what is shown already nothing depends on the answer: no more than the bound at a time.
        let mut room = self.incoming.swap.most;
        textures.retain(|t| {
            let bytes = self.host.backend.texture_bytes(t);
            room.checked_sub(bytes).inspect(|&left| room = left).is_some()
        });
        self.reside(&textures);
    }

    /// The keys with a wish whose memory this sync reads: while textures wait, only as many more as
    /// [`MOST`] has room for, the ones that free memory first and then the oldest. New contents never
    /// wait here.
    pub(super) fn wishes_to_read(&self) -> Vec<usize> {
        let unmade = self.incoming.wishes.iter().filter(|(_, w)| w.made.is_none());
        if !self.incoming.swap.on || !self.work_runs() {
            return unmade.map(|(&k, _)| k).collect();
        }
        let mut keys: Vec<_> = unmade.map(|(&k, w)| (w.why != Why::Changed, w.why != Why::Shrunk, w.asked, k)).collect();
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

    /// The host texture made for the wish that read `r` is filled. It is shown now, and `r` comes back
    /// as the read of the copy there is now; or its turn has not come, and it is shown by a later sync
    /// ([`Self::show_turns`]); or the title texture went meanwhile.
    pub(super) fn show_or_wait(&mut self, mut r: Ready, turn: Option<Turn>) -> Option<Ready> {
        if let Some(turn) = turn
            && let Some(turn) = self.must_wait(&r, turn)
        {
            let w = self.incoming.wishes.remove(&r.key)?;
            let (tex, desc) = w.made?;
            let bytes = self.bytes_of(&tex, &desc);
            let (key, serial) = (r.key, w.serial);
            let (why, dropped, after) = (w.why, w.dropped, After::Read(r));
            let t = self.textures.get(&key)?;
            let (uploads, frees) = (t.uploads, t.host_bytes.saturating_sub(bytes));
            self.incoming.swap.add(key, Waiting { tex, desc, why, dropped, serial, uploads, turn, unasked: false, after, bytes, frees, stale: false });
            return None;
        }
        r.serial = self.show_wished(r.key)?;
        Some(r)
    }

    fn bytes_of(&self, tex: &B::Texture, desc: &TextureDesc) -> u64 {
        match self.host.backend.texture_bytes(tex) {
            0 => host_texture_bytes(desc),
            b => b,
        }
    }

    /// The turn the texture made for the wish that read `r` has to wait for, if any.
    fn must_wait(&mut self, r: &Ready, turn: Turn) -> Option<Turn> {
        let w = self.incoming.wishes.get(&r.key)?;
        let t = self.textures.get(&r.key).filter(|t| t.serial == w.serial && !t.kept_from_memory())?;
        // One filled before goes on with the turn it had.
        let turn = Turn { mark: w.named.or(turn.mark), since: w.since.unwrap_or(turn.since) };
        let runs = self.work_runs();
        let bytes = w.made.as_ref().map_or(0, |(tex, desc)| self.bytes_of(tex, desc));
        let named = t.last_named_epoch > self.retired_epoch;
        let empty = t.uploads == 0 || t.blank;
        let same = w.why == Why::Shrunk || r.same_levels;
        let swap = &mut self.incoming.swap;
        if !runs {
            swap.tally.at_once += 1;
            return None;
        }
        if empty || !same {
            swap.tally.other += 1;
            swap.tally.other_named += u64::from(named);
            return None;
        }
        if turn.mark.is_some_and(|mark| self.host.backend.work_done(mark)) {
            swap.tally.note_wait(turn.since);
            return None;
        }
        if turn.since.elapsed() >= swap.limit || swap.bytes != 0 && swap.bytes + bytes > swap.most {
            swap.tally.at_limit += 1;
            return None;
        }
        Some(turn)
    }

    /// Whether the read `r` (of the levels its copy has, from `dropped` down) found the same texture
    /// with finer levels written, while work is in flight: they go into the copy that is shown.
    pub(super) fn goes_in_place(&self, r: &Ready, dropped: usize) -> bool {
        if !self.incoming.swap.on || !self.work_runs() || r.blank || self.kept.contains(r.key) {
            return false;
        }
        // A level of zeros is not among those read: it would keep the texels it has.
        self.textures.get(&r.key).is_some_and(|t| all_levels(t, r, dropped)) && self.is_same_texture(r, dropped)
    }

    /// Whether the coarse levels of the read `r` (from `dropped` down) are those its copy shows: it is
    /// the same texture then, whatever was written to finer ones. `false` where there is none to
    /// compare besides the finest read.
    pub(super) fn is_same_texture(&self, r: &Ready, dropped: usize) -> bool {
        if !self.incoming.swap.on || !self.work_runs() {
            return false;
        }
        let (Some(t), Some((levels, mips, Ok(())))) = (self.textures.get(&r.key), &r.levels) else { return false };
        let layout = &t.info.layout;
        let all = layout.mips.len();
        let side = |m: usize| (t.info.width.max(t.info.height) as usize >> m).max(1);
        let Some(coarse) = (dropped + 1..all).find(|&m| m >= t.dropped && side(m) <= COARSE) else { return false };
        t.uploads > 0
            && !t.blank
            && t.info.dimension != Dimension::Tex3d
            && layout.slices <= COARSE_SLICES
            && (coarse..all).all(|m| m < 32 && mips & (1 << m) != 0)
            && levels.iter().filter(|l| l.mip + dropped >= coarse).all(|l| {
                let mut had = vec![0u8; l.texels.len()];
                self.host.backend.read_texture(&t.texture, l.mip + dropped - t.dropped, l.slice, &mut had, l.row, l.slice_pitch);
                l.rows.is_none() && had == l.texels
            })
    }

    /// The finer levels a read found for texture `key` go into the copy it has.
    pub(super) fn written_in_place(&mut self, key: usize) {
        self.incoming.swap.tally.in_place += 1;
        self.marks.shown(key, self.sync_serial);
        // One that waits was read before they were written.
        self.drop_waiting(key);
    }

    /// The texture that waited for `key`, for a read that found every level of one without the top
    /// `dropped`: nothing shows it, so it can be filled again and keeps its turn. Any other one is
    /// let go; the new one waits no longer than that one would have.
    pub(super) fn waited_for(&mut self, key: usize, dropped: usize, r: &Ready) -> (Option<Rc<B::Texture>>, Option<u64>, Option<Instant>) {
        let Some(w) = self.incoming.swap.take(key) else { return (None, None, None) };
        let Some(t) = self.textures.get(&key).filter(|t| t.serial == w.serial) else { return (None, None, None) };
        let since = Some(w.turn.since);
        if w.dropped != dropped || !all_levels(t, r, dropped) || w.unasked {
            // Neither small nor uncut now, unless the new one is for that too.
            let why = self.incoming.wishes.get(&key).map(|w| w.why);
            if why != Some(w.why) {
                self.over(key, w.why);
            }
            return (None, None, since);
        }
        (Some(w.tex), w.turn.mark, since)
    }

    /// The texture that waits for `key` comes to nothing: it keeps the copy it has.
    pub(super) fn drop_waiting(&mut self, key: usize) {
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
    /// copy it has: whether that waits for its turn.
    pub(super) fn cut_waits(&mut self, key: usize, tex: &Rc<B::Texture>, dropped: usize, desc: &TextureDesc, mips: u32) -> bool {
        if !self.incoming.swap.on || !self.work_runs() {
            return false;
        }
        let bytes = self.bytes_of(tex, desc);
        let swap = &mut self.incoming.swap;
        if swap.bytes != 0 && swap.bytes + bytes > swap.most {
            swap.tally.at_limit += 1;
            return false;
        }
        let Some(t) = self.textures.get(&key) else { return false };
        let turn = Turn { mark: None, since: Instant::now() };
        let (serial, uploads, after) = (t.serial, t.uploads, After::Cut(mips, t.last));
        let frees = t.host_bytes.saturating_sub(bytes);
        swap.add(key, Waiting { tex: tex.clone(), desc: *desc, why: Why::Shrunk, dropped, serial, uploads, turn, unasked: true, after, bytes, frees, stale: false });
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
        let (mut due, mut over) = (Vec::new(), Vec::new());
        for (&key, w) in &self.incoming.swap.waiting {
            if self.textures.get(&key).is_none_or(|t| t.serial != w.serial || t.uploads != w.uploads || t.kept_from_memory()) {
                over.push(key);
                continue;
            }
            let limit = w.turn.since.elapsed() >= self.incoming.swap.limit;
            // Its memory is read again at this sync: what that finds is shown instead.
            if self.incoming.wishes.contains_key(&key) && !limit {
                continue;
            }
            let turn = idle || w.turn.mark.is_some_and(|mark| backend.work_done(mark));
            if turn || limit {
                due.push((key, turn));
            }
        }
        for key in over {
            self.drop_waiting(key);
        }
        let mut ready = Vec::new();
        for (key, turn) in due {
            let Some(w) = self.incoming.swap.take(key) else { continue };
            // A wish for the copy that goes now: what it was made for is read for the next one.
            let again = self.incoming.wishes.remove(&key).is_some() || w.stale;
            let tally = &mut self.incoming.swap.tally;
            if turn {
                tally.note_wait(w.turn.since);
            } else {
                tally.at_limit += 1;
            }
            let wish = Wish { made: Some((w.tex, w.desc)), ..Wish::new(w.why, w.dropped, w.serial, self.sync_serial) };
            self.incoming.wishes.insert(key, wish);
            let Some(serial) = self.show_wished(key) else { continue };
            match w.after {
                After::Read(r) => ready.push(Ready { serial, ..r }),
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
