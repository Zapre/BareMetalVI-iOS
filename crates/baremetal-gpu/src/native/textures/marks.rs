//! `BAREMETAL_TEXTURE_MARKS=1`: what the host hears of changes in title memory says which textures
//! are read again, before the submission that names them is encoded.
//!
//! A copy is filled once and then trusted until something finds other bytes in its memory: the
//! probes of textures written lately, or the scanner, which needs a minute for a world's copies at
//! the rate a phone can pay. The title's allocator gives a freed block to the next texture, and a
//! view of the same description there finds the copy of the last one ([`placed_key`]), so the last
//! texture's picture showed until the scanner came round. Work that reads a block once, right after
//! it was filled (the title packs a character's small colour tables into a target that way), kept
//! what it had read from the old copy.
//!
//! What is heard:
//! - bytes written ([`note`], from any thread): finished storage and file reads, `memcpy` calls,
//!   copies and fills the GPU has made;
//! - pages mapped and unmapped ([`PoolTable::changes`]);
//! - views the title makes. It may fill the block before or after, and its own stores are heard by
//!   nobody, so the memory is compared with the copy at the next submission and at five more
//!   within the next 32 ([`Title::mark_placed`]);
//! - a small texture that work names again after a pause: compared then, for the same reason.
//!
//! A mark only makes a texture suspect. The submission that names it (the scans run before
//! [`Title::begin_sync`]) reads its kept levels again, whole when bytes were written, by its samples
//! otherwise; a suspect no scan names is read a little later if an entry shows it. The new contents
//! go into a new host texture, filled before the entries show it (`incoming.rs`); a texture that
//! changes all the time is still written in place, and with `BAREMETAL_TEXTURE_SWAP_WAIT` any is that
//! can be (`swap.rs`).
//!
//! What is left to the scanner: stores by title code, and buffer writes by shaders, into a texture
//! that is neither small nor placed lately. A copy the GPU makes is heard once it has run, so work
//! of the same submission that reads the block as a texture still reads the old copy.

use super::super::host::DescriptorBackend;
use super::*;
use crate::native::content_hash::Hash;
use crate::native::memory::Cursor;
use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

/// The blocks of title memory (64 KiB, by address modulo 64 GiB) with a texture that has a copy,
/// one bit each: most writes the title makes are nowhere near one, and end here. A bit is set
/// before the copy is first read, so a write that misses it came before that read.
static TEXTURED: [AtomicU64; BLOCKS / 64] = [const { AtomicU64::new(0) }; BLOCKS / 64];
const BLOCK_BITS: u32 = 16;
const BLOCKS: usize = 1 << 20;

fn blocks(at: usize, len: usize) -> std::ops::RangeInclusive<usize> {
    at >> BLOCK_BITS..=at.saturating_add(len - 1) >> BLOCK_BITS
}

/// Whether a texture with a copy may share a block with `[at, at + len)`.
#[cfg(any(target_vendor = "apple", test))]
pub(super) fn textured(at: usize, len: usize) -> bool {
    let near = |b: usize| TEXTURED[b % BLOCKS / 64].load(Relaxed) & (1 << (b % 64)) != 0;
    len > 0 && (len >= BLOCKS << BLOCK_BITS || blocks(at, len).any(near))
}

/// Ranges written since the last sync, in the order they came.
struct Notes {
    ranges: Vec<(usize, usize)>,
    lost: bool,
}

static NOTES: Mutex<Notes> = Mutex::new(Notes { ranges: Vec::new(), lost: false });

/// More ranges than this between two syncs are not kept: every texture is suspect then.
#[cfg(any(target_vendor = "apple", test))]
const MOST_NOTES: usize = 1 << 14;

/// The title's bytes `[at, at + len)` were written. Called after the write and before the title
/// hears of it.
#[cfg(any(target_vendor = "apple", test))]
pub(super) fn note(at: usize, len: usize) {
    if !HEARD.load(Relaxed) || !textured(at, len) {
        return;
    }
    let end = at.saturating_add(len);
    let mut notes = NOTES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(last) = notes.ranges.last_mut().filter(|last| at <= last.1 && end >= last.0) {
        *last = (last.0.min(at), last.1.max(end));
    } else if notes.ranges.len() < MOST_NOTES {
        notes.ranges.push((at, end));
    } else {
        notes.lost = true;
    }
}

/// Whether a title takes notes: what costs more than a call of [`note`] to find out is not worth
/// it otherwise.
static HEARD: AtomicBool = AtomicBool::new(false);

/// Whether writes into title memory are to be reported at every address that shows them.
#[cfg(target_vendor = "apple")]
pub fn texture_marks_on() -> bool {
    HEARD.load(Relaxed)
}

