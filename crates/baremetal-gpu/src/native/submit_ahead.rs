//! Two scans the submit thread makes before it encodes a submission, made by a helper thread while
//! the submission before is still being encoded (`BAREMETAL_SUBMIT_AHEAD`).
//!
//! The scans look through a submission's draws and dispatches for the heap entries a shader may take
//! textures from at indices in its constants ([`draws`], `textures/bake.rs`), and for the resources
//! its bound tables name ([`names`], `textures/names.rs`). Both only read: descriptor records, the
//! view table, and title memory. The commands of an executed list are fixed, and D3D12 has the title
//! leave alone what they read until the GPU is done with them, so a scan can be made as soon as the
//! submission is queued.
//!
//! **Plain in, plain out.** The helper never takes the title lock and never sees the backend's `Rc`s
//! and `RefCell`s. It works on [`ListWork`], a copy of what the scans need of a list, made by the
//! title's thread that executes it. What it gives back is numbers ([`Draws`], [`Names`]); the submit
//! thread turns them into textures under the lock, with the `Rc`s of its own lists.
//!
//! **What may change meanwhile**, and what tells ([`Read::still_true`], asked under the lock right
//! before a result is used):
//! - Mappings: the pool table logs every change with a generation. A change over a range that was
//!   read, or a log that does not reach back, refuses the result.
//! - A descriptor heap goes: [`Live`] numbers the heaps, and its lock, held while the helper reads,
//!   holds the release back. Memory the title placed a heap in stays the title's: as on the submit
//!   thread the kernel is asked once a scan whether it can be read, and it has to stay until the GPU
//!   is done with the submission. The GPU does not get the submission while the helper reads for it:
//!   the submit thread, when it does not want to wait for a scan, tells the helper to stop and waits
//!   until it has ([`Task::collect`]).
//! - A resource is released: the records of its views are asked again. [`Buffers`] tells which
//!   resources were registered as buffers, or no more, since the scan began.
//!
//! A refused result is dropped and the submit thread scans itself, as without the switch. It does the
//! same with what the helper has not begun, and with lists executed again without `Reset`.
//!
//! What nothing tells: a store into a constant or a record of a list that is already executed. The
//! rule above forbids it, and the submit thread's own scan reads those bytes at a time of its own
//! after the execute, too. `verify` makes both scans and says which submissions differ. Both read
//! more than the shaders do (4,096 bytes from each root constant buffer, 16 entries of each table),
//! and what lies behind the title may write for its next lists: [`judge`] tells that apart.

use super::descriptors::{decode, Decoded, Res};
use super::host::{named, DescriptorBackend};
use super::list::{Binding, StageHeapElem, StageTextureIndex, View as RootView, TEXTURE_INDEX_SLOTS};
use super::memory::PoolTable;
use super::submit_queue::Stamp;
use super::textures::{bake, switch};
use super::title::Title;
use crate::descriptor::{view_records, View};
use baremetal_backend::resources::PresentBackend;
use baremetal_core::fast_hash::{HashMap, HashSet};
use std::collections::VecDeque;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock, RwLockReadGuard};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Mode {
    Off,
    On,
    Verify,
}

/// `BAREMETAL_SUBMIT_AHEAD`. The plain scans follow the rules of `BAREMETAL_BAKE_SCAN_FAST=1` and trace no
/// draws (`BAREMETAL_TRACE_HEAP_DRAWS`): off without the one or with the other.
pub(super) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| match baremetal_core::switches::SUBMIT_AHEAD.value().as_str() {
        _ if bake::scan_fast_mode() != bake::FastMode::On || bake::heap_draw_trace_spec().is_some() => Mode::Off,
        "1" => Mode::On,
        "verify" => Mode::Verify,
        _ => Mode::Off,
    })
}

/// A part of a list's root entries or root words.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) struct Span {
    pub(super) start: u32,
    pub(super) len: u16,
}

impl Span {
    pub(super) fn range(self) -> Range<usize> {
        let s = self.start as usize;
        s..s + usize::from(self.len)
    }
}

/// A root parameter of a recorded draw or dispatch. A table is on the list's heap of that number.
#[derive(Clone, Copy)]
pub(super) enum FastRootEntry {
    None,
    View(u64),
    Table(u32, usize),
    Constants(Span),
}

/// What the scans need of an object the title lock guards, kept beside it ([`super::off_lock::TitleOwned`]).
pub(super) enum Facts {
    Heap(HeapFacts),
    /// `None`: a pipeline without a binding.
    Binding(Option<Arc<BindingFacts>>),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct HeapFacts {
    pub(super) start: u64,
    pub(super) count: usize,
    pub(super) resource: bool,
    /// The host made the heap's memory, so it is readable until the heap is released.
    pub(super) owned: bool,
}

/// What the scans need of a pipeline's [`Binding`].
#[derive(Default)]
pub(super) struct BindingFacts {
    /// A stage indexes the resource heap itself (`bake::is_heap_draw`).
    heap: bool,
    /// Root parameters that are constant buffers.
    constants: Vec<u8>,
    /// How far the shaders reach into a root parameter's table, where they say.
    reach: Vec<(u8, usize)>,
    /// Table entries `(root parameter, offset)` the pixel stage only reads: small ones are parameter buffers.
    parameters: Vec<(u8, u32)>,
    indices: Vec<StageTextureIndex>,
}

/// The least entries of a bound table a submission looks at (`NativeHost::TABLE_CHECK`).
const LEAST_REACH: usize = 16;

impl BindingFacts {
    pub(super) fn of(b: &Binding) -> Arc<Self> {
        let stages = || std::iter::once(b).chain(b.ps.as_deref());
        let wide = switch::on(switch::TABLE_TEXTURE_INDICES_FROM_VIEWS);
        let mut reach: Vec<(u8, usize)> = Vec::new();
        for &(slot, n) in stages().flat_map(|s| &s.table_entries) {
            match reach.iter_mut().find(|r| r.0 == slot) {
                Some(r) => r.1 = r.1.max(n),
                None => reach.push((slot, n)),
            }
        }
        let parameters = b.ps_heap_access.iter().flat_map(|a| &a.bounded).filter_map(|e| match e {
            StageHeapElem::Table { slot, offset, writes: false } => Some((*slot, *offset)),
            _ => None,
        });
        Arc::new(Self {
            heap: bake::is_heap_draw(b),
            constants: stages().flat_map(|s| &s.views).filter(|v| v.1 == RootView::Cbv).map(|v| v.0).collect(),
            reach,
            parameters: parameters.collect(),
            indices: stages()
                .flat_map(|s| &s.texture_indices)
                .filter(|s| (wide || !s.wide) && switch::on(switch::TABLE_TEXTURE_INDICES))
                .copied()
                .collect(),
        })
    }

