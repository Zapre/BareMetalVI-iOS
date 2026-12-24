//! Textures the title reads once and never again (`CS_CopyTile*`).
//!
//! The title keeps maps of the ground around the player that are made of tiles: the height of the
//! ground, the shape of the shore. When one of its streamed tiles is loaded, one small dispatch a mip
//! copies it into the map, with texel loads, and the title does not come back to it while the tile is
//! in the map. A copy the host took of that tile that is coarse, small or behind its memory at that
//! moment is not a blurred picture for a moment, as with any other texture: texel loads past the end
//! of a coarser copy read zeros, and the zeros stay in the map. With a shore map of zeros the water is
//! laid just under the ground, everywhere: the sea is gone for the picture and for what floats on it,
//! also after a checkpoint is loaded again.
//!
//! The tables of these dispatches are read when their submission is made, and what they show is made
//! whole and read from title memory before the submission runs, whatever the scans, the budget and the
//! turns of `swap.rs` would have it wait for ([`Title::keep_once_sources`]).
//!
//! What could not be made whole then (its pages were not there) is copied again as soon as it is, with
//! the title's own dispatch, as long as its table and constants still hold what they held
//! ([`Title::once_again`]).

#![cfg_attr(not(any(test, target_vendor = "apple")), allow(dead_code, unused_imports))]

use super::super::host::DescriptorBackend;
use super::super::list::{Cmd, NativeHeap, Root};
use super::marks::Suspect;
use super::{FastMap, NativeList, Title, watch};
use crate::descriptor::{View, view_records};
use baremetal_backend::resources::{HeapKind, PresentBackend};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// What a compute program does with the texture at the start of its table, if it is one of these.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reads {
    /// None of them.
    #[default]
    Often,
    /// A tile that is copied once.
    Tile,
    /// The coarse map of the whole world, in a tile's place until that is loaded.
    Fallback,
}

/// `CS_CopyTile2D`, `_Flipped` and `_Sampled`, and the same for 3D.
const TILES: [&str; 6] =
    ["947b28df8f05e62f", "5eee5e965fc3c828", "56de63980576591b", "cf05480789767d27", "0f37550d311ac016", "092477f92ea988af"];
/// `CS_CopyTile2D_FromFallback` and `CS_CopyTile3D_FromFallback`.
const FALLBACKS: [&str; 2] = ["8a4336adc37735ab", "60ea8638c33cac45"];

impl Reads {
    /// For the compute pipeline of this name, which has its shader's hash in it.
    pub(in crate::native) fn of(name: &str) -> Reads {
        let is = |hashes: &[&str]| hashes.iter().any(|h| name.contains(h));
        if !baremetal_core::switches::TILE_COPIES.on() {
            Reads::Often
        } else if is(&TILES) {
            Reads::Tile
        } else if is(&FALLBACKS) {
            Reads::Fallback
        } else {
            Reads::Often
        }
    }
}

/// Pictures in a row after which a pipeline's work counts as done anew in every picture. The painter of
/// the ground's pages runs in nine of ten while the camera moves.
const OFTEN: u16 = 256;
/// How far that is counted, and what a picture without the work takes away: now and then a submission
/// falls into the next picture's time.
const COUNTED: u16 = 2 * OFTEN;
const MISSED: u64 = 64;

/// In how many pictures a pipeline ran lately.
#[derive(Clone, Debug, Default)]
pub struct Runs {
    last: Cell<u64>,
    row: Cell<u16>,
}

impl Runs {
    /// The pipeline runs in picture `picture` (from 1 on): whether the result of its work is taken to be kept.
    pub(in crate::native) fn keeps(&self, picture: u64) -> bool {
        let last = self.last.replace(picture);
        if last != picture {
            let missed = if last == 0 { 0 } else { picture.saturating_sub(last + 1) };
            let less = missed.saturating_mul(MISSED).min(u64::from(COUNTED)) as u16;
            self.row.set(self.row.get().saturating_sub(less).saturating_add(1).min(COUNTED));
        }
        self.is_kept()
    }

    /// The same for work that is not in this picture's count: it was, and waits.
    pub(in crate::native) fn is_kept(&self) -> bool {
        self.row.get() < OFTEN
    }
}