/// What the copies and fills of `cmds` write near a texture, for [`gpu_wrote`] once they have run.
#[cfg(target_vendor = "apple")]
pub(super) fn gpu_writes<B: baremetal_backend::resources::GraphicsBackend>(cmds: &[&crate::native::list::Cmd<B>]) -> Vec<(usize, u64, u64)> {
    use crate::native::list::Cmd;
    if !HEARD.load(Relaxed) {
        return Vec::new();
    }
    cmds.iter()
        .filter_map(|cmd| match cmd {
            Cmd::Copy { dst, len, .. } | Cmd::Fill { dst, len, .. } | Cmd::CopyTextureToBuffer { dst, len, .. } => Some((*dst, *len)),
            _ => None,
        })
        .filter(|&(dst, len)| textured(dst as usize, len))
        .map(|(dst, len)| (usize::MAX, dst, len as u64))
        .collect()
}

/// Writes were made that nobody kept: every texture is suspect.
#[cfg(target_vendor = "apple")]
pub(super) fn lose() {
    if HEARD.load(Relaxed) {
        NOTES.lock().unwrap_or_else(|e| e.into_inner()).lost = true;
    }
}

#[cfg(target_vendor = "apple")]
pub(super) fn gpu_wrote(ranges: &[(usize, u64, u64)]) {
    for &(_, at, len) in ranges {
        note(at as usize, len as usize);
    }
}

/// The ranges noted since the last call, sorted and merged, and whether some were lost.
pub(super) fn take_notes() -> (Vec<(usize, usize)>, bool) {
    let (mut ranges, lost) = {
        let mut notes = NOTES.lock().unwrap_or_else(|e| e.into_inner());
        (std::mem::take(&mut notes.ranges), std::mem::take(&mut notes.lost))
    };
    ranges.sort_unstable();
    ranges.dedup_by(|next, last| {
        let joined = next.0 <= last.1;
        if joined {
            last.1 = last.1.max(next.1);
        }
        joined
    });
    (ranges, lost)
}

/// The textures with a copy by their title memory, for which of them a range touches.
#[derive(Default)]
struct Index {
    /// (start, key) and size, by the bits a size needs: a texture of class `n` that reaches into a
    /// range starts less than `1 << n` before it.
    classes: Vec<BTreeMap<(usize, usize), usize>>,
    /// How many there are.
    len: usize,
    /// Removed since [`TEXTURED`] was last made from what is here.
    gone: usize,
}

impl Index {
    fn class(size: usize) -> usize {
        (usize::BITS - size.leading_zeros()) as usize
    }

    fn add(&mut self, key: usize, at: usize, size: usize) {
        if size == 0 {
            return;
        }
        let class = Self::class(size);
        if self.classes.len() <= class {
            self.classes.resize_with(class + 1, BTreeMap::new);
        }
        self.len += usize::from(self.classes[class].insert((at, key), size).is_none());
        for b in blocks(at, size) {
            TEXTURED[b % BLOCKS / 64].fetch_or(1 << (b % 64), Relaxed);
        }
    }

    fn remove(&mut self, key: usize, at: usize, size: usize) {
        if self.classes.get_mut(Self::class(size)).and_then(|c| c.remove(&(at, key))).is_none() {
            return;
        }
        self.len -= 1;
        self.gone += 1;
        if self.gone >= 4096 {
            self.gone = 0;
            self.clear_blocks();
        }
    }

    /// Clears the blocks no texture is in any more. Other threads look meanwhile: each word goes
    /// from its old value to its new one at once, and both have the bits of every texture here.
    fn clear_blocks(&self) {
        let mut words = vec![0u64; BLOCKS / 64];
        for (&(at, _), &size) in self.classes.iter().flatten() {
            for b in blocks(at, size) {
                words[b % BLOCKS / 64] |= 1 << (b % 64);
            }
        }
        for (block, word) in TEXTURED.iter().zip(words) {
            block.store(word, Relaxed);
        }
    }

    /// The textures with a byte in `[lo, hi)`.
    fn over(&self, lo: usize, hi: usize, found: &mut Vec<usize>) {
        for (bits, class) in self.classes.iter().enumerate().filter(|(_, c)| !c.is_empty()) {
            let from = lo.saturating_sub(1usize.checked_shl(bits as u32).unwrap_or(usize::MAX));
            found.extend(class.range((from, 0)..(hi, 0)).filter(|&(&(at, _), &size)| at + size > lo).map(|(&(_, key), _)| key));
        }
    }

    /// The textures with a byte in one of `ranges` (sorted and apart), each with the span from the
    /// start of the first of these to the end of the last. A look at every range, or at every
    /// texture where there are more ranges than that is worth.
    fn over_all(&self, ranges: &[(usize, usize)], found: &mut Vec<(usize, usize, usize)>) {
        let classes = self.classes.iter().filter(|c| !c.is_empty()).count();
        if ranges.len() >= 64 && ranges.len() * classes >= self.len {
            for (&(at, key), &size) in self.classes.iter().flatten() {
                let first = ranges.partition_point(|r| r.1 <= at);
                let after = first + ranges[first..].partition_point(|r| r.0 < at + size);
                if first < after {
                    found.push((key, ranges[first].0, ranges[after - 1].1));
                }
            }
            return;
        }
        let mut keys = Vec::new();
        for &(lo, hi) in ranges {
            self.over(lo, hi, &mut keys);
            found.extend(keys.drain(..).map(|key| (key, lo, hi)));
        }
    }