    /// The entries of the table at root parameter `slot` a submission looks at.
    fn reach(&self, slot: usize) -> usize {
        self.reach.iter().find(|r| usize::from(r.0) == slot).map_or(LEAST_REACH, |r| r.1.max(LEAST_REACH))
    }

    fn is_constants(&self, slot: usize) -> bool {
        self.constants.iter().any(|&s| usize::from(s) == slot)
    }

    fn is_parameters(&self, slot: usize, offset: usize) -> bool {
        self.parameters.iter().any(|&(s, o)| usize::from(s) == slot && o as usize == offset)
    }

    /// [`Self::is_parameters`] of the first 64 offsets below `len`.
    fn parameters_mask(&self, slot: usize, len: usize) -> u64 {
        self.parameters
            .iter()
            .filter(|&&(s, o)| usize::from(s) == slot && (o as usize) < len.min(64))
            .fold(0, |mask, &(_, o)| mask | 1 << o)
    }
}

pub(super) const NONE: u32 = u32::MAX;

/// Commands that follow one another with the same pipeline, roots and heap.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Piece {
    pub(super) dispatch: bool,
    /// The list's compute or graphics pipeline of that number.
    pub(super) pipe: u32,
    /// The list's heap bound as its resource heap, or [`NONE`].
    pub(super) heap: u32,
    pub(super) roots: Span,
}

/// What the scans need of a list, copied when it is executed.
#[derive(Default)]
pub(super) struct ListWork {
    pub(super) heaps: Vec<Option<HeapFacts>>,
    pub(super) compute: Vec<Option<Arc<BindingFacts>>>,
    pub(super) graphics: Vec<Option<Arc<BindingFacts>>>,
    pub(super) roots: Vec<FastRootEntry>,
    pub(super) words: Vec<u32>,
    pub(super) pieces: Vec<(Piece, u32)>,
}

impl ListWork {
    /// The next command, in the order recorded.
    pub(super) fn add(&mut self, piece: Piece) {
        match self.pieces.last_mut() {
            Some((last, n)) if *last == piece => *n += 1,
            _ => self.pieces.push((piece, 1)),
        }
    }

    fn binding(&self, piece: &Piece) -> Option<&BindingFacts> {
        let pipes = if piece.dispatch { &self.compute } else { &self.graphics };
        pipes.get(piece.pipe as usize)?.as_deref()
    }
}

/// Where the buffers behind buffer views lie: a copy of the host's registered buffers for the helper.
/// It changes under the title lock.
#[derive(Default)]
pub(super) struct Buffers(RwLock<Registered>);

#[derive(Default)]
struct Registered {
    by_key: HashMap<usize, Res<()>>,
    changes: u64,
    /// The resources of the last [`Buffers::LOG`] changes.
    changed: VecDeque<usize>,
}

impl Buffers {
    const LOG: usize = 1024;

    /// Resource `key` is a buffer of `(address, bytes)` from now on, or none.
    pub(super) fn set(&self, key: usize, lies: Option<(u64, u64)>) {
        let mut r = self.0.write().unwrap_or_else(|e| e.into_inner());
        if r.lies(key) == lies {
            return;
        }
        match lies {
            Some((addr, len)) => r.by_key.insert(key, Res::Buffer(addr, len)),
            None => r.by_key.remove(&key),
        };
        r.changes += 1;
        if r.changed.len() == Self::LOG {
            r.changed.pop_front();
        }
        r.changed.push_back(key);
    }

    fn read(&self) -> RwLockReadGuard<'_, Registered> {
        self.0.read().unwrap_or_else(|e| e.into_inner())
    }
}

impl Registered {
    fn lies(&self, key: usize) -> Option<(u64, u64)> {
        match self.by_key.get(&key) {
            Some(Res::Buffer(addr, len)) => Some((*addr, *len)),
            _ => None,
        }
    }

    /// The resources of the changes after the first `n`. None: the log does not reach back.
    fn changed_since(&self, n: u64) -> Option<impl Iterator<Item = usize> + '_> {
        let new = (self.changes - n) as usize;
        (new <= self.changed.len()).then(|| self.changed.iter().rev().take(new).copied())
    }
}

/// What the scans read besides the lists.
pub(super) struct Env {
    pub(super) memory: Arc<PoolTable>,
    /// `NativeHost::guest_descriptors_on`.
    pub(super) guest: bool,
    pub(super) buffers: Arc<Buffers>,
    /// Whether all of `(address, bytes)` can be read now ([`super::readable`]).
    pub(super) readable: fn(u64, u64) -> bool,
}

/// The title's resource heaps, `(first entry, entries, number)`. The helper holds the lock while it
/// reads them.
struct Live {
    heaps: Vec<(u64, usize, u64)>,
    next: u64,
}

static LIVE: RwLock<Live> = RwLock::new(Live { heaps: Vec::new(), next: 1 });

fn live() -> RwLockReadGuard<'static, Live> {
    LIVE.read().unwrap_or_else(|e| e.into_inner())
}

/// The title made a resource heap of `count` entries.
pub(super) fn heap_made(start: u64, count: usize) {
    let mut live = LIVE.write().unwrap_or_else(|e| e.into_inner());
    let number = live.next;
    live.next += 1;
    live.heaps.push((start, count, number));
}

/// The title releases the heap: returns once the helper reads it no more.
pub(super) fn heap_gone(start: u64) {
    LIVE.write().unwrap_or_else(|e| e.into_inner()).heaps.retain(|h| h.0 != start);
}

impl Live {
    fn number(&self, heap: &HeapFacts) -> Option<u64> {
        self.heaps.iter().find(|h| h.0 == heap.start && h.1 == heap.count).map(|h| h.2)
    }
}

type Record = [u8; 12];

/// What a scan read, to ask whether it would read the same now.
#[derive(Default)]
struct Read {
    /// The pool table's generation before the first read.
    mapping: u64,
    /// The title memory read, sorted and merged once the scan is done, and the heaps the title placed.
    ranges: Vec<(usize, usize)>,
    heaps: Vec<u64>,
    /// Released resources and created ones so far ([`crate::resource::object_epoch`]).
    objects: u64,
    /// Records whose views have to be there still: those that show a resource's buffer, and one of
    /// each resource named.
    records: Vec<Record>,
    /// The resources looked up in [`Buffers`], sorted once the scan is done, and its changes before the
    /// first look.
    asked: Vec<usize>,
    registered: u64,
    /// Some memory read is no pool's.
    outside: bool,
}