/// The table such a dispatch bound: the texture it reads, the one it writes, its constants.
pub(in crate::native) type Table<B> = (Rc<NativeHeap<B>>, usize, Reads);
const ENTRIES: usize = 3;
/// Bytes of the constants: how many texels, the mip, where they go, and the fallback's scale.
const CONSTANTS: usize = 48;
/// Of these, the texel they go to.
const PLACE: std::ops::Range<usize> = 16..24;

/// Copies watched at a time.
const MOST: usize = 128;
/// Syncs a copy whose source was whole is watched, two or three pictures: its memory may be written
/// a moment late. Later the title may have another tile there.
const WATCHED: u64 = 64;
/// The same for one whose source was not.
const WATCHED_LACKING: u64 = 1024;
/// What a dispatch read whose source had no texture on the host at all: a view the title placed where
/// no page is mapped yet.
const NOTHING: (u64, u64, usize) = (0, 0, usize::MAX);
/// Syncs a source counts as named by the submission being made: its probes and its reads are one each.
const NAMED: u64 = 3;

/// Since the last line: sources named, those of them that had to be made whole or read again before
/// their submission (coarse, small, behind their memory, empty), copies made again, and copies that
/// lacked something and could not be.
static DONE: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

fn done(i: usize) {
    DONE[i].fetch_add(1, Relaxed);
}

/// Takes the counts, for the line of `marks.rs`.
pub(super) fn take_done() -> [u64; 7] {
    std::array::from_fn(|i| DONE[i].swap(0, Relaxed))
}

/// What the entries of a table hold: their records, and the constants the third one shows.
type Held = ([[u8; 12]; ENTRIES], Vec<u8>);

struct Copied<B: PresentBackend + DescriptorBackend> {
    /// The title's dispatch.
    cmd: Cmd<B>,
    table: (Rc<NativeHeap<B>>, usize),
    held: Held,
    source: usize,
    /// The copy of `source` it read: which host texture, which contents, the levels it left off.
    read: (u64, u64, usize),
    whole: bool,
    at: u64,
}

pub(in crate::native) struct Once<B: PresentBackend + DescriptorBackend> {
    /// The submission being made has such dispatches.
    named: bool,
    /// The sources of work whose result is kept, and the sync they are read for.
    sources: FastMap<usize, u64>,
    copied: Vec<Copied<B>>,
    /// The gate for all such work, whichever program it has.
    #[cfg(any(test, target_vendor = "apple"))]
    pub(super) keeps: super::keeps::Keeps<B>,
}

impl<B: PresentBackend + DescriptorBackend> Default for Once<B> {
    fn default() -> Self {
        Self {
            named: false,
            sources: FastMap::default(),
            copied: Vec::new(),
            #[cfg(any(test, target_vendor = "apple"))]
            keeps: Default::default(),
        }
    }
}

impl<B: PresentBackend + DescriptorBackend> Once<B> {
    /// Whether texture `key` is read once by the submission sync `serial` is for.
    pub(super) fn reads(&self, key: usize, serial: u64) -> bool {
        self.sources.get(&key).is_some_and(|&at| serial >= at && serial < at + NAMED)
    }

    /// Texture `key` is read by the submission of sync `stamp` whatever would have it wait.
    pub(super) fn read_out_of_turn(&mut self, key: usize, stamp: u64) {
        self.sources.insert(key, stamp);
    }

    /// How many things it remembers.
    #[cfg(test)]
    pub(super) fn remembered(&self) -> usize {
        self.sources.len() + self.copied.len() + self.keeps.remembered()
    }

    /// Those of syncs long before `stamp` are done with.
    pub(super) fn forget_before(&mut self, stamp: u64) {
        self.sources.retain(|_, at| stamp < *at + NAMED);
    }

    /// The sources of the watched copies that are among `suspects`: nearly always none.
    pub(super) fn watched_among(&self, suspects: &FastMap<usize, Suspect>) -> Vec<usize> {
        self.copied.iter().map(|c| c.source).filter(|source| suspects.contains_key(source)).collect()
    }
}

/// The table of `cmd` if it is a dispatch of one of the programs.
fn table_of<B: PresentBackend + DescriptorBackend>(cmd: &Cmd<B>) -> Option<Table<B>> {
    let Cmd::Dispatch { pso, root, .. } = cmd else { return None };
    let reads = pso.binding.as_ref()?.reads;
    if reads == Reads::Often {
        return None;
    }
    root.iter().find_map(|r| match r {
        Some(Root::Table(heap, at)) if heap.kind == HeapKind::Resource => Some((heap.clone(), *at, reads)),
        _ => None,
    })
}