    fn keys(&self) -> impl Iterator<Item = usize> + '_ {
        self.classes.iter().flatten().map(|(&(_, key), _)| key)
    }
}

/// Why a copy may no longer show what its memory holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::native) enum Suspect {
    /// Its pages were mapped anew: its samples say whether they hold something else.
    Mapped,
    /// Bytes it is read from were written.
    Written,
}

/// A copy of at most this many bytes is compared whole, a larger one by the samples a probe takes.
const LOOK_WHOLE: usize = 16 << 10;
/// One of at most this many bytes is read again at once when they were written, named or not: the
/// scans may miss work that reads a table once.
const SMALL: usize = 64 << 10;
/// Copies one sync compares or reads again, and bytes it reads again (one texture at least). The
/// rest waits for the next.
const LOOKS: usize = 256;
const READ_AGAIN: usize = 16 << 20;
/// The same for suspects an entry shows and no scan names.
const SPARE_LOOKS: usize = 16;
const SPARE_READ: usize = 2 << 20;
/// A view the title made is looked at at the next sync, then these many syncs after each look.
const LOOK_AFTER: [u64; 5] = [1, 2, 4, 8, 16];
/// A scan stamps a texture again after at most this many submissions that name it (`bake.rs`).
const STAMPED_WITHIN: u64 = 16;
#[cfg(target_vendor = "apple")]
const _: () = assert!(STAMPED_WITHIN >= bake::MEMO_KEEP);
/// A small texture no submission named for more than this many is compared when one does.
pub(super) const PAUSE: u64 = 2 * STAMPED_WITHIN;
/// A texture that got new contents this often, none longer than [`OFTEN_WITHIN`] syncs after the
/// last, is written in place.
const OFTEN: u8 = 3;
const OFTEN_WITHIN: u64 = 256;
/// Such a texture of more than [`SMALL`] bytes is read again once in this many syncs: one that is
/// read in by many storage reads was read whole after each of them.
const LARGE_EVERY: u64 = 8;
/// Host bytes of new textures of more than [`SMALL`] made in so many syncs. The old ones they take
/// the place of live on until the GPU is done with them, and the budget does not count those: past
/// this the new contents go into the old ones, as without the switch.
const BESIDE_MOST: usize = 64 << 20;
const BESIDE_WITHIN: u64 = 32;
/// Syncs until a copy whose read was refused twice is read again though nothing was heard of its memory, doubled
/// each time up to `BAREMETAL_TEXTURE_REFUSED_WAIT`.
const REFUSED_WAIT: u64 = 16;
const REFUSED_LONGEST: u64 = 512;
/// Memory that turned all zeros under a picture is believed after this many syncs.
const ZEROS_HOLD: u64 = 24;

/// What is known of title memory's changes, and which copies wait for a look.
pub(in crate::native) struct Marks {
    pub(in crate::native) on: bool,
    index: Index,
    mapped: Option<Cursor>,
    pub(super) suspects: FastMap<usize, Suspect>,
    /// Suspects still to be seen in this round whether a scan names them or not, the newest last.
    pub(super) waiting: Vec<usize>,
    /// To be compared at the next sync.
    looks: Vec<usize>,
    /// The later looks at placed textures, by how long after the last one; and the textures in
    /// them, with whether they were placed again since.
    later: [VecDeque<(u64, usize)>; LOOK_AFTER.len()],
    windows: FastMap<usize, bool>,
    /// The last sync a texture changed at, and how often in a row it did.
    changed: FastMap<usize, (u64, u8)>,
    /// The last sync a texture of more than [`SMALL`] bytes was read again at, and in how many syncs
    /// one that is written all the time is ([`LARGE_EVERY`]).
    read: FastMap<usize, u64>,
    pub(super) large_every: u64,
    /// Textures that pictures the title keeps are composed of (`bake/words.rs`), and the sync they were last named
    /// at: such a picture keeps what it is composed of, so they are read first and wait for no turn.
    composed: FastMap<usize, u64>,
    /// The span of [`BESIDE_WITHIN`] syncs new large textures were last made in, and their bytes.
    beside: (u64, usize),
    pub(super) beside_most: usize,
    /// Since when a texture's memory is all zeros while its copy is not.
    zeros: FastMap<usize, u64>,
    /// Getting new contents that the scanner or a probe found: the title writes them with its own
    /// stores, and may go on.
    found: FastSet<usize>,
    /// To be read into the copy they have.
    plain: FastSet<usize>,
    /// Copies whose last read was refused ([`Marks::refused`]): the sync the next one is due at (`u64::MAX` once it is
    /// marked for it) and the wait before it. The first sync one of them is due at, and the longest wait (0: none).
    refusals: FastMap<usize, (u64, u64)>,
    refusal_due: u64,
    pub(super) refused_longest: u64,
    /// Trimmed textures whose finer levels were written or mapped since the last sync.
    pub(super) finer: Vec<usize>,
    pub(super) scratch: Vec<u8>,
}