impl Read {
    fn begin(env: &Env) -> Self {
        let registered = env.buffers.read().changes;
        Self { mapping: env.memory.generation(), objects: crate::resource::object_epoch(), registered, ..Self::default() }
    }

    /// The scan is about to read `heap`; none if it may not.
    fn heap(&mut self, env: &Env, live: &Live, heap: &HeapFacts) -> Option<()> {
        let number = live.number(heap)?;
        if !self.heaps.contains(&number) {
            if !heap.owned {
                let bytes = heap.count as u64 * STEP;
                if !(env.readable)(heap.start, bytes) {
                    return None;
                }
                self.range(heap.start, bytes as usize);
            }
            self.heaps.push(number);
        }
        Some(())
    }

    fn range(&mut self, addr: u64, len: usize) {
        if let Ok(addr) = usize::try_from(addr) {
            self.ranges.push((addr, addr.saturating_add(len)));
        }
    }

    fn seal(&mut self) {
        // The submit thread searches it once for each buffer that came or went since, under the lock.
        self.asked.sort_unstable();
        self.asked.dedup();
        self.ranges.sort_unstable();
        self.ranges.dedup_by(|next, last| {
            let joins = next.0 <= last.1;
            if joins {
                last.1 = last.1.max(next.1);
            }
            joins
        });
    }

    /// Whether nothing the scan read has changed since, as far as anything tells (the module's notes).
    fn still_true(&self, memory: &PoolTable, buffers: &Buffers) -> bool {
        if memory.generation() != self.mapping {
            let Some(changed) = memory.changed_since(self.mapping) else { return false };
            if meet(&changed, &self.ranges) {
                return false;
            }
        }
        // Memory of no pool belongs to a resource, which may be the one released.
        if self.outside && crate::resource::object_epoch() != self.objects {
            return false;
        }
        // Also with no resource released since: the epoch counts a release before its views go.
        let views = view_records();
        if !self.records.iter().all(|r| views.get(*r).is_ok()) {
            return false;
        }
        drop(views);
        if !buffers.read().changed_since(self.registered).is_some_and(|mut new| !new.any(|key| self.asked.binary_search(&key).is_ok())) {
            return false;
        }
        let live = live();
        self.heaps.iter().all(|n| live.heaps.iter().any(|h| h.2 == *n))
    }
}

/// Whether two sorted lists of ranges, each apart from the next, share a byte.
fn meet(a: &[(usize, usize)], b: &[(usize, usize)]) -> bool {
    let (mut i, mut j) = (0, 0);
    while let (Some(x), Some(y)) = (a.get(i), b.get(j)) {
        if x.0 < y.1 && y.0 < x.1 {
            return true;
        }
        if x.1 <= y.1 { i += 1 } else { j += 1 }
    }
    false
}

/// The buffer a record's view shows, as `bake.rs` takes it.
#[derive(Clone, Copy)]
enum Shown {
    Constant(u64, u32),
    /// `true`: a shader-resource view.
    Buffer(u64, u32, bool),
    Neither,
}

/// What the helper keeps from one submission to the next.
#[derive(Default)]
pub(super) struct Memo {
    /// By ticket.
    views: HashMap<u64, Known>,
    /// The resource objects of the views that are of one, with the views' records.
    objects: Vec<(usize, Record)>,
    /// The epoch of resources and the changes of [`Buffers`] these are of.
    of: (u64, u64),
    scans: u32,
    buf: Vec<u8>,
    tables: Vec<(u64, usize, usize)>,
}

/// A view the helper looked up.
#[derive(Clone, Copy)]
struct Known {
    shown: Shown,
    /// Its place in [`Memo::objects`], or [`NONE`].
    object: u32,
    /// The last scan that went by it.
    scan: u32,
}

/// The candidate entries of one heap that one kind of work names.
pub(super) struct Found {
    /// The first command that names the heap: its list, and its heap and pipeline in that list.
    pub(super) list: u32,
    pub(super) heap: u32,
    pub(super) pipe: u32,
    pub(super) dispatch: bool,
    pub(super) commands: u64,
    pub(super) indices: Vec<usize>,
}

/// [`draws`]' result.
pub(super) struct Draws {
    /// The lists scanned. The others are the submit thread's.
    pub(super) covered: Vec<bool>,
    pub(super) found: Vec<Found>,
    read: Read,
}

/// [`names`]' result.
pub(super) struct Names {
    pub(super) covered: Vec<bool>,
    /// Placed textures, and the resource objects that are not registered as buffers.
    pub(super) keys: HashSet<usize>,
    /// What was gone over, for the look at it as the work is encoded (`NativeHost::walked_ahead`).
    pub(super) tables: Vec<(u64, usize, usize)>,
    pub(super) tickets: Box<named::Tickets>,
    read: Read,
}

impl Draws {
    pub(super) fn still_true(&self, memory: &PoolTable, buffers: &Buffers) -> bool {
        self.read.still_true(memory, buffers)
    }
}

impl Names {
    pub(super) fn still_true(&self, memory: &PoolTable, buffers: &Buffers) -> bool {
        self.read.still_true(memory, buffers)
    }
}

/// Bytes of a resource heap's entry.
const STEP: u64 = 32;

/// The most entries gone over before a scan asks again whether to stop. The view table is held for no
/// more of them either (`BAREMETAL_VIEW_TABLE=lock`).
const LOOK: usize = 256;

/// The record and the check word of the entry at `handle`.
///
/// # Safety
/// `handle` is an entry of a heap in [`Live`], whose lock is held.
unsafe fn head(handle: u64) -> (Record, u32) {
    // SAFETY: the caller's. Volatile: the title may store there.
    let b = unsafe { (handle as *const [u8; 16]).read_volatile() };
    (b[..12].try_into().expect("12 bytes"), u32::from_le_bytes(b[12..].try_into().expect("4 bytes")))
}

fn ticket(record: &Record) -> u64 {
    u64::from_ne_bytes(record[4..].try_into().expect("8 bytes"))
}