/// The tables of the dispatches of these programs in `list`.
pub(in crate::native) fn tables_in<B: PresentBackend + DescriptorBackend>(list: &NativeList<B>, tables: &mut Vec<Table<B>>) {
    tables.extend(list.cmds.iter().filter_map(table_of));
}

#[cfg(any(test, target_vendor = "apple"))]
impl<B: PresentBackend + DescriptorBackend> Title<B> {
    /// The submission being made reads through `tables` what it does not read again: before its sync,
    /// so that this one makes the sources whole.
    pub(in crate::native) fn keep_once_sources(&mut self, tables: Vec<Table<B>>) {
        self.once.named = !tables.is_empty();
        if !self.once.named && self.once.copied.is_empty() {
            return;
        }
        let stamp = self.sync_serial.saturating_add(1);
        self.once.forget_before(stamp);
        // Bytes that arrive late are read as soon as they are heard of.
        for i in 0..self.once.copied.len() {
            let source = self.once.copied[i].source;
            self.heap_read.insert(source, stamp);
            if self.once.copied[i].read == NOTHING {
                let (heap, at) = self.once.copied[i].table.clone();
                if let Some((key, placed)) = self.view_at(&heap, at) {
                    self.make_for_heap_read(key, placed);
                }
            }
            if !self.once.copied[i].whole {
                self.make_whole(source, false);
            }
        }
        for (heap, at, reads) in tables {
            let Some((key, placed)) = self.view_at(&heap, at) else { continue };
            self.make_for_heap_read(key, placed);
            let owner = self.owner_of(key);
            let owner = self.sharing_object(owner).unwrap_or(owner);
            if self.once.sources.get(&owner) == Some(&stamp) {
                continue;
            }
            self.once.read_out_of_turn(owner, stamp);
            let last = self.heap_read.insert(owner, stamp);
            self.heap_read.insert(key, stamp);
            self.named_firsts += u64::from(last.is_none());
            done(0);
            self.count_lacking(owner);
            self.make_whole(owner, reads == Reads::Tile);
        }
    }

    /// The texture entry `at` of `heap` shows, and how it was placed.
    #[allow(clippy::type_complexity)]
    fn view_at(&self, heap: &NativeHeap<B>, at: usize) -> Option<(usize, Option<(u64, [u32; 14])>)> {
        let record = self.host.entry_record(heap, at);
        match view_records().get(record).ok()? {
            &View::Shader(resource, _) if resource != 0 => Some((resource, None)),
            View::Placed(false, res, d) if res[0] > 1 => {
                let address = u64::from(d[10]) | u64::from(d[11]) << 32;
                Some((super::placed_key(address, res), Some((address, *res))))
            }
            _ => None,
        }
    }

    /// Counts what the copy of texture `key` would have lacked.
    fn count_lacking(&self, key: usize) {
        let Some(t) = self.textures.get(&key) else { return done(4) };
        if t.kept_from_memory() {
        } else if t.uploads == 0 || t.blank {
            done(4);
        } else if self.shrunk.contains(&key) {
            done(2);
        } else if t.dropped > t.info.dropped_levels() {
            done(1);
        } else if self.marks.suspects.contains_key(&key) {
            done(3);
        }
    }

    /// The next sync asks for all the levels the pages of texture `key` hold; with `read` nothing puts
    /// that off, and they are read whatever was heard of them.
    pub(super) fn make_whole(&mut self, key: usize, read: bool) {
        let Some(t) = self.textures.get(&key) else { return };
        if t.kept_from_memory() || t.info.render_target() {
            return;
        }
        if t.uploads == 0 {
            self.unloaded.insert(key);
            return;
        }
        let coarse = t.dropped > t.info.dropped_levels();
        if read {
            // What waits for its turn would come too late, and is read again below.
            self.drop_waiting(key);
            self.incoming.ask_now(key);
        }
        self.restore_shrunk(key);
        if coarse && self.trimmed.contains(&key) {
            self.marks.finer.push(key);
        }
        if read || self.marks.suspects.contains_key(&key) {
            watch(|w| w.dirty.insert(key));
        }
    }