impl Marks {
    pub(in crate::native) fn from_env() -> Self {
        Self::new(baremetal_core::switches::TEXTURE_MARKS.on())
    }

    pub(super) fn new(on: bool) -> Self {
        if on {
            HEARD.store(true, Relaxed);
        }
        Self {
            on,
            index: Index::default(),
            mapped: None,
            suspects: FastMap::default(),
            waiting: Vec::new(),
            looks: Vec::new(),
            later: Default::default(),
            windows: FastMap::default(),
            changed: FastMap::default(),
            read: FastMap::default(),
            large_every: LARGE_EVERY,
            composed: FastMap::default(),
            beside: (0, 0),
            beside_most: BESIDE_MOST,
            zeros: FastMap::default(),
            found: FastSet::default(),
            plain: FastSet::default(),
            refusals: FastMap::default(),
            refusal_due: u64::MAX,
            refused_longest: refused_longest(baremetal_core::switches::TEXTURE_REFUSED_WAIT.var().ok().as_deref()),
            finer: Vec::new(),
            scratch: Vec::new(),
        }
    }

    /// Title texture `key` has a copy.
    pub(super) fn add(&mut self, key: usize, info: &TextureInfo) {
        if self.on {
            self.index.add(key, info.memory as usize, info.size);
        }
    }

    /// The copy of title texture `key` is gone.
    pub(super) fn remove(&mut self, key: usize, info: &TextureInfo) {
        if !self.on {
            return;
        }
        self.index.remove(key, info.memory as usize, info.size);
        self.suspects.remove(&key);
        self.windows.remove(&key);
        self.changed.remove(&key);
        self.read.remove(&key);
        self.zeros.remove(&key);
        self.plain.remove(&key);
        self.found.remove(&key);
        self.refusals.remove(&key);
    }

    /// Whether the change texture `key` was made again for was found by the scanner or a probe.
    pub(super) fn take_found(&mut self, key: usize) -> bool {
        self.found.remove(&key)
    }

    fn suspect(&mut self, key: usize, why: Suspect) {
        let waiting = &mut self.waiting;
        let known = self.suspects.entry(key).or_insert_with(|| {
            waiting.push(key);
            why
        });
        *known = why.max(*known);
    }

    /// A read into the copy of texture `key` was refused at sync `serial`, for want of levels it has: when it is
    /// named, the levels that are there may make a new one. Where they do not, the next read is refused as this one
    /// was until its pages are mapped again, which is heard of ([`Title::touched`]), so it waits, longer each time:
    /// read again whenever work named them, some twenty such textures took 9 MB of reading in every frame.
    pub(super) fn refused(&mut self, key: usize, serial: u64) {
        if !self.on {
            return;
        }
        if self.refused_longest == 0 {
            return self.suspect(key, Suspect::Written);
        }
        match self.refusals.get_mut(&key) {
            None => {
                self.refusals.insert(key, (u64::MAX, 0));
                self.suspect(key, Suspect::Written);
            }
            Some((due, wait)) => {
                *wait = (*wait * 2).max(REFUSED_WAIT).min(self.refused_longest);
                *due = serial.saturating_add(*wait);
                self.refusal_due = self.refusal_due.min(*due);
            }
        }
    }

    /// A read of texture `key` arrived, or was held up by something else than its memory: the next one that is refused
    /// is the first again, and waits for nothing.
    pub(super) fn not_refused(&mut self, key: usize) {
        if !self.refusals.is_empty() {
            self.refusals.remove(&key);
        }
    }

    /// The copies whose wait after a refused read has ended by sync `serial` are suspect again.
    fn refusals_due(&mut self, serial: u64) {
        if serial < self.refusal_due {
            return;
        }
        self.refusal_due = u64::MAX;
        let mut over = Vec::new();
        for (&key, (due, _)) in &mut self.refusals {
            if serial >= *due {
                *due = u64::MAX;
                over.push(key);
            } else {
                self.refusal_due = self.refusal_due.min(*due);
            }
        }
        for key in over {
            self.suspect(key, Suspect::Written);
        }
    }

    /// The next few suspects of the round, the newest first; the next round begins with all there
    /// are. The `kept` ones among them are passed over: they stay suspect until work names them.
    pub(super) fn next_waiting(&mut self, kept: &kept::Kept) -> Vec<usize> {
        if self.waiting.is_empty() || self.waiting.len() > 2 * self.suspects.len() + 1024 {
            self.waiting = self.suspects.keys().copied().collect();
        }
        let (mut next, mut passed) = (Vec::new(), 0);
        while next.len() < SPARE_LOOKS
            && passed < LOOKS
            && let Some(key) = self.waiting.pop()
        {
            if kept.contains(key) {
                passed += 1;
            } else {
                next.push(key);
            }
        }
        next.retain(|k| self.suspects.contains_key(k));
        next
    }