/// The tables bound by draws and dispatches: `(heap's first entry, from, to)`. `None`: one is on a heap that
/// may not be read here, or told to `stop`.
fn tables(env: &Env, live: &Live, lists: &[Option<ListWork>], out: &mut Vec<(u64, usize, usize)>, read: &mut Read, stop: &dyn Fn() -> bool) -> Option<()> {
    out.clear();
    for list in lists.iter().flatten() {
        for (n, (piece, _)) in list.pieces.iter().enumerate() {
            if n % LOOK == 0 && stop() {
                return None;
            }
            let binding = list.binding(piece);
            for (slot, root) in list.roots[piece.roots.range()].iter().enumerate() {
                let &FastRootEntry::Table(heap, at) = root else { continue };
                let heap = list.heaps[heap as usize].as_ref()?;
                let end = (at + binding.map_or(LEAST_REACH, |b| b.reach(slot))).min(heap.count);
                if !heap.resource || at >= end || out.last() == Some(&(heap.start, at, end)) {
                    continue;
                }
                read.heap(env, live, heap)?;
                out.push((heap.start, at, end));
            }
        }
    }
    out.sort_unstable();
    out.dedup_by(|next, last| {
        let joins = next.0 == last.0 && next.1 <= last.2;
        if joins {
            last.2 = last.2.max(next.2);
        }
        joins
    });
    Some(())
}

/// The resources the tables bound by `lists`' draws and dispatches name
/// (`NativeHost::resources_named_from_tables`). `None`: told to `stop`, or a heap may not be read.
pub(super) fn names(env: &Env, lists: &[Option<ListWork>], memo: &mut Memo, stop: &dyn Fn() -> bool) -> Option<Names> {
    let mut read = Read::begin(env);
    let live = live();
    tables(env, &live, lists, &mut memo.tables, &mut read, stop)?;
    let (mut keys, mut objects) = (HashSet::default(), HashMap::<usize, Record>::default());
    let mut tickets: Box<named::Tickets> = Box::new([0; _]);
    // Tables that touch are one range by now, which may be most of what the title has bound.
    let parts = |&(heap, start, end): &(u64, usize, usize)| (start..end).step_by(LOOK).map(move |at| (heap, at, end.min(at + LOOK)));
    for (heap, start, end) in memo.tables.iter().flat_map(parts) {
        if stop() {
            return None;
        }
        let views = view_records();
        for index in start..end {
            let handle = heap + index as u64 * STEP;
            // SAFETY: `tables` found the heap in `live`, whose lock is held, and `index` is below its count.
            let (record, check) = unsafe { head(handle) };
            // SAFETY: as above; the check word stands for the entry's other 16 bytes.
            if &record[..4] != b"vVIE" || env.guest && unsafe { is_guest(handle, check) } {
                continue;
            }
            let ticket = ticket(&record);
            let seen = &mut tickets[named::place(ticket)];
            if ticket != 0 && std::mem::replace(seen, ticket) == ticket {
                continue;
            }
            match views.get(record) {
                Ok(View::Shader(key, _) | View::Unordered(key, ..)) => {
                    objects.entry(*key).or_insert(record);
                }
                Ok(View::Placed(_, res, d)) if res[0] > 1 => {
                    keys.insert(super::textures::placed_key(u64::from(d[10]) | u64::from(d[11]) << 32, res));
                }
                _ => {}
            }
        }
    }
    drop(live);
    // What follows takes about as long as a few hundred entries more.
    if stop() {
        return None;
    }
    read.records.extend(objects.values().copied());
    read.asked.extend(objects.keys().copied());
    let buffers = env.buffers.read();
    keys.extend(objects.into_keys().filter(|&key| buffers.lies(key).is_none()));
    drop(buffers);
    read.seal();
    let covered = lists.iter().map(Option::is_some).collect();
    Some(Names { covered, keys, tables: memo.tables.clone(), tickets, read })
}

/// Whether the entry at `handle` holds a buffer descriptor of the title's own form.
///
/// # Safety
/// As [`head`].
unsafe fn is_guest(handle: u64, check: u32) -> bool {
    // SAFETY: the entry's last 16 bytes.
    check != 0 && check == baremetal_backend::guest_descriptor::check_word(&unsafe { ((handle + 16) as *const [u8; 16]).read_volatile() })
}

/// What one kind of work named in one heap so far.
struct Part {
    found: Found,
    heap: HeapFacts,
    bits: Vec<u64>,
    buffers: HashSet<(u64, usize)>,
    words: HashSet<u64>,
    /// Tables of up to 64 entries, with the parameter offsets looked at.
    tables: HashMap<(u64, usize, usize), u64>,
    long_tables: HashSet<(u64, usize, usize, u64)>,
    /// Tickets looked at: anywhere, and as a parameter buffer, which covers both. A draw's tables are its
    /// own but show the same views. A ticket another one pushed out is only looked up again. 0 is none.
    done: Box<[[u64; DONE]; 2]>,
}

const DONE: usize = 1024;

impl Part {
    /// Whether the view of `ticket` was looked at before, from now on it was.
    fn repeats(&mut self, ticket: u64, parameters: bool) -> bool {
        let at = (ticket ^ ticket >> 10) as usize % DONE;
        let [anywhere, both] = &mut *self.done;
        ticket != 0 && (both[at] == ticket || std::mem::replace(if parameters { &mut both[at] } else { &mut anywhere[at] }, ticket) == ticket)
    }
}

struct Scan<'a> {
    env: &'a Env,
    live: &'a Live,
    memo: &'a mut Memo,
    read: Read,
    /// By entry address, and whether a constant buffer view will do.
    raw: HashMap<(u64, bool), Option<(u64, u32)>>,
    stop: &'a dyn Fn() -> bool,
}

/// The heap entries `lists`' draws and dispatches may take textures from at indices in their
/// constants (`HeapDrawScan::visit`, the fast scan). `None` as with [`names`].
pub(super) fn draws(env: &Env, lists: &[Option<ListWork>], memo: &mut Memo, stop: &dyn Fn() -> bool) -> Option<Draws> {
    let read = Read::begin(env);
    memo.begin((read.objects, read.registered));
    let live = live();
    let mut scan = Scan { env, live: &live, memo, read, raw: HashMap::default(), stop };
    let mut parts: Vec<Part> = Vec::new();
    for (i, list) in lists.iter().enumerate() {
        let Some(list) = list else { continue };
        for (piece, times) in &list.pieces {
            let Some(binding) = list.binding(piece).filter(|b| b.heap) else { continue };
            if piece.heap == NONE {
                continue;
            }
            if stop() {
                return None;
            }
            let heap = list.heaps[piece.heap as usize]?;
            let at = parts.iter().position(|p| p.found.dispatch == piece.dispatch && p.heap.start == heap.start);
            let at = at.unwrap_or_else(|| {
                let found = Found { list: i as u32, heap: piece.heap, pipe: piece.pipe, dispatch: piece.dispatch, commands: 0, indices: Vec::new() };
                parts.push(Part {
                    found,
                    heap,
                    bits: vec![0; heap.count.div_ceil(64)],
                    buffers: HashSet::default(),
                    words: HashSet::default(),
                    tables: HashMap::default(),
                    long_tables: HashSet::default(),
                    done: Box::new([[0; DONE]; 2]),
                });
                parts.len() - 1
            });
            let part = &mut parts[at];
            part.found.commands += u64::from(*times);
            scan.visit(list, binding, &list.roots[piece.roots.range()], part)?;
        }
    }
    let mut read = scan.read;
    drop(live);
    read.seal();
    let covered = lists.iter().map(Option::is_some).collect();
    Some(Draws { covered, found: parts.into_iter().map(|p| p.found).collect(), read })
}