    /// Whether the copy of texture `key` is all its memory can give.
    fn is_whole(&self, key: usize) -> bool {
        !self.incoming.is_coming(key)
            && !self.shrunk.contains(&key)
            && !self.marks.suspects.contains_key(&key)
            && self.textures.get(&key).is_some_and(|t| t.kept_from_memory() || t.uploads > 0 && !t.blank && t.dropped <= t.info.dropped_levels())
    }

    fn held_by(&self, heap: &NativeHeap<B>, at: usize) -> Held {
        let records: [[u8; 12]; ENTRIES] = std::array::from_fn(|i| self.host.entry_record(heap, at + i));
        let shown = match view_records().get(records[2]) {
            Ok(&View::Constant(address, size)) => Some((address, size)),
            Ok(view) => self.host.view_buffer(view),
            _ => None,
        };
        let mut bytes = vec![0; shown.map_or(0, |s| (s.1 as usize).min(CONSTANTS))];
        if !shown.is_some_and(|(address, _)| super::bake::read_title_bytes(&self.host.memory(), address, &mut bytes)) {
            bytes.clear();
        }
        (records, bytes)
    }

    /// The submission being made runs `lists`: its copies are watched for a while.
    pub(in crate::native) fn watch_once<'a>(&mut self, lists: impl Iterator<Item = &'a NativeList<B>>)
    where
        B: 'a,
    {
        if !std::mem::take(&mut self.once.named) {
            return;
        }
        for cmd in lists.flat_map(|l| &l.cmds) {
            let Some((heap, at, reads)) = table_of(cmd) else { continue };
            let held = self.held_by(&heap, at);
            // An earlier copy into the same place is not made again over this one.
            self.once.copied.retain(|c| !same_place(&c.held, &held));
            if reads != Reads::Tile || held.1.len() < PLACE.end {
                continue;
            }
            let Some((key, _)) = self.view_at(&heap, at) else { continue };
            let owner = self.owner_of(key);
            let source = self.sharing_object(owner).unwrap_or(owner);
            let read = match self.textures.get(&source) {
                Some(t) if t.kept_from_memory() => continue,
                Some(t) => (t.serial, t.uploads, t.dropped),
                None => NOTHING,
            };
            if self.once.copied.len() >= MOST {
                self.once.copied.remove(0);
            }
            let whole = self.is_whole(source);
            self.once.copied.push(Copied { cmd: cmd.clone(), table: (heap, at), held, source, read, whole, at: self.sync_serial });
        }
    }

    /// One list with the copies whose source has other texels now than when they ran: the levels it
    /// lacked, or what its memory was given since. Run after the lists of the submission being made.
    pub(in crate::native) fn once_again(&mut self) -> Option<NativeList<B>> {
        if self.once.copied.is_empty() {
            return None;
        }
        let mut list = NativeList::default();
        let mut kept = Vec::new();
        for mut c in std::mem::take(&mut self.once.copied) {
            let read = match self.textures.get(&c.source) {
                Some(t) => (t.serial, t.uploads, t.dropped),
                None if c.read == NOTHING => NOTHING,
                None => continue,
            };
            // Not from a copy the budget made small since.
            let filled = read.1 > 0 && read.2 <= c.read.2 && !self.incoming.is_coming(c.source);
            if read != c.read && filled {
                if self.held_by(&c.table.0, c.table.1) != c.held {
                    done(6);
                    continue;
                }
                done(5);
                if list.cmds.is_empty() {
                    list.cmds.push(Cmd::Barrier);
                }
                list.cmds.push(c.cmd.clone());
                (c.read, c.whole) = (read, self.is_whole(c.source));
            }
            let most = if c.whole { WATCHED } else { WATCHED_LACKING };
            if self.sync_serial.saturating_sub(c.at) < most {
                kept.push(c);
            } else if !c.whole {
                done(6);
            }
        }
        self.once.copied = kept;
        if !list.cmds.is_empty() {
            list.cmds.push(Cmd::Barrier);
        }
        (!list.cmds.is_empty()).then_some(list)
    }
}

/// Whether two copies write the same texels: the same view of the map, from the same texel on.
fn same_place(a: &Held, b: &Held) -> bool {
    let to = |h: &Held| h.1.get(PLACE).map(<[u8]>::to_vec);
    a.0[1] == b.0[1] && to(a) == to(b)
}

#[cfg(test)]
#[path = "once_tests.rs"]
pub(super) mod tests;

#[cfg(test)]
#[path = "tile_names_tests.rs"]
mod tile_names_tests;