    /// Texture `key` is looked at from the sync after `serial` on.
    fn watch(&mut self, key: usize, serial: u64) -> bool {
        let new = !self.windows.contains_key(&key);
        if new {
            self.windows.insert(key, false);
            self.later[0].push_back((serial + LOOK_AFTER[0], key));
        }
        new
    }

    /// The looks asked for, then the later looks at placed textures due by sync `serial`.
    fn due(&mut self, serial: u64) -> Vec<usize> {
        let mut asked = std::mem::take(&mut self.looks);
        asked.sort_unstable();
        asked.dedup();
        let mut looks = Vec::new();
        for i in 0..self.later.len() {
            while let Some(&(at, key)) = self.later[i].front().filter(|l| l.0 <= serial) {
                self.later[i].pop_front();
                let Some(placed) = self.windows.get_mut(&key) else { continue };
                // Placed again since: its looks begin anew.
                let next = if std::mem::take(placed) { 1 } else { i + 1 };
                looks.push(key);
                if next < LOOK_AFTER.len() {
                    self.later[next].push_back((at + LOOK_AFTER[next], key));
                } else {
                    self.windows.remove(&key);
                }
            }
        }
        looks.sort_unstable();
        looks.dedup();
        looks.retain(|key| asked.binary_search(key).is_err());
        asked.append(&mut looks);
        asked
    }

    /// Whether texture `key` changes all the time, as of sync `serial`.
    fn often(&self, key: usize, serial: u64) -> bool {
        self.changed.get(&key).is_some_and(|c| c.1 >= OFTEN && serial.saturating_sub(c.0) <= OFTEN_WITHIN)
    }

    /// Whether a new texture of `bytes` may be made beside the old one at sync `serial`; counted if
    /// so.
    fn beside(&mut self, bytes: usize, serial: u64) -> bool {
        if bytes <= SMALL {
            return true;
        }
        let span = serial / BESIDE_WITHIN;
        if self.beside.0 != span {
            self.beside = (span, 0);
        }
        let fits = self.beside.1 == 0 || self.beside.1 + bytes <= self.beside_most;
        if fits {
            self.beside.1 += bytes;
        }
        fits
    }

    /// Whether texture `key`, more than [`SMALL`] bytes, was read again too lately to be now.
    fn hold(&self, key: usize, serial: u64) -> bool {
        self.often(key, serial) && !self.is_composed(key, serial) && self.read.get(&key).is_some_and(|&at| serial < at + self.large_every)
    }

    /// How many things it remembers.
    #[cfg(test)]
    pub(super) fn remembered(&self) -> usize {
        self.suspects.len() + self.waiting.len() + self.looks.len() + self.later.iter().map(VecDeque::len).sum::<usize>()
            + self.windows.len() + self.changed.len() + self.read.len() + self.composed.len() + self.zeros.len()
            + self.refusals.len() + self.finer.len()
    }

    /// Work named at sync `serial` composes pictures of texture `key`.
    pub(super) fn composed(&mut self, key: usize, serial: u64) {
        if self.composed.len() > 4096 {
            self.composed.retain(|_, at| serial <= *at + HEAP_READ_KEEP);
        }
        self.composed.insert(key, serial);
    }

    fn is_composed(&self, key: usize, serial: u64) -> bool {
        self.composed.get(&key).is_some_and(|&at| serial <= at + HEAP_READ_KEEP)
    }

    /// The new contents of texture `key` are shown, at sync `serial`.
    pub(super) fn shown(&mut self, key: usize, serial: u64) {
        self.zeros.remove(&key);
        if self.changed.len() > 4096 {
            self.changed.retain(|_, c| serial.saturating_sub(c.0) <= OFTEN_WITHIN);
        }
        let c = self.changed.entry(key).or_insert((serial, 0));
        c.1 = if serial.saturating_sub(c.0) <= OFTEN_WITHIN { c.1.saturating_add(1) } else { 1 };
        c.0 = serial;
    }
}

/// `BAREMETAL_TEXTURE_REFUSED_WAIT`: the longest wait in syncs after refused reads; 0 is none, as before.
fn refused_longest(raw: Option<&str>) -> u64 {
    raw.and_then(|v| v.trim().parse().ok()).unwrap_or(REFUSED_LONGEST)
}

/// What a sync may still do for marks.
struct Left {
    looks: usize,
    bytes: usize,
}

/// Since the last line ([`say`]): ranges written and remapped, copies they made suspect, copies
/// compared with memory and found to differ, copies read again (count, bytes) and of those into a
/// new host texture, those the scanner or a probe found first, and new host textures there was no room for.
static DONE: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

fn done(i: usize, n: usize) {
    if n > 0 {
        DONE[i].fetch_add(n as u64, Relaxed);
    }
}