impl Memo {
    /// As `HeapDrawScan::clear_reuse_with_maps`: what a ticket shows stays until a resource comes or
    /// goes, or is registered.
    fn begin(&mut self, of: (u64, u64)) {
        self.scans = self.scans.wrapping_add(1);
        if self.of != of || self.views.len() > 32_768 || self.scans == 0 {
            self.views.clear();
            self.objects.clear();
            self.of = of;
        }
    }
}

impl Scan<'_> {
    fn visit(&mut self, list: &ListWork, binding: &BindingFacts, roots: &[FastRootEntry], part: &mut Part) -> Option<()> {
        for source in &binding.indices {
            self.follow(list, roots, source, part)?;
        }
        for (slot, root) in roots.iter().enumerate() {
            match *root {
                FastRootEntry::Constants(words) => {
                    for &word in &list.words[words.range()] {
                        bake::push_bit_index(word as usize, &mut part.found.indices, &mut part.bits, part.heap.count);
                    }
                }
                FastRootEntry::View(at) if at != 0 && binding.is_constants(slot) => {
                    self.words_of(part, at, bake::CBV_BYTES, true);
                }
                FastRootEntry::Table(heap, at) => {
                    let heap = list.heaps[heap as usize]?;
                    if heap.resource {
                        self.table(binding, slot, &heap, at, part)?;
                    }
                }
                _ => {}
            }
        }
        Some(())
    }

    /// The buffers a bound table names: constants, and the small ones the pixel stage only reads.
    fn table(&mut self, binding: &BindingFacts, slot: usize, heap: &HeapFacts, at: usize, part: &mut Part) -> Option<()> {
        let end = (at + binding.reach(slot)).min(heap.count);
        let len = end.saturating_sub(at);
        let mask = binding.parameters_mask(slot, len);
        // Only the parameter offsets not looked at yet: the constants were the first time.
        let mut only = u64::MAX;
        if len <= 64 {
            match part.tables.entry((heap.start, at, end)) {
                std::collections::hash_map::Entry::Occupied(mut seen) => {
                    only = mask & !*seen.get();
                    if only == 0 {
                        return Some(());
                    }
                    *seen.get_mut() |= only;
                }
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert(mask);
                }
            }
        } else if !part.long_tables.insert((heap.start, at, end, mask)) {
            return Some(());
        }
        if len == 0 {
            return Some(());
        }
        self.read.heap(self.env, self.live, heap)?;
        let mut views = view_records();
        for offset in 0..len {
            if offset % LOOK == LOOK - 1 {
                drop(views);
                if (self.stop)() {
                    return None;
                }
                views = view_records();
            }
            if offset < 64 && only >> offset & 1 == 0 {
                continue;
            }
            let handle = heap.start + (at + offset) as u64 * STEP;
            // SAFETY: `Read::heap` found it in `Live`, whose lock is held; `at + offset` is below its count.
            let (record, check) = unsafe { head(handle) };
            if &record[..4] != b"vVIE" {
                continue;
            }
            let parameters = if offset < 64 { mask >> offset & 1 != 0 } else { binding.is_parameters(slot, offset) };
            // SAFETY: as above.
            if self.env.guest && let Some((addr, size, constant)) = unsafe { bake::decode_guest_buf(handle, check) } {
                if constant {
                    self.words_of(part, addr, size.min(bake::CBV_BYTES as u64) as usize, false);
                } else if parameters && size <= bake::SBUF_BYTES as u64 {
                    self.words_of(part, addr, size as usize, false);
                }
                continue;
            }
            if part.repeats(ticket(&record), parameters) {
                continue;
            }
            match self.shown(&views, record) {
                Shown::Constant(addr, size) => self.words_of(part, addr, (size as usize).min(bake::CBV_BYTES), false),
                Shown::Buffer(addr, size, _) if parameters && size as usize <= bake::SBUF_BYTES => {
                    self.words_of(part, addr, size as usize, false);
                }
                _ => {}
            }
        }
        Some(())
    }

    /// The buffer `record` shows (`NativeHost::view_buffer_with_resources`, the constant views apart).
    fn shown(&mut self, views: &crate::descriptor::ViewRecords, record: Record) -> Shown {
        if let Some(known) = self.memo.views.get_mut(&ticket(&record)) {
            let shown = known.shown;
            if std::mem::replace(&mut known.scan, self.memo.scans) != self.memo.scans && known.object != NONE {
                let (key, record) = self.memo.objects[known.object as usize];
                self.goes_by(key, record, shown);
            }
            return shown;
        }
        let Ok(view) = views.get(record) else { return Shown::Neither };
        let shown = |decoded: Option<Decoded>, srv| match decoded {
            Some(Decoded::Buffer { addr, size }) if addr != 0 && size != 0 => Shown::Buffer(addr, size, srv),
            _ => Shown::Neither,
        };
        let got = match view {
            &View::Constant(addr, size) if addr != 0 && size != 0 => Shown::Constant(addr, size),
            View::Shader(key, _) | View::Unordered(key, ..) if *key != 0 => {
                let got = shown(decode(view, &self.env.buffers.read().by_key), matches!(view, View::Shader(..)));
                let known = Known { shown: got, object: self.memo.objects.len() as u32, scan: self.memo.scans };
                self.memo.objects.push((*key, record));
                self.memo.views.insert(ticket(&record), known);
                self.goes_by(*key, record, got);
                return got;
            }
            _ => shown(decode::<(), _>(view, &HashMap::default()), matches!(view, View::Shader(..) | View::Placed(false, ..))),
        };
        self.memo.views.insert(ticket(&record), Known { shown: got, object: NONE, scan: self.memo.scans });
        got
    }

    /// The scan goes by what the view `record` names of resource `key` shows. One that shows no buffer
    /// shows none either once it is gone.
    fn goes_by(&mut self, key: usize, record: Record, shown: Shown) {
        self.read.asked.push(key);
        if !matches!(shown, Shown::Neither) {
            self.read.records.push(record);
        }
    }

    /// Every word of `len` bytes at `addr` that could be an entry of the part's heap.
    fn words_of(&mut self, part: &mut Part, addr: u64, len: usize, first_256: bool) {
        if addr == 0 || len == 0 || !part.buffers.insert((addr, len)) {
            return;
        }
        self.read.range(addr, len);
        let count = part.heap.count;
        let (indices, bits) = (&mut part.found.indices, &mut part.bits);
        // SAFETY: (in `scan_ptr_words`) the closure runs with the pool held in place, `len` bytes from `ptr`.
        let mapped = self.env.memory.with_linear_mapping(addr, len as u64, |_, ptr, _| bake::scan_ptr_words(ptr, len, count, indices, bits));
        if mapped.is_none() {
            self.read.outside = true;
            let n = bake::read_buffer(&self.env.memory, &mut self.memo.buf, addr, len, first_256);
            bake::scan_slice_words(&self.memo.buf[..n], count, indices, bits);
        }
    }

    fn word(&mut self, addr: u64) -> Option<[u8; 4]> {
        self.read.range(addr, 4);
        let mut word = [0; 4];
        // SAFETY: the closure runs with the pool held in place, four bytes from `ptr`.
        let mapped = self.env.memory.with_linear_mapping(addr, 4, |_, ptr, _| word = unsafe { ptr.cast::<[u8; 4]>().read_volatile() });
        if mapped.is_none() {
            self.read.outside = true;
            return bake::read_title_bytes(&self.env.memory, addr, &mut word).then_some(word);
        }
        Some(word)
    }

    /// The raw buffer view in entry `entry` of the table at root parameter `slot`: its address and size.
    #[allow(clippy::option_option)] // outer: the heap may not be read
    fn raw_view(&mut self, list: &ListWork, roots: &[FastRootEntry], slot: u8, entry: u32, constant: bool) -> Option<Option<(u64, u32)>> {
        let Some(&FastRootEntry::Table(heap, start)) = roots.get(usize::from(slot)) else { return Some(None) };
        let heap = list.heaps[heap as usize]?;
        let entry = start.checked_add(entry as usize).filter(|&e| heap.resource && e < heap.count);
        let Some(entry) = entry else { return Some(None) };
        self.read.heap(self.env, self.live, &heap)?;
        let handle = heap.start + entry as u64 * STEP;
        if let Some(&known) = self.raw.get(&(handle, constant)) {
            return Some(known);
        }
        // SAFETY: `Read::heap` found it in `Live`, whose lock is held; `entry` is below its count.
        let (record, _) = unsafe { head(handle) };
        let shown = if &record[..4] == b"vVIE" { self.shown(&view_records(), record) } else { Shown::Neither };
        let raw = match shown {
            Shown::Constant(addr, size) if constant => Some((addr, size)),
            Shown::Buffer(addr, size, true) => Some((addr, size)),
            _ => None,
        };
        self.raw.insert((handle, constant), raw);
        Some(raw)
    }

    /// The texture indices `source` names in a raw buffer (`bake::resolve_texture_index_source`).
    fn follow(&mut self, list: &ListWork, roots: &[FastRootEntry], source: &StageTextureIndex, part: &mut Part) -> Option<()> {
        let base = match source.base_view {
            None => match roots.get(usize::from(source.constants)) {
                Some(FastRootEntry::Constants(words)) => list.words[words.range()].get(source.dword as usize).copied(),
                _ => None,
            },
            Some((slot, entry)) => self.raw_view(list, roots, slot, entry, true)?.and_then(|(addr, size)| {
                let at = source.dword.checked_mul(4)?;
                let inside = at.checked_add(4)? <= size;
                let addr = addr.checked_add(u64::from(at)).filter(|_| inside)?;
                self.word(addr).map(u32::from_le_bytes)
            }),
        };
        let Some(base) = base else { return Some(()) };
        let Some((addr, size)) = self.raw_view(list, roots, source.table, source.entry, false)? else { return Some(()) };
        let slots = if source.stride == 0 { 1 } else { TEXTURE_INDEX_SLOTS };
        for slot in 0..slots {
            let offset = (base & source.mask).wrapping_add(source.byte_offset.wrapping_add(slot.wrapping_mul(source.stride)));
            if offset.checked_add(4).is_none_or(|end| end > size) {
                break;
            }
            let Some(address) = addr.checked_add(u64::from(offset)) else { break };
            if part.words.insert(address) && let Some(word) = self.word(address) {
                bake::push_bit_index(bake::texture_index(word), &mut part.found.indices, &mut part.bits, part.heap.count);
            }
        }
        Some(())
    }
}