fn say(suspects: usize, refused: usize, kept: &mut kept::Kept) {
    static SAID: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.is_some_and(|t| t.elapsed().as_secs() < 10) {
        return;
    }
    *said = Some(std::time::Instant::now());
    let n = |i: usize| DONE[i].swap(0, Relaxed);
    // Counted since the start, or since another line took the count (`keep_to_budget`'s trace).
    static CLEARED: AtomicU64 = AtomicU64::new(0);
    let cleared = OVERLAP_TRACE[2].load(Relaxed);
    let before = CLEARED.swap(cleared, Relaxed);
    let once = super::once::take_done();
    tracing::info!(
        written = n(0),
        remapped = n(1),
        lost = n(2),
        suspected = n(3),
        compared = n(4),
        differed = n(5),
        read_again = n(6),
        read_again_kib = n(7) >> 10,
        found_otherwise = n(8),
        no_room = n(9),
        refused,
        suspects,
        covered_kept = kept.len(),
        covered_kept_kib = kept.bytes() >> 10,
        covered_let_go = kept.take_let_go(),
        covered_tables = kept.tables(),
        covered_tables_cleared = kept.take_tables_cleared(),
        covered_small = kept.cuts(),
        covered_made_small = kept.take_made_small(),
        covered_small_used = kept.take_small_used(),
        covered_cleared = cleared.checked_sub(before).unwrap_or(cleared),
        once_read = once[0],
        once_coarse = once[1],
        once_small = once[2],
        once_behind = once[3],
        once_empty = once[4],
        once_again = once[5],
        once_lost = once[6],
        "texture marks since the last line"
    );
}

/// Whether the copy of `t` shows what its memory holds, once it was read from there.
fn follows<B: ResourceBackend>(t: &Tracked<B>) -> bool {
    t.last.is_some() && !t.kept_from_memory() && !t.info.render_target()
}

/// Whether the bytes `t` is read from are those it was read from; `None` when some are not mapped
/// that were then.
pub(super) fn same<B: ResourceBackend>(pools: &PoolTable, t: &Tracked<B>, scratch: &mut Vec<u8>) -> Option<bool> {
    let now = now(pools, t, scratch)?;
    Some(if t.sync_size() <= LOOK_WHOLE { t.last == Some(now) } else { t.probe == Some(now) })
}

/// A number of the bytes `t` is read from: of samples, past [`LOOK_WHOLE`]. `None` as for [`same`].
pub(super) fn now<B: ResourceBackend>(pools: &PoolTable, t: &Tracked<B>, scratch: &mut Vec<u8>) -> Option<Hash> {
    let (at, size) = (t.info.memory as usize, t.sync_size());
    if pools.any_mapped(at as u64, t.info.size as u64) {
        let mapped = pools.mapped_len(at, size);
        if mapped < size && !(t.partial && mapped >= t.filled.held()) {
            return None;
        }
    }
    let whole = size <= LOOK_WHOLE;
    Some(probe_hash(Some(pools), at, size, Some(&t.info.layout), whole, t.partial, scratch))
}

impl<B: PresentBackend + DescriptorBackend> Title<B> {
    /// The title made a view of texture `key`: its block may hold another texture by now, or get
    /// one soon.
    #[cfg(any(target_vendor = "apple", test))]
    pub(super) fn mark_placed(&mut self, key: usize) {
        if !self.marks.on {
            return;
        }
        let owner = self.owner_of(key);
        let owner = self.sharing_object(owner).unwrap_or(owner);
        if !self.textures.contains_key(&owner) {
            return;
        }
        self.marks.looks.push(owner);
        if !self.marks.watch(owner, self.sync_serial + 1) {
            self.marks.windows.insert(owner, true);
        }
    }

    /// The submission being made names texture `key`, for the first time in more than [`PAUSE`]
    /// submissions if `first`.
    pub(super) fn mark_named(&mut self, key: usize, first: bool) {
        if self.marks.on
            && (self.marks.suspects.contains_key(&key)
                || first && self.textures.get(&key).is_some_and(|t| t.sync_size() <= LOOK_WHOLE))
        {
            self.marks.looks.push(key);
        }
    }

    /// Whether the submission being made may name texture `key`. For a covered one that is held or to
    /// be held, a stamp from before it was covered does not count (`kept.rs`): its memory is another
    /// texture's since.
    pub(super) fn named_now(&self, key: usize) -> bool {
        let stamped = |&s: &u64| s + STAMPED_WITHIN >= self.sync_serial && !(self.kept.covered_after(key, s) && self.is_covered(key));
        self.is_named(key) || self.heap_read.get(&key).is_some_and(stamped)
    }

    /// Takes what was written and mapped since the last sync, and suspects the copies it concerns.
    pub(super) fn hear_marks(&mut self) {
        if !self.marks.on {
            return;
        }
        #[cfg(target_vendor = "apple")]
        self.host.drain_texture_gpu_writes();
        let (written, lost) = take_notes();
        let pools = self.host.memory();
        let since = self.marks.mapped.get_or_insert_with(|| pools.cursor());
        let remapped = pools.changes(since);
        done(0, written.len());
        done(1, remapped.as_ref().map_or(0, Vec::len));
        if lost || remapped.is_none() {
            // Which ones is not known: each is compared when it is named, or in its turn.
            done(2, 1);
            let all: Vec<usize> = self.marks.index.keys().collect();
            for key in all {
                self.marks.suspect(key, Suspect::Mapped);
            }
        }
        self.touched(&written, Suspect::Written);
        self.touched(&remapped.unwrap_or_default(), Suspect::Mapped);
        self.marks.refusals_due(self.sync_serial);
    }

    /// Whether a heap entry shows the copy of texture `key`, under its own key or another.
    fn copy_shown(&self, key: usize) -> bool {
        let host = &self.host;
        host.texture_in_use(key)
            || self.shared.get(&key).is_some_and(|views| views.iter().any(|v| host.texture_in_use(v.1)))
            || self.copies_of.iter().any(|(&k, (owner, _))| *owner == key && host.texture_in_use(k))
    }

    /// Something happened to these title bytes (sorted, apart).
    pub(super) fn touched(&mut self, ranges: &[(usize, usize)], why: Suspect) {
        let mut over = Vec::new();
        self.marks.index.over_all(ranges, &mut over);
        for (key, lo, hi) in over {
            let Some(t) = self.textures.get(&key).filter(|t| follows(t)) else { continue };
            let (at, kept, floor) = (t.info.memory as usize, t.sync_size(), t.info.dropped_levels());
            if hi > at + kept {
                self.incoming.swap.heard(key);
            }
            // The finer levels a copy lacks lie past those it keeps: they may be there now.
            if t.dropped > floor && hi > at + kept && self.trimmed.contains(&key) {
                self.incoming.ask_now(key);
                self.marks.finer.push(key);
            }
            if lo >= at + kept {
                continue;
            }
            done(3, usize::from(!self.marks.suspects.contains_key(&key)));
            if why == Suspect::Mapped {
                // The next read may find what the last one lacked.
                self.marks.refusals.remove(&key);
            }
            self.marks.suspect(key, why);
            // One nobody shows waits until it is named: its block may be anything by now, such as
            // a buffer the title writes for every submission. So does a kept covered one.
            if self.named_now(key)
                || why == Suspect::Written && kept <= SMALL && !self.kept.contains(key) && self.copy_shown(key)
            {
                self.marks.looks.push(key);
            }
        }
    }

    /// Reads again the suspects the submission being made names, the placed textures whose look is
    /// due and a few suspects nobody named: those to be read into the copy they have go to
    /// `dirty`, which holds what the scanner and the probes found changed.
    pub(super) fn follow_marks(&mut self, dirty: &mut FastSet<usize>) {
        if !self.marks.on {
            return;
        }
        done(8, dirty.len());
        let found: Vec<usize> = dirty.drain().collect();
        for key in found {
            // Read now, whatever the marks say.
            self.marks.suspects.remove(&key);
            if !self.read_anew(key) {
                dirty.insert(key);
            } else if self.incoming.is_wished(key) && !self.once.reads(key, self.sync_serial) {
                self.marks.found.insert(key);
            }
        }
        let mut left = Left { looks: LOOKS, bytes: READ_AGAIN };
        let mut looks = self.marks.due(self.sync_serial);
        if looks.len() > LOOKS {
            // What the submission reads does not wait behind views nobody uses yet.
            looks.sort_by_cached_key(|&key| !self.named_now(key));
        }
        if looks.len() > 1 && !self.marks.composed.is_empty() {
            // Nor do those a page is composed of, once, behind what is drawn anew in each picture.
            looks.sort_by_key(|&key| !self.marks.is_composed(key, self.sync_serial));
        }
        if looks.len() > 1 {
            // Before all of them a tile whose copy into the title's map is watched: that is made again only for so
            // many syncs, and while the ground streams in its layers are more than a sync reads.
            let late = self.once.watched_among(&self.marks.suspects);
            if !late.is_empty() {
                looks.sort_by_key(|key| !late.contains(key));
            }
        }
        for key in looks {
            match self.differs(key, &mut left) {
                Some(true) if !self.read_anew(key) => _ = dirty.insert(key),
                Some(_) => {}
                None => self.marks.looks.push(key),
            }
        }
        let mut left = Left { looks: SPARE_LOOKS, bytes: SPARE_READ };
        for key in self.marks.next_waiting(&self.kept) {
            if !self.is_covered(key)
                && self.copy_shown(key)
                && self.differs(key, &mut left) == Some(true)
                && !self.read_anew(key)
            {
                dirty.insert(key);
            }
        }
        say(self.marks.suspects.len(), self.marks.refusals.len(), &mut self.kept);
    }