/// One scan of one submission: the helper's until the submit thread wants it.
struct Task<T> {
    state: Mutex<State<T>>,
    done: Condvar,
    /// Tells the helper to give the scan up.
    stop: AtomicBool,
    /// The helper has it while it reads for the scan. A lock and not a flag: Darwin lends the owner
    /// of a mutex the priority of a thread that waits for it.
    reading: Mutex<()>,
}

enum State<T> {
    Open,
    Running,
    /// `None`: the helper gave up.
    Done(Option<T>),
    /// The submit thread has been here.
    Closed,
}

impl<T> Task<T> {
    fn new() -> Self {
        Self { state: Mutex::new(State::Open), done: Condvar::new(), stop: AtomicBool::new(false), reading: Mutex::new(()) }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn is_open(&self) -> bool {
        matches!(*self.state(), State::Open)
    }

    /// Makes the scan unless the submit thread was here first.
    fn run(&self, scan: impl FnOnce(&AtomicBool) -> Option<T>) {
        {
            let mut state = self.state();
            if !matches!(*state, State::Open) {
                return;
            }
            *state = State::Running;
        }
        let made = {
            let _reading = self.reading.lock().unwrap_or_else(|e| e.into_inner());
            // Told to stop before the lock was taken: the submit thread is past [`Self::collect`].
            if self.stop.load(Ordering::Relaxed) { None } else { scan(&self.stop) }
        };
        let mut state = self.state();
        if matches!(*state, State::Running) {
            *state = State::Done(made);
            self.done.notify_one();
        }
    }

    /// The result, waited for up to `patience` if the helper is at it. The task is over either way,
    /// and the helper reads nothing for it any more once this returns.
    fn collect(&self, patience: Duration) -> Got<T> {
        let mut state = self.state();
        let until = Instant::now() + patience;
        while matches!(*state, State::Running) {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            state = self.done.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        match std::mem::replace(&mut *state, State::Closed) {
            State::Done(made) => Got::Made(made),
            State::Running => {
                drop(state);
                self.stop.store(true, Ordering::Relaxed);
                drop(self.reading.lock().unwrap_or_else(|e| e.into_inner()));
                Got::Late
            }
            State::Open | State::Closed => Got::NotBegun,
        }
    }
}

enum Got<T> {
    Made(Option<T>),
    Late,
    NotBegun,
}

/// A submission that waits for the submit thread.
pub(super) struct Ahead {
    /// The first of its recordings, which no other submission has.
    stamp: Stamp,
    lists: Vec<Option<ListWork>>,
    draws: Task<Draws>,
    names: Task<Names>,
}

impl Ahead {
    pub(super) fn new(stamp: Stamp, lists: Vec<Option<ListWork>>) -> Arc<Self> {
        Arc::new(Self { stamp, lists, draws: Task::new(), names: Task::new() })
    }
}

/// What the helper made of the submission the submit thread is at.
#[derive(Default)]
pub(super) struct Ready {
    pub(super) draws: Option<Draws>,
    pub(super) names: Option<Names>,
    /// `verify`: what the scans were made of, to make them again.
    ahead: Option<Arc<Ahead>>,
}

/// How far down the line the helper looks. A result made long before its turn is more often refused.
const DEEP: usize = 4;

/// The most the submit thread waits for a scan being made: about what it takes itself.
const PATIENCE: Duration = Duration::from_millis(1);

/// Submissions the submit thread does not wait in at all after it waited in vain: the helper has no core.
const NO_CORE: u32 = 32;

/// The submissions that wait for the submit thread, first come first.
pub(super) struct Line {
    env: Env,
    queue: Mutex<Queue>,
    wake: Condvar,
    counts: Counts,
}

#[derive(Default)]
struct Queue {
    waiting: VecDeque<Arc<Ahead>>,
    /// The frame the names were taken in last, and whether the next submission takes them anew even
    /// so (`Title::names_due`). `None` while the submit thread syncs a submission.
    names: Option<(u64, bool)>,
    /// The submissions left that no scan is waited for in.
    no_core: u32,
    over: bool,
}

impl Queue {
    /// Whether the next submission looks through its tables for names.
    fn names_due(&self) -> bool {
        self.names.is_some_and(|(frame, due)| due || frame == 0 || crate::frame::current() != frame)
    }
}

#[derive(Default)]
struct Counts {
    submissions: AtomicU64,
    draws: [AtomicU64; 4],
    names: [AtomicU64; 4],
    /// `verify`: by [`Verdict`], for the draws and for the names.
    verified: [[AtomicU64; 4]; 2],
}

/// Places in [`Counts`]: used; not begun; the helper gave up or was late; refused.
const USED: usize = 0;
const NOT_BEGUN: usize = 1;
const GAVE_UP: usize = 2;
const REFUSED: usize = 3;

impl Line {
    pub(super) fn new(env: Env) -> Self {
        Self { env, queue: Mutex::default(), wake: Condvar::new(), counts: Counts::default() }
    }

    fn queue(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A submission is about to be queued.
    pub(super) fn push(&self, ahead: Arc<Ahead>) {
        self.queue().waiting.push_back(ahead);
        self.wake.notify_one();
    }

    /// The submit thread is at the submission whose first recording is `stamp`: what the helper has of it.
    pub(super) fn begin(&self, stamp: Stamp) -> Ready {
        let (ahead, due, patience) = {
            let mut queue = self.queue();
            let due = queue.names_due();
            queue.names = None;
            let Some(at) = queue.waiting.iter().position(|a| a.stamp == stamp) else { return Ready::default() };
            let patience = if queue.no_core == 0 { PATIENCE } else { Duration::ZERO };
            queue.no_core = queue.no_core.saturating_sub(1);
            let ahead = queue.waiting.remove(at).expect("found there");
            // One more is near enough to be looked at.
            if queue.waiting.len() >= DEEP {
                self.wake.notify_one();
            }
            (ahead, due, patience)
        };
        let draws = self.count(&self.counts.draws, ahead.draws.collect(patience));
        let names = ahead.names.collect(if due { patience } else { Duration::ZERO });
        let names = if due { self.count(&self.counts.names, names) } else { None };
        let n = self.counts.submissions.fetch_add(1, Ordering::Relaxed) + 1;
        if n == 256 || n.is_multiple_of(4096) {
            let of = |c: &[AtomicU64; 4]| c.each_ref().map(|c| c.load(Ordering::Relaxed));
            tracing::info!(submissions = n, draws = ?of(&self.counts.draws), names = ?of(&self.counts.names), "submissions looked at ahead: used, not begun, given up or late, refused");
            if mode() == Mode::Verify {
                let [draws, names] = self.counts.verified.each_ref().map(of);
                tracing::info!(submissions = n, ?draws, ?names, "BAREMETAL_SUBMIT_AHEAD=verify, by what the scans found: the same, the same once made again (written since), never still enough to tell, something else");
            }
        }
        Ready { draws, names, ahead: (mode() == Mode::Verify).then_some(ahead) }
    }

    /// `verify`: what became of one result, the names' or the draws'. How often that was so far.
    fn verified(&self, names: bool, verdict: Verdict) -> u64 {
        self.counts.verified[usize::from(names)][verdict as usize].fetch_add(1, Ordering::Relaxed) + 1
    }

    fn count<T>(&self, counts: &[AtomicU64; 4], got: Got<T>) -> Option<T> {
        let (place, made) = match got {
            Got::Made(Some(made)) => (USED, Some(made)),
            Got::Made(None) => (GAVE_UP, None),
            Got::Late => {
                self.queue().no_core = NO_CORE;
                (GAVE_UP, None)
            }
            Got::NotBegun => (NOT_BEGUN, None),
        };
        counts[place].fetch_add(1, Ordering::Relaxed);
        made
    }

    /// Asks a result once more, right before it is used under the title lock.
    pub(super) fn checked<T>(&self, names: bool, made: Option<T>, still_true: impl FnOnce(&T) -> bool) -> Option<T> {
        let made = made?;
        if still_true(&made) {
            return Some(made);
        }
        let counts = if names { &self.counts.names } else { &self.counts.draws };
        counts[USED].fetch_sub(1, Ordering::Relaxed);
        counts[REFUSED].fetch_add(1, Ordering::Relaxed);
        None
    }

    /// The submit thread's sync is over and it goes on to encode. The names are of `frame`, and
    /// `due` tells whether the next submission takes them anew even in it.
    pub(super) fn synced(&self, frame: u64, due: bool) {
        let mut queue = self.queue();
        queue.names = Some((frame, due));
        if !queue.waiting.is_empty() && queue.names_due() {
            self.wake.notify_one();
        }
    }

    /// The helper thread: scans what comes next, and sleeps when there is nothing.
    pub(super) fn run(&self) {
        let mut memo = Memo::default();
        let mut queue = self.queue();
        loop {
            if queue.over {
                return;
            }
            let open = |a: &&Arc<Ahead>| a.draws.is_open();
            // The next submission's draws, then its names, then the draws further down: without a head
            // start the submit thread takes the names itself meanwhile.
            let next = queue.waiting.front().filter(open).map(|a| (a.clone(), false));
            let next = next.or_else(|| {
                let front = queue.waiting.front().filter(|a| a.names.is_open() && queue.names_due())?;
                Some((front.clone(), true))
            });
            let next = next.or_else(|| Some((queue.waiting.iter().take(DEEP).find(open)?.clone(), false)));
            let Some((ahead, named)) = next else {
                queue = self.wake.wait(queue).unwrap_or_else(|e| e.into_inner());
                continue;
            };
            drop(queue);
            if named {
                ahead.names.run(|stop| names(&self.env, &ahead.lists, &mut memo, &|| stop.load(Ordering::Relaxed)));
            } else {
                ahead.draws.run(|stop| draws(&self.env, &ahead.lists, &mut memo, &|| stop.load(Ordering::Relaxed)));
            }
            drop(ahead);
            queue = self.queue();
        }
    }

    #[cfg(test)]
    pub(super) fn end(&self) {
        self.queue().over = true;
        self.wake.notify_all();
    }
}

static LINE: OnceLock<Line> = OnceLock::new();

/// The line of the process, once the host is made with the switch on.
pub(super) fn line() -> Option<&'static Line> {
    LINE.get()
}

/// Starts the helper thread over the host just made.
pub(super) fn open(env: impl FnOnce() -> Env) {
    if mode() == Mode::Off || LINE.get().is_some() {
        return;
    }
    let line = LINE.get_or_init(|| Line::new(env()));
    let helper = std::thread::Builder::new().name("baremetal submit ahead".into()).spawn(|| line.run());
    if let Err(error) = helper {
        // Nothing is begun, so the submit thread does it all.
        tracing::warn!(%error, "no helper thread for the submissions ahead");
    }
}

thread_local! {
    /// The submit thread's, from [`begin`] until the two scans took theirs.
    static READY: std::cell::RefCell<Ready> = const { std::cell::RefCell::new(Ready { draws: None, names: None, ahead: None }) };
}

/// The submit thread's turn at a submission.
pub(super) struct Turn(());

impl Drop for Turn {
    fn drop(&mut self) {
        READY.take();
    }
}

/// The submit thread is at the submission of `lists`: [`take_draws`] and [`take_names`] have what the
/// helper made of it until the turn is over.
pub(super) fn begin<T>(lists: &[super::submit_queue::Handed<T>]) -> Option<Turn> {
    let line = line()?;
    let (_, stamp, _) = lists.iter().find(|(_, _, recording)| recording.is_some())?;
    READY.set(line.begin(*stamp));
    Some(Turn(()))
}

/// What [`draws`] found in the submission of `lists` recordings, if it still holds.
pub(super) fn take_draws<B: PresentBackend + DescriptorBackend>(t: &Title<B>, lists: usize) -> Option<Draws> {
    let made = READY.with_borrow_mut(|r| r.draws.take())?;
    line()?.checked(false, Some(made), |d| d.covered.len() == lists && d.still_true(&t.host.memory(), &t.host.copy_buffers()))
}

/// What [`names`] found in the submission of `lists` recordings, if it still holds.
pub(super) fn take_names<B: PresentBackend + DescriptorBackend>(t: &Title<B>, lists: usize) -> Option<Names> {
    let made = READY.with_borrow_mut(|r| r.names.take())?;
    line()?.checked(true, Some(made), |n| n.covered.len() == lists && n.still_true(&t.host.memory(), &t.host.copy_buffers()))
}

/// `verify`: the helper's scan of the submission the submit thread is at, made again by this thread now.
pub(super) fn draws_again() -> Option<Draws> {
    let ahead = READY.with_borrow(|r| r.ahead.clone())?;
    draws(&line()?.env, &ahead.lists, &mut Memo::default(), &|| false)
}

/// [`draws_again`], for the names.
pub(super) fn names_again() -> Option<Names> {
    let ahead = READY.with_borrow(|r| r.ahead.clone())?;
    names(&line()?.env, &ahead.lists, &mut Memo::default(), &|| false)
}

/// What `verify` makes of a result against the submit thread's own scan.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Verdict {
    Same,
    /// The same once the helper's scan is made again: something it read was written after its look.
    /// As a rule that is what the title gives its next lists, behind the constants and tables of this
    /// one. A title that writes into those of an executed list looks the same from here.
    Written,
    /// Something was written in each try, or the helper's scan cannot be made here.
    Restless,
    /// The two scans find something else in the same bytes: one of them is wrong.
    Differs,
}

/// Compares `ahead` with the submit thread's `own` result. When they differ the helper's scan is made
/// `again` here, between two of the submit thread's `by_itself`: other threads of the title write all
/// the while, so only a difference that is there twice, and with the submit thread's result the same
/// around it, is one of the scans and not of the bytes.
pub(super) fn judge<T: PartialEq>(ahead: &T, mut own: T, mut by_itself: impl FnMut() -> T, mut again: impl FnMut() -> Option<T>) -> Verdict {
    if *ahead == own {
        return Verdict::Same;
    }
    let mut before = None;
    for _ in 0..4 {
        let Some(made) = again() else { return Verdict::Restless };
        if made == own {
            return Verdict::Written;
        }
        if before.as_ref() == Some(&made) {
            return Verdict::Differs;
        }
        let next = by_itself();
        before = (next == own).then_some(made);
        own = next;
    }
    Verdict::Restless
}

/// `verify`: counts what [`judge`] made of the names or the draws of a submission, `own` and `ahead` of
/// them found. Only scans that find something else in the same bytes are worth a warning.
pub(super) fn verified(names: bool, verdict: Verdict, own: usize, ahead: usize) {
    let Some(line) = line() else { return };
    let times = line.verified(names, verdict);
    if verdict == Verdict::Differs && (times <= 16 || times.is_multiple_of(1024)) {
        let what = if names { "names" } else { "draws" };
        tracing::warn!(what, own, ahead, times, "BAREMETAL_SUBMIT_AHEAD=verify: the scan made ahead differs");
    }
}

#[cfg(test)]
#[path = "submit_ahead_tests.rs"]
mod tests;