    /// Whether texture `key` is to be read again: bytes it is read from were written, or it was
    /// compared with them now and differs. `None` when this sync has done enough.
    fn differs(&mut self, key: usize, left: &mut Left) -> Option<bool> {
        let Some(t) = self.textures.get(&key).filter(|t| follows(t)) else {
            self.marks.suspects.remove(&key);
            return Some(false);
        };
        let bytes = t.sync_size();
        if bytes > SMALL && self.marks.hold(key, self.sync_serial) {
            return None;
        }
        left.looks = left.looks.checked_sub(1)?;
        if self.marks.suspects.get(&key) != Some(&Suspect::Written) {
            done(4, 1);
            let same = same(&self.host.memory(), t, &mut self.marks.scratch);
            // Where pages are gone the copy keeps its picture; new ones are heard of.
            if same != Some(false) {
                self.marks.suspects.remove(&key);
                self.marks.zeros.remove(&key);
                return Some(false);
            }
            done(5, 1);
            self.marks.suspect(key, Suspect::Written);
        }
        // Work may read a small one this once: it never waits for the large ones.
        if left.bytes == 0 && bytes > SMALL {
            return None;
        }
        left.bytes = left.bytes.saturating_sub(bytes);
        done(6, 1);
        done(7, bytes);
        self.marks.suspects.remove(&key);
        if bytes > SMALL {
            if self.marks.read.len() > 4096 {
                let (serial, every) = (self.sync_serial, self.marks.large_every);
                self.marks.read.retain(|_, at| serial < *at + every);
            }
            self.marks.read.insert(key, self.sync_serial);
        }
        Some(true)
    }

    /// The memory of texture `key` changed: its new contents go into a new host texture, which is
    /// shown once it is filled. `false` when they are to go into the one it has: that one shows
    /// nothing yet, or is written all the time.
    pub(super) fn read_anew(&mut self, key: usize) -> bool {
        let plain = self.marks.plain.remove(&key);
        let Some(t) = self.textures.get(&key).filter(|t| follows(t)) else { return false };
        if self.is_covered(key) && !self.named_now(key) {
            // The bytes of the texture placed over it, which its own entries never show.
            self.marks.suspect(key, Suspect::Written);
            return true;
        }
        // One that waits for its first write or was written in place already goes on so. A kept
        // covered one never does: what it shows is not what its block holds.
        let kept = self.kept.contains(key);
        let hot = !kept && (t.hot_until == u64::MAX || t.hot_until != 0 && t.uploads > t.first_uploads);
        // Not one whose finest levels are gone: what is there now does not fill the copy it has,
        // which would keep the last picture ([`incoming::lost`]).
        let size = t.sync_size();
        let pools = self.host.memory();
        let short = pools.any_mapped(t.info.memory as u64, t.info.size as u64)
            && pools.mapped_len(t.info.memory as usize, size) < t.filled.held().min(size);
        if plain || t.blank && !kept || hot && !short || t.info.written_kind() || t.is_glyph_cache() || subresource::on() {
            // It is read whole again however it goes into the copy, and `hold` goes by that. Without
            // `swap.rs` such a texture gets a new copy now and then, which counts as well.
            if hot && !plain && self.incoming.swap.on {
                self.marks.shown(key, self.sync_serial);
            }
            return false;
        }
        if self.incoming.is_wished(key) {
            // Its memory is read for that already, or as soon as there is room for the new copy, but
            // work that names it is not to wait for other contents.
            self.incoming.rewritten(key);
            return true;
        }
        let bytes = t.host_bytes as usize;
        if !short && (self.marks.often(key, self.sync_serial) || !self.marks.beside(bytes, self.sync_serial)) {
            return false;
        }
        // With part of its memory missing it is read into the copy it has, as far as it goes; a
        // copy filled from more than that is left alone, as [`incoming::lost`] would.
        self.wish_changed(key) || short || !self.any_memory(key)
    }

    /// Whether some of the bytes texture `key` is read from are mapped.
    pub(super) fn any_memory(&self, key: usize) -> bool {
        self.textures.get(&key).is_some_and(|t| self.host.memory().any_mapped(t.info.memory as u64, t.sync_size() as u64))
    }

    /// The memory of texture `key` holds what its copy was read from after all.
    pub(super) fn found_same(&mut self, key: usize) {
        self.marks.zeros.remove(&key);
    }

    /// The host had no room for the new texture of `key`: the one it has is read into. If that is refused, for want of
    /// pages, a new one is asked for as soon as it is named, since nobody says when there is room again.
    pub(super) fn no_room(&mut self, key: usize) {
        done(9, 1);
        self.marks.not_refused(key);
        self.read_in_place(key);
    }

    /// The new contents of texture `key` go into the host texture it has, at the next sync.
    pub(super) fn read_in_place(&mut self, key: usize) {
        self.marks.plain.insert(key);
        watch(|w| w.dirty.insert(key));
    }

    /// The kept levels of texture `key` read as zeros while its copy has texels: pages just mapped,
    /// which the title is about to fill, or a texture it cleared. The copy is kept for a while,
    /// then the zeros are uploaded.
    pub(super) fn zeros_found(&mut self, key: usize) {
        let serial = self.sync_serial;
        let since = *self.marks.zeros.entry(key).or_insert(serial);
        if serial.saturating_sub(since) >= ZEROS_HOLD {
            self.marks.zeros.remove(&key);
            self.read_in_place(key);
        } else {
            self.marks.watch(key, serial);
        }
    }
}

#[cfg(test)]
#[path = "marks_tests.rs"]
pub(super) mod tests;

#[cfg(test)]
#[path = "review_tests.rs"]
mod review_tests;
