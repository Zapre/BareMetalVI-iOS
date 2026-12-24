//! The native host: what `host.rs` is for D3D12, over any [`GraphicsBackend`].
//!
//! One thread drives it (backends hold Objective-C objects). Queues, fences, pipelines, descriptor
//! heaps and textures are made here; title lists are [`NativeList`]s; [`NativeHost::execute`] turns
//! lists into passes and submits them without waiting. Title memory is wrapped lazily, one buffer
//! per pool (see [`super::memory`]); nothing is copied to or from it.

use super::addr::{self, Mapping, Pages, Pairs};
use super::descriptors::{Decoded, Res, decode, typed_buffer};
use super::list::{
    Binding, Cmd, ComputePso, NativeHeap, NativeList, Root, StageHeapAccess, StageHeapElem, Targets, TitleView,
};
use super::memory::PoolTable;
use super::prep_error::{Cause, PrepError};
use super::prep_slot::{IndirectRecord, PrepSlot};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use baremetal_backend::backend::{
    BarrierBefore, Dispatch, HeapAccess, HeapRange, Heaps, RootArgs, STAGE_FIRST, STAGE_FRAGMENT,
};
use baremetal_backend::resources::*;
use baremetal_core::fast_hash::{FxHashMap, FxHashSet, HashMap as CacheMap, HashSet as CacheSet};

/// What a table entry names, for `BAREMETAL_TRACE_IC` ([`NativeHost::entry_view`]).
#[derive(Clone, Debug)]
pub enum EntryView {
    /// A buffer view: its first element's title address, its bytes, the bytes of an element and
    /// its typed format (none for raw and structured views).
    Buffer { addr: u64, size: u32, element: u32, format: Option<Format> },
    /// A texture view of this resource.
    Image(usize),
}
use super::twin::{self, Twin};
use super::typed_entries::{self, TypedPromote};
#[cfg(target_vendor = "apple")]
use baremetal_metal::frame_time::{self, Metric, Timer};

/// A twin copy to run before a command: the twin, whether into the depth texture, and the side
/// that was newer before it ([`NativeHost::twin_copies_before`]).
type TwinCopy<B> = (Rc<Twin<B>>, bool, u8);

#[cfg(test)]
thread_local! {
    /// Signature walks to compare or build direct title wraps, for tests.
    pub(crate) static SIGNATURES: Cell<u64> = const { Cell::new(0) };
    /// Views [`NativeHost::follow_title_pages`] tested, for tests.
    pub(crate) static FOLLOW_VISITS: Cell<u64> = const { Cell::new(0) };
    /// Entries [`NativeHost::follow_title_pages`] mirrored again, for tests.
    pub(crate) static FOLLOW_MIRRORED: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    /// Pair lookups [`NativeHost::root_view`] made, for tests.
    pub(crate) static ROOT_VIEWS: Cell<u64> = const { Cell::new(0) };
}

/// Buffers over ranges of the title's own addresses, by `(start, end)`: the signature of the
/// mappings they were made over, the pool-table generation last verified against, when they were
/// last used, and the buffer.
type TitleAliases<Buf> = RefCell<CacheMap<(u64, u64), (u64, u64, u64, Rc<Buf>)>>;

/// Count of live or pending tracked no-copy `own_buffer` wraps across hosts: lets `Memory::drop`
/// skip locking `TITLE` when no host-memory buffer has been wrapped for the GPU.
static OWN_WRAPS_LIVE: AtomicUsize = AtomicUsize::new(0);

#[cfg(target_vendor = "apple")]
pub(crate) fn has_live_own_wraps() -> bool {
    OWN_WRAPS_LIVE.load(Ordering::Acquire) != 0
}

/// RAII balance token for [`OWN_WRAPS_LIVE`].
struct OwnWrapGuard;

impl OwnWrapGuard {
    fn new() -> Self {
        OWN_WRAPS_LIVE.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for OwnWrapGuard {
    fn drop(&mut self) {
        OWN_WRAPS_LIVE.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A tracked no-copy wrap of a host-memory buffer (`own_buffer`).
struct OwnWrap<Buf> {
    buf: Rc<Buf>,
    /// Flips to `true` once the backend and all command buffers, views, and heaps have dropped `buf`.
    released: Arc<AtomicBool>,
    guard: OwnWrapGuard,
}

/// A registered host-memory buffer (`register_own_buffer`): its exclusive end and lazy wrap.
struct OwnBuffer<Buf> {
    stop: u64,
    wrap: Option<OwnWrap<Buf>>,
}

/// A released host-memory buffer wrap whose backing pages must stay mapped until the backend sets
/// `released` and all work submitted before `mark` has finished.
struct PendingOwnWrap {
    #[cfg(target_vendor = "apple")]
    start: u64,
    #[cfg(target_vendor = "apple")]
    stop: u64,
    released: Arc<AtomicBool>,
    mark: Option<u64>,
    _guard: OwnWrapGuard,
}

/// A dropping host-memory allocation held until every overlapping no-copy wrap has finished.
#[cfg(target_vendor = "apple")]
struct HeldMemory {
    memory: crate::resource::RawMemory,
    waits: Vec<(Arc<AtomicBool>, Option<u64>)>,
}

#[cfg(target_vendor = "apple")]
impl HeldMemory {
    fn is_ready<B: DescriptorBackend>(&self, backend: &B) -> bool {
        self.waits
            .iter()
            .all(|(rel, mark)| rel.load(Ordering::Acquire) && pool_may_go(*mark, |m| backend.work_done(m)))
    }
}

/// Deferred host-memory allocations held as the last field of [`NativeHost`] so every buffer,
/// cache, heap, and `kept_until_done` queue drops before this [`Drop`] runs.
#[cfg(target_vendor = "apple")]
#[derive(Default)]
struct HeldMemories(Vec<HeldMemory>);

#[cfg(target_vendor = "apple")]
impl Drop for HeldMemories {
    fn drop(&mut self) {
        for entry in self.0.drain(..) {
            if entry.waits.iter().all(|(rel, _)| rel.load(Ordering::Acquire)) {
                drop(entry.memory);
            } else {
                tracing::warn!(
                    at = format_args!("{:#x}", entry.memory.address()),
                    len = entry.memory.len(),
                    "native host dropped while GPU still holds a no-copy buffer wrap; keeping pages mapped"
                );
                std::mem::forget(entry.memory);
            }
        }
    }
}

/// Buffers in the host's own memory by `(start, key)`: their end and their wrap once made.
type OwnBuffers<Buf> = RefCell<std::collections::BTreeMap<(u64, usize), OwnBuffer<Buf>>>;

type DepthTextures<T> = RefCell<CacheMap<usize, (Rc<T>, TextureDesc)>>;
/// A pool mapping resolved, its buffer, the mapping's signature if asked for, and what the buffer
/// shows (`ComputeBackend::buffer_range`): a pool in several buffers has a mapping in several, and
/// the one remembered holds only some of the mapping's views ([`super::pool_hit`]).
type PoolWay<Buf> = (Mapping, Rc<Buf>, Option<u64>, Option<(usize, usize)>);
/// Pool mappings resolved last, most recent first, for one pool-table generation: a buffer view
/// that fits one of them needs no search and no buffer lookup.
struct PoolHits<Buf> {
    generation: u64,
    /// Each with the signature of its mapping ([`super::memory::PoolTable::signature`]), which
    /// is that of every view the mapping holds; `None` if not asked for.
    hits: [Option<PoolWay<Buf>>; POOL_WAYS],
    pages: super::pool_hit::Index,
    /// Main page runs can go away without the title changing a single mapping.
    runs: Option<u64>,
}
const POOL_WAYS: usize = 4;
impl<Buf> Default for PoolHits<Buf> {
    fn default() -> Self {
        Self { generation: u64::MAX, hits: Default::default(), pages: Default::default(), runs: None }
    }
}
impl<Buf> PoolHits<Buf> {
    fn remember(&mut self, ways: usize, runs: Option<u64>, hit: PoolWay<Buf>) {
        if self.runs != runs {
            self.hits = Default::default();
            self.runs = runs;
        }
        self.hits[..ways].rotate_right(1);
        self.hits[0] = Some(hit);
    }
}
type PoolHit<Buf> = RefCell<PoolHits<Buf>>;

/// `BAREMETAL_ARGS_MEMO`: what root views resolved to, for the pool-table generation and pair-slot
/// epoch in `at`; a change of either empties it.
struct ArgsMemo<B: DescriptorBackend> {
    at: (u64, u64),
    /// Root view address: its pool buffer and GPU address.
    bufs: CacheMap<u64, (Rc<B::Buffer>, u64)>,
    /// Root view address and heap size: the pair and offset the shader is given.
    views: CacheMap<(u64, usize), (u32, u32)>,
}
impl<B: DescriptorBackend> ArgsMemo<B> {
    fn revalidate(&mut self, generation: u64, epoch: u64) {
        if self.at != (generation, epoch) {
            self.at = (generation, epoch);
            self.bufs.clear();
            self.views.clear();
        }
    }
}

/// `BAREMETAL_ENTRY_CACHE`: off; `1` (answer a buffer view again from what was kept); `verify`
/// (resolve as ever, compare with what was kept and count differences).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntryMode { Off, On, Verify }

/// A quick buffer view's resolution: what [`NativeHost::resolve_pool_followed`] and the backend's
/// entry words made of its range at one pool-table generation.
struct EntryHit<Buf> {
    addr: u64,
    size: u32,
    /// Weak: the cache never keeps a pool buffer alive.
    buf: std::rc::Weak<Buf>,
    ptr: *const u8,
    sig: Option<u64>,
    words: [u64; 3],
}

/// Resolutions by view ticket (index, generation). All are valid for `generation` only: the
/// signatures, mappings and buffers they came from change with the pool table's generation.
struct EntryCache<Buf> {
    generation: u64,
    map: CacheMap<u64, EntryHit<Buf>>,
}
impl<Buf> Default for EntryCache<Buf> {
    fn default() -> Self { Self { generation: u64::MAX, map: CacheMap::default() } }
}
/// Resolutions kept at most; a full cache starts over.
const ENTRY_CACHE_LIMIT: usize = 1 << 18;

/// What a table scan found a record to be before mirroring it, decoded under one lock of the
/// view table for the whole table ([`NativeHost::classify`]).
#[derive(Clone, Copy, Debug)]
enum Quick {
    /// A kind only the general path writes (images, samplers, null and typed buffer views).
    General,
    /// No view, or one that decodes to nothing now: the entry keeps what it shows.
    Nothing { kind: Nothing, zero_words: bool },
    /// A plain buffer view (constant buffer or raw / structured view that needs no typed view):
    /// its title range, the resource its stamp follows, and its address and stride words.
    Buffer { addr: u64, size: u32, key: Option<usize>, words: quick_run::BufferWords },
}

impl Quick {
    /// A buffer view that a program may open as a typed buffer.
    #[inline]
    fn may_be_typed(self) -> bool {
        matches!(self, Self::Buffer { words, .. } if words.may_be_typed())
    }

    /// As the program at hand takes it: a view it opens as typed gets its texture, and a snapshot
    /// with it, on the general path.
    #[inline]
    fn for_program(self, index: usize, promote: &TypedPromote) -> Self {
        if self.may_be_typed() && promote.wants(index) { Self::General } else { self }
    }
}

/// Why a record decodes to nothing (the kinds of `miss_unknown` before the third pass).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Nothing {
    /// Twelve zero bytes over an entry that was mirrored: the title cleared the record.
    Empty,
    /// Bytes that are not a view record.
    Foreign,
    /// A record of a view whose resource the title released since.
    DeadView,
    /// A view of a resource object the host has not registered (not realized yet, or gone).
    Unregistered,
    /// A view the host does not decode (a plain sampler description, an unknown dimension).
    Unknown,
}
type ResolvedBuffer<B> = (Rc<B>, *const u8);
/// A [`ResolvedBuffer`] with the signature of the title's mappings under it, if followed.
type FollowedBuffer<B> = (Rc<B>, *const u8, Option<u64>);
struct ResolvedView<B> {
    buf: Rc<B>,
    ptr: *const u8,
    span: Option<SpanRef>,
    own: Option<usize>,
}
#[cfg(target_vendor = "apple")]
type TwinPlane<T> = (usize, usize, Rc<T>, [usize; 3]);
#[cfg(target_vendor = "apple")]
type TwinDepth<T> = (usize, Rc<T>, Rc<T>, [usize; 3]);

#[path = "descriptor_batch.rs"]
mod descriptor_batch;
#[path = "gone_runs.rs"]
mod gone_runs;
#[path = "mirror_cache.rs"]
mod mirror_cache;
#[path = "miss_history.rs"]
mod miss_history;
#[path = "mirror_keep.rs"]
mod mirror_keep;
#[path = "named.rs"]
mod named;
#[path = "note_written.rs"]
mod note_written;
#[path = "null_textures.rs"]
mod null_textures;
#[path = "page_chunks.rs"]
mod page_chunks;
#[path = "quick_run.rs"]
mod quick_run;
#[path = "room.rs"]
mod room;
#[path = "command_room.rs"]
mod command_room;
#[path = "runs_table.rs"]
mod runs_table;
#[path = "buffer_epoch.rs"]
mod buffer_epoch;
#[path = "span_pruning.rs"]
pub(super) mod span_pruning;
#[path = "submission.rs"]
mod submission;
#[path = "table_clean.rs"]
mod table_clean;
#[path = "trace_hooks.rs"]
mod trace_hooks;
#[path = "view_holes.rs"]
mod view_holes;
#[path = "view_scan.rs"]
mod view_scan;
#[path = "viewed_pages.rs"]
mod viewed_pages;
pub use mirror_cache::{DescriptorBackend, GuestFeedback, GuestJob};
#[path = "guest_descriptors.rs"]
mod guest_descriptors;
pub(super) use guest_descriptors::GuestHeap;
use guest_descriptors::{GuestClaim, Slot as GuestSlot};
use super::command_verify::PrepMode;

pub struct NativeHost<B: DescriptorBackend> {
    #[cfg(target_vendor = "apple")]
    texture_gpu_writes: RefCell<super::textures::write_watch::GpuWrites>,
    pub backend: B,
    /// What the plan of `BAREMETAL_OWN_LIGHT` has seen of the title's frame.
    pub(super) own_light: RefCell<super::own_light::State<B>>,
    cache_mirrors: bool,
    strict_sampled: bool,
    sampled_replay: bool,
    /// `BAREMETAL_QUICK_REPLAY`: kept snapshots are replayed inside a quick run.
    replay_in_run: bool,
    disjoint_slots: bool,
    keep_placed_srv: bool,
    span_prune: bool,
    fast_buffers: bool,
    /// Heap buffer views one pool run holds are followed when the title's pages under them
    /// change ([`Self::follow_title_pages`]), unless `BAREMETAL_FOLLOW_POOL_VIEWS=0`.
    follow_pool_views: bool,
    /// [`Self::follow_title_pages`] walks only the views over the ranges the pool table changed,
    /// unless `BAREMETAL_FOLLOW_CHANGED=0` (every view).
    follow_changed: bool,
    dense_entries: bool,
    /// Read descriptor records with plain loads where the heap's memory is known readable
    /// (`BAREMETAL_RECORD_LOADS=0`, or `BAREMETAL_DENSE_ENTRIES=0`: always through the kernel).
    record_loads: bool,
    /// `BAREMETAL_TABLE_AHEAD`, and how far the last look went: the heap's address and the entry.
    pub(super) table_ahead: super::table_ahead::Ahead,
    pub(super) looked: Cell<(u64, usize)>,
    /// `BAREMETAL_TYPED_VIEWS`.
    pub(super) typed_rule: typed_entries::Rule,
    #[cfg(test)]
    pub(super) looked_at: Cell<usize>,
    /// Counts submission preparations: what a title-placed heap's readability is asked once for.
    prep_scope: Cell<u64>,
    /// Scratch of [`Self::remirror_tables`]: each record of the table being scanned and its kind.
    quick: RefCell<Vec<(usize, [u8; 12], Quick)>>,
    /// `BAREMETAL_ENTRY_CACHE`: what [`Self::mirror_quick`] keeps of a buffer view's resolution.
    entry_cache: RefCell<EntryCache<B::Buffer>>,
    entry_mode: Cell<EntryMode>,
    /// Buffer views answered from `entry_cache`, and verified answers that differed.
    entry_hits: Cell<u64>,
    entry_missed: Cell<u64>,
    /// `BAREMETAL_POOL_PAGES_CARRY`: resolved title pages outlive changes to other pages.
    carry_pages: bool,
    /// Views `quick_page` found in its index, for tests.
    #[cfg(test)]
    page_hits: Cell<u64>,
    /// Snapshots replayed inside a quick run, for tests.
    #[cfg(test)]
    replayed_in_run: Cell<u64>,
    /// Entries [`Self::mirror_quick`] wrote or settled, for tests.
    #[cfg(test)]
    quick_mirrored: Cell<u64>,
    quick_buffer_cleanup: mirror_cache::PrepMode,
    quick_run: quick_run::Switch,
    pool_map_signature: mirror_cache::PrepMode,
    descriptor_batch: descriptor_batch::Mode,
    guest_mode: PrepMode,
    guest_page_limit: u32,
    guest_stale: RefCell<Vec<usize>>,
    guest_clear: RefCell<Vec<usize>>,
    table_clean: bool,
    /// `BAREMETAL_TABLE_CLEAN_RANGES`: a table overlapping clean entries reads only the rest.
    table_ranges: bool,
    clean_tables: table_clean::CleanTables,
    note_written_memo: super::command_verify::PrepMode,
    note_written_fast: super::command_verify::PrepMode,
    note_written_epoch: Cell<u64>,
    note_written_scratch: RefCell<Vec<usize>>,
    /// What the last walk over tables for names went over ([`Self::resources_named_from_tables`]).
    walked: RefCell<named::Walked>,
    /// Buffers kept from one submission to the next.
    room: RefCell<room::Room<B>>,
    /// Lists of commands that ran, for later commands.
    command_room: RefCell<command_room::CommandRoom<B>>,
    memory_table_fast: super::command_verify::PrepMode,
    memory_table_scratch: RefCell<Vec<u32>>,
    #[allow(clippy::type_complexity)]
    retired_tables: RefCell<Vec<runs_table::Retired<B>>>,
    memory_table_words_len: RefCell<HashMap<u64, usize>>,
    /// What each heap's page table over runs was built from (`runs_table`), and that table.
    memory_table_inputs: RefCell<HashMap<u64, runs_table::Built<B>>>,
    /// `BAREMETAL_REMIRROR=buffers`: what address-only views follow (`buffer_epoch`); the buffer resources' changes,
    /// and the keys that are buffers.
    buffer_follow: buffer_epoch::Mode,
    buffers_epoch: Cell<u64>,
    buffer_keys: RefCell<FxHashSet<usize>>,
    /// `BAREMETAL_REMIRROR=ranges`: the mappings changed since a generation, kept for the next look (`buffer_epoch`).
    range_log: RefCell<buffer_epoch::RangeLog>,
    /// Ranges of owned sample-only images fully mapped at registration. Remove on version changes.
    sampled_ranges: RefCell<CacheMap<usize, (u64, u64)>>,
    policy_ranges: RefCell<CacheMap<usize, buffer_epoch::PolicyRange>>,
    image_log: RefCell<buffer_epoch::RangeLog>,
    twin_fast: super::command_verify::PrepMode,
    last_pool: PoolHit<B::Buffer>,
    release_generation: Cell<u64>,
    /// `BAREMETAL_ARGS_MEMO`: root views' buffers and pairs, kept while the pool table and the pair slots are as they were.
    args_memo: RefCell<ArgsMemo<B>>,
    args_memo_on: bool,
    mirror_cache_limit: usize,
    // Diagnostic history holds keys/reasons only, never allocations. Absent with tracing off.
    mirror_misses: RefCell<miss_history::MissHistory>,
    #[cfg(target_vendor = "apple")]
    cache_working: RefCell<(u64, std::collections::HashSet<[u8; 12]>)>,
    mirror_cache: RefCell<CacheMap<[u8; 12], mirror_cache::CachedMirror<B::Descriptor, B::Buffer>>>,
    mirror_releases: RefCell<mirror_cache::ReleaseIndex>,
    /// `BAREMETAL_MIRROR_KEEP`: snapshots and image slots outlive edits of the pool table (`mirror_keep`).
    mirror_keep: PrepMode,
    mirror_kept: RefCell<mirror_keep::Kept>,
    /// Its `verify`: the snapshot to compare with the mirror being made, and the outcomes so far.
    mirror_compare: RefCell<Option<mirror_cache::CachedMirror<B::Descriptor, B::Buffer>>>,
    mirror_compared: Cell<mirror_keep::Compared>,
    #[cfg(target_vendor = "apple")]
    trace_mirrors: bool,
    memory: Arc<PoolTable>,
    /// A buffer over each pool, made the first time the GPU needs it.
    buffers: RefCell<CacheMap<usize, Rc<B::Buffer>>>,
    /// The backend's longest buffer, in bytes. A longer pool has two buffers: its first part
    /// in `buffers`, its last in `buffers_high` ([`Self::pool_buffer`]).
    longest: usize,
    buffers_high: RefCell<CacheMap<usize, Rc<B::Buffer>>>,
    /// `BAREMETAL_POOL_WINDOW_MB`, in bytes: pools are wrapped a window at a time, not whole
    /// ([`pool_window_bytes`]); 0: whole pools.
    window: usize,
    /// The windows wrapped, by pool, start in the pool and length ([`Self::pool_buffer`]). Heap
    /// entries name them without keeping them, so each stays until its pool is released.
    windows: RefCell<CacheMap<(usize, usize, usize), Rc<B::Buffer>>>,
    /// With windows: which chunks of the pools hold data, and so get a view pair in the page
    /// table ([`super::live`]). `None`: every pool has its pairs, 2 GiB apart, as without windows.
    live: Option<Arc<super::live::Live>>,
    /// Chunks this host has marked live already, `(pool, chunk)`: asked before the shared list.
    marked: RefCell<CacheSet<(usize, u64)>>,
    /// With views by use: the pairs of chunks that lost their views, until the work that may
    /// still name them has finished ([`super::live::Idle`]).
    idling: RefCell<super::live::Idle<addr::PairKey>>,
    /// Run generation, pair epoch and pair count last checked by free_idle_pairs.
    idled_runs: Cell<Option<(u64, u64, usize)>>,
    /// `BAREMETAL_POOL_PAIRS=pages`: the runs of the pools' pages that have a view, in place
    /// of whole chunks ([`super::regions`]).
    regions: Option<RefCell<super::regions::Regions>>,
    /// `BAREMETAL_POOL_RELEASE_GONE_RUNS`: gone runs' buffers, until no heap entry names them.
    gone_runs: RefCell<gone_runs::GoneRuns<B::Buffer>>,
    /// What the mapping list of one generation says of the pools' pages ([`Self::page_view`]).
    page_view: RefCell<Option<((u64, u64), Rc<PageView>)>>,
    page_chunks: RefCell<page_chunks::Cache>,
    /// The frame the runs last followed the mapping list for a command ([`Self::run_for`]).
    runs_fresh: Cell<u64>,
    /// Pool pages only sampled textures lie on (`texture_pages`), as the title last counted
    /// them, how many times it did, and the count the runs were last cut by.
    texture_pages: RefCell<super::texture_pages::Count>,
    texture_pages_counted: Cell<u64>,
    texture_pages_cut: Cell<u64>,
    /// `BAREMETAL_POOL_RUNS_IDLE`: the marks of the pages shaders reach (`super::use_marks`).
    use_marks: RefCell<super::use_marks::State<B>>,
    /// `BAREMETAL_SHADER_HEAP_KIND_GUARD`: the null textures every resource heap shows (`null_textures`).
    null_textures: RefCell<Option<null_textures::NullTextures<B::Texture>>>,
    /// `BAREMETAL_POOL_RUNS_IDLE=<frames>`: pages no lookup marked lately get no run (`runs_idle`).
    runs_idle: RefCell<super::runs_idle::RunsIdle>,
    /// `BAREMETAL_POOL_RUNS_VIEWED`: pages under the title's buffer views stay (`viewed_pages`).
    viewed: Option<viewed_pages::Viewed<B>>,
    /// `BAREMETAL_MEMORY_TABLE_FAST=...-patch`: tables over runs patched from the last one built
    /// (`table_patch`).
    table_patch: RefCell<super::table_patch::Patcher>,
    /// `BAREMETAL_POOL_PAGES_KEEP=1`: runs are never dropped.
    keep_runs: bool,
    /// `BAREMETAL_POOL_PAGES_SHOW=mapped`: a page the GPU can reach has a view whether or not
    /// the scan has found data in its chunk ([`Self::follow_runs`]).
    runs_by_mapping: bool,
    /// Buffers over the title's own addresses, by page-aligned range ([`Self::title_alias`]).
    aliases: TitleAliases<B::Buffer>,
    /// New small and large wraps since the alias cache was last trimmed.
    new_aliases: Cell<[usize; 2]>,
    /// The pool table's mappings as [`Self::mapping_list`] last read them, and their generation.
    maps: RefCell<Option<(u64, Rc<Vec<Mapping>>)>>,
    /// Pools released whose buffers went, not yet taken by [`Self::released_pools`].
    released: RefCell<Vec<usize>>,
    /// Released pools whose buffers and memory are kept until the work submitted before the host
    /// heard of the release has finished ([`Self::let_go_of_pools`]).
    held_pools: RefCell<std::collections::VecDeque<HeldPools<B::Buffer>>>,
    /// The pool-table generation [`Self::follow_title_pages`] last looked at.
    followed: Cell<u64>,
    resources: RefCell<CacheMap<usize, Res<Rc<B::Texture>>>>,
    /// A copy of the buffers among them, for the thread that looks at submissions ahead.
    #[cfg(any(test, target_vendor = "apple"))]
    copied_buffers: std::cell::OnceCell<Arc<super::submit_ahead::Buffers>>,
    /// Buffers in the host's own memory (committed, or placed in a heap), which no pool holds
    /// ([`Self::own_buffer`]).
    own: OwnBuffers<B::Buffer>,
    /// Released `own_buffer` wraps still waiting for the backend and in-flight GPU work to let go.
    pending_own: RefCell<Vec<PendingOwnWrap>>,
    /// Buffers registered in the host's own memory so far ([`Self::register_own_buffer`]), and
    /// that count when [`Self::refresh_spans`] last tried the null-view entries again.
    own_made: Cell<u64>,
    own_seen: Cell<u64>,
    /// Counts changes to [`Self::resources`], so unrealized table entries retry once registered.
    resources_epoch: std::cell::Cell<u64>,
    /// Each live resource key's last change, from `resources_epoch`. Absent keys have version 0;
    /// a re-registration always gets a fresh nonzero version, even at the same title address.
    resource_versions: RefCell<CacheMap<usize, u64>>,
    /// Textures made without their top levels (`BAREMETAL_TEXTURE_DROP_TOP_MIP`): key to
    /// (levels dropped, levels the host texture has).
    dropped: RefCell<CacheMap<usize, (usize, usize)>>,
    heaps: RefCell<Vec<Rc<NativeHeap<B>>>>,
    contract: RefCell<Contract<B>>,
    /// Buffers over title ranges that no single run of one pool shows ([`Self::span`]), by their
    /// 64 KiB aligned start and length.
    spans: RefCell<CacheMap<(usize, usize), Span<B>>>,
    /// Span buffers whose range the title has mapped differently since, with the submission
    /// count they were replaced at and the backend's work mark then. The heap entries that showed
    /// one are written again at the next submission ([`Self::refresh_spans`]); the buffer is kept
    /// until the work submitted before it was replaced has finished (where the backend cannot tell,
    /// for [`SPAN_GRACE`] submissions more).
    retired_spans: RefCell<std::collections::VecDeque<RetiredSpan<B::Buffer>>>,
    /// The pool-table generation [`Self::refresh_spans`] last ran for.
    span_generation: std::cell::Cell<u64>,
    /// Span buffers made so far (each gets the next number as its version).
    spans_made: std::cell::Cell<u64>,
    /// [`Self::spans_made`] when [`Self::refresh_spans`] last looked through the entries that show
    /// a span.
    spans_looked: std::cell::Cell<u64>,
    /// Calls of [`Self::execute`] so far.
    submissions: std::cell::Cell<u64>,
    /// Draws and dispatches dropped because they read a root parameter the title never set.
    unset_roots: std::cell::Cell<u64>,
    /// Draws and clears dropped because none of their targets has a host texture.
    no_targets: std::cell::Cell<u64>,
    /// Commands dropped because they name title memory outside every mapped pool.
    unmapped: std::cell::Cell<u64>,
    /// With `BAREMETAL_TRACE_TARGETS`: those commands by kind and error text (at most 512 kinds).
    unmapped_kinds: RefCell<HashMap<String, u64>>,
    /// Heap entries cleared because the texture they showed was released.
    cleared: std::cell::Cell<u64>,
    /// Commands dropped because the host could not prepare them for another reason.
    failed: std::cell::Cell<u64>,
    /// Passes handed to the backend.
    passes: std::cell::Cell<u64>,
    /// The value writes of submissions that never committed and waited for a fence value not yet
    /// reached, oldest first ([`Self::pay_held_fills`]).
    held_fills: RefCell<std::collections::VecDeque<HeldFills<B>>>,
    /// Buffer heap entries promoted lazily to `texture_buffer` views so far.
    typed_views: std::cell::Cell<u64>,
    /// With texture copy-back on: the keys dispatches had bound for unordered access, not yet
    /// taken by [`Self::take_written`].
    written: RefCell<Option<CacheSet<usize>>>,
    /// The same keys always, for the title side to stop filling them from title memory
    /// ([`Self::take_gpu_written`]).
    gpu_written: RefCell<CacheSet<usize>>,
    /// Textures given up under the texture budget (`Title::keep_to_budget`) and not made again.
    evicted: RefCell<CacheSet<usize>>,
    #[cfg(any(test, target_vendor = "apple"))]
    texture_give_ups: std::cell::Cell<u64>,
    /// Covered placed copies stay null until the title places them again. Unlike budget
    /// evictions, merely reading or copying an old descriptor cannot revive them.
    covered: RefCell<CacheSet<usize>>,
    /// Evicted textures an entry's record named since the last [`Self::take_wanted`].
    wanted: RefCell<Vec<usize>>,
    /// Textures a heap entry showed through an unordered access view: what a shader may write,
    /// so the host texture may hold what title memory does not and is never given up.
    unordered: RefCell<CacheSet<usize>>,
    /// The depth textures among the title's, by key, as their descriptions say
    /// ([`Self::register_depth`]).
    depths: DepthTextures<B::Texture>,
    /// Their writable twins ([`super::twin`]), each made at the first unordered access view of
    /// its texture; `None` where the host could make none.
    twins: RefCell<CacheMap<usize, Option<Rc<Twin<B>>>>>,
    /// Depth keys whose colour SRVs were mirrored before their writable twin existed and must be
    /// re-mirrored once the current mirror or clear lookup releases `resources` (#230).
    twin_remirror: RefCell<Vec<usize>>,
    /// Copies between a depth texture and its twin so far, either way.
    twin_copies: std::cell::Cell<u64>,
    /// The colour textures that can be render pass attachments ([`Self::register_attachable`]):
    /// what an unordered access clear can clear.
    clearable: RefCell<CacheSet<usize>>,
    /// Host-memory allocations whose `Memory::drop` arrived while overlapping `own_buffer` wraps
    /// were still live in Metal. Declared last so all host-held buffers, caches, and heaps drop
    /// before [`HeldMemories::drop`] frees any backing memory.
    #[cfg(target_vendor = "apple")]
    held_memory: RefCell<HeldMemories>,
}

/// Warns that a dropped command was a fill: a bottom-of-pipe value write, which another queue's
/// list (or this queue's next segment) may wait for with no other way to go on.
fn lost_fill<B: GraphicsBackend>(c: &Cmd<B>, why: &dyn std::fmt::Display) {
    // Once per page: a title writes the same unmapped words every frame.
    static PAGES: std::sync::Mutex<std::collections::BTreeSet<u64>> = std::sync::Mutex::new(std::collections::BTreeSet::new());
    for (dst, len, value) in super::value_writes::fills_of(c).take(1) {
        let mut pages = PAGES.lock().unwrap_or_else(|e| e.into_inner());
        if pages.len() < 50 && pages.insert(dst >> 12) {
            tracing::warn!("native host drops a value write: byte {value:#x} x{len} at {dst:#x}: {why}");
        }
    }
}

/// The host's side of the pool-offset contract ([`super::addr`]).
/// A buffer over a title range whose 64 KiB pages come from several pools, or from places of one
/// pool that are not next to each other: an alias of those pages side by side
/// (`ComputeBackend::wrap_title_span`).
struct Span<B: GraphicsBackend> {
    buf: Rc<B::Buffer>,
    /// Where the alias is mapped: title address `start + n` is `base + n`.
    base: *mut u8,
    /// What the range showed when the alias was made (`PoolTable::covering`).
    layout: Vec<(usize, usize, usize, usize)>,
    /// The pool-table generation the layout was last checked in.
    generation: u64,
    /// Which buffer this is of those made for the range: a heap entry written for another one
    /// shows a buffer since replaced.
    version: u64,
    used: u64,
}

/// How many submissions a replaced span buffer outlives the rewrite of the heap entries that
/// showed it, on a backend that cannot tell when submitted work has finished
/// (`ComputeBackend::work_mark` is `None`). Where it can (Metal), the buffer is kept until the
/// work submitted before it was replaced has finished, however many submissions that takes: a
/// count let a buffer go (and its alias be unmapped) while command buffers that read it were
/// still queued behind held work, and the GPU then faulted on the unmapped pages (docs/hang-notes.md).
const SPAN_GRACE: u64 = 64;

/// Released pools ([`NativeHost::held_pools`]): the pool-table generation of the release, the
/// backend's work mark (updated after dirty heaps are flushed once `follow_title_pages` has
/// rewritten or cleared stale heap entries), whether dirty heaps were flushed for this batch,
/// the buffers (pool buffers and invalidated title aliases) kept alive, and the released pool ids.
struct HeldPools<Buf> {
    release_gen: u64,
    mark: Option<u64>,
    flushed: bool,
    buffers: Vec<Rc<Buf>>,
    ids: Vec<usize>,
}

/// Whether released pools held with work mark `mark` may go: once the work before the mark has
/// finished (`done`); at once on a backend that cannot tell (`None`), as before.
fn pool_may_go(mark: Option<u64>, done: impl FnOnce(u64) -> bool) -> bool {
    mark.is_none_or(done)
}

/// A replaced span buffer ([`NativeHost::retired_spans`]): the submission count when it was
/// replaced, the backend's work mark then, and the buffer.
type RetiredSpan<Buf> = (u64, Option<u64>, Rc<Buf>);

/// Whether a replaced span buffer retired at submission `at` with work mark `mark` may go at
/// submission `now`: once the work before `mark` has finished (`done`), or without a mark after
/// [`SPAN_GRACE`] submissions.
fn span_may_go(at: u64, mark: Option<u64>, now: u64, done: impl FnOnce(u64) -> bool) -> bool {
    match mark {
        Some(mark) => done(mark),
        None => at + SPAN_GRACE <= now,
    }
}

/// The most heap entries with a view of unmapped memory that are tried again when the pool table
/// changes ([`NativeHost::refresh_spans`]).
const UNMAPPED_ENTRIES: usize = 4096;

#[cfg(test)]
thread_local! {
    /// Heap entries [`NativeHost::refresh_spans`] mirrored again on this thread (tests: what a
    /// look costs).
    pub(crate) static SPAN_REFRESH_TRIED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Looks of [`NativeHost::refresh_spans`] through the entries that show a span.
    pub(crate) static SPANNED_LOOKS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// A span's key (64 KiB aligned start and length) and the version of its buffer.
pub(super) type SpanRef = ((usize, usize), u64);

/// The longest title range one span buffer covers.
const SPAN_LIMIT: usize = 1 << 30;
const IDLE_SPANS: usize = 64;

/// One entry per mapped pool, in the order expected by the live scan. Consecutive
/// mappings of one pool are common enough to collapse before allocating and sorting.
fn mapped_pools(maps: &[Mapping]) -> Vec<(usize, usize, u64)> {
    use page_chunks::Mode;
    let mode = Mode::read();
    if mode == Mode::Old {
        return mapped_pools_sorted(maps);
    }
    let pools = mapped_pools_seen(maps);
    if mode == Mode::Verify {
        let sorted = mapped_pools_sorted(maps);
        if pools != sorted {
            tracing::warn!(?pools, ?sorted, "the pools of the mappings differ");
        }
        return sorted;
    }
    pools
}

/// ~40 pools under ~60,000 mappings, whose neighbours are often of two pools in turn: a pool is
/// looked for among those seen and not listed again to be sorted away.
fn mapped_pools_seen(maps: &[Mapping]) -> Vec<(usize, usize, u64)> {
    let mut seen = FxHashSet::default();
    let mut last = [None; 2];
    for m in maps {
        let pool = (m.pool, m.base, m.pool_len);
        if !last.contains(&Some(pool)) {
            seen.insert(pool);
            last = [Some(pool), last[0]];
        }
    }
    let mut pools: Vec<_> = seen.into_iter().collect();
    pools.sort_unstable();
    pools
}

fn mapped_pools_sorted(maps: &[Mapping]) -> Vec<(usize, usize, u64)> {
    let mut pools = Vec::new();
    for m in maps {
        let pool = (m.pool, m.base, m.pool_len);
        if pools.last() != Some(&pool) {
            pools.push(pool);
        }
    }
    pools.sort_unstable();
    pools.dedup();
    pools
}

/// Revisions sampled before following a mapping list. The scanner and pager
/// can advance independently while the host prepares the page table.
struct FollowStamp {
    mapping: u64,
    live: u64,
    pager: u64,
}

/// With views by page: what one generation of the mapping list says of the pools' pages.
pub(crate) struct PageView {
    visibility: u64,
    /// The title pages of each pool the GPU can reach ([`super::regions::reachable`]).
    pub(crate) reach: FxHashMap<usize, Vec<u64>>,
    /// The mappings a page table is made of: all but those the title made for the CPU only
    /// and a pager's own view of its pool ([`super::give_back::pager_view`]).
    for_gpu: Rc<Vec<Mapping>>,
    /// The pools a pager of the title hands the pages of out and takes them back: a page of
    /// one that only the pager's view shows is free, and its runs are short.
    paged: FxHashSet<usize>,
}

/// Frames a run made for a command's range stays after the last command that asked for it.
const RUN_IDLE: u64 = 600;

struct Contract<B: GraphicsBackend> {
    pairs: Pairs,
    /// The memory the null view (pair 0) has, with size 0.
    null: Option<Rc<Pages<B>>>,
    /// The lock words of 64-bit image atomics under locks ([`NativeHost::lock_words`]).
    locks: Option<Rc<Pages<B>>>,
    /// A resource heap of the host's own, for shaders that need the pairs and the title bound none.
    heap: Option<Rc<NativeHeap<B>>>,
}

impl<B: GraphicsBackend> Default for Contract<B> {
    fn default() -> Self {
        Contract {
            pairs: Pairs::default(),
            null: None,
            locks: None,
            heap: None,
        }
    }
}

/// The fills of a submission that never committed, held on the CPU until every fence it waited
/// for reaches its value (#484).
struct HeldFills<B: GraphicsBackend> {
    waits: Vec<(Rc<B::Fence>, u64)>,
    /// Title address, length and byte value of each fill, in queue order. The address is
    /// resolved again when the fill is paid: the title may have unmapped it meanwhile.
    fills: Vec<(u64, usize, u8)>,
}

/// What one command resolved to: title addresses are made into buffers here, kept alive until the
/// submission has been handed over.
struct Prep<B: GraphicsBackend> {
    root: RootArgs,
    /// The pixel stage's own arguments.
    ps_root: Option<RootArgs>,
    bufs: Vec<Rc<B::Buffer>>,
    vertex: Vec<(usize, Rc<B::Buffer>, *const u8)>,
    index: Option<(Rc<B::Buffer>, *const u8)>,
    blit: Vec<(Rc<B::Buffer>, *const u8)>,
    /// The `ExecuteIndirect` argument record.
    indirect: Option<(Rc<B::Buffer>, *const u8)>,
    /// Its count buffer word and the record's index.
    count: Option<(Rc<B::Buffer>, *const u8, u32)>,
    /// The resource heap the work needs in place of the one the title bound (none bound).
    heap: Option<Rc<NativeHeap<B>>>,
    /// Unbounded stage bits (`STAGE_FIRST`, `STAGE_FRAGMENT`), whether any unbounded stage may
    /// write to the resource heap, and `[start, end)` into `execute`'s shared `HeapRange` buffer.
    heap_all_stages: u8,
    heap_all_writes: bool,
    heap_ranges: (usize, usize),
    heap_ranges_complete: bool,
}

fn push_stage_heap_ranges<B: GraphicsBackend>(
    stage: &StageHeapAccess,
    fragment: bool,
    root: &[Option<Root<B>>],
    bound_heap: Option<&Rc<NativeHeap<B>>>,
    p: &mut Prep<B>,
    ranges_from: usize,
    ranges: &mut Vec<HeapRange>,
) {
    if stage.unbounded {
        p.heap_all_stages |= if fragment { STAGE_FRAGMENT } else { STAGE_FIRST };
        p.heap_all_writes |= stage.unbounded_writes;
        if stage.unbounded_writes {
            return;
        }
    }
    let max_idx = baremetal_shader::emit::HEAP_VIEWS as usize - 1;
    let mut push = |start: usize, end: usize, writes: bool, pool_pairs: bool| {
        if start >= end || (stage.unbounded && !writes) {
            return;
        }
        if ranges.len() > ranges_from
            && let Some(last) = ranges.last_mut()
            && last.end == start
            && last.writes == writes
            && last.fragment == fragment
            && last.pool_pairs == pool_pairs
        {
            last.end = end;
        } else {
            ranges.push(HeapRange {
                start,
                end,
                writes,
                fragment,
                pool_pairs,
            });
        }
    };
    let mut included_pairs = false;
    for &elem in &stage.bounded {
        match elem {
            StageHeapElem::Table { slot, offset, writes } => {
                if let Some(Some(Root::Table(h, at))) = root.get(usize::from(slot))
                    && h.kind == HeapKind::Resource
                {
                    let idx = *at + offset as usize;
                    p.heap_ranges_complete &= idx <= max_idx;
                    let idx = idx.min(max_idx);
                    push(idx, idx + 1, writes, false);
                } else {
                    p.heap_ranges_complete = false;
                }
            }
            StageHeapElem::Pairs { .. } | StageHeapElem::RootPair { .. } => {
                if std::mem::replace(&mut included_pairs, true) {
                    continue;
                }
                let writes = stage.bounded.iter().any(|e| {
                    matches!(e, StageHeapElem::Pairs { writes: true } | StageHeapElem::RootPair { writes: true, .. })
                });
                if let Some(bh) = bound_heap {
                    let pairs = bh.pairs.get().1;
                    p.heap_ranges_complete &= pairs > 0;
                    push(bh.count, bh.count + 2 * pairs, writes, true);
                } else {
                    p.heap_ranges_complete = false;
                }
            }
            StageHeapElem::Fixed { index, writes } => {
                let idx = (index as usize).min(max_idx);
                p.heap_ranges_complete &= idx == index as usize;
                push(idx, idx + 1, writes, false);
            }
        }
    }
}

/// The bytes of an `ExecuteIndirect` argument record of `cmd`'s kind.
fn indirect_size<B: GraphicsBackend>(cmd: &Cmd<B>) -> u64 {
    match cmd {
        Cmd::Draw { call: DrawCall::Indexed { .. } | DrawCall::InstancedRect, .. } => 20,
        Cmd::Draw { call: DrawCall::Arrays { .. } | DrawCall::Rects, .. } => 16,
        _ => 12,
    }
}

enum Group {
    #[cfg(target_vendor = "apple")]
    Ambient(usize),
    #[cfg(target_vendor = "apple")]
    Upscale(usize),
    #[cfg(target_vendor = "apple")]
    Planes(usize),
    Compute(usize, usize),
    Blit(usize, usize),
    Render(usize, usize),
    Clear(usize),
    /// A pass of ours (`own_light`).
    Own(usize),
}

type HeapPair<B> = (Option<Rc<NativeHeap<B>>>, Option<Rc<NativeHeap<B>>>);

fn heaps<B: GraphicsBackend>(h: &HeapPair<B>) -> Heaps<'_, B> {
    Heaps {
        resource: h.0.as_ref().map(|h| &h.heap),
        sampler: h.1.as_ref().map(|h| &h.heap),
    }
}

/// The title's record in descriptor slot `handle` (tag, view index, generation).
pub(crate) fn record_at(handle: u64) -> [u8; 12] {
    record_read(handle).0
}

/// [`record_at`], and whether the record could be read (zeros when not).
fn record_read(handle: u64) -> ([u8; 12], bool) {
    let mut r = [0u8; 12];
    let read = super::safe_read(handle as *const u8, &mut r);
    (r, read)
}

/// [`record_at`] with a plain load, for a slot of a heap whose memory is known readable
/// ([`NativeHost::records_readable`]).
///
/// # Safety
/// `handle..handle + 12` is mapped readable. The title may store to it meanwhile, as it may
/// between any two reads of the kernel path.
pub(crate) unsafe fn record_loaded(handle: u64) -> [u8; 12] {
    // SAFETY: the caller's. Volatile: the bytes are the title's, never assumed unchanged.
    unsafe { (handle as *const [u8; 12]).read_volatile() }
}

#[cfg(target_vendor = "apple")]
impl<B: PresentBackend + DescriptorBackend> super::title::Title<B> {
    pub(super) fn mirror_heap_contents(&mut self, heap: &NativeHeap<B>, unordered_now_bytes: u64) {
        use crate::descriptor::View;
        let step = NativeHost::<B>::step(heap.kind);
        let eager = unordered_now_bytes > 0 && heap.kind == HeapKind::Resource;
        for index in 0..heap.count {
            let handle = heap.start + index as u64 * step;
            if !matches!(self.host.mirror_bound_index(heap, index), Ok(false)) || !eager || self.pending.is_empty() {
                continue;
            }
            // Heap-indexed shaders may be the only users of a UAV-only texture, so no list
            // names it. Ported from readmet3xt-lab/foxhound (GPL-3.0), commit 86ed737 (#230).
            let record = if self.host.records_readable(heap) {
                // SAFETY: the heap's whole range is readable, and `index` is inside it.
                unsafe { record_loaded(handle) }
            } else {
                record_at(handle)
            };
            let Ok(&(View::Shader(key, _) | View::Unordered(key, ..))) = crate::descriptor::view_records().get(record) else {
                continue;
            };
            if self.pending.get(&key).is_some_and(|info| {
                !info.render_target() && info.desc().is_some_and(|desc| {
                    desc.unordered_access
                        && super::textures::host_texture_bytes(&desc)
                            .saturating_mul(u64::from(info.layout.desc.samples.max(1))) <= unordered_now_bytes
                })
            }) && self.realize(key) {
                let _ = self.host.mirror_bound_index(heap, index);
            }
        }
    }
}

/// Whether two records are the same bytes: two integer compares, not a call.
#[inline(always)]
pub(crate) fn same_record(a: &[u8; 12], b: &[u8; 12]) -> bool {
    let words = |r: &[u8; 12]| {
        (u64::from_ne_bytes(r[..8].try_into().expect("8 bytes")), u32::from_ne_bytes(r[8..].try_into().expect("4 bytes")))
    };
    words(a) == words(b)
}

/// Descriptor bytes alone do not identify a GPU view: streaming can remap the
/// same title address to another pool slice without changing the descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MirrorStamp {
    record: [u8; 12],
    memory: u64,
    /// An address-only buffer record naming zero cannot change without a record rewrite.
    fixed_null: bool,
    /// The quick path cleared the slot's auxiliary view state when publishing this stamp.
    quick_buffer: bool,
    /// The single key this view names and its version. None uses the global epoch instead
    /// (address-only views, samplers, and UAVs with a separate counter resource).
    resources: Option<(usize, u64)>,
    /// Global epoch when the dependency was last checked, so the usual table scan needs no
    /// descriptor decode or resource-version lookup. Pending mirrors always use this epoch.
    epoch: Cell<u64>,
    /// What else the view follows (`BAREMETAL_REMIRROR=buffers`, `buffer_epoch`).
    follows: buffer_epoch::Follows,
}

#[cfg(any(test, target_vendor = "apple"))]
impl MirrorStamp {
    #[inline]
    pub(crate) fn carries(&self, record: &[u8; 12], key: usize, version: u64) -> bool {
        same_record(&self.record, record) && self.resources == Some((key, version))
    }
}

impl Nothing {
    fn of(e: crate::descriptor::RecordError) -> Self {
        use crate::descriptor::RecordError;
        match e {
            RecordError::Empty => Nothing::Empty,
            RecordError::Foreign => Nothing::Foreign,
            RecordError::Stale => Nothing::DeadView,
        }
    }

    /// Why `view`, which `decode` made nothing of, did not decode.
    fn undecoded<T>(view: &crate::descriptor::View, resources: &CacheMap<usize, Res<T>>) -> Self {
        use crate::descriptor::View;
        match view {
            View::Shader(r, _) | View::Unordered(r, ..) if !resources.contains_key(r) => Nothing::Unregistered,
            _ => Nothing::Unknown,
        }
    }

    #[cfg(target_vendor = "apple")]
    fn metric(self) -> Metric {
        match self {
            Nothing::Empty => Metric::MissEmpty,
            Nothing::Foreign => Metric::MissForeign,
            Nothing::DeadView => Metric::MissDeadView,
            Nothing::Unregistered => Metric::MissUnregistered,
            Nothing::Unknown => Metric::MissUnknown,
        }
    }
}

impl<B: DescriptorBackend> NativeHost<B> {
    #[cfg(test)]
    pub(super) fn enable_descriptor_batch_for_test(&mut self) {
        self.descriptor_batch = descriptor_batch::Mode::On;
    }

    pub fn new(backend: B) -> Self {
        Self::with_memory(backend, Arc::new(PoolTable::default()))
    }

    /// A host over a pool table the pool observer already feeds.
    pub fn with_memory(backend: B, memory: Arc<PoolTable>) -> Self {
        let longest = backend.longest_buffer();
        let window = pool_window_bytes();
        let runs_by_mapping = super::regions::by_mapping(
            baremetal_core::switches::POOL_PAGES_SHOW.var().ok().as_deref(),
            cfg!(target_os = "ios"),
        );
        let live = (window != 0).then(|| {
            let all = baremetal_core::switches::POOL_PAIRS.var().is_ok_and(|v| v.trim() == "all");
            let by_use = pairs_asked("commands") && !pairs_asked("pages");
            let idle = baremetal_core::switches::POOL_PAIRS_IDLE.var().ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0);
            let live = super::live::Live::new(pair_chunk(), all);
            let live = Arc::new(if by_use { live.by_use(idle) } else { live });
            tracing::info!(
                window_mib = window >> 20,
                chunk_mib = pair_chunk() >> 20,
                every_chunk = all,
                only_mapped_for_the_gpu = graphics_pairs(),
                only_given_to_commands = live.uses(),
                by_page = pairs_asked("pages"),
                idle_frames = idle,
                "title pools are shown to the GPU by window, and to shaders that compute addresses by chunk (BAREMETAL_POOL_WINDOW_MB, BAREMETAL_POOL_CHUNK_MB, BAREMETAL_POOL_PAIRS)"
            );
            #[cfg(target_vendor = "apple")]
            if super::live::scan_shows_pages(pairs_asked("pages"), runs_by_mapping) {
                super::live::start_scanning(&live);
            }
            live
        });
        let pairs = if live.is_some() { Pairs::chunked(pair_chunk()) } else { Pairs::default() };
        // Views over runs of pages: thousands of pairs, for which heaps made from now on have room.
        let regions = (live.is_some() && pairs_asked("pages")).then(|| {
            addr::reserve(addr::PAIRS_BY_PAGE);
            let gap = baremetal_core::switches::POOL_PAGES_GAP_KB.var().ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0);
            RefCell::new(super::regions::Regions::new(gap << 10, RUN_IDLE))
        });
        let runs_idle = super::runs_idle::RunsIdle::from_switch(regions.is_some());
        if runs_idle.on() {
            memory.track_idle_edits();
        }
        let viewed = viewed_pages::Viewed::new(if runs_idle.on() { baremetal_core::pool_runs::viewed() } else { baremetal_core::pool_runs::RunsViewed::Off });
        NativeHost {
            backend,
            own_light: RefCell::default(),
            keep_placed_srv: baremetal_core::switches::TEXTURE_KEEP_PLACED_SRV.on(),
            span_prune: baremetal_core::switches::SPAN_PRUNE.on(),
            strict_sampled: baremetal_core::switches::STRICT_SAMPLED.on(),
            sampled_replay: baremetal_core::switches::SAMPLED_REPLAY.on(),
            replay_in_run: baremetal_core::switches::QUICK_REPLAY.on(),
            disjoint_slots: baremetal_core::switches::DISJOINT_SLOTS.on(),
            cache_mirrors: std::env::var_os("BAREMETAL_MIRROR_CACHE").is_none_or(|v| v != "0"),
            mirror_cache: RefCell::default(),
            mirror_releases: RefCell::default(),
            mirror_keep: PrepMode::read(&baremetal_core::switches::MIRROR_KEEP),
            mirror_kept: RefCell::default(),
            mirror_compare: RefCell::default(),
            mirror_compared: Cell::default(),
            mirror_cache_limit: std::env::var("BAREMETAL_MIRROR_CACHE_LIMIT").ok().and_then(|n| n.parse::<usize>().ok()).filter(|n| *n > 0).unwrap_or(mirror_cache::CACHE_LIMIT),
            mirror_misses: RefCell::default(),
            #[cfg(target_vendor = "apple")]
            cache_working: RefCell::default(),
            dense_entries: std::env::var("BAREMETAL_DENSE_ENTRIES").as_deref() != Ok("0"),
            record_loads: std::env::var("BAREMETAL_RECORD_LOADS").as_deref() != Ok("0"),
            table_ahead: super::table_ahead::Ahead::read(),
            looked: Cell::new((0, 0)),
            typed_rule: typed_entries::Rule::read(),
            #[cfg(test)]
            looked_at: Cell::new(0),
            prep_scope: Cell::new(0),
            quick: RefCell::default(),
            entry_cache: RefCell::default(),
            entry_mode: Cell::new(match std::env::var("BAREMETAL_ENTRY_CACHE").as_deref() {
                Ok("1") => EntryMode::On,
                Ok("verify") => EntryMode::Verify,
                _ => EntryMode::Off,
            }),
            entry_hits: Cell::new(0),
            entry_missed: Cell::new(0),
            carry_pages: baremetal_core::switches::POOL_PAGES_CARRY.on(),
            #[cfg(test)]
            page_hits: Cell::new(0),
            #[cfg(test)]
            replayed_in_run: Cell::new(0),
            #[cfg(test)]
            quick_mirrored: Cell::new(0),
            quick_buffer_cleanup: mirror_cache::PrepMode::read(&baremetal_core::switches::QUICK_BUFFER_CLEANUP),
            quick_run: quick_run::Switch::new(mirror_cache::PrepMode::read(&baremetal_core::switches::QUICK_RUN)),
            pool_map_signature: mirror_cache::PrepMode::read(&baremetal_core::switches::POOL_MAP_SIGNATURE),
            fast_buffers: std::env::var("BAREMETAL_BUFFER_FAST").as_deref() != Ok("0"),
            follow_pool_views: std::env::var("BAREMETAL_FOLLOW_POOL_VIEWS").as_deref() != Ok("0"),
            follow_changed: std::env::var("BAREMETAL_FOLLOW_CHANGED").as_deref() != Ok("0"),
            descriptor_batch: descriptor_batch::Mode::from_switch(),
            #[cfg(target_vendor = "apple")]
            guest_mode: crate::descriptor::guest_mode(),
            #[cfg(not(target_vendor = "apple"))]
            guest_mode: PrepMode::Off,
            guest_page_limit: guest_descriptors::page_limit(baremetal_core::switches::GUEST_PAGE_LIMIT.var().ok().as_deref()),
            guest_stale: RefCell::default(),
            guest_clear: RefCell::default(),
            table_clean: std::env::var("BAREMETAL_TABLE_CLEAN").as_deref() != Ok("0"),
            table_ranges: std::env::var("BAREMETAL_TABLE_CLEAN_RANGES").as_deref() != Ok("0"),
            clean_tables: Default::default(),
            note_written_memo: super::command_verify::PrepMode::read(&baremetal_core::switches::NOTE_WRITTEN_MEMO),
            note_written_fast: super::command_verify::PrepMode::read(&baremetal_core::switches::NOTE_WRITTEN_FAST),
            note_written_epoch: Cell::new(1),
            note_written_scratch: RefCell::default(),
            walked: RefCell::default(),
            room: RefCell::default(),
            command_room: RefCell::default(),
            memory_table_fast: super::command_verify::PrepMode::read(&baremetal_core::switches::MEMORY_TABLE_FAST),
            memory_table_scratch: RefCell::default(),
            retired_tables: RefCell::default(),
            memory_table_words_len: RefCell::default(),
            memory_table_inputs: RefCell::default(),
            buffer_follow: buffer_epoch::Mode::now(),
            buffers_epoch: Cell::new(0),
            buffer_keys: RefCell::default(),
            range_log: RefCell::default(),
            sampled_ranges: RefCell::default(),
            policy_ranges: RefCell::default(),
            image_log: RefCell::default(),
            twin_fast: super::command_verify::PrepMode::read(&baremetal_core::switches::TWIN_FAST),
            last_pool: RefCell::default(),
            release_generation: Cell::new(u64::MAX),
            args_memo: RefCell::new(ArgsMemo { at: (u64::MAX, 0), bufs: Default::default(), views: Default::default() }),
            args_memo_on: baremetal_core::switches::ARGS_MEMO.on(),
            #[cfg(target_vendor = "apple")]
            trace_mirrors: frame_time::enabled(),
            memory,
            buffers: RefCell::default(),
            longest,
            buffers_high: RefCell::default(),
            window,
            windows: RefCell::default(),
            live,
            marked: RefCell::default(),
            idling: RefCell::default(),
            idled_runs: Cell::new(None),
            runs_idle: RefCell::new(runs_idle),
            viewed,
            table_patch: RefCell::default(),
            regions,
            gone_runs: RefCell::new(gone_runs::GoneRuns::new(baremetal_core::switches::POOL_RELEASE_GONE_RUNS.on()).configured(baremetal_core::switches::POOL_RELEASE_REWRITE.var_os().as_deref())),
            page_view: RefCell::default(),
            page_chunks: RefCell::default(),
            runs_fresh: Cell::new(u64::MAX),
            texture_pages: RefCell::default(),
            texture_pages_counted: Cell::new(0),
            texture_pages_cut: Cell::new(0),
            use_marks: RefCell::default(),
            null_textures: RefCell::default(),
            keep_runs: baremetal_core::switches::POOL_PAGES_KEEP.on(),
            runs_by_mapping,
            aliases: RefCell::default(),
            new_aliases: Cell::default(),
            released: RefCell::default(),
            held_pools: RefCell::default(),
            followed: Cell::new(0),
            maps: RefCell::default(),
            resources: RefCell::default(),
            #[cfg(any(test, target_vendor = "apple"))]
            copied_buffers: Default::default(),
            own: RefCell::default(),
            pending_own: RefCell::default(),
            own_made: Cell::new(0),
            own_seen: Cell::new(0),
            resources_epoch: std::cell::Cell::new(0),
            resource_versions: RefCell::default(),
            dropped: RefCell::default(),
            heaps: RefCell::default(),
            contract: RefCell::new(Contract { pairs, ..Contract::default() }),
            spans: RefCell::default(),
            retired_spans: RefCell::default(),
            // Not a generation the table has: the first submission checks.
            span_generation: std::cell::Cell::new(u64::MAX),
            spans_made: std::cell::Cell::new(0),
            // Not a count the host has had: the first look goes through them.
            spans_looked: std::cell::Cell::new(u64::MAX),
            submissions: std::cell::Cell::new(0),
            unset_roots: std::cell::Cell::new(0),
            no_targets: std::cell::Cell::new(0),
            unmapped: std::cell::Cell::new(0),
            unmapped_kinds: RefCell::default(),
            cleared: std::cell::Cell::new(0),
            failed: std::cell::Cell::new(0),
            passes: std::cell::Cell::new(0),
            held_fills: RefCell::default(),
            typed_views: std::cell::Cell::new(0),
            written: Default::default(),
            gpu_written: Default::default(),
            evicted: Default::default(),
            #[cfg(any(test, target_vendor = "apple"))]
            texture_give_ups: Default::default(),
            covered: Default::default(),
            wanted: Default::default(),
            unordered: Default::default(),
            depths: RefCell::default(),
            twins: RefCell::default(),
            twin_remirror: RefCell::default(),
            twin_copies: std::cell::Cell::new(0),
            clearable: RefCell::default(),
            #[cfg(target_vendor = "apple")]
            held_memory: RefCell::default(),
            #[cfg(target_vendor = "apple")]
            texture_gpu_writes: RefCell::default(),
        }
    }

    /// Texture `key` was made a render target: an unordered access clear of it is a render
    /// pass's load action ([`Self::unordered_clear_target`]).
    pub fn register_attachable(&self, key: usize) {
        self.clearable.borrow_mut().insert(key);
    }

    /// Copies between a depth texture and its writable twin so far ([`super::twin`]).
    pub fn twin_copies(&self) -> u64 {
        self.twin_copies.get()
    }

    /// Texture `key`, registered as `texture`, is a depth texture as `desc` says: an unordered
    /// access view of it shows a plane of a writable twin instead ([`super::twin`]).
    pub fn register_depth(&self, key: usize, texture: &Rc<B::Texture>, desc: &TextureDesc) {
        if super::twin::plane_formats(desc.format).is_some() {
            self.twins.borrow_mut().remove(&key);
            self.depths.borrow_mut().insert(key, (texture.clone(), *desc));
            self.resources_changed(key);
        }
    }

    /// Plane `plane` of the twin of depth texture `key`, if it has one (tests read it back).
    #[cfg(test)]
    pub(crate) fn twin_plane_of(&self, key: usize, plane: usize) -> Option<Rc<B::Texture>> {
        Some(self.twins.borrow().get(&key)?.as_ref()?.planes.get(plane)?.texture.clone())
    }

    /// What an unordered access clear of `view` clears: the level of a texture the view names
    /// (the plane of its twin, for a depth texture), as an attachment, with its host format when
    /// known and a description for traces; or a buffer view's range. A texture the host has not
    /// realized gives `None`.
    #[cfg(target_vendor = "apple")]
    pub(crate) fn unordered_clear_target(&self, view: &crate::descriptor::View) -> Option<(ClearTarget<B>, String, (u32, u32))> {
        let resources = self.resources.borrow();
        match decode(view, &resources)? {
            Decoded::Buffer { addr, size, .. } => Some((ClearTarget::Buffer(addr, size as usize), "buffer".into(), (size, 0))),
            Decoded::Image { resource, mips, slices, .. } => {
                let Some(Res::Texture(texture)) = resources.get(&resource) else { return None };
                let texture = texture.clone();
                let regions = baremetal_core::switch_on!(baremetal_core::switches::UAV_CLEAR_REGIONS);
                let info = texture_info_of(resource).or_else(|| {
                    let (address, desc) = regions.then(|| super::uav_clear_regions::placed_texture(view)).flatten()?;
                    crate::resource::placed_info(address, desc)
                });
                let (format, size) = info.as_ref().map_or((0, (0, 0)), |i| (i.format, (i.width, i.height)));
                if let Some((plane, _)) = self.twin_plane(resource, &texture, view) {
                    return Some((ClearTarget::Texture(plane.clone(), self.twin_clear_format(resource, &plane, view)), format!("depth twin of format {format}"), size));
                }
                if self.depths.borrow().contains_key(&resource) {
                    return None;
                }
                let attachable = self.clearable.borrow().contains(&resource);
                let mip = mips.map_or(0, |m| m.0 as usize);
                if regions
                    && let Some(desc) = info.and_then(|i| i.desc())
                    && desc.dim != TexDim::D3
                {
                    let target = super::uav_clear_regions::target(&self.backend, texture, &desc, mip, slices, attachable)?;
                    return Some((target, format!("texture of format {format} level {mip}"), size));
                }
                if !attachable {
                    return None;
                }
                let own = info_format(resource);
                let target = if mip == 0 {
                    texture
                } else {
                    Rc::new(self.backend.create_texture_view(&texture, &ViewDesc { format: own?, dim: None, mips: (mip, 1), slices: (0, usize::MAX), swizzle: ViewDesc::IDENTITY }).ok()?)
                };
                Some((ClearTarget::Texture(target, own), format!("texture of format {format} level {mip}"), size))
            }
            Decoded::Sampler { .. } => None,
        }
    }

    /// The format an unordered access clear of `view` writes to twin `plane` of depth texture
    /// `resource` in: the plane's own (`twin::plane_formats`), whatever the view's, as the plane
    /// is a texture of that format; but R16_UNORM for a 16-bit unorm view of a float plane (the
    /// console's 16-bit depth held as host float depth), so a uint clear's 16 bits are its value.
    #[cfg(target_vendor = "apple")]
    fn twin_clear_format(&self, resource: usize, plane: &Rc<B::Texture>, view: &crate::descriptor::View) -> Option<Format> {
        use crate::descriptor::View;
        let desc = self.depths.borrow().get(&resource)?.1;
        let twins = self.twins.borrow();
        let i = twins.get(&resource)?.as_ref()?.planes.iter().position(|p| Rc::ptr_eq(&p.texture, plane))?;
        let physical = twin::plane_formats(desc.format)?.get(i)?.0;
        let requested = match view {
            View::Unordered(_, _, Some(d)) => super::descriptors::format(d[0]),
            View::Placed(_, _, d) => super::descriptors::format(d[0]),
            _ => None,
        };
        Some(match (physical, requested) {
            (Format::R32Float, Some(Format::R16Unorm)) => Format::R16Unorm,
            _ => physical,
        })
    }

    /// The title texture the table bound at root `slot` shows at `entry` (debugging).
    #[cfg(any(target_vendor = "apple", test))]
    pub(crate) fn table_texture(&self, root: &[Option<Root<B>>], slot: usize, entry: usize) -> Option<usize> {
        let Some(Some(Root::Table(h, at))) = root.get(slot) else { return None };
        if h.kind != HeapKind::Resource || at + entry >= h.count {
            return None;
        }
        match self.entry_view_of(h, at + entry)? {
            crate::descriptor::View::Shader(r, Some(d)) | crate::descriptor::View::Unordered(r, _, Some(d)) if d[1] != 1 => Some(r),
            _ => None,
        }
    }

    /// Resolves the exact bound image at submission, including trimmed mips and typed views.
    #[cfg(target_vendor = "apple")]
    fn ambient_image(&self, root: &[Option<Root<B>>], at: (usize, usize), write: bool) -> Option<Rc<B::Texture>> {
        self.bound_image(root, at, write).map(|found| found.0)
    }

    /// As [`Self::ambient_image`], with the key of the title texture.
    pub(super) fn bound_image(
        &self, root: &[Option<Root<B>>], (slot, entry): (usize, usize), write: bool,
    ) -> Option<(Rc<B::Texture>, usize)> {
        use crate::descriptor::View;
        let Some(Some(Root::Table(heap, start))) = root.get(slot) else { return None };
        let index = start.checked_add(entry)?;
        if heap.kind != HeapKind::Resource || index >= heap.count {
            return None;
        }
        let view = self.entry_view_of(heap, index)?;
        match &view {
            View::Unordered(..) | View::Placed(true, ..) if write => {}
            View::Shader(..) | View::Placed(false, ..) if !write => {}
            _ => return None,
        }
        let resources = self.resources.borrow();
        let Decoded::Image { resource, mips, slices, dim, format, swizzle, .. } = decode(&view, &resources)? else {
            return None;
        };
        let Res::Texture(texture) = resources.get(&resource)? else { return None };
        if let Some((plane, format)) = self.twin_plane(resource, texture, &view) {
            let desc = twin::plane_view(format, mips, swizzle);
            return self.backend.create_texture_view(&plane, &desc).ok().map(|view| (Rc::new(view), resource));
        }
        let (Some(format), Some((first, count))) = (format.or_else(|| info_format(resource)), mips) else {
            return Some((texture.clone(), resource));
        };
        // The resolve can bind the stencil plane of a packed depth-stencil resource.
        // Ambient shading reads the depth plane of that same resource and subresource.
        let format = if !write && format == Format::X32Stencil8 {
            Format::D32FloatS8
        } else {
            format
        };
        let (dropped, host_mips) = self.dropped.borrow().get(&resource).copied().unwrap_or((0, 0));
        let desc = ViewDesc {
            format,
            dim,
            mips: super::textures::host_mip_range(first as usize, count as usize, dropped, host_mips),
            slices: slices.map_or((0, usize::MAX), |(a, b)| (a as usize, b as usize)),
            swizzle,
        };
        self.backend.create_texture_view(texture, &desc).ok().map(|view| (Rc::new(view), resource))
    }

    /// Every twin plane there is: its depth texture's key, the plane's index, its texture, and
    /// the texture's width, height and bytes a texel (for traces).
    #[cfg(target_vendor = "apple")]
    pub(crate) fn twin_planes(&self) -> Vec<TwinPlane<B::Texture>> {
        let depths = self.depths.borrow();
        let mut out = Vec::new();
        for (key, twin) in self.twins.borrow().iter() {
            let (Some(twin), Some((_, desc))) = (twin, depths.get(key)) else { continue };
            let formats = twin::plane_formats(desc.format).unwrap_or(&[]);
            for (i, p) in twin.planes.iter().enumerate() {
                out.push((*key, i, p.texture.clone(), [desc.width, desc.height, formats.get(i).map_or(0, |f| f.1)]));
            }
        }
        out
    }

    /// Every twin's depth texture with its key, the twin's depth plane, and the width, height
    /// and bytes a texel of that plane (for traces).
    #[cfg(target_vendor = "apple")]
    pub(crate) fn twin_depths(&self) -> Vec<TwinDepth<B::Texture>> {
        let depths = self.depths.borrow();
        let mut out = Vec::new();
        for (key, twin) in self.twins.borrow().iter() {
            let (Some(twin), Some((_, desc))) = (twin, depths.get(key)) else { continue };
            let bytes = twin::plane_formats(desc.format).and_then(|f| f.first()).map_or(0, |f| f.1);
            if let Some(p) = twin.planes.first() {
                out.push((*key, twin.depth.clone(), p.texture.clone(), [desc.width, desc.height, bytes]));
            }
        }
        out
    }

    /// A view of a depth plane: unordered views create a writable twin, and later colour
    /// reads share it. All resource keys backed by one host texture share one plane-aware twin.
    /// Depth-format reads stay on the depth texture. `BAREMETAL_DEPTH_TWINS=0` disables twins.
    fn twin_plane(&self, resource: usize, depth: &Rc<B::Texture>, view: &crate::descriptor::View) -> Option<(Rc<B::Texture>, Format)> {
        use crate::descriptor::View;
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("BAREMETAL_DEPTH_TWINS").is_none_or(|v| v != "0")) {
            return None;
        }
        let (unordered, d): (bool, &[u32]) = match view {
            View::Unordered(_, _, Some(d)) => (true, d),
            View::Shader(_, Some(d)) => (false, d),
            View::Placed(unordered, _, d) => (*unordered, d),
            _ => return None,
        };
        let (mip, plane) = if unordered { (d[2], d[3]) } else { (d[4], d[6]) };
        if d[1] != 4 || (mip != 0 && (unordered || !twin::preserve_view())) {
            return None;
        }
        // Only these view formats can show a plane (the match below), and a view in a depth
        // format still registers its texture as before; checked first, so a colour texture's
        // view (most of a frame's image entries) does not read the title's resource description,
        // which costs tens of microseconds, at every mirror (derz92, on pull request 437).
        let requested = super::descriptors::format(d[0])?;
        if !(requested.is_depth()
            || matches!(
                requested,
                Format::R32Float | Format::R32Uint | Format::R16Unorm | Format::R16Uint | Format::R8Uint
            ))
        {
            return None;
        }
        if !self.depths.borrow().contains_key(&resource) {
            let desc = texture_info_of(resource)?.desc()?;
            self.register_depth(resource, depth, &desc);
        }
        let desc = self.depths.borrow().get(&resource)?.1;
        let physical = twin::plane_formats(desc.format)?.get(plane as usize)?.0;
        let format = match (physical, requested) {
            (Format::R32Float, Format::R32Float | Format::R32Uint)
            | (Format::R16Unorm, Format::R16Unorm | Format::R16Uint)
            | (Format::R8Uint, Format::R8Uint) => requested,
            // The console's 16-bit depth with stencil is held as host float depth.
            (Format::R32Float, Format::R16Unorm) => Format::R32Float,
            _ => return None,
        };
        let known = self.twins.borrow().values().flatten().find(|t| Rc::ptr_eq(&t.depth, depth)).cloned();
        let twin = if let Some(twin) = known {
            twin
        } else {
            if !unordered || self.twins.borrow().contains_key(&resource) {
                return None;
            }
            let made = match Twin::new(&self.backend, depth, &desc) {
                Ok(t) => {
                    tracing::info!(format = ?desc.format, width = desc.width, height = desc.height, planes = t.planes.len(), mips = desc.mips, layers = desc.depth_or_layers, "a writable twin for a depth texture");
                    Rc::new(t)
                }
                Err(e) => {
                    tracing::warn!(error = %e, ?desc, "no writable twin for a depth texture: its unordered writes are lost");
                    self.twins.borrow_mut().insert(resource, None);
                    return None;
                }
            };
            // Colour reads mirrored before the first UAV must now follow the twin too,
            // including resource aliases that share this host texture and bindless SRVs
            // outside any bound table (#230).
            for (&key, res) in self.resources.borrow().iter() {
                if matches!(res, Res::Texture(t) if Rc::ptr_eq(t, depth)) {
                    self.resources_changed(key);
                    self.twin_remirror.borrow_mut().push(key);
                }
            }
            made
        };
        let texture = twin.planes.get(plane as usize)?.texture.clone();
        self.twins.borrow_mut().insert(resource, Some(twin));
        Some((texture, format))
    }

    fn flush_twin_remirror(&self) {
        if self.twin_remirror.borrow().is_empty() {
            return;
        }
        let keys = std::mem::take(&mut *self.twin_remirror.borrow_mut());
        for key in keys {
            if matches!(self.resources.borrow().get(&key), Some(Res::Texture(_))) {
                self.remirror_shown(key);
            }
        }
    }

    /// Draws and clears dropped so far because none of their targets has a host texture.
    pub fn no_targets(&self) -> u64 {
        self.no_targets.get()
    }

    /// Draws and dispatches dropped so far because they read a root parameter never set.
    pub fn unset_roots(&self) -> u64 {
        self.unset_roots.get()
    }

    /// Commands dropped so far because they name title memory outside every mapped pool.
    pub fn unmapped(&self) -> u64 {
        self.unmapped.get()
    }

    /// With `BAREMETAL_TRACE_TARGETS=1`: the `n` kinds of commands dropped most often at unmapped
    /// title memory so far (kind and error text, with their counts), and how many kinds there are.
    pub fn unmapped_kinds(&self, n: usize) -> (usize, Vec<(u64, String)>) {
        let kinds = self.unmapped_kinds.borrow();
        let mut top: Vec<(u64, String)> = kinds.iter().map(|(k, &c)| (c, k.clone())).collect();
        top.sort_unstable_by(|a, b| b.cmp(a));
        top.truncate(n);
        (kinds.len(), top)
    }

    /// Commands dropped so far because the host could not prepare them (not an unset root
    /// parameter, not unmapped memory).
    pub fn failed(&self) -> u64 {
        self.failed.get()
    }

    /// Passes handed to the backend so far (compute, render and blit; a clear is a render pass).
    pub fn passes(&self) -> u64 {
        self.passes.get()
    }

    /// Buffer heap entries promoted lazily to `texture_buffer` views so far.
    pub fn typed_views(&self) -> u64 {
        self.typed_views.get()
    }

    /// Resource heaps the title made (the host's own contract heap apart).
    pub fn resource_heaps(&self) -> usize {
        self.heaps.borrow().iter().filter(|h| h.kind == HeapKind::Resource).count()
    }

    /// Buffer heap entries across all resource heaps that currently hold a live `texture_buffer`
    /// view (overwriting an entry with `write_buffer` / `write_texture` or `clear_entry` drops it).
    pub fn live_typed_views(&self) -> usize {
        self.heaps
            .borrow()
            .iter()
            .map(|h| self.backend.heap_typed_views(&h.heap))
            .sum()
    }

    /// The table the pool observer keeps current; register it as (or call it from) the observer.
    pub fn memory(&self) -> Arc<PoolTable> {
        self.memory.clone()
    }

    /// The buffer and pool-mapping address of `[addr, addr + len)` of title memory.
    /// Outside every pool, a buffer in the host's own memory that holds the whole range.
    pub fn resolve(&self, addr: u64, len: u64) -> Result<(Rc<B::Buffer>, *const u8), PrepError> {
        crate::native::freed::check(addr, len, "resolve");
        self.forget_released();
        match self.memory.resolve(addr, len) {
            Some((pool, ptr)) => Ok((self.pool_buffer(pool.id, pool.base, pool.len, ptr as usize, len as usize)?, ptr)),
            None => self.own_buffer(addr, len)
                .map_or_else(|| self.span(addr, len).map(|(buf, ptr, _)| (buf, ptr)), Ok),
        }
    }

    /// [`Self::resolve`] for a heap entry: also the span the view is shown through, if it is
    /// (its key and the buffer's version), for [`Self::refresh_spans`], and the host-memory buffer
    /// key if it resolved through [`Self::own_buffer`].
    fn resolve_view(&self, addr: u64, len: u64) -> Result<ResolvedView<B::Buffer>, PrepError> {
        self.forget_released();
        if self.fast_buffers && let Some((buf, ptr)) = self.resolve_pool_cached(addr, len)? {
            return Ok(ResolvedView { buf, ptr, span: None, own: None });
        }
        match self.memory.resolve(addr, len) {
            Some((pool, ptr)) => Ok(ResolvedView {
                buf: self.pool_buffer(pool.id, pool.base, pool.len, ptr as usize, len as usize)?,
                ptr,
                span: None,
                own: None,
            }),
            None => match self.own_buffer_key(addr, len) {
                Some((buf, ptr, key)) => Ok(ResolvedView { buf, ptr, span: None, own: Some(key) }),
                None => self.span(addr, len).map(|(buf, ptr, at)| ResolvedView {
                    buf,
                    ptr,
                    span: Some(at),
                    own: None,
                }),
            },
        }
    }

    /// The usual buffer view fits one mapping. Reuse its pool wrap without a mutex or hash
    /// lookup; otherwise binary-search the existing immutable, generation-tagged snapshot.
    fn resolve_pool_cached(&self, addr: u64, len: u64) -> Result<Option<ResolvedBuffer<B::Buffer>>, String> {
        Ok(self.resolve_pool_followed(addr, len)?.map(|(buf, ptr, _)| (buf, ptr)))
    }

    /// [`Self::resolve_pool_cached`], with the signature of the title's mappings under the view
    /// ([`Self::alias_signature`]) for [`Self::follow_title_pages`]: the one mapping's, kept with
    /// the mapping, where the view's pages are all in it (one walk of the pool table a mapping
    /// and pool-table generation, not one a view). `None` with `BAREMETAL_FOLLOW_POOL_VIEWS=0`.
    fn resolve_pool_followed(&self, addr: u64, len: u64) -> Result<Option<FollowedBuffer<B::Buffer>>, String> {
        let Some(end) = addr.checked_add(len.max(1)) else { return Ok(None) };
        let generation = self.memory.generation();
        let fits = |m: &Mapping| m.at <= addr && end <= m.at.saturating_add(m.len);
        // The signature of a view `m` holds: `m`'s own where the view's pages are all in `m`.
        let signature = |m: &Mapping, of_mapping: Option<u64>| {
            if !self.follow_pool_views { return None; }
            match Self::alias_range(addr, len) {
                Some((base, end)) if m.at <= base && end <= m.at.saturating_add(m.len) => of_mapping,
                _ => self.alias_signature(addr, len),
            }
        };
        // The reference remembers one mapping; a ring heap's views alternate over a few pools.
        let ways = if self.dense_entries { POOL_WAYS } else { 1 };
        {
            let mut last = self.last_pool.borrow_mut();
            if last.generation == generation {
                for i in 0..ways {
                    // A pool in two buffers: which one depends on the range, not on the mapping.
                    if let Some((m, buf, sig, _)) = &last.hits[i]
                        && fits(m)
                        && m.pool_len as usize <= self.longest
                        && self.window == 0
                        && self.regions.is_none()
                    {
                        let found = (buf.clone(), (m.base as u64 + m.offset + addr - m.at) as *const u8, signature(m, *sig));
                        if i != 0 { last.hits.swap(0, i); }
                        #[cfg(target_vendor = "apple")]
                        if self.trace_mirrors { frame_time::count(Metric::PoolLast, 1); }
                        return Ok(Some(found));
                    }
                }
            }
        }
        // One lookup in the pool table, not a snapshot of all of it (`mapping_list`): streaming
        // changes the table between draws, and a snapshot made again per change cost about a
        // fifth of the remirror time in the world (#537). `generation` was read before the
        // lookup, so a change after it only makes the hit below stale, never wrong.
        let Some(m) = self.memory.mapping_at(addr) else { return Ok(None) };
        if !fits(&m) { return Ok(None); } // multi-mapping runs/spans use the established resolver
        let ptr = (m.base as u64 + m.offset + addr - m.at) as *const u8;
        let buf = self.pool_buffer(m.pool, m.base, m.pool_len as usize, ptr as usize, len as usize)?;
        let of_mapping = self.pool_mapping_signature(&m, generation);
        let mut last = self.last_pool.borrow_mut();
        if last.generation != generation {
            last.generation = generation;
            last.hits = Default::default();
        }
        let held = self.backend.buffer_range(&buf);
        // A temporary run that spans other runs has its own aging in Regions::hold.
        // Cache only an exact main run, and only while its topology is unchanged.
        let runs = self.regions.as_ref().and_then(|r| {
            let r = r.borrow();
            let (from, bytes) = r.held(m.pool, m.offset + (addr - m.at), len)?;
            (held == Some((m.base + from as usize, bytes as usize))).then(|| (r.generation(), from, bytes))
        });
        if self.dense_entries && self.regions.is_some() && self.pool_map_signature == mirror_cache::PrepMode::On {
            last.pages.put(generation, addr, m, of_mapping, runs);
        }
        if self.regions.is_none() || runs.is_some() {
            last.remember(ways, runs.map(|r| r.0), (m, buf.clone(), of_mapping, held));
        }
        #[cfg(target_vendor = "apple")]
        if self.trace_mirrors { frame_time::count(Metric::PoolSearch, 1); }
        Ok(Some((buf, ptr, signature(&m, of_mapping))))
    }

    /// Brings what heap entries show of title memory up to the pool table, once per change of it
    /// (every submission starts here; nothing changed is one comparison). A heap entry is written
    /// when the title writes its record or a bound table is checked, but a shader also loads
    /// entries no table binds (the culling shaders' scene buffer), and the title maps pages into
    /// such a view's range long after it wrote the record. So when the table changed:
    /// - each span's layout is compared with the range as it is mapped now, and the entries that
    ///   show a span whose layout changed, or a buffer since replaced, are mirrored again (which
    ///   makes the span again, [`Self::span`]);
    /// - entries left with the null view because their memory was not mapped are tried again;
    /// - a span no entry was written for again is dropped, and replaced buffers past
    ///   [`SPAN_GRACE`] are let go.
    fn refresh_spans(&self) {
        #[cfg(target_vendor = "apple")]
        let _refresh = Timer::new(Metric::RefreshSpans);
        let now = self.submissions.get();
        {
            let mut retired = self.retired_spans.borrow_mut();
            // Marks only grow, so the oldest goes first.
            while retired.front().is_some_and(|&(at, mark, _)| span_may_go(at, mark, now, |m| self.backend.work_done(m))) {
                retired.pop_front();
            }
            // What the count alone would have let go here while work that may read it is queued.
            if let Some(&(at, Some(_), _)) = retired.front()
                && at + SPAN_GRACE <= now
            {
                static LATE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                let n = LATE.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                if n <= 16 || n.is_power_of_two() {
                    tracing::info!(
                        submissions = now - at,
                        kept = retired.len(),
                        times = n,
                        "a replaced span buffer outlives the 64-submission count: work submitted before it has not finished"
                    );
                }
            }
        }
        let generation = self.memory.generation();
        let since = self.span_generation.replace(generation);
        if since == generation {
            if self.prune_idle_spans(now) > 0 {
                self.forget_stale_spans();
            }
            return;
        }
        self.forget_moved_snapshots(generation);
        // Reuse the retry log below for spans last checked at the same generation.
        let span_changes = self.memory.span_changes(since);
        // The spans whose range is mapped differently now (their buffers show the old pages).
        let mut stale: Vec<(usize, usize)> = Vec::new();
        let mut versions: CacheMap<(usize, usize), u64> = CacheMap::default();
        for (&k, s) in self.spans.borrow_mut().iter_mut() {
            if s.generation != generation {
                if span_changes.matches(k.0, k.0 + k.1, s.generation, &s.layout) {
                    s.generation = generation;
                } else {
                    stale.push(k);
                    continue;
                }
            }
            versions.insert(k, s.version);
        }
        // The entries left with the null view are tried again only where the mappings over their
        // range changed since the last look (the pool table's change log,
        // `PoolTable::changed_since`), rounded out to the title's 64 KiB pages (what `span` and
        // `title_alias` look at); all of them when the log does not reach back that far, or when
        // the host registered buffers of its own since (`own_buffer` may reach the range now).
        // Such an entry resolves through the mappings over its range alone, so the others fail
        // again as they did. The world remaps some range before nearly every submission, and
        // trying up to 4,096 such entries each time took ~10 ms a world frame under the lock.
        let own = self.own_made.get();
        let changed = (self.own_seen.replace(own) == own && since < generation)
            .then(|| span_changes.into_current())
            .flatten();
        let touched = |&(addr, len): &(u64, u64)| match &changed {
            None => true,
            Some(c) => {
                const PAGE: u64 = 1 << 16;
                let a = (addr & !(PAGE - 1)) as usize;
                let b = addr.saturating_add(len).saturating_add(PAGE - 1) & !(PAGE - 1);
                let i = c.partition_point(|&(_, end)| end <= a);
                c.get(i).is_some_and(|&(start, _)| start < b as usize)
            }
        };
        // An entry that shows a span names the buffer it was given, and is written again when that
        // is no longer the span's buffer. That takes a span made again (`span`, which counts it in
        // `spans_made`) or one whose layout went stale here; the last look wrote again every entry
        // that named an older one. With neither since, no entry can name an old buffer, and the
        // entries are not gone through: thousands of them in a world heap's pages, ~3 ms a world
        // frame. The count is taken before the mirrors below, which may make spans again.
        let made = self.spans_made.get();
        let look = !stale.is_empty() || self.spans_looked.replace(made) != made;
        #[cfg(test)]
        if look { SPANNED_LOOKS.with(|n| n.set(n.get() + 1)); }
        let heaps: Vec<Rc<NativeHeap<B>>> = self.heaps.borrow().clone();
        let mut again = 0usize;
        for heap in heaps.iter().filter(|h| h.kind == HeapKind::Resource) {
            let mut entries: Vec<usize> = if look {
                heap.spanned
                    .borrow()
                    .iter()
                    .filter(|&(_, &(key, version))| versions.get(&key) != Some(&version))
                    .map(|(i, _)| i)
                    .collect()
            } else {
                Vec::new()
            };
            entries.extend(heap.unmapped.borrow().iter().filter(|(_, r)| touched(r)).map(|(&i, _)| i));
            entries.extend(heap.waiting.borrow_mut().ready(changed.as_deref(), |at| self.memory.any_mapped(at, 1)));
            #[cfg(test)]
            SPAN_REFRESH_TRIED.with(|n| n.set(n.get() + entries.len() as u64));
            entries.sort_unstable();
            entries.dedup();
            for index in entries {
                again += 1;
                if let Err(e) = self.mirror_bound_index(heap, index) {
                    tracing::debug!(error = %e, index, "a heap entry was not mirrored when title memory changed");
                }
            }
        }
        // What no entry asked for again shows nothing any more (its range starts unmapped now, or
        // the title's records moved on).
        let mut spans = self.spans.borrow_mut();
        let mut dropped = 0usize;
        for k in &stale {
            if spans.get(k).is_some_and(|s| s.generation != generation && self.memory.covering(k.0, k.0 + k.1) != s.layout)
                && let Some(old) = spans.remove(k)
            {
                dropped += 1;
                self.retired_spans.borrow_mut().push_back((now, self.backend.work_mark(), old.buf));
            }
        }
        if !stale.is_empty() {
            static LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if n <= 64 || n.is_power_of_two() {
                tracing::info!(
                    remapped = stale.len(),
                    entries = again,
                    dropped,
                    spans = spans.len(),
                    kept = self.retired_spans.borrow().len(),
                    times = n,
                    "title ranges shown through buffers of their own were mapped differently: their heap entries are written again"
                );
            }
        }
        drop(spans);
        let pruned = self.prune_idle_spans(now);
        if dropped > 0 || pruned > 0 {
            self.forget_stale_spans();
        }
    }

    /// The buffer and address of `[addr, addr + len)` where no single run of one pool shows it:
    /// a title maps 64 KiB physical pages into its reservations in any order and makes buffer
    /// views across them (the scene buffer its culling shaders take from the resource heap is
    /// one view of 174 MiB over a whole arena). The range's pages, as they are mapped now, are
    /// shown side by side in an alias of their own, which one buffer wraps; pages the title has
    /// not mapped read as zeros. The alias is made again when the title maps the range
    /// differently. `addr` itself must be mapped: a view of nothing stays unmapped.
    ///
    /// A buffer whose range was remapped is replaced here; the heap entries that still show the
    /// old one are found and written again by [`Self::refresh_spans`] before the next submission.
    /// Also returns the span's key and the buffer's version.
    fn span(&self, addr: u64, len: u64) -> Result<(Rc<B::Buffer>, *const u8, SpanRef), PrepError> {
        const PAGE: usize = 1 << 16;
        let unmapped = || PrepError::not_mapped(addr, len);
        let (Ok(a), Ok(n)) = (usize::try_from(addr), usize::try_from(len.max(1))) else {
            return Err(unmapped());
        };
        let Some(last) = a.checked_add(n).and_then(|e| e.checked_add(PAGE - 1)) else {
            return Err(unmapped());
        };
        let generation = self.memory.generation();
        let mut spans = self.spans.borrow_mut();
        // A span made for a longer view (the arena's) serves the views inside it.
        let holder = spans
            .iter()
            .find(|(k, _)| k.0 <= a && a + n <= k.0 + k.1)
            .map(|(&k, _)| k);
        let (start, size) = holder.unwrap_or((a & !(PAGE - 1), (last & !(PAGE - 1)) - (a & !(PAGE - 1))));
        if size > SPAN_LIMIT {
            return Err(unmapped());
        }
        if let Some(s) = spans.get_mut(&(start, size))
            && s.generation == generation
        {
            s.used = self.submissions.get();
            return Ok((s.buf.clone(), s.base.wrapping_add(a - start).cast_const(), ((start, size), s.version)));
        }
        let layout = self.memory.covering(start, start + size);
        // Spans implement the pool-offset contract's whole 64 KiB title pages. A smaller
        // mapping is not one of those pages: heap views may still use a direct title wrap,
        // but a gap in that wrap must leave the whole view null, not become a partial span.
        // Pool bases need only be host-page aligned; their absolute addresses are not title VAs.
        if layout.iter().any(|&(at, n, ..)| !(at - start).is_multiple_of(PAGE) || !n.is_multiple_of(PAGE)) {
            return Err(unmapped());
        }
        if !layout.iter().any(|&(at, n, ..)| at <= a && a < at + n) {
            return Err(unmapped());
        }
        if let Some(s) = spans.get_mut(&(start, size))
            && s.layout == layout
        {
            s.generation = generation;
            s.used = self.submissions.get();
            return Ok((s.buf.clone(), s.base.wrapping_add(a - start).cast_const(), ((start, size), s.version)));
        }
        let pieces: Vec<(usize, *mut u8, usize)> =
            layout.iter().map(|&(at, n, _, from)| (at - start, from as *mut u8, n)).collect();
        // A backend without such buffers leaves the range as unreachable as it was (the command
        // is dropped and counted with the unmapped ones).
        // Watched, as every buffer over pool pages ([`Self::wrap_pool`]): its pieces are the pools'.
        let gone = super::give_back::watch(pieces.iter().map(|&(_, from, n)| (from as usize, n)).collect());
        let (buf, base) = self.backend.wrap_watched(baremetal_backend::backend::Wrap::Span(size, &pieces), gone).map_err(|e| {
            tracing::debug!(error = %e, "no buffer over a title range of several pool runs");
            unmapped()
        })?;
        let buf = Rc::new(buf);
        self.mark_title_live(start as u64, size as u64);
        let mapped: usize = layout.iter().map(|p| p.1).sum();
        let mut pools: Vec<usize> = layout.iter().map(|p| p.2).collect();
        pools.sort_unstable();
        pools.dedup();
        let made = self.spans_made.get() + 1;
        self.spans_made.set(made);
        if made <= 64 || made.is_power_of_two() {
            tracing::info!(
                start = format!("{start:#x}"),
                size = format!("{size:#x}"),
                mapped = format!("{mapped:#x}"),
                pieces = pieces.len(),
                pools = pools.len(),
                made,
                "a title range over several pool runs is shown through a buffer of its own"
            );
        }
        if let Some(old) = spans.insert((start, size), Span { buf: buf.clone(), base, layout, generation, version: made, used: self.submissions.get() }) {
            self.retired_spans.borrow_mut().push_back((self.submissions.get(), self.backend.work_mark(), old.buf));
        }
        Ok((buf, base.wrapping_add(a - start).cast_const(), ((start, size), made)))
    }



    /// `BAREMETAL_TRACE_VALUE_WRITES`: a buffer view of `size` bytes at title address `addr` was
    /// written into a heap. It is noted by the pool's own addresses, which the watched range is
    /// in, a mapping at a time: a view shown through a buffer of its own (a span over several
    /// pool runs, an alias) is at that buffer's address, where no watch looks, and a title's
    /// one view over its command pages and the regions after them was such a span.
    #[cfg(target_vendor = "apple")]
    fn note_view(&self, kind: &'static str, addr: u64, size: u32) {
        if !baremetal_metal::value_trace::on() || size == 0 {
            return;
        }
        let (start, end) = (addr as usize, (addr as usize).saturating_add(size as usize));
        for (title, len, _, pool_at) in self.memory.covering(start, end) {
            baremetal_metal::value_trace::view(kind, pool_at, len, title as u64);
        }
    }

    /// As [`Self::resolve`], falling back to [`Self::title_alias`] when `[addr, addr + len)` is
    /// mapped without gaps across non-adjacent pool pages or multiple pools.
    pub fn resolve_or_alias(&self, addr: u64, len: u64) -> Result<(Rc<B::Buffer>, *const u8), PrepError> {
        self.resolve(addr, len).or_else(|e| {
            self.title_alias(addr, len)
                .map(|(b, p, _)| (b, p))
                .ok_or(e)
        })
    }

    /// Pays on the CPU the value writes of lists that will never reach the GPU (their queue has
    /// no backend queue): as for a submission that never committed ([`Self::execute`]), no GPU
    /// work of theirs is in flight, and a waiter on one has no other way to go on (#80, #532).
    pub fn pay_fills_on_cpu(&self, lists: &[&NativeList<B>]) -> usize {
        let mut paid = 0usize;
        for (c, (dst, len, value)) in
            lists.iter().flat_map(|l| &l.cmds).flat_map(|c| super::value_writes::fills_of(c).map(move |f| (c, f)))
        {
            match self.resolve_or_alias(dst, len as u64) {
                Ok((_, ptr)) => {
                    // SAFETY: the range lies inside a mapped pool's title memory: it resolved.
                    unsafe { std::ptr::write_bytes(ptr.cast_mut(), value, len) };
                    self.trace_write(dst, len as u64, super::pool_trace::WriteSource::Fill);
                    #[cfg(target_vendor = "apple")]
                    super::note_texture_write(dst as usize, len);
                    paid += 1;
                }
                Err(e) => lost_fill(c, &e),
            }
        }
        if paid > 0 {
            std::sync::atomic::fence(Ordering::Release);
        }
        paid
    }

    /// Resolves the mapped prefix of `[addr, addr + len)` for a hardware vertex or index buffer
    /// view: uses the pool buffer directly when all mapped pages of the view follow linearly in one
    /// pool, wraps the title's own virtual pages via [`Self::title_alias`] when the mapped prefix
    /// spans descending or scattered pool pages (even if a reserved buffer's `SizeInBytes` extends
    /// past its mapped tail), and falls back to [`Self::own_buffer`] outside every pool.
    pub fn resolve_span(&self, addr: u64, len: u64) -> Result<(Rc<B::Buffer>, *const u8), PrepError> {
        let len = len.max(1);
        crate::native::freed::check(addr, len, "resolve");
        self.forget_released();
        match self.memory.resolve_prefix(addr, len) {
            Some(super::memory::ResolvedPrefix::Linear(pool, ptr)) => {
                Ok((self.pool_buffer(pool.id, pool.base, pool.len, ptr as usize, len as usize)?, ptr))
            }
            Some(super::memory::ResolvedPrefix::Scattered(covered)) => {
                if let Some((buf, ptr, _)) = self.title_alias(addr, covered) {
                    Ok((buf, ptr))
                } else {
                    self.resolve(addr, 1)
                }
            }
            None => self
                .own_buffer(addr, len)
                .or_else(|| self.own_buffer(addr, 1))
                .ok_or_else(|| PrepError::not_mapped(addr, len)),
        }
    }

    /// The wrap of the host-memory buffer ([`Self::register_own_buffer`]) holding all of
    /// `[addr, addr + len)`, made at first use and dropped when the buffer is released. It is kept
    /// out of the pool table, so the page table, the view pairs, the pool generation and the
    /// texture placement that walk it never take host memory for title memory.
    // shortcut: only the buffer starting nearest below `addr` is tried, so of buffers placed
    // over one another in a heap an outer one is missed (the command stays refused); look
    // further back if a title roots views in such a buffer.
    fn own_buffer(&self, addr: u64, len: u64) -> Option<(Rc<B::Buffer>, *const u8)> {
        self.own_buffer_key(addr, len).map(|(buf, ptr, _)| (buf, ptr))
    }

    fn own_buffer_key(&self, addr: u64, len: u64) -> Option<(Rc<B::Buffer>, *const u8, usize)> {
        let end = addr.checked_add(len.max(1))?;
        let mut own = self.own.borrow_mut();
        let (&(start, key), entry) = own.range_mut(..=(addr, usize::MAX)).next_back()?;
        if end > entry.stop {
            return None;
        }
        if entry.wrap.is_none() {
            let (base, top) = Self::alias_range(start, entry.stop - start)?;
            let released = Arc::new(AtomicBool::new(false));
            let buf = Rc::new(
                self.backend
                    .wrap_title_memory_tracked(base as *mut u8, (top - base) as usize, released.clone())
                    .ok()?,
            );
            entry.wrap = Some(OwnWrap { buf, released, guard: OwnWrapGuard::new() });
        }
        Some((entry.wrap.as_ref()?.buf.clone(), addr as *const u8, key))
    }

    /// Whether a host-memory buffer holds `addr`: [`Self::own_buffer`]'s lookup without making
    /// or caching its wrap (`BAREMETAL_TRACE_SILENT` only asks).
    fn has_own_buffer(&self, addr: u64) -> bool {
        self.own.borrow().range(..=(addr, usize::MAX)).next_back().is_some_and(|(_, entry)| addr < entry.stop)
    }

    /// Drops what the host keeps of pools released since the last call: their buffers, invalidated
    /// title aliases, cached descriptors, and reserved pair slots (free for other pools from now
    /// on). [`Self::released_pools`] lists them.
    fn forget_released(&self) {
        let generation = self.memory.generation();
        if self.release_generation.replace(generation) == generation { return; }
        let gone = self.memory.take_released();
        if gone.is_empty() {
            return;
        }
        // Purge cached descriptor snapshots from earlier pool-table generations now so
        // `mirror_cache` cannot pin a released pool's or stale alias's buffer across unmap.
        self.forget_moved_snapshots(generation);
        self.forget_pool_snapshots(&gone);
        let mut kept = Vec::new();
        // A wrap over pages of a released pool no longer matches the mappings there: later
        // mirrors make new ones, while removed wraps stay in `held_pools` until GPU work finishes.
        // The others stay, so a heap entry mirrored again reuses its wrap (dropping them all made
        // a new 174 MB wrap at each release, while the old ones stayed alive in the heap entries
        // and in-flight work: Metal's count rose by gigabytes).
        {
            let mut aliases = self.aliases.borrow_mut();
            let mut stale = Vec::new();
            for (&(base, end), (sig, g, _, _)) in aliases.iter_mut() {
                if self.memory.signature(base, end - base) == Some(*sig) {
                    *g = generation;
                } else {
                    stale.push((base, end));
                }
            }
            for key in stale {
                if let Some((_, _, _, buf)) = aliases.remove(&key) {
                    kept.push(buf);
                }
            }
        }
        *self.last_pool.borrow_mut() = Default::default();
        // Its buffers must not outlive the release (as `last_pool`'s).
        self.args_memo.borrow_mut().revalidate(u64::MAX, 0);
        let mut freed_pairs = Vec::new();
        let contract_heap = {
            let mut buffers = self.buffers.borrow_mut();
            let mut c = self.contract.borrow_mut();
            let mut high = self.buffers_high.borrow_mut();
            let mut windows = self.windows.borrow_mut();
            for &id in &gone {
                kept.extend(buffers.remove(&id));
                kept.extend(high.remove(&id));
                let of_pool: Vec<(usize, usize, usize)> = windows.keys().filter(|k| k.0 == id).copied().collect();
                kept.extend(of_pool.iter().filter_map(|k| windows.remove(k)));
                kept.extend(self.gone_runs.borrow_mut().take_pool(id));
                if let Some(live) = &self.live {
                    live.forget(id);
                    self.marked.borrow_mut().retain(|k| k.0 != id);
                }
                if let Some(regions) = &self.regions {
                    regions.borrow_mut().forget(id);
                }
                freed_pairs.extend(c.pairs.release(id));
            }
            c.heap.clone()
        };
        for buf in &kept {
            super::pool_trace_sink::released(super::pool_trace_sink::key_of(&**buf));
        }
        // Immediately overwrite released pair slots with the null view on every heap that already
        // wrote pairs, so an idle heap (or one whose next shader lacks `memory`/`root_views`) does
        // not retain the released pool's buffer in its residency set across `let_go_of_pool`.
        if !freed_pairs.is_empty()
            && let Ok(null) = self.null_view()
        {
            let clear_pairs = |heap: &NativeHeap<B>| {
                let have = heap.pairs.get().1;
                if have == 0 {
                    return;
                }
                for &n in &freed_pairs {
                    if (n as usize) < have {
                        let index = addr::pair_index(heap.count as u32, n) as usize;
                        for i in [index, index + 1] {
                            self.backend.write_buffer(&heap.heap, i, &null.buf, null.ptr().cast_const(), 0);
                        }
                    }
                }
            };
            for heap in self.heaps.borrow().iter() {
                clear_pairs(heap);
            }
            if let Some(heap) = &contract_heap {
                clear_pairs(heap);
            }
        }
        self.held_pools.borrow_mut().push_back(HeldPools {
            release_gen: generation,
            mark: self.backend.work_mark(),
            flushed: false,
            buffers: kept,
            ids: gone.clone(),
        });
        self.released.borrow_mut().extend(gone);
        self.let_go_of_pools();
    }

    /// Lets go of released pools once heap entries have followed the release, dirty heap sets have
    /// been reconciled into the backend's completion queue, and the work submitted before then has
    /// finished: their buffers (and invalidated aliases), and the pools' own mappings
    /// (`memory::let_go_of_pool`, which unmaps them). A buffer over a pool is reached by heap
    /// entries and the residency set, which retain nothing, so unmapping a pool while a heap or
    /// queued command buffer still references it faults the GPU ("MMU interrupt", docs/hang-notes.md).
    fn let_go_of_pools(&self) {
        let has_heaps = !self.heaps.borrow().is_empty();
        let followed = self.followed.get();
        let mut flushed_now = false;
        loop {
            let gone = {
                let mut held = self.held_pools.borrow_mut();
                let Some(front) = held.front_mut() else { break };
                if has_heaps && followed < front.release_gen {
                    break;
                }
                if !front.flushed {
                    if !flushed_now {
                        for heap in self.heaps.borrow().iter() {
                            self.backend.flush_heap(&heap.heap);
                        }
                        if let Some(heap) = &self.contract.borrow().heap {
                            self.backend.flush_heap(&heap.heap);
                        }
                        flushed_now = true;
                    }
                    front.mark = self.backend.work_mark();
                    front.flushed = true;
                }
                if pool_may_go(front.mark, |m| self.backend.work_done(m)) {
                    held.pop_front()
                } else {
                    None
                }
            };
            let Some(batch) = gone else { break };
            self.backend.reclaim_completed();
            drop(batch.buffers);
            for id in batch.ids {
                super::memory::let_go_of_pool(id);
            }
        }
    }

    /// Pools released since the last call (for what the title side keeps of them).
    pub(crate) fn released_pools(&self) -> Vec<usize> {
        self.forget_released();
        std::mem::take(&mut self.released.borrow_mut())
    }

    /// A buffer over the title's own addresses `[addr, addr + len)`, for a buffer view whose range
    /// is not one linear run of a pool but which the title maps without a gap: title memory is
    /// mapped at its own addresses in this process, so the view wraps those (whole 16 KiB host
    /// pages, the alignment the no-copy wrap needs, also under Rosetta's 4 KiB pages; the title's
    /// own pages are 64 KiB). The G-buffer's culling programs read
    /// their instances through a heap view of 174 MB whose pages the title mapped from scattered
    /// pool pages (#258); the null view gave them zeros. A wrap is reused while the mappings under
    /// it are the same ([`PoolTable::signature`]), made again when they change; every wrap a heap
    /// entry shows is kept, plus up to 1024 small wraps (`< 16 MiB`, e.g. multi-page vertex/index
    /// buffers) and 64 large wraps (`>= 16 MiB`), and those over a released pool's pages are
    /// dropped. A range with a gap stays the null view. A wrap keeps
    /// the physical pages it was made over, so the heap entries that show one are mirrored again
    /// when the title's mappings under them change ([`Self::follow_title_pages`]).
    // shortcut: a range partly unmapped is the null view as a whole (zeros), where a reserved
    // resource reads zeros only at its unmapped tiles (D3D12 tier 2); give such a range a wrap of
    // its own with zero pages in the holes if a title reads a view it maps sparsely.
    pub(super) fn title_alias(&self, addr: u64, len: u64) -> Option<(Rc<B::Buffer>, *const u8, u64)> {
        const LARGE_BYTES: u64 = 16 << 20;
        static USE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let (base, end) = Self::alias_range(addr, len)?;
        let generation = self.memory.generation();
        let now = USE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        {
            let mut aliases = self.aliases.borrow_mut();
            if let Some((sig, g, used, b)) = aliases.get_mut(&(base, end))
                && *g == generation
            {
                *used = now;
                return Some((b.clone(), addr as *const u8, *sig));
            }
        }
        let Some(sig) = self.alias_signature(base, end - base) else {
            // A real gap: the title maps nothing at part of the view. It stays the null view.
            static GAPS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if GAPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 64 {
                tracing::info!(addr = format!("{addr:#x}"), len, "a buffer view over title memory with a gap stays the null view");
            }
            return None;
        };
        {
            let mut aliases = self.aliases.borrow_mut();
            if let Some((s, g, used, b)) = aliases.get_mut(&(base, end))
                && *s == sig
            {
                *g = generation;
                *used = now;
                return Some((b.clone(), addr as *const u8, sig));
            }
        }
        // What a large wrap costs (#267 review): the process footprint and Metal's own count.
        #[cfg(target_vendor = "apple")]
        let footprint = baremetal_platform::mem::footprint;
        #[cfg(not(target_vendor = "apple"))]
        let footprint = || 0usize;
        let measure = || (footprint(), self.backend.allocated_bytes());
        let before = (len >= LARGE_BYTES).then(measure);
        // Watched ([`Self::wrap_pool`]): where in their pools the title's pages are now.
        let ranges = self.memory.pool_ranges(base, end - base);
        let (_, maps) = self.mapping_list();
        let in_pools: Vec<(usize, usize)> = ranges
            .iter()
            .filter_map(|&(pool, offset, n)| maps.iter().find(|m| m.pool == pool).map(|m| (m.base + offset as usize, n as usize)))
            .collect();
        let wrap = baremetal_backend::backend::Wrap::Alias(base as *mut u8, (end - base) as usize, &in_pools);
        let buf = Rc::new(self.backend.wrap_watched(wrap, super::give_back::watch(in_pools.clone())).ok()?.0);
        self.mark_title_live(base, end - base);
        if let Some(before) = before {
            static BIG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if BIG.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 32 {
                let after = measure();
                tracing::info!(addr = format!("{addr:#x}"), len, signature = format!("{sig:#x}"), footprint_before = before.0, footprint_after = after.0, metal_before = before.1, metal_after = after.1, "a large buffer view wraps the title's own pages");
            }
        }
        let large = end - base >= LARGE_BYTES;
        self.prune_aliases(large);
        self.aliases.borrow_mut().insert((base, end), (sig, generation, now, buf.clone()));
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::info!(addr = format!("{addr:#x}"), len, "a buffer view not linear in its pool reads the title's own mapping (first time)");
        });
        Some((buf, addr as *const u8, sig))
    }

    fn prune_aliases(&self, large: bool) {
        const LIMITS: [usize; 2] = [1024, 64];
        const LARGE_BYTES: u64 = 16 << 20;
        const BATCH: [usize; 2] = [128, 4];
        let mut new = self.new_aliases.get();
        new[usize::from(large)] += 1;
        if new[0] < BATCH[0] && new[1] < BATCH[1] {
            self.new_aliases.set(new);
            return;
        }
        self.new_aliases.set([0; 2]);
        let mut aliases = self.aliases.borrow_mut();
        let mut counts = [0usize; 2];
        for &(base, end) in aliases.keys() {
            counts[usize::from(end - base >= LARGE_BYTES)] += 1;
        }
        if counts[0] < LIMITS[0] && counts[1] < LIMITS[1] {
            return;
        }
        // Keep any wrap already named by a descriptor so other descriptors can reuse it.
        let mut shown = std::collections::HashSet::new();
        for heap in self.heaps.borrow().iter() {
            shown.extend(heap.title_views.borrow().values().filter_map(|&(addr, len, sig)| {
                Some((Self::alias_range(addr, len)?, sig?))
            }));
        }
        let mut unused = [Vec::new(), Vec::new()];
        for (&range, &(sig, _, used, _)) in aliases.iter() {
            if !shown.contains(&(range, sig)) {
                unused[usize::from(range.1 - range.0 >= LARGE_BYTES)].push((used, range));
            }
        }
        for (class, unused) in unused.iter_mut().enumerate() {
            unused.sort_unstable();
            let excess = counts[class].saturating_sub(LIMITS[class] - 1);
            for (_, range) in unused.iter().take(excess) {
                aliases.remove(range);
            }
        }
    }

    /// Under memory pressure (`baremetal_metal::pressure`): lets go of every wrap of the title's
    /// own pages that no heap entry shows, whatever the cache's limits ([`Self::prune_aliases`]
    /// keeps up to 1,024 small and 64 large ones), and says how many and how many bytes. A view
    /// that names one again wraps its pages again.
    pub(crate) fn trim_under_pressure(&self) -> (usize, u64) {
        let mut shown = std::collections::HashSet::new();
        for heap in self.heaps.borrow().iter() {
            shown.extend(heap.title_views.borrow().values().filter_map(|&(addr, len, sig)| {
                Some((Self::alias_range(addr, len)?, sig?))
            }));
        }
        let mut aliases = self.aliases.borrow_mut();
        let unused: Vec<(u64, u64)> =
            aliases.iter().filter(|&(range, &(sig, ..))| !shown.contains(&(*range, sig))).map(|(range, _)| *range).collect();
        for range in &unused {
            aliases.remove(range);
        }
        (unused.len(), unused.iter().map(|&(base, end)| end - base).sum())
    }

    /// The whole 16 KiB host pages a wrap of `[addr, addr + len)` covers (the alignment the
    /// no-copy wrap needs, also under Rosetta's 4 KiB pages), as `(start, end)`.
    fn alias_range(addr: u64, len: u64) -> Option<(u64, u64)> {
        super::list::TitleViews::page_range(addr, len)
    }

    /// The signature of the title's mappings under a wrap of `[addr, addr + len)`; `None` where
    /// part of it is not mapped.
    /// Whether the title's mappings changed since this submission's look at the pages under heap
    /// buffer views ([`Self::follow_title_pages`]), for `write_check`.
    pub(super) fn pages_moved_since_follow(&self) -> bool {
        self.memory.generation() != self.followed.get()
    }

    /// [`Self::alias_signature`] for `write_check`.
    pub(super) fn title_signature_now(&self, addr: u64, len: u64) -> Option<u64> {
        self.alias_signature(addr, len)
    }

    /// The pool and byte in it that title address `addr` is mapped to now, for `write_check`.
    pub(super) fn title_pool_at(&self, addr: u64) -> Option<(usize, u64)> {
        self.memory.resolve(addr, 1).map(|(pool, ptr)| (pool.id, (ptr as usize).wrapping_sub(pool.base) as u64))
    }

    fn alias_signature(&self, addr: u64, len: u64) -> Option<u64> {
        let (base, end) = Self::alias_range(addr, len)?;
        #[cfg(test)]
        SIGNATURES.with(|n| n.set(n.get() + 1));
        self.memory.signature(base, end - base)
    }

    /// Mirrors again, once per pool-table change and before the work that reads them, the heap
    /// buffer views over title memory whose pages changed since they were written: a view one
    /// pool run holds or a wrap whose mappings the title changed or removed, and a null view whose
    /// gap the title has mapped since. A shader can load such an entry from the heap itself (the
    /// G-buffer culling programs' 174 MB view, #258), so no bound table brings it back to
    /// [`Self::remirror_tables`], and the title writes the entry once, early, while it keeps
    /// mapping pages into the range. Costs one comparison while the pool table is unchanged.
    fn follow_title_pages(&self) {
        let generation = self.memory.generation();
        let since = self.followed.replace(generation);
        if since == generation {
            return;
        }
        // BAREMETAL_FOLLOW_CHANGED (on by default; `=0` walks every view as before): only the
        // views over ranges whose mappings changed since the last look are walked (the pool
        // table's change log, `PoolTable::changed_since`); every view when the log does not reach
        // back that far. Measured before: this look ran about 5 times a world frame over ~800,000
        // views, the bulk of ~65 ms a frame of submission bookkeeping under the lock. The views
        // are found through the heap's address index (`TitleViews::near_moved`), not by walking all.
        let changed = if self.follow_changed { self.memory.changed_since(since) } else { None };
        let touches = |range: (u64, u64)| match &changed {
            None => true,
            Some(c) => {
                let (a, b) = (range.0 as usize, range.1 as usize);
                // The first change ending after `a`; it touches when it starts before `b`.
                let i = c.partition_point(|&(_, end)| end <= a);
                c.get(i).is_some_and(|&(start, _)| start < b)
            }
        };
        if changed.as_ref().is_some_and(|c| c.is_empty()) {
            return;
        }
        let heaps: Vec<Rc<NativeHeap<B>>> = self.heaps.borrow().clone();
        // The 1st, 10th, 100th... look: the large views followed and their signatures now.
        static LOOKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let looks = LOOKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if matches!(looks, 1 | 10 | 100 | 1_000 | 10_000 | 100_000 | 1_000_000) {
            let large: Vec<String> = heaps
                .iter()
                .flat_map(|h| h.title_views.borrow().iter().filter(|v| v.1.1 >= 16 << 20).map(|(i, &(a, l, _))| format!("{i}: {a:#x}+{l:#x} {:?}", self.alias_signature(a, l).map(|s| format!("{s:#x}")))).collect::<Vec<_>>())
                .collect();
            tracing::info!(looks, generation, ?large, "following the title's pages under heap buffer views");
        }
        // The title copies one view into many entries (54 of the 174 MiB one in a world run): each
        // range's walk is made once a look (about 3 ms a look before, the pool table locked).
        let mut walked: CacheMap<(u64, u64), Option<u64>> = CacheMap::default();
        let mut visited = 0u64;
        for heap in heaps {
            let mut views = heap.title_views.borrow_mut();
            let candidates = changed.as_ref().map(|c| views.near_moved(c, |addr, len| {
                // Use the same per-look result for this range across heaps
                // and for the entries that still need a rewrite below.
                let range = Self::alias_range(addr, len)?;
                *walked.entry(range).or_insert_with(|| self.alias_signature(addr, len))
            }));
            // FollowVisited counts the unique entries reaching the ordered
            // pass after near_moved has excluded unchanged short views.
            let mut check = |index: usize, &(addr, len, was): &TitleView| {
                visited += 1;
                let now = match Self::alias_range(addr, len) {
                    // For small views near() already tested this exact 16 KiB page span.
                    // Large views may be on the flat fallback list. A full walk has no filter.
                    Some(range) if !super::list::TitleViews::is_small(addr, len) && !touches(range) => return None,
                    Some(range) => *walked.entry(range).or_insert_with(|| self.alias_signature(addr, len)),
                    None => None,
                };
                (now != was).then_some((index, addr, len, was, now))
            };
            let moved: Vec<_> = match candidates {
                Some(indices) => indices.into_iter().filter_map(|i| check(i, views.get(&i)?)).collect(),
                None => views.iter().filter_map(|(i, v)| check(i, v)).collect(),
            };
            drop(views);
            for (index, addr, len, was, now) in moved {
                #[cfg(test)]
                FOLLOW_MIRRORED.with(|m| m.borrow_mut().push(index));
                let result = self.mirror_bound_index(&heap, index);
                if let Ok(false) = result {
                    // The old buffer view's title mappings changed or disappeared and the slot's
                    // record is no longer a valid view (e.g. zeroed or overwritten with foreign
                    // bytes): clear the stale backend entry so a released pool or alias buffer is
                    // not left retained in the heap or its residency set.
                    heap.typed_pending.borrow_mut().set(index, false, false);
                    heap.shows(index, None);
                    self.backend.clear_entry(&heap.heap, index);
                    heap.title_views.borrow_mut().remove(&index);
                }
                // Large views apart, so the few that matter are not lost among small ones.
                static LARGE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                static SMALL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                let logged = if len >= 16 << 20 { &LARGE } else { &SMALL };
                if logged.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 64 {
                    let sig = |s: Option<u64>| s.map(|s| format!("{s:#x}"));
                    tracing::info!(index, addr = format!("{addr:#x}"), len, was = ?sig(was), now = ?sig(now), ?result, "a heap buffer view's title pages changed: mirrored again");
                }
            }
        }
        #[cfg(test)]
        FOLLOW_VISITS.with(|n| n.set(n.get() + visited));
        #[cfg(target_vendor = "apple")]
        if self.trace_mirrors { frame_time::count(Metric::FollowVisited, visited); }
        let _ = visited;
    }

    /// What the host keeps besides texture copies, for `BAREMETAL_TRACE_MEMORY`: buffers over pools
    /// (they wrap title memory: no memory of their own), span buffers and wraps of the title's
    /// own pages (aliases of title pages: no memory of their own either), the host's own buffers
    /// (committed and heap-placed resources: memory of their own), released pools still held for
    /// work in flight, depth textures and twins, and Metal's whole count.
    pub(crate) fn buffer_breakdown(&self) -> String {
        let mib = |b: u64| b >> 20;
        let pools = self.buffers.borrow().len();
        let windows = self.windows.borrow();
        let window_bytes: u64 = windows.keys().map(|k| k.2 as u64).sum();
        let tables = self.memory.mappings().1;
        let mut pool_lens: HashMap<usize, usize> = HashMap::new();
        for (_, _, p, _) in &tables {
            pool_lens.insert(p.id, p.len);
        }
        let pool_bytes: u64 = pool_lens.values().map(|&l| l as u64).sum();
        let spans = self.spans.borrow();
        let span_bytes: u64 = spans.keys().map(|&(_, size)| size as u64).sum();
        let retired = self.retired_spans.borrow().len();
        let aliases = self.aliases.borrow();
        let alias_bytes: u64 = aliases.keys().map(|&(b, e)| e - b).sum();
        let own = self.own.borrow();
        let own_bytes: u64 = own.iter().map(|(&(start, _), entry)| entry.stop - start).sum();
        let own_wrapped = own.values().filter(|entry| entry.wrap.is_some()).count();
        let held = self.held_pools.borrow();
        let held_pools: usize = held.iter().map(|b| b.ids.len()).sum();
        let depths = self.depths.borrow();
        let depth_bytes: u64 = depths.values().map(|(t, _)| self.backend.texture_bytes(t)).sum();
        let twins = self.twins.borrow();
        let twin_bytes: u64 = twins.values().flatten().map(|t| self.backend.texture_bytes(&t.depth)).sum();
        format!(
            "metal allocated {} MiB; title pools mapped {} ({} MiB), wrapped {pools} whole and in {} windows ({} MiB, overlapping); span buffers {} ({} MiB of title pages), replaced and kept {retired}; wraps of title pages {} ({} MiB); host buffers {} ({} MiB, {own_wrapped} wrapped); released pools held for work in flight {held_pools} in {} batches; depth textures {} ({} MiB), twins {} ({} MiB)",
            mib(self.backend.allocated_bytes()),
            pool_lens.len(), mib(pool_bytes),
            windows.len(), mib(window_bytes),
            spans.len(), mib(span_bytes),
            aliases.len(), mib(alias_bytes),
            own.len(), mib(own_bytes),
            held.len(),
            depths.len(), mib(depth_bytes),
            twins.values().flatten().count(), mib(twin_bytes),
        )
    }

    /// Where title range `[addr, addr + len)` lies now, for diagnostics: its pool and offset, the
    /// span buffer that shows it, or neither.
    fn describe_title(&self, addr: u64, len: usize) -> String {
        if let Some((pool, ptr)) = self.memory.resolve(addr, len as u64) {
            return format!("title {addr:#x}+{len} pool {} (len {:#x}) off {:#x}", pool.id, pool.len, ptr as usize - pool.base);
        }
        let a = addr as usize;
        let spans = self.spans.borrow();
        if let Some((&(start, size), s)) = spans.iter().find(|&(&(start, size), _)| a >= start && a + len <= start + size) {
            return format!("title {addr:#x}+{len} span {start:#x}+{size:#x} v{} off {:#x}", s.version, a - start);
        }
        format!("title {addr:#x}+{len} own or unknown memory")
    }

    /// The buffer over pool `id` that shows `size` bytes at `at` of it, made the first time the
    /// GPU needs it: the whole pool, or of a pool longer than the backend's longest buffer (an
    /// iPhone makes 6,144 MiB and the title asks for 6.1 GiB of physical pages at once) its
    /// first part or its last, which overlap (`baremetal_backend::backend::pool_piece`).
    ///
    /// With `BAREMETAL_POOL_WINDOW_MB`, a window of the pool around the range
    /// (`baremetal_backend::backend::pool_window`): the GPU keeps a whole buffer in memory for
    /// any byte of it a command uses, and a buffer over the whole of a 4 GiB pool pinned 4 GiB
    /// on a phone at the first draw that read a vertex buffer from it.
    ///
    /// Where the views of the pools' chunks are buffers of their own ([`Self::pair_buffer`]), a
    /// command is given one of those (`baremetal_backend::backend::pool_chunk_window`) and a
    /// window only for a range none of them holds: the phone refuses command buffers by the
    /// lengths of the buffers they name, and a page under a window and a view counted twice.
    ///
    /// Where a view is over a run of pages (`BAREMETAL_POOL_PAIRS=pages`), a command is given
    /// the buffer of the run that holds its range ([`Self::run_for`]): the one the page table's
    /// pair has, and no chunk around it.
    fn pool_buffer(&self, id: usize, base: usize, len: usize, at: usize, size: usize) -> Result<Rc<B::Buffer>, String> {
        let off = at.wrapping_sub(base);
        if let Some(regions) = &self.regions
            && off < len
        {
            let (from, piece) = self.run_for(regions, id, base, len as u64, off as u64, size.max(1) as u64, false);
            let (from, piece) = (from as usize, piece as usize);
            if piece <= self.longest {
                return Ok(match self.windows.borrow_mut().entry((id, from, piece)) {
                    std::collections::hash_map::Entry::Occupied(e) => e.get().clone(),
                    std::collections::hash_map::Entry::Vacant(e) => e
                        .insert(self.new_window(id, from, (base + from) as *mut u8, piece, super::pool_trace::BufferKind::Run)?)
                        .clone(),
                });
            }
        }
        let chunk = self.live.as_ref().map_or(0, |l| l.chunk() as usize);
        let shared = (chunk != 0)
            .then(|| baremetal_backend::backend::pool_chunk_window(len, chunk, addr::PAGE as usize, off, size.max(1)))
            .flatten();
        let window = match shared {
            // What the buffer shows of its chunks, less the title page past a chunk's end, which
            // makes nothing live (`live::Live::scan` passes it over too).
            Some((from, piece)) => Some((from, piece, piece.min(chunk))),
            None if self.window != 0 => {
                baremetal_backend::backend::pool_window(len, self.window, off, size.max(1)).map(|(from, piece)| (from, piece, piece))
            }
            None => None,
        };
        if let Some((from, piece, live)) = window
            && piece < len
            && piece <= self.longest
        {
            self.mark_live(id, base, len, from, live);
            return Ok(match self.windows.borrow_mut().entry((id, from, piece)) {
                std::collections::hash_map::Entry::Occupied(e) => e.get().clone(),
                std::collections::hash_map::Entry::Vacant(e) => e
                    .insert(self.new_window(id, from, (base + from) as *mut u8, piece, super::pool_trace::BufferKind::Window)?)
                    .clone(),
            });
        }
        let whole = len;
        let (from, len) = baremetal_backend::backend::pool_piece(len, self.longest, off, size.max(1)).ok_or_else(|| {
            format!(
                "{size} bytes at {off:#x} of a pool of {} MiB lie in no one buffer of this device ({} MiB at the most)",
                len >> 20,
                self.longest >> 20
            )
        })?;
        self.mark_live(id, base, whole, from, len);
        let base = base + from;
        let mut buffers = if from == 0 { self.buffers.borrow_mut() } else { self.buffers_high.borrow_mut() };
        Ok(match buffers.entry(id) {
            std::collections::hash_map::Entry::Occupied(e) => e.get().clone(),
            std::collections::hash_map::Entry::Vacant(e) => e
                .insert(self.new_window(id, from, base as *mut u8, len, super::pool_trace::BufferKind::Pool)?)
                .clone(),
        })
    }

    pub fn compute_pipeline(
        &self,
        dxil: &[u8],
        threads: [usize; 3],
    ) -> Result<Rc<ComputePso<B>>, String> {
        Ok(Rc::new(ComputePso {
            pso: self.backend.create_compute_pipeline(dxil)?,
            threads,
            binding: None,
        }))
    }

    pub fn render_pipeline(
        &self,
        desc: &RenderPipelineDesc<'_>,
    ) -> Result<Rc<B::RenderPipeline>, String> {
        self.backend.create_render_pipeline(desc).map(Rc::new)
    }

    pub fn texture(&self, desc: &TextureDesc) -> Result<Rc<B::Texture>, String> {
        self.backend.create_texture(desc).map(Rc::new)
    }

    #[cfg(all(test, target_vendor = "apple"))]
    pub(crate) fn twin_of(&self, depth: &Rc<B::Texture>) -> Option<Rc<B::Texture>> {
        self.twins.borrow().values().flatten().find(|t| Rc::ptr_eq(&t.depth, depth))
            .and_then(|t| t.planes.first()).map(|p| p.texture.clone())
    }

    #[cfg(all(test, target_vendor = "apple"))]
    fn twin_test_use(&self, compute: bool, depth: &Rc<B::Texture>) -> Option<(Rc<Twin<B>>, bool)> {
        let twin = self.twins.borrow().values().flatten().find(|t| Rc::ptr_eq(&t.depth, depth)).cloned()?;
        let side = if compute { twin::TWIN } else { twin::DEPTH };
        let copy = twin.need(side);
        twin.newer.set(side);
        copy.map(|to_depth| (twin, to_depth))
    }

    #[cfg(all(test, target_vendor = "apple"))]
    pub(crate) fn twin_copies_for_test(&self, compute: bool, depth: &Rc<B::Texture>) -> Vec<bool> {
        self.twin_test_use(compute, depth).into_iter().map(|(_, to_depth)| to_depth).collect()
    }

    #[cfg(all(test, target_vendor = "apple"))]
    pub(crate) fn run_twin_copies_for_test(&self, compute: bool, depth: &Rc<B::Texture>) -> usize {
        let Some((twin, to_depth)) = self.twin_test_use(compute, depth) else { return 0 };
        let q = self.backend.create_queue().unwrap();
        let f = self.backend.create_fence(0).unwrap();
        let passes = [Pass::Blit(twin.copy(to_depth))];
        self.backend.submit_passes(&q, &PassSubmission { waits: &[], passes: &passes, signals: &[(&f, 1)] }).unwrap();
        assert!(self.backend.wait(&f, 1, 10_000), "GPU did not finish");
        1
    }

    /// Names a buffer resource object `key` (what `CreateShaderResourceView` is passed) at title memory.
    pub fn register_buffer(&self, key: usize, addr: u64, len: u64) {
        self.resources
            .borrow_mut()
            .insert(key, Res::Buffer(addr, len));
        self.resources_changed(key);
    }

    /// Besides [`Self::register_buffer`]: the buffer's memory is the host's own, not a pool's, and
    /// root views, copies and buffer views into it reach it ([`Self::resolve`]) until it is released.
    pub fn register_own_buffer(&self, key: usize, addr: u64, len: u64) {
        self.register_buffer(key, addr, len);
        let old = self.own.borrow_mut().insert(
            (addr, key),
            OwnBuffer { stop: addr.saturating_add(len), wrap: None },
        );
        if let Some(OwnBuffer { stop, wrap: Some(OwnWrap { buf, released, guard }) }) = old {
            #[cfg(not(target_vendor = "apple"))]
            let _ = stop;
            drop(buf);
            self.pending_own.borrow_mut().push(PendingOwnWrap {
                #[cfg(target_vendor = "apple")]
                start: addr,
                #[cfg(target_vendor = "apple")]
                stop,
                released,
                mark: self.backend.work_mark(),
                _guard: guard,
            });
        }
        self.own_made.set(self.own_made.get() + 1);
    }

    /// Records that texture `key` was made without its top `dropped` levels, `host_mips` left,
    /// so views of it map the title's levels onto the host's.
    pub fn set_dropped_levels(&self, key: usize, dropped: usize, host_mips: usize) {
        let mut map = self.dropped.borrow_mut();
        let next = (dropped != 0).then_some((dropped, host_mips));
        if map.get(&key).copied() == next { return; }
        if dropped == 0 {
            map.remove(&key);
        } else {
            map.insert(key, (dropped, host_mips));
        }
        drop(map);
        self.resources_changed(key);
    }

    /// Top title levels left off `key`'s host texture (0: it has them all).
    pub fn dropped_count(&self, key: usize) -> usize {
        self.dropped.borrow().get(&key).map_or(0, |&(d, _)| d)
    }

    /// `key`'s host level 0 for a readback, the title's level 0 being `w` x `h`: the title level it
    /// holds ([`Self::dropped_count`]) and that level's size. Reading the title's size from a
    /// texture made without its top level filled only a quarter of the image.
    ///
    /// This and [`Self::host_level`] are the only places a readback maps the title's levels to
    /// the host texture's. Pass the title's size (`Title::title_desc`), never a host size: halving
    /// a host size again read a quarter of the level.
    pub(crate) fn top_level(&self, key: usize, w: usize, h: usize) -> (usize, usize, usize) {
        let top = self.dropped_count(key);
        (top, (w >> top).max(1), (h >> top).max(1))
    }

    /// The host level of `key` that holds title level `mip`: `mip` less [`Self::dropped_count`],
    /// `None` for a level the host texture lacks. Read by the title's index, a texture made without
    /// its top level gave the next smaller level, and past its last level Metal asserted
    /// ("Specified mipmap level OOB").
    #[cfg(target_vendor = "apple")]
    pub(crate) fn host_level(&self, key: usize, mip: usize) -> Option<usize> {
        mip.checked_sub(self.dropped_count(key))
    }

    /// Writes again every heap entry that shows texture `key`, and every entry cleared when the
    /// texture last at that key was given up, from the record the title has there now. Entries
    /// are otherwise written only when the title writes their record or a bound table spans
    /// them, while shaders also take views from the heap at indices they compute: without this
    /// such an entry goes on showing the host texture `key` had before it was registered again
    /// (or nothing, once cleared) for as long as the title leaves the record alone. Returns how
    /// many entries were written.
    pub(crate) fn remirror_shown(&self, key: usize) -> usize {
        let mut batches = Vec::new();
        for heap in self.heaps.borrow().iter() {
            let mut indices = heap.entries_of(key);
            indices.extend(heap.take_gone(key));
            indices.sort_unstable();
            indices.dedup();
            if !indices.is_empty() {
                let mut stamps = heap.mirrored.borrow_mut();
                let mut pending = heap.pending_mirror.borrow_mut();
                for index in &indices {
                    // A cleared entry's stamp may be the one a covered key was given.
                    stamps.remove(index);
                    pending.remove(index);
                }
                batches.push((heap.clone(), indices));
            }
        }
        batches.into_iter().map(|(heap, indices)| {
            indices.into_iter().filter(|&i| self.mirror_bound_index(&heap, i).is_ok_and(|done| done)).count()
        }).sum()
    }

    /// The texture the title's record in entry `index` of `heap` names for sampling: its key,
    /// and for a texture the title placed itself the address and description. `None` for any
    /// other record (a buffer, an unordered access view, nothing).
    #[cfg(any(test, target_vendor = "apple"))]
    pub(crate) fn entry_texture(&self, heap: &NativeHeap<B>, index: usize) -> Option<(usize, Option<(u64, [u32; 14])>)> {
        let record = self.entry_record(heap, index);
        if &record[..4] != b"vVIE" {
            return None;
        }
        // Read in place (#13): the view table's lock is dropped before the resource is asked.
        let shown = view_scan::shown(&crate::descriptor::view_records(), record)?;
        Self::shown_texture(shown)
    }

    /// Writes entry `index` of `heap` again from the title's record there, whatever was mirrored
    /// before (`bake.rs`: a texture made again for it). Whether it now shows something.
    #[cfg(any(target_vendor = "apple", test))]
    pub(crate) fn mirror_index(&self, heap: &NativeHeap<B>, index: usize) -> bool {
        // Two bindings can cover the same title records. Looking the handle
        // up again can update a different backend heap, including a new one
        // installed after the bound list's original heap was released.
        if index >= heap.count || matches!(heap.records.get(), super::list::Records::Released) {
            return false;
        }
        heap.mirrored.borrow_mut().remove(&index);
        heap.pending_mirror.borrow_mut().remove(&index);
        self.mirror_bound_index(heap, index).is_ok_and(|done| done)
    }

    /// Whether entry `index` of `heap` was last mirrored from `record`.
    pub(super) fn shows_record(&self, heap: &NativeHeap<B>, index: usize, record: &[u8; 12]) -> bool {
        heap.mirrored.borrow().get(&index).is_some_and(|s| s.record == *record)
    }

    /// Keep a known binding through refresh, even if another heap covers
    /// the same address. Preserve the caller's stamp and retry policy.
    fn mirror_bound_index(&self, heap: &NativeHeap<B>, index: usize) -> Result<bool, String> {
        if index >= heap.count || matches!(heap.records.get(), super::list::Records::Released) {
            return Ok(false);
        }
        let handle = heap.start + index as u64 * Self::step(heap.kind);
        #[cfg(target_vendor = "apple")]
        let _mirror = self.trace_mirrors.then(|| Timer::counted(Metric::Mirror, Metric::Mirrors));
        self.mirror_bound_slot(heap, index, handle, None)
    }

    /// The title's 12-byte record in entry `index` of `heap` (`[0; 12]` when unreadable or Past
    /// the heap), and for `BAREMETAL_TRACE_HEAP_DRAWS` how its mirror stands against `key`.
    #[cfg(any(test, target_vendor = "apple"))]
    pub(crate) fn entry_mirror_status(
        &self,
        heap: &NativeHeap<B>,
        index: usize,
        key: Option<usize>,
    ) -> ([u8; 12], &'static str) {
        if index >= heap.count {
            return ([0; 12], "out");
        }
        let rec = self.entry_record(heap, index);
        let status = match heap.mirrored.borrow().get(&index) {
            None if heap.pending_mirror.borrow().contains_key(&index) => "mir=pending",
            None => "mir=none",
            Some(st) if st.record != rec => "mir=rec_stale",
            Some(st)
                if key.is_some_and(|k| {
                    st.resources.is_some_and(|(rk, rv)| rk != k || rv != self.resource_version(k))
                }) =>
            {
                "mir=ver_stale"
            }
            Some(_) => "mir=ok",
        };
        (rec, status)
    }

    /// Whether the mirror of entry `index` of `heap` was made from `record` and texture `key` at `version`.
    #[cfg(any(test, target_vendor = "apple"))]
    pub(crate) fn mirror_carries(&self, heap: &NativeHeap<B>, index: usize, record: &[u8; 12], key: usize, version: u64) -> bool {
        heap.mirrored.borrow().get(&index).is_some_and(|st| st.record == *record && st.resources == Some((key, version)))
    }

    /// The title's 12-byte record in entry `index` of `heap` (`[0; 12]` when unreadable or past
    /// the heap): what [`Self::entry_mirror_status`] reads, without looking up the mirror.
    #[cfg(any(test, target_vendor = "apple"))]
    /// Folds the records of entries `at..end` with `f`, each read as [`Self::entry_record`] reads
    /// it, but with the choice between plain loads and kernel reads made once for the range.
    pub(crate) fn fold_entry_records<T>(&self, heap: &NativeHeap<B>, at: usize, end: usize, init: T, mut f: impl FnMut(T, &[u8; 12]) -> T) -> T {
        let step = Self::step(heap.kind);
        let readable = self.records_readable(heap);
        let mut acc = init;
        for index in at..end {
            let record = if index >= heap.count {
                [0; 12]
            } else {
                let handle = heap.start + index as u64 * step;
                // SAFETY: the heap's whole range is readable when `readable`, and `index` is inside it.
                if readable { unsafe { record_loaded(handle) } } else { record_at(handle) }
            };
            acc = f(acc, &record);
        }
        acc
    }

    #[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
    pub(crate) fn entry_record(&self, heap: &NativeHeap<B>, index: usize) -> [u8; 12] {
        if index >= heap.count {
            return [0; 12];
        }
        let handle = heap.start + index as u64 * Self::step(heap.kind);
        if self.records_readable(heap) {
            // SAFETY: the heap's whole range is readable, and `index` is inside it.
            unsafe { record_loaded(handle) }
        } else {
            record_at(handle)
        }
    }

    /// The view in entry `index` of `heap`, its record read as [`Self::entry_record`] reads it:
    /// none past the heap's end or where the title's memory cannot be read (#19).
    pub(crate) fn entry_view_of(
        &self, heap: &NativeHeap<B>, index: usize,
    ) -> Option<crate::descriptor::View> {
        crate::descriptor::view_record(self.entry_record(heap, index))
    }

    /// Title address and byte length of a buffer view in entry `index` of `heap`.
    pub(crate) fn entry_buffer(&self, heap: &NativeHeap<B>, index: usize) -> Option<(u64, u32)> {
        let rec = self.entry_record(heap, index);
        if &rec[..4] != b"vVIE" {
            return None;
        }
        self.view_buffer(crate::descriptor::view_records().get(rec).ok()?)
    }

    /// Title address and byte length of the buffer `view` shows ([`Self::entry_buffer`] for a
    /// view already decoded from the entry's record).
    pub(crate) fn view_buffer(&self, view: &crate::descriptor::View) -> Option<(u64, u32)> {
        Self::view_buffer_with_resources(view, &self.resources.borrow())
    }

    #[cfg(any(test, target_vendor = "apple"))]
    pub(in crate::native) fn resources_borrow(&self) -> std::cell::Ref<'_, CacheMap<usize, Res<Rc<B::Texture>>>> {
        self.resources.borrow()
    }

    pub(in crate::native) fn view_buffer_with_resources(
        view: &crate::descriptor::View,
        resources: &CacheMap<usize, Res<Rc<B::Texture>>>,
    ) -> Option<(u64, u32)> {
        match decode(view, resources)? {
            Decoded::Buffer { addr, size } if addr != 0 && size != 0 => Some((addr, size)),
            _ => None,
        }
    }

    pub fn register_texture(&self, key: usize, texture: &Rc<B::Texture>) {
        self.evicted.borrow_mut().remove(&key);
        self.resources
            .borrow_mut()
            .insert(key, Res::Texture(texture.clone()));
        self.resources_changed(key);
        // A new texture at this key: the old one's twin goes ([`Self::register_depth`] follows
        // for a depth texture).
        self.depths.borrow_mut().remove(&key);
        self.twins.borrow_mut().remove(&key);
        self.twin_remirror.borrow_mut().retain(|&k| k != key);
        self.clearable.borrow_mut().remove(&key);
        // The entries cleared when the texture last at this address was released are checked
        // again: the record the title writes for the new one may equal the old one's. Leave
        // `gone` intact until `remirror_shown` runs after depth/mip metadata are set (#230).
        for heap in self.heaps.borrow().iter() {
            for index in heap.gone_of(key) {
                heap.mirrored.borrow_mut().remove(&index);
                heap.pending_mirror.borrow_mut().remove(&index);
            }
        }
    }

    /// A shader-visible heap over the title's descriptor memory at `start` (zeroed memory the title
    /// writes views into; 32 bytes an entry, 16 for samplers).
    pub fn heap(
        &self,
        kind: HeapKind,
        start: u64,
        count: usize,
    ) -> Result<Rc<NativeHeap<B>>, String> {
        // A resource heap is longer than the title made it by the entries that hold the pool-offset
        // contract's view pairs.
        let entries = if kind == HeapKind::Resource {
            if !addr::fits(count) {
                tracing::warn!(
                    count,
                    "a resource heap too long for title memory views: shaders that find memory by address will not run with it"
                );
            }
            Self::resource_entries(count)
        } else {
            count
        };
        let heap = Rc::new(NativeHeap {
            heap: self.backend.create_heap(kind, entries)?,
            kind,
            start,
            count,
            pairs: Default::default(),
            guest: Default::default(),
            table: Default::default(),
            table_visibility: Cell::new(0),
            strides: Default::default(),
            addresses: Default::default(),
            mirrored: RefCell::new(super::entries::Entries::new(count, self.dense_entries)),
            pending_mirror: RefCell::new(super::entries::Entries::new(count, self.dense_entries)),
            title_views: RefCell::new(super::list::TitleViews::new(count, self.dense_entries).noting(self.viewed.as_ref().map(|v| v.fresh.clone()))),
            images: RefCell::new(super::list::Shown::new(count, self.dense_entries)),
            own_buffers: RefCell::new(super::list::OwnShown::new(count, self.dense_entries)),
            spanned: RefCell::new(super::entries::Entries::new(count, self.dense_entries)),
            unmapped: Default::default(),
            waiting: Default::default(),
            emptied: Default::default(),
            twin_uavs: RefCell::new(super::entries::Entries::sparse_spans(count, self.dense_entries)),
            twin_srvs: RefCell::new(super::entries::Entries::sparse_spans(count, self.dense_entries)),
            depth_srvs: RefCell::new(super::entries::Entries::sparse_spans(count, self.dense_entries)),
            used: Default::default(),
            typed_pending: RefCell::new(super::list::PendingTyped::new(
                self.descriptor_batch != descriptor_batch::Mode::Off,
            )),
            records: Cell::new(super::list::Records::Title(None)),
            unread: Default::default(),
        });
        self.heaps.borrow_mut().push(heap.clone());
        Ok(heap)
    }

    /// The entries of a resource heap of `count` title entries: the title's, the view pairs of
    /// the pool-offset contract, and then up to the translator's clamp of heap indices
    /// (`HEAP_VIEWS`: a translated shader reads no entry past it, and reads the host's null
    /// buffer views just below it, see [`Self::write_null_buffers`]). A heap too long for the
    /// pairs ([`addr::fits`]) stays as long as it is.
    ///
    /// shortcut: every such heap is `HEAP_VIEWS` long (48 MiB of Metal entries, and its stride
    /// table 8 MiB, both resident from its first dispatch) because a translated shader's clamp
    /// and its null view index are constants, not the heap's length: sizing heap and table to
    /// `count` needs the shader to read a per-heap bound (a root constant, say) instead.
    fn resource_entries(count: usize) -> usize {
        addr::reserve_beside(count);
        let entries = count + addr::reserved();
        if addr::fits(count) {
            entries.max(baremetal_shader::emit::HEAP_VIEWS as usize)
        } else {
            entries
        }
    }

    /// Writes the null raw buffer views a translated shader reads in place of a heap entry that
    /// holds no buffer view (`baremetal_shader::emit`, "Buffer views at computed heap indices"):
    /// the shader view at `NULL_BUFFER_VIEW` and the unordered one just below it. Written with
    /// the heap's view-stride table ([`Self::view_strides`]), which is what sends a shader there.
    fn write_null_buffers(&self, heap: &NativeHeap<B>) -> Result<(), String> {
        if !addr::fits(heap.count) {
            return Err(format!(
                "a resource heap of {} entries has no room for the null buffer views",
                heap.count
            ));
        }
        let null = self.null_view()?;
        let at = baremetal_shader::emit::NULL_BUFFER_VIEW as usize;
        for index in [at - 1, at] {
            self.backend.write_buffer(&heap.heap, index, &null.buf, null.ptr().cast_const(), 0);
        }
        Ok(())
    }

    /// Each heap's descriptor records, `[start, end)` in the title's memory (its own view, which
    /// the device's view calls and the title's stores write).
    #[cfg(target_vendor = "apple")]
    pub(crate) fn heap_ranges(&self) -> Vec<(usize, usize)> {
        self.heaps
            .borrow()
            .iter()
            .map(|h| {
                let end = h.start + h.count as u64 * Self::step(h.kind);
                (h.start as usize, end as usize)
            })
            .collect()
    }

    /// The heap `handle` (a descriptor's address, a root table's) lies in, and the entry's index.
    pub fn heap_at(&self, handle: u64) -> Option<(Rc<NativeHeap<B>>, usize)> {
        self.heaps.borrow().iter().find_map(|h| {
            let index = (handle.checked_sub(h.start)? / Self::step(h.kind)) as usize;
            (index < h.count).then(|| (h.clone(), index))
        })
    }

    #[cfg(target_vendor = "apple")]
    #[allow(clippy::type_complexity)]
    pub(super) fn heap_at_readable(&self, handle: u64) -> Option<(Rc<NativeHeap<B>>, usize, bool, u64, u64)> {
        self.heaps.borrow().iter().find_map(|h| {
            let step = Self::step(h.kind);
            let index = (handle.checked_sub(h.start)? / step) as usize;
            (index < h.count).then(|| {
                let end = h.start + h.count as u64 * step;
                let readable = self.records_readable(h);
                (h.clone(), index, readable, end, step)
            })
        })
    }

    /// The record the entry at `handle` was last mirrored from, if it was.
    #[cfg(target_vendor = "apple")]
    pub(crate) fn mirrored_record(&self, handle: u64) -> Option<[u8; 12]> {
        let (heap, index) = self.heap_at(handle)?;
        heap.mirrored.borrow().get(&index).map(|stamp| stamp.record)
    }

    /// The title released the heap whose descriptors start at `start`.
    pub fn drop_heap(&self, start: u64) {
        self.clean_tables.invalidate(start, 0, usize::MAX);
        // Lists recorded earlier may still bind it: its memory is the title's to free now.
        self.heaps.borrow_mut().retain(|h| {
            if h.start == start { h.records.set(super::list::Records::Released); }
            h.start != start
        });
    }

    /// The title released resource object `key`: later views naming it decode to nothing.
    pub fn forget_resource(&self, key: usize) {
        self.forget_cached_resource(key);
        self.forget_marks(key);
        self.resources.borrow_mut().remove(&key);
        self.resources_changed(key);
        self.depths.borrow_mut().remove(&key);
        self.twins.borrow_mut().remove(&key);
        self.clearable.borrow_mut().remove(&key);
    }

    /// Where resource `key` lies if it is registered as a buffer.
    #[cfg(any(test, target_vendor = "apple"))]
    pub(super) fn buffer_of(&self, key: usize) -> Option<(u64, u64)> {
        match self.resources.borrow().get(&key) {
            Some(Res::Buffer(addr, len)) => Some((*addr, *len)),
            _ => None,
        }
    }

    /// The registered buffers, kept up to date from here on.
    #[cfg(any(test, target_vendor = "apple"))]
    pub(super) fn copy_buffers(&self) -> Arc<super::submit_ahead::Buffers> {
        let copy = || {
            let copy = super::submit_ahead::Buffers::default();
            self.resources.borrow().keys().for_each(|&key| copy.set(key, self.buffer_of(key)));
            Arc::new(copy)
        };
        self.copied_buffers.get_or_init(copy).clone()
    }

    fn resources_changed(&self, key: usize) {
        #[cfg(any(test, target_vendor = "apple"))]
        if let Some(copy) = self.copied_buffers.get() {
            copy.set(key, self.buffer_of(key));
        }
        self.forget_key_snapshots(key);
        self.forget_policy_range(key);
        self.sampled_ranges.borrow_mut().remove(&key);
        self.note_buffer_kind(key);
        let epoch = self.resources_epoch.get().checked_add(1).expect("resource version overflow");
        self.resources_epoch.set(epoch);
        let mut versions = self.resource_versions.borrow_mut();
        if self.resources.borrow().contains_key(&key) {
            versions.insert(key, epoch);
        } else {
            versions.remove(&key);
        }
    }

    pub(crate) fn resource_version(&self, key: usize) -> u64 {
        self.resource_versions.borrow().get(&key).copied().unwrap_or(0)
    }

    #[cfg(any(test, target_vendor = "apple"))]
    pub(crate) fn resource_versions_borrow(&self) -> std::cell::Ref<'_, CacheMap<usize, u64>> {
        self.resource_versions.borrow()
    }

    #[cfg(any(test, target_vendor = "apple"))]
    pub(crate) fn resources_epoch(&self) -> u64 {
        self.resources_epoch.get()
    }

    pub(crate) fn guest_descriptors_on(&self) -> bool {
        self.guest_mode != PrepMode::Off
    }

    #[cfg(test)]
    pub(crate) fn set_guest_mode_on_for_tests(&mut self) {
        self.guest_mode = PrepMode::On;
    }

    #[cfg(any(test, target_vendor = "apple"))]
    pub(crate) fn records_readable_heap(&self, heap: &NativeHeap<B>) -> bool {
        self.records_readable(heap)
    }

    #[cfg(any(test, target_vendor = "apple"))]
    pub(crate) fn step_bytes(kind: HeapKind) -> u64 {
        Self::step(kind)
    }

    /// Only decode dependencies when actually mirroring, never on an unchanged table scan.
    fn stamp_of(&self, record: [u8; 12], memory: u64, epoch: u64, view: &crate::descriptor::View, decoded: &Decoded) -> MirrorStamp {
        use crate::descriptor::View;
        let key = match view {
            View::Shader(r, _) | View::Unordered(r, 0, _) => Some(*r),
            View::Placed(..) => match decoded {
                Decoded::Image { resource, .. } => Some(*resource),
                _ => None,
            },
            // A UAV counter is a second resource: descriptor::forget of either invalidates
            // the record. Address-only views and samplers have no single resource key.
            _ => None,
        };
        MirrorStamp {
            record,
            memory,
            fixed_null: false,
            quick_buffer: false,
            resources: key.map(|key| (key, self.resource_version(key))),
            epoch: Cell::new(epoch),
            follows: self.follows(view, memory),
        }
    }

    /// Fast path shared by device writes and table checks. Keep the pool generation for every
    /// kind except fixed null buffers, including placed images: glue resolves their backing
    /// memory through the pool table.
    fn mirror_current(&self, heap: &NativeHeap<B>, index: usize, record: [u8; 12], memory: u64, epoch: u64) -> bool {
        let mirrored = heap.mirrored.borrow();
        let Some(stamp) = mirrored.get(&index) else { return false };
        if stamp.record != record {
            return false;
        }
        if matches!(stamp.follows, buffer_epoch::Follows::Image { .. }) {
            return self.image_slot_current(heap, index, stamp, memory, epoch, || crate::descriptor::view_records().get(record).is_ok());
        }
        Self::published_tables_match(heap, stamp)
            && self.stamp_current(stamp, memory, epoch)
            && self.sampled_ticket_live(stamp)
    }

    fn sampled_ticket_live(&self, stamp: &MirrorStamp) -> bool {
        !self.strict_sampled || !matches!(stamp.follows, buffer_epoch::Follows::Sampled { .. } | buffer_epoch::Follows::PolicySlot { .. })
            || crate::descriptor::view_records().get(stamp.record).is_ok()
    }

    fn stamp_current(&self, stamp: &MirrorStamp, memory: u64, epoch: u64) -> bool {
        if stamp.fixed_null {
            return true;
        }
        // `BAREMETAL_REMIRROR=buffers`: a sampler holds with its record, an address-only buffer view with the buffers.
        if let Some(current) = self.follows_current(stamp, memory, epoch) {
            return current;
        }
        if stamp.memory != memory {
            return false;
        }
        if stamp.epoch.get() == epoch {
            return true;
        }
        if let Some((key, version)) = stamp.resources
            && self.resource_version(key) == version
        {
            stamp.epoch.set(epoch);
            #[cfg(target_vendor = "apple")]
            if self.trace_mirrors { frame_time::count(Metric::StampRevalidated, 1); }
            return true;
        }
        false
    }

    /// The title released texture `key` for good (its object's last reference, or the pool it was
    /// placed in). Clears retained heap views, but keeps
    /// their old stamps until a record rewrite or registration names the replacement.
    /// Left as they were, they kept the host texture alive and resident until the title happened
    /// to write another view there, so the memory the GPU holds wired grew with play time.
    /// A cleared entry is written again when the title writes another record there, or makes a
    /// texture at this address again ([`Self::register_texture`]). Its old record is not: it may
    /// name the next object at this address, of a format the view cannot be made over.
    pub fn release_resource(&self, key: usize) {
        self.release_resource_inner(key, false);
    }

    /// Eviction can revive an unchanged record; final release waits for a replacement.
    fn release_resource_inner(&self, key: usize, remirror: bool) {
        self.forget_cached_resource(key);
        self.forget_marks(key);
        let removed = self.resources.borrow_mut().remove(&key);
        if removed.is_some() {
            self.resources_changed(key);
        }
        let retired_own = if let Some(Res::Buffer(addr, _)) = removed {
            self.own
                .borrow_mut()
                .remove(&(addr, key))
                .and_then(|entry| entry.wrap.map(|wrap| (addr, entry.stop, wrap)))
        } else {
            None
        };
        let texture = matches!(removed, Some(Res::Texture(_)));
        let buffer = matches!(removed, Some(Res::Buffer(..)));
        self.depths.borrow_mut().remove(&key);
        self.twins.borrow_mut().remove(&key);
        self.twin_remirror.borrow_mut().retain(|&k| k != key);
        self.clearable.borrow_mut().remove(&key);
        if buffer {
            for heap in self.heaps.borrow().iter() {
                let entries = heap.take_own_entries(key);
                if entries.is_empty() {
                    continue;
                }
                for index in entries {
                    heap.mirrored.borrow_mut().remove(&index);
                    heap.pending_mirror.borrow_mut().remove(&index);
                    heap.title_views.borrow_mut().remove(&index);
                    heap.typed_pending.borrow_mut().set(index, false, false);
                    self.clean_tables.invalidate(heap.start, index, index + 1);
                    self.backend.clear_entry(&heap.heap, index);
                    self.cleared.set(self.cleared.get() + 1);
                }
                // Reconcile the cleared slots into the backend's completion queue now so an idle
                // heap cannot pin the buffer's backing memory after GPU work finishes.
                self.backend.flush_heap(&heap.heap);
            }
            if let Some((start, stop, wrap)) = retired_own {
                #[cfg(not(target_vendor = "apple"))]
                let _ = (start, stop);
                let OwnWrap { buf, released, guard } = wrap;
                drop(buf);
                self.pending_own.borrow_mut().push(PendingOwnWrap {
                    #[cfg(target_vendor = "apple")]
                    start,
                    #[cfg(target_vendor = "apple")]
                    stop,
                    released,
                    mark: self.backend.work_mark(),
                    _guard: guard,
                });
                self.refresh_pending_own();
            }
            return;
        }
        if !texture {
            return;
        }
        for heap in self.heaps.borrow().iter() {
            for index in heap.take_entries(key) {
                if remirror {
                    heap.mirrored.borrow_mut().remove(&index);
                    heap.pending_mirror.borrow_mut().remove(&index);
                }
                heap.typed_pending.borrow_mut().set(index, false, false);
                self.backend.clear_entry(&heap.heap, index);
                self.cleared.set(self.cleared.get() + 1);
            }
        }
    }

    /// Reclaims backend objects whose GPU work has completed and prunes released `own_buffer`
    /// wraps once both their work mark has landed and the backend has dropped the buffer.
    fn refresh_pending_own(&self) {
        #[cfg(target_vendor = "apple")]
        let any_held = !self.held_memory.borrow().0.is_empty();
        #[cfg(not(target_vendor = "apple"))]
        let any_held = false;
        if self.pending_own.borrow().is_empty() && !any_held {
            return;
        }
        self.backend.reclaim_completed();
        let need_flush = self.pending_own.borrow().iter().any(|w| {
            !w.released.load(Ordering::Acquire)
                && pool_may_go(w.mark, |m| self.backend.work_done(m))
        });
        if need_flush {
            for heap in self.heaps.borrow().iter() {
                self.backend.flush_heap(&heap.heap);
            }
            self.backend.reclaim_completed();
        }
        self.pending_own.borrow_mut().retain(|w| {
            !w.released.load(Ordering::Acquire)
                || !pool_may_go(w.mark, |m| self.backend.work_done(m))
        });
    }

    /// Keeps `raw` alive until every overlapping `own_buffer` wrap has been released by the
    /// backend and its submitted GPU work has finished; returns `Some(raw)` immediately if no
    /// wrap overlaps it (the caller drops `raw` outside any host lock).
    #[cfg(target_vendor = "apple")]
    pub(crate) fn defer_or_return_memory(
        &self,
        raw: crate::resource::RawMemory,
    ) -> Option<crate::resource::RawMemory> {
        self.refresh_pending_own();
        let mem_start = raw.address();
        let mem_end = mem_start.saturating_add(raw.len());
        let mut waits = Vec::new();
        for (&(start, _), entry) in self.own.borrow().iter() {
            if mem_start < entry.stop
                && start < mem_end
                && let Some(wrap) = &entry.wrap
            {
                waits.push((wrap.released.clone(), None));
            }
        }
        for w in self.pending_own.borrow().iter() {
            if mem_start < w.stop && w.start < mem_end {
                waits.push((w.released.clone(), w.mark));
            }
        }
        if waits.is_empty() {
            return Some(raw);
        }
        let entry = HeldMemory { memory: raw, waits };
        if entry.is_ready(&self.backend) {
            return Some(entry.memory);
        }
        self.held_memory.borrow_mut().0.push(entry);
        None
    }

    /// Returns deferred host-memory allocations whose overlapping no-copy wraps have all been
    /// released by the backend and whose GPU work has finished. Callers drop the returned
    /// allocations on a title thread outside `TITLE`.
    #[cfg(target_vendor = "apple")]
    pub(crate) fn take_ready_memory(&self) -> Vec<crate::resource::RawMemory> {
        self.refresh_pending_own();
        let mut held = self.held_memory.borrow_mut();
        if held.0.is_empty() {
            return Vec::new();
        }
        let mut ready = Vec::new();
        let mut keep = Vec::with_capacity(held.0.len());
        for entry in held.0.drain(..) {
            if entry.is_ready(&self.backend) {
                ready.push(entry.memory);
            } else {
                keep.push(entry);
            }
        }
        held.0 = keep;
        ready
    }

    #[cfg(all(test, target_vendor = "apple"))]
    pub(crate) fn has_ready_memory_for_test(&self) -> bool {
        self.refresh_pending_own();
        self.held_memory.borrow().0.iter().any(|e| e.is_ready(&self.backend))
    }

    /// What the host noted of texture `key`, which is gone for good (the next object at its
    /// address starts afresh).
    fn forget_marks(&self, key: usize) {
        self.evicted.borrow_mut().remove(&key);
        self.covered.borrow_mut().remove(&key);
        self.unordered.borrow_mut().remove(&key);
    }

    /// Gives up the host texture of `key` under the texture budget: as [`Self::release_resource`]
    /// but cleared entries lose their stamps too, so an unchanged record asks for the texture
    /// again ([`Self::take_wanted`]). Backend clears retire their allocations through the heap's
    /// existing residency reconciliation; they do not edit a residency set directly.
    pub(crate) fn evict_texture(&self, key: usize) {
        self.release_resource_inner(key, true);
        self.evicted.borrow_mut().insert(key);
        #[cfg(any(test, target_vendor = "apple"))]
        self.texture_give_ups.set(self.texture_give_ups.get().wrapping_add(1));
    }

    /// A later placement owns this copy's memory. Keep its records null, including copies of
    /// them into other entries, until an explicit title placement authorizes another copy.
    pub(crate) fn cover_texture(&self, key: usize) {
        self.release_resource_inner(key, true);
        self.covered.borrow_mut().insert(key);
        #[cfg(any(test, target_vendor = "apple"))]
        self.texture_give_ups.set(self.texture_give_ups.get().wrapping_add(1));
    }

    #[cfg(any(test, target_vendor = "apple"))]
    pub(super) fn texture_give_ups(&self) -> u64 {
        self.texture_give_ups.get()
    }

    pub(crate) fn is_covered(&self, key: usize) -> bool {
        self.covered.borrow().contains(&key)
    }

    pub(crate) fn placed_again(&self, key: usize) {
        self.covered.borrow_mut().remove(&key);
    }

    /// Whether `key` was given up under the texture budget and not made again since.
    pub(crate) fn is_evicted(&self, key: usize) -> bool {
        self.evicted.borrow().contains(&key)
    }

    /// The evicted textures entries named since the last call (`Title` makes them again).
    pub(crate) fn take_wanted(&self) -> Vec<usize> {
        std::mem::take(&mut self.wanted.borrow_mut())
    }

    /// Whether an entry ever showed texture `key` for unordered access.
    pub(crate) fn ever_unordered(&self, key: usize) -> bool {
        self.unordered.borrow().contains(&key)
    }

    /// Whether a heap entry shows texture `key` (shaders index heaps themselves, so a texture an
    /// entry shows counts as used), or ever showed it for unordered access.
    pub(crate) fn texture_in_use(&self, key: usize) -> bool {
        self.unordered.borrow().contains(&key) || self.heaps.borrow().iter().any(|h| h.shows_texture(key))
    }

    /// For `BAREMETAL_TRACE_STALE`: how many heap entries show a texture, and of those the ones
    /// written for another version of their key than the one registered now (the key was
    /// forgotten, or its texture made again, and nothing wrote the entry since: it still shows
    /// the old host texture), counted by key and the version their stamp names.
    pub(crate) fn stale_entries(&self) -> (usize, HashMap<(usize, u64), u32>) {
        let (mut shown, mut stale) = (0, HashMap::new());
        for heap in self.heaps.borrow().iter() {
            let mirrored = heap.mirrored.borrow();
            for (index, key) in heap.shown_entries() {
                shown += 1;
                let version = match mirrored.get(&index).and_then(|s| s.resources) {
                    Some((k, v)) if k == key => v,
                    _ => continue,
                };
                if self.resource_version(key) != version {
                    *stale.entry((key, version)).or_default() += 1;
                }
            }
        }
        (shown, stale)
    }

    /// The version of `key`'s registration (0: not registered), which entry stamps name.
    pub(crate) fn version_of(&self, key: usize) -> u64 {
        self.resource_version(key)
    }

    /// Heap entries cleared so far because the texture they showed was released.
    pub fn cleared(&self) -> u64 {
        self.cleared.get()
    }

    /// What the descriptor heaps keep resident, each allocation counted once over all of them,
    /// split by whether a bound table named it within the last `idle_frames` frames
    /// (`BAREMETAL_TRACE_HEAP_SET`): `[all, idle, never]`, each `(textures, texture bytes, buffers,
    /// buffer bytes)`.
    /// shortcut: entries a shader reaches by indexing the heap itself are never "named" here, so
    /// `idle` and `never` are upper bounds.
    pub fn heap_set_report(&self, idle_frames: u32) -> Option<[(usize, u64, usize, u64); 3]> {
        let now = (crate::frame::current() as u32).saturating_add(1);
        let before = now.saturating_sub(idle_frames).max(1);
        let mut merged = std::collections::HashMap::<usize, HeapAllocation>::new();
        let mut any = false;
        for h in self.heaps.borrow().iter() {
            let Some(all) = self.backend.heap_allocations(&h.heap, &h.used.borrow()) else { continue };
            any = true;
            for a in all {
                merged.entry(a.id).and_modify(|m| m.latest = m.latest.max(a.latest)).or_insert(a);
            }
        }
        any.then(|| {
            let mut r = [(0, 0, 0, 0); 3];
            for a in merged.values() {
                let kinds = [true, a.latest != 0 && a.latest < before, a.latest == 0];
                for (k, hit) in kinds.into_iter().enumerate() {
                    if hit {
                        let e = &mut r[k];
                        if a.texture {
                            e.0 += 1;
                            e.1 += a.bytes;
                        } else {
                            e.2 += 1;
                            e.3 += a.bytes;
                        }
                    }
                }
            }
            r
        })
    }

    /// Whether resource object `key` is registered (as a buffer or a texture).
    pub fn knows(&self, key: usize) -> bool {
        self.resources.borrow().contains_key(&key)
    }

    #[cfg(any(target_vendor = "apple", test))]
    pub(super) fn texture_at(&self, key: usize) -> Option<Rc<B::Texture>> {
        match self.resources.borrow().get(&key) {
            Some(Res::Texture(t)) => Some(t.clone()),
            _ => None,
        }
    }

    pub(super) fn step(kind: HeapKind) -> u64 {
        u64::from(crate::descriptor::increment(u32::from(kind == HeapKind::Sampler)).unwrap_or(32))
    }

    /// The title wrote a view at descriptor `handle` (the call `descriptor::mirror` makes on
    /// D3D12): decode its record and write the backend's entry, or reuse an already current
    /// entry; returns whether either succeeded. A buffer view of memory in no pool gets the
    /// null view (no bytes) and the error:
    /// left as it was, the entry would still show the buffer an earlier view named there, which
    /// the title may have given to something else since, and the shader would read and write it.
    /// The entry is not marked mirrored, so the real view is written once the memory is mapped.
    /// Undecodable records and image or sampler views the host cannot make still leave the entry
    /// as it was: a buffer in a texture or sampler entry is not something to hand the GPU.
    pub fn mirror(&self, handle: u64) -> Result<bool, String> {
        self.mirror_expected(handle, None)
    }

    /// [`Self::mirror`], skipping the slot if `expected` is `Some` and the slot's current 12-byte
    /// record no longer matches it (a deferred write superseded before drain).
    pub(crate) fn mirror_expected(&self, handle: u64, expected: Option<[u8; 12]>) -> Result<bool, String> {
        #[cfg(target_vendor = "apple")]
        let _mirror = self.trace_mirrors.then(|| Timer::counted(Metric::Mirror, Metric::Mirrors));
        let Some((heap, index)) = self.heap_at(handle) else { return Ok(false) };
        self.mirror_bound_slot(&heap, index, handle, expected)
    }

    /// The caller already resolved the descriptor to this live heap.
    fn mirror_bound_slot(
        &self,
        heap: &NativeHeap<B>,
        index: usize,
        handle: u64,
        expected: Option<[u8; 12]>,
    ) -> Result<bool, String> {
        self.clean_tables.invalidate(heap.start, index, index + 1);
        // Capture before resolving; a concurrent mapping change cannot certify old memory.
        let readable = self.records_readable(heap);
        let record = if readable {
            // SAFETY: the heap's whole range is readable, and `index` is inside it.
            unsafe { record_loaded(handle) }
        } else {
            #[cfg(target_vendor = "apple")]
            let _read = self.trace_mirrors.then(|| Timer::counted(Metric::SafeRead, Metric::SafeReads));
            record_at(handle)
        };
        if expected.is_some_and(|want| !same_record(&record, &want)) {
            return Ok(false);
        }
        let guest_slot = if self.guest_heap(heap) && index < heap.count {
            let ptr = (heap.start + index as u64 * 32) as *const u8;
            if readable {
                // SAFETY: caller verified heap readability and `index < heap.count`.
                let head = unsafe { ptr.cast::<[u8; 16]>().read_volatile() };
                (head[..4] == baremetal_backend::guest_descriptor::VIEW_TAG.to_le_bytes()
                    && head[12..16] != [0; 4])
                    .then(|| {
                        // SAFETY: `index < heap.count` guarantees bytes 16..32 are live.
                        let tail = unsafe { ptr.cast::<[u8; 16]>().add(1).read_volatile() };
                        let mut slot = [0u8; 32];
                        slot[..16].copy_from_slice(&head);
                        slot[16..].copy_from_slice(&tail);
                        slot
                    })
            } else {
                self.guest_slot(heap, index, false)
            }
        } else {
            None
        };
        if self.guest_claim_or_clear(heap, index, record, guest_slot) {
            self.forget_guest_stamp(heap, index);
            return Ok(true);
        }
        let memory = self.memory.generation();
        let epoch = self.resources_epoch.get();
        // Ordered descriptor writes already checked the live record and the guest
        // claim. Reuse a sampled image only in this exact slot, with its ticket
        // still live and all mapping, resource and side table checks intact.
        let current = if expected.is_some() {
            let stamps = heap.mirrored.borrow();
            stamps.get(&index).is_some_and(|stamp| {
                let valid = stamp.record == record
                    && self.slot_current(heap, index, stamp, memory, epoch, || {
                        crate::descriptor::view_records().get(record).is_ok()
                    });
                #[cfg(target_vendor = "apple")]
                if self.trace_mirrors && valid && stamp.memory != memory
                    && matches!(stamp.follows, buffer_epoch::Follows::Sampled { .. })
                {
                    frame_time::count(Metric::SampledWriteReused, 1);
                }
                valid
            })
        } else {
            self.mirror_current(heap, index, record, memory, epoch)
        };
        if current {
            #[cfg(target_vendor = "apple")]
            if self.trace_mirrors { frame_time::count(Metric::MirrorSame, 1); }
            return Ok(true);
        }
        if self.quick_mirrors(heap) {
            let quick = {
                let resources = self.resources.borrow();
                // The view table's lock is held for the decode alone, never across a write.
                let views = crate::descriptor::view_records();
                Self::classify(views.get(record), &resources, self.typed_rule.quick)
            };
            if let Some(done) = self.mirror_quick(heap, index, record, quick, memory, epoch) {
                return done;
            }
        }
        self.mirror_record(heap, index, record, memory, epoch)
    }

    #[cfg(target_vendor = "apple")]
    #[allow(clippy::type_complexity)]
    pub(super) fn mirror_expected_batch(
        &self,
        ops: &[(Rc<NativeHeap<B>>, usize, u64, bool, [u8; 12])],
    ) -> Vec<(u64, String)> {
        let mut failed = Vec::new();
        if ops.is_empty() {
            return failed;
        }
        let _mirror = self.trace_mirrors.then(|| {
            frame_time::count(Metric::Mirrors, ops.len() as u64);
            Timer::new(Metric::Mirror)
        });
        let memory = self.memory.generation();
        let epoch = self.resources_epoch.get();
        let view_tag = baremetal_backend::guest_descriptor::VIEW_TAG.to_le_bytes();
        let mut surviving: Vec<(usize, [u8; 12], bool)> = Vec::with_capacity(ops.len());
        let mut run_start = 0;
        while run_start < ops.len() {
            let heap = &ops[run_start].0;
            let mut run_end = run_start + 1;
            while run_end < ops.len() && Rc::ptr_eq(heap, &ops[run_end].0) {
                run_end += 1;
            }
            let guest_heap = self.guest_heap(heap);
            let mut guest_state = guest_heap.then(|| heap.guest.borrow_mut());
            let mut stale = std::mem::take(&mut *self.guest_stale.borrow_mut());
            stale.clear();
            let mut to_clear = std::mem::take(&mut *self.guest_clear.borrow_mut());
            to_clear.clear();
            for (offset, (_, index, handle, readable, want)) in
                ops[run_start..run_end].iter().enumerate()
            {
                let op_idx = run_start + offset;
                self.clean_tables.invalidate(heap.start, *index, *index + 1);
                let (record, guest) = if *readable {
                    if guest_heap && *index < heap.count {
                        // SAFETY: `*readable` covers the live heap and `*index < heap.count`.
                        let head = unsafe { (*handle as *const [u8; 16]).read_volatile() };
                        let record: [u8; 12] = head[..12].try_into().expect("12 bytes");
                        if !same_record(&record, want) {
                            continue;
                        }
                        let slot = (head[..4] == view_tag && head[12..16] != [0; 4]).then(|| {
                            // SAFETY: `*index < heap.count` guarantees bytes 16..32 are live.
                            let tail =
                                unsafe { (*handle as *const [u8; 16]).add(1).read_volatile() };
                            let mut slot = [0u8; 32];
                            slot[..16].copy_from_slice(&head);
                            slot[16..].copy_from_slice(&tail);
                            slot
                        });
                        (record, slot)
                    } else {
                        // SAFETY: `*readable` covers the heap and `*handle` is inside it.
                        let record = unsafe { record_loaded(*handle) };
                        if !same_record(&record, want) {
                            continue;
                        }
                        (record, None)
                    }
                } else {
                    let record = {
                        let _read = self
                            .trace_mirrors
                            .then(|| Timer::counted(Metric::SafeRead, Metric::SafeReads));
                        record_at(*handle)
                    };
                    if !same_record(&record, want) {
                        continue;
                    }
                    let slot = if guest_heap {
                        self.guest_slot(heap, *index, false)
                    } else {
                        None
                    };
                    (record, slot)
                };
                if let Some(guest_state) = guest_state.as_deref_mut() {
                    let claim = match guest {
                        Some(slot) => guest_state.claim_slot(*index, slot, self.guest_mode, self.guest_page_limit),
                        None => {
                            let tag =
                                u32::from_le_bytes([record[0], record[1], record[2], record[3]]);
                            guest_state.claim_non_guest(*index, tag, self.guest_mode)
                        }
                    };
                    match claim {
                        GuestClaim::Guest => {
                            if heap.mirrored.borrow().contains_key(index) {
                                guest_state.mark_dirty(*index);
                                stale.push(*index);
                            } else if heap.pending_mirror.borrow().contains_key(index) {
                                stale.push(*index);
                            }
                            continue;
                        }
                        GuestClaim::ClearAndCpu => to_clear.push(*index),
                        GuestClaim::Cpu => {}
                    }
                }
                if self.mirror_current(heap, *index, record, memory, epoch) {
                    if self.trace_mirrors {
                        frame_time::count(Metric::MirrorSame, 1);
                    }
                    continue;
                }
                surviving.push((op_idx, record, self.quick_mirrors(heap)));
            }
            drop(guest_state);
            for &index in &to_clear {
                self.clear_guest_entry(heap, index);
            }
            self.forget_guest_stamps(heap, &stale);
            stale.clear();
            to_clear.clear();
            *self.guest_stale.borrow_mut() = stale;
            *self.guest_clear.borrow_mut() = to_clear;
            run_start = run_end;
        }
        if surviving.is_empty() {
            return failed;
        }
        let any_quick = surviving.iter().any(|&(_, _, q)| q);
        let quicks: Vec<Option<Quick>> = if any_quick {
            let resources = self.resources.borrow();
            let mut views = None;
            surviving
                .iter()
                .map(|&(_, record, is_quick)| {
                    is_quick.then(|| {
                        if record == [0; 12] {
                            Quick::Nothing {
                                kind: Nothing::Empty,
                                zero_words: true,
                            }
                        } else if record[..4] != view_tag {
                            Quick::Nothing {
                                kind: Nothing::Foreign,
                                zero_words: true,
                            }
                        } else {
                            let views = views.get_or_insert_with(crate::descriptor::view_records);
                            Self::classify(views.get(record), &resources, self.typed_rule.quick)
                        }
                    })
                })
                .collect()
        } else {
            vec![None; surviving.len()]
        };
        for ((op_idx, record, _), quick) in surviving.into_iter().zip(quicks) {
            let (heap, index, handle, _, _) = &ops[op_idx];
            let res = if let Some(q) = quick
                && let Some(done) = self.mirror_quick(heap, *index, record, q, memory, epoch)
            {
                done
            } else {
                self.mirror_record(heap, *index, record, memory, epoch)
            };
            if let Err(e) = res {
                failed.push((*handle, e));
            }
        }
        failed
    }

    #[cfg(target_vendor = "apple")]
    pub(super) fn slot_matches(&self, handle: u64, want: [u8; 12]) -> bool {
        let record = if let Some((heap, _)) = self.heap_at(handle)
            && self.records_readable(&heap)
        {
            // SAFETY: the heap's whole range is readable, and `handle` is inside it.
            unsafe { record_loaded(handle) }
        } else {
            record_at(handle)
        };
        same_record(&record, &want)
    }

    #[cfg(any(test, target_vendor = "apple"))]
    pub(crate) fn begin_mirror_scope(&self) {
        self.prep_scope.set(self.prep_scope.get() + 1);
    }

    /// What the host noted of entry `index` beyond its backend entry, which a new record there
    /// replaces: the first step of every mirror, quick or general.
    fn forget_entry(heap: &NativeHeap<B>, index: usize) {
        heap.mirrored.borrow_mut().remove(&index);
        Self::forget_views(heap, index);
    }

    /// [`Self::forget_entry`] without the stamp.
    fn forget_views(heap: &NativeHeap<B>, index: usize) {
        {
            let mut spanned = heap.spanned.borrow_mut();
            if !spanned.is_empty() { spanned.remove(&index); }
        }
        {
            let mut unmapped = heap.unmapped.borrow_mut();
            if !unmapped.is_empty() { unmapped.remove(&index); }
        }
        heap.waiting.borrow_mut().forget(index);
        heap.shows_own(index, None);
        {
            let mut uavs = heap.twin_uavs.borrow_mut();
            if !uavs.is_empty() { uavs.remove(&index); }
        }
        {
            let mut srvs = heap.twin_srvs.borrow_mut();
            if !srvs.is_empty() { srvs.remove(&index); }
        }
        {
            let mut depth = heap.depth_srvs.borrow_mut();
            if !depth.is_empty() { depth.remove(&index); }
        }
    }

    /// Whether `heap`'s descriptor records can be read with plain loads now: memory the heap
    /// object owns while the title holds the heap, or title memory the kernel reported readable
    /// over the heap's whole range in this preparation scope (one query a heap and scope instead
    /// of a kernel read a table). Otherwise records are read through the kernel, which cannot
    /// fault.
    fn records_readable(&self, heap: &NativeHeap<B>) -> bool {
        use super::list::Records;
        if !self.record_loads || !self.dense_entries { return false; }
        let scope = self.prep_scope.get();
        match heap.records.get() {
            Records::Owned => true,
            Records::Released => false,
            Records::Title(Some((asked, readable))) if asked == scope => readable,
            Records::Title(_) => {
                let readable = super::readable(heap.start, heap.count as u64 * Self::step(heap.kind));
                heap.records.set(Records::Title(Some((scope, readable))));
                #[cfg(target_vendor = "apple")]
                if self.trace_mirrors { frame_time::count(Metric::RegionQueries, 1); }
                readable
            }
        }
    }

    /// Whether entries of `heap` may take [`Self::mirror_quick`].
    fn quick_mirrors(&self, heap: &NativeHeap<B>) -> bool {
        self.dense_entries && self.fast_buffers && heap.kind == HeapKind::Resource
    }

    /// What a record is, from its view (`Err`: none) and the registered resources, with the
    /// address and stride words the heap's tables take where they follow from those alone
    /// (as [`Self::address_words`] and [`Self::stride_word`] give them). It writes nothing,
    /// takes no lock and reads no title object, so a table's records are classified together
    /// under one lock of the view table. `structured`: a structured view that may be opened as a
    /// typed buffer is a plain one with a mark.
    fn classify(
        view: Result<&crate::descriptor::View, crate::descriptor::RecordError>,
        resources: &CacheMap<usize, Res<Rc<B::Texture>>>,
        structured: bool,
    ) -> Quick {
        let view = match view {
            Ok(view) => view,
            Err(e) => return Quick::Nothing { kind: Nothing::of(e), zero_words: true },
        };
        // A non-null constant has no resource lookup or typed interpretation.
        // Decode its address, size, descriptor words and byte stride together.
        if let crate::descriptor::View::Constant(addr, size) = *view
            && addr != 0
        {
            let words = quick_run::BufferWords::Constant { size };
            return Quick::Buffer {
                addr, size, key: None, words,
            };
        }
        if let Some(buffer) = super::descriptors::plain_buffer(view, resources, structured) {
            use crate::descriptor::View;
            // As `stamp_of`: only a view of a single object follows its version.
            let key = match view {
                View::Shader(r, _) | View::Unordered(r, 0, _) => Some(*r),
                _ => None,
            };
            return Quick::Buffer {
                addr: buffer.addr, size: buffer.size, key,
                words: quick_run::BufferWords::plain(buffer.words, buffer.stride, buffer.typed),
            };
        }
        if super::descriptors::decodable(view, resources) {
            Quick::General
        } else {
            // Reading a texture's address can touch the title's object. Leave it to
            // `mirror_quick` outside the view lock.
            Quick::Nothing { kind: Nothing::undecoded(view, resources), zero_words: false }
        }
    }

    /// Shared with the ordered path. Stamps, pending attempts, and view records use the
    /// same comparison and classification in both modes.
    fn classify_changes<const WITH_GUEST: bool>(
        &self,
        heap: &NativeHeap<B>,
        indices: impl IntoIterator<Item = usize>,
        dependencies: table_clean::Dependencies,
        quick: &mut Vec<(usize, [u8; 12], Quick)>,
        mut saved: Option<&mut quick_run::Views>,
        record_of: impl Fn(usize) -> ([u8; 12], bool, Option<GuestSlot>),
    ) {
        let mirrored = heap.mirrored.borrow();
        let pending = heap.pending_mirror.borrow();
        let resources = self.resources.borrow();
        debug_assert!(WITH_GUEST || !self.guest_heap(heap));
        let guest_heap = WITH_GUEST && self.guest_heap(heap);
        let mut guest_state = guest_heap.then(|| heap.guest.borrow_mut());
        let mut views = None;
        let mut stamps = mirrored.cursor();
        let (mut stale, mut to_clear) = if guest_heap {
            (self.guest_stale.take(), self.guest_clear.take())
        } else {
            (Vec::new(), Vec::new())
        };
        debug_assert!(stale.is_empty() && to_clear.is_empty());
        let view_tag = baremetal_backend::guest_descriptor::VIEW_TAG.to_le_bytes();
        for index in indices {
            let (record, _, guest) = record_of(index);
            if let Some(guest_state) = guest_state.as_deref_mut() {
                let claim = match guest {
                    Some(slot) => guest_state.claim_slot(index, slot, self.guest_mode, self.guest_page_limit),
                    None => {
                        let tag = u32::from_le_bytes([record[0], record[1], record[2], record[3]]);
                        guest_state.claim_non_guest(index, tag, self.guest_mode)
                    }
                };
                match claim {
                    GuestClaim::Guest => {
                        if stamps.get(index).is_some() {
                            guest_state.mark_dirty(index);
                            stale.push(index);
                        } else if pending.get(&index).is_some() {
                            stale.push(index);
                        }
                        continue;
                    }
                    GuestClaim::ClearAndCpu => to_clear.push(index),
                    GuestClaim::Cpu => {}
                }
            }
            let current = match stamps.get(index) {
                Some(stamp) => {
                    same_record(&stamp.record, &record)
                        && self.slot_current(heap, index, stamp, dependencies.memory, dependencies.resources,
                            || views.get_or_insert_with(crate::descriptor::view_records).get(record).is_ok())
                }
                None => same_record(&record, &[0; 12]) && !super::table_reach::emptied(pending.get(&index)),
            };
            if !current
                && pending.get(&index)
                    != Some(&(record, dependencies.memory, dependencies.resources))
            {
                let kind = if record == [0; 12] {
                    Quick::Nothing {
                        kind: Nothing::Empty,
                        zero_words: true,
                    }
                } else if record[..4] != view_tag {
                    Quick::Nothing {
                        kind: Nothing::Foreign,
                        zero_words: true,
                    }
                } else {
                    let views = views.get_or_insert_with(crate::descriptor::view_records);
                    let view = views.get(record);
                    let kind = Self::classify(view, &resources, self.typed_rule.quick);
                    if let Quick::Nothing { zero_words: false, .. } = kind
                        && let (Some(saved), Ok(view)) = (saved.as_deref_mut(), view)
                    {
                        saved.push((index, view.clone()));
                    }
                    kind
                };
                quick.push((index, record, kind));
            }
        }
        if !guest_heap { return; }
        drop((mirrored, pending, views, guest_state));
        for &index in &to_clear {
            self.clear_guest_entry(heap, index);
        }
        self.forget_guest_stamps(heap, &stale);
        stale.clear();
        to_clear.clear();
        *self.guest_stale.borrow_mut() = stale;
        *self.guest_clear.borrow_mut() = to_clear;
    }

    /// [`Self::mirror_record`] for the two kinds a ring heap's fresh entries mostly are, with
    /// nothing decoded twice, hashed or allocated: a plain buffer view that one pool mapping
    /// holds, and a record that is no view. The same state as the general path leaves; `None`
    /// when that path must run (a buffer no single mapping holds: spans, wraps, unmapped memory;
    /// a record with a cached snapshot).
    fn mirror_quick(&self, heap: &NativeHeap<B>, index: usize, record: [u8; 12], quick: Quick, memory: u64, epoch: u64) -> Option<Result<bool, String>> {
        self.mirror_quick_with(heap, index, quick, (record, memory, epoch), |entry| {
            self.backend.write_buffer(&heap.heap, entry.index, &entry.buffer, entry.address, entry.size);
        })
    }

    fn mirror_quick_with(
        &self,
        heap: &NativeHeap<B>,
        index: usize,
        quick: Quick,
        (record, memory, epoch): ([u8; 12], u64, u64),
        write: impl FnOnce(BufferEntry<Rc<B::Buffer>>),
    ) -> Option<Result<bool, String>> {
        // The heap's address and stride tables, if made, as the general path writes them.
        let tables = |words: Option<([u32; 8], u32)>| {
            let (addresses, strides) = (heap.addresses.borrow(), heap.strides.borrow());
            if addresses.is_none() && strides.is_none() { return; }
            let (address, stride) = words.unwrap_or_else(|| {
                // Read in place (#13): neither takes a lock of the view table.
                let views = crate::descriptor::view_records();
                let view = views.get(record).ok();
                (self.address_words(view), self.stride_word(view))
            });
            if let Some(pages) = &*addresses { pages.write_at(8 * index, &address); }
            // No texture view takes this path: no minimum LOD clamp.
            if let Some(pages) = &*strides { Self::write_stride_words(pages, index, stride, 0, 0); }
        };
        match quick {
            Quick::General => None,
            Quick::Nothing { kind, zero_words } => {
                // Only a populated slot can have an old image to discard. Preserve the
                // quick path on empty slots, especially right after resource release.
                if self.strict_sampled && matches!(kind, Nothing::DeadView | Nothing::Unregistered)
                    && heap.shown(index).is_some()
                {
                    return None;
                }
                // A snapshot of the record replays in the general path (a view whose resource
                // the title is still releasing).
                if record[..4] == baremetal_backend::guest_descriptor::VIEW_TAG.to_le_bytes()
                    && self.cache_mirrors
                    && self.mirror_cache.borrow().contains_key(&record)
                {
                    return None;
                }
                // As the general path does: the slot stops showing its earlier buffer view
                // (`BAREMETAL_QUICK_NULL_EMPTY`; `show_nothing_for_now`).
                if quick_run::null_empty() && quick_run::clears(kind) {
                    self.show_nothing_for_now(heap, index);
                }
                Self::forget_entry(heap, index);
                tables(zero_words.then_some(([0; 8], 0)));
                self.count_quick(record, Some(kind), false);
                Some(Ok(false))
            }
            Quick::Buffer { addr, size, key, words } => {
                let (constant, marked) = (words.is_constant(), words.may_be_typed());
                self.forget_released();
                let (buf, ptr, sig, entry) = self.resolve_entry(record, addr, size)?;
                let skip_cleanup = self.skip_quick_buffer_cleanup(heap, index);
                // The stamp is replaced below: nothing between here and there can fail.
                if !skip_cleanup { Self::forget_views(heap, index); }
                tables(Some(words.expand(addr)));
                // Followed as the general path follows a view one pool run holds.
                match sig {
                    Some(sig) => {
                        let again = heap.title_views.borrow_mut().insert(index, (addr, u64::from(size), Some(sig))).is_some();
                        self.trace_view(heap, index, addr, u64::from(size), again, Self::traced_buffer(&buf));
                    }
                    None => drop(heap.title_views.borrow_mut().remove(&index)),
                }
                // `BAREMETAL_TRACE_VALUE_WRITES`: this path writes entries the backend's own
                // note does not see.
                #[cfg(target_vendor = "apple")]
                self.note_view(if constant { "a constant buffer view" } else { "a buffer view (plain, for reading or writing)" }, addr, size);
                match entry {
                    Some(entry) => self.backend.write_buffer_words(&heap.heap, index, &buf, entry, size),
                    None => write(BufferEntry { index, buffer: buf, address: ptr, size }),
                }
                if !skip_cleanup || marked {
                    heap.typed_pending.borrow_mut().set(index, marked, false);
                }
                if !skip_cleanup {
                    heap.shows(index, None);
                }
                heap.mark_mirrored(index, self.quick_stamp(Self::image_tables(heap), record, (memory, epoch), key, addr, size, !marked));
                self.count_quick(record, None, constant);
                Some(Ok(true))
            }
        }
    }

    /// [`Self::resolve_pool_followed`] for a quick buffer view, with the entry words the backend
    /// makes of it (`None` when the cache is off or the backend has none). The result is a pure
    /// function of the range and the pool-table generation, so it is kept by view ticket and
    /// checked against the range; the generation is read before any resolution, so a change
    /// during one leaves the result under a generation that is dropped at the next look.
    /// Everything else a mirror does to the entry (side tables, stamp, residency) still runs.
    #[allow(clippy::type_complexity)]
    fn resolve_entry(&self, record: [u8; 12], addr: u64, size: u32) -> Option<(Rc<B::Buffer>, *const u8, Option<u64>, Option<[u64; 3]>)> {
        let mode = self.entry_mode.get();
        let len = u64::from(size);
        if mode == EntryMode::Off {
            let (buf, ptr, sig) = self.resolve_pool_followed(addr, len).ok().flatten()?;
            return Some((buf, ptr, sig, None));
        }
        let generation = self.memory.generation();
        let ticket = u64::from_ne_bytes(record[4..].try_into().expect("8 bytes"));
        let kept = {
            let mut cache = self.entry_cache.borrow_mut();
            if cache.generation != generation || cache.map.len() >= ENTRY_CACHE_LIMIT {
                cache.map.clear();
                cache.generation = generation;
            }
            cache.map.get(&ticket).filter(|h| h.addr == addr && h.size == size).and_then(|h| Some((h.buf.upgrade()?, h.ptr, h.sig, h.words)))
        };
        if let Some((buf, ptr, sig, words)) = kept {
            self.entry_hits.set(self.entry_hits.get() + 1);
            #[cfg(target_vendor = "apple")]
            if self.trace_mirrors { frame_time::count(Metric::EntryCacheHits, 1); }
            if mode == EntryMode::On { return Some((buf, ptr, sig, Some(words))); }
            let fresh = self.resolve_pool_followed(addr, len).ok().flatten();
            let same = fresh.as_ref().is_some_and(|(b, p, s)| {
                Rc::ptr_eq(b, &buf) && *p == ptr && *s == sig && self.backend.buffer_words(b, *p, size) == Some(words)
            });
            if !same {
                let n = self.entry_missed.get() + 1;
                self.entry_missed.set(n);
                #[cfg(target_vendor = "apple")]
                frame_time::count(Metric::EntryCacheMissed, 1);
                if n <= 64 || n.is_power_of_two() {
                    tracing::warn!(missed = n, addr = format!("{addr:#x}"), size, "BAREMETAL_ENTRY_CACHE: a kept buffer view differs from a new resolution");
                }
            }
            let (buf, ptr, sig) = fresh?;
            return Some((buf, ptr, sig, None));
        }
        let (buf, ptr, sig) = self.resolve_pool_followed(addr, len).ok().flatten()?;
        let words = self.backend.buffer_words(&buf, ptr, size);
        if let Some(words) = words {
            self.entry_cache.borrow_mut().map.insert(ticket, EntryHit { addr, size, buf: Rc::downgrade(&buf), ptr, sig, words });
        }
        // Verify mode writes as the cache-off path does.
        Some((buf, ptr, sig, if mode == EntryMode::On { words } else { None }))
    }

    /// The decode-cache miss counters of one quick mirror, as the general path counts them.
    fn count_quick(&self, record: [u8; 12], nothing: Option<Nothing>, constant: bool) {
        #[cfg(test)]
        self.quick_mirrored.set(self.quick_mirrored.get() + 1);
        #[cfg(target_vendor = "apple")]
        if self.trace_mirrors {
            use mirror_cache::Miss;
            let reason = if !self.cache_mirrors { Miss::Disabled } else if matches!(nothing, Some(Nothing::Foreign | Nothing::Empty)) {
                Miss::Uncacheable
            } else {
                match self.mirror_misses.borrow().get(&record) {
                    None | Some(Miss::Cold) => Miss::Uncacheable,
                    Some(reason) => reason,
                }
            };
            frame_time::count(reason.metric(), 1);
            frame_time::count(match nothing {
                Some(nothing) => nothing.metric(),
                None if constant => Metric::MissConstant,
                None => Metric::MissBuffer,
            }, 1);
            frame_time::count(Metric::MirrorQuick, 1);
        }
        #[cfg(not(target_vendor = "apple"))]
        let _ = (record, nothing, constant);
    }

    /// Keeps only a compatible, still-live SRV. Nulls, writes and incompatible views follow
    /// ordinary invalidation. Leave both the descriptor and its side tables intact for the retry.
    fn defer_placed_srv(&self, heap: &NativeHeap<B>, index: usize, record: [u8; 12]) -> bool {
        use crate::descriptor::View;
        let Some(old) = heap.shown(index) else { return false };
        let mirrored = heap.mirrored.borrow();
        let Some(stamp) = mirrored.get(&index) else { return false };
        if stamp.resources != Some((old, self.resource_version(old))) || !self.knows(old) {
            return false;
        }
        let views = crate::descriptor::view_records();
        let (Ok(View::Placed(false, old_res, old_desc)), Ok(View::Placed(false, res, desc))) =
            (views.get(stamp.record), views.get(record))
        else { return false };
        // The placed key also ignores resource-description padding.
        if res[0] <= 1 || res[0] != old_res[0] || res[2..13] != old_res[2..13] || desc[..10] != old_desc[..10] {
            return false;
        }
        let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
        let replacement = super::textures::placed_key(address, res);
        if !self.is_evicted(replacement) || self.is_covered(replacement) {
            return false;
        }
        self.wanted.borrow_mut().push(replacement);
        true
    }

    /// Forget the previous sampled image only on a retired ticket or a known
    /// different object. Leave ambiguous records and deferred placed views alone.
    /// A failed decode publishes no stamp, so registration can retry the record.
    fn discard_previous_sample(&self, heap: &NativeHeap<B>, index: usize, new_key: Option<usize>) {
        if !self.strict_sampled { return; }
        let Some(old) = heap.shown(index) else { return };
        if Some(old) != new_key && self.sampled_ranges.borrow().contains_key(&old) {
            heap.shows(index, None);
        }
    }

    /// An entry whose new record cannot be made into a view now (a zeroed descriptor, a released
    /// resource's record, a console descriptor, a view of a resource the host does not know)
    /// shows nothing until it can, unless it shows a texture (kept as before: a texture made again
    /// later is written then, and a texture is the host's copy, not the title's pages). Left as it
    /// was, it kept the buffer view of the slot's earlier record, over the pages that view was
    /// made over, which the title may since have unmapped and mapped at another address for
    /// something else: run 2023's heap victims took dispatch arguments that way, and a store
    /// through such a slot cannot happen on the console, where the GPU reads the slot as it runs.
    /// The record stays pending and is mirrored when it can be.
    fn show_nothing_for_now(&self, heap: &NativeHeap<B>, index: usize) {
        if heap.shown(index).is_some() {
            return;
        }
        let earlier = heap.title_views.borrow_mut().remove(&index);
        heap.typed_pending.borrow_mut().set(index, false, false);
        self.backend.clear_entry(&heap.heap, index);
        static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if let Some((addr, len, sig)) = earlier
            && (n <= 32 || n.is_power_of_two())
        {
            let now = match self.alias_signature(addr, len) {
                None => "not mapped now",
                Some(s) if Some(s) == sig => "mapped as when the view was made",
                Some(_) => "mapped to other pages now",
            };
            tracing::info!(
                cleared = n,
                heap = format_args!("{:#x}", heap.start),
                index,
                earlier = format_args!("{addr:#x}+{len:#x}"),
                now,
                "a descriptor slot whose record cannot be made into a view no longer shows its earlier buffer view"
            );
        }
    }

    /// Both callers have already checked the slot's stamp; table scans also supply its bytes.
    fn mirror_record(&self, heap: &NativeHeap<B>, index: usize, record: [u8; 12], memory: u64, epoch: u64) -> Result<bool, String> {
        self.mirror_record_typed(heap, index, record, memory, epoch, false)
    }

    /// [`Self::mirror_record_typed`]'s work.
    fn mirror_record_made(&self, heap: &NativeHeap<B>, index: usize, record: [u8; 12], memory: u64, epoch: u64, promote_typed: bool) -> Result<bool, String> {
        if self.keep_placed_srv && self.defer_placed_srv(heap, index, record) {
            return Ok(false);
        }
        Self::forget_entry(heap, index);
        let miss = match self.cached_mirror(heap, index, record, memory, epoch, promote_typed) {
            Ok(()) => return Ok(true), Err(reason) => reason,
        };
        let (view, nothing) = match crate::descriptor::view_records().get(record) {
            Ok(view) => (Some(view.clone()), Nothing::Unknown),
            Err(e) => (None, Nothing::of(e)),
        };
        if heap.kind == HeapKind::Resource
            && let Some(addresses) = &*heap.addresses.borrow()
        {
            addresses.write_at(8 * index, &self.address_words(view.as_ref()));
        }
        // A miss has a fresh view record. Share this decode across its metadata,
        // dependency stamp, backend write and cache entry within the same resource borrow.
        let resources = self.resources.borrow();
        let decoded = view.as_ref().and_then(|v| decode(v, &resources));
        if heap.kind == HeapKind::Resource
            && let Some(strides) = &*heap.strides.borrow()
        {
            self.write_strides(strides, index, view.as_ref(), decoded.as_ref());
        }
        let Some(view) = view else {
            drop(resources);
            let _miss = self.miss_counter(miss, None, None, nothing);
            if nothing == Nothing::DeadView {
                self.discard_previous_sample(heap, index, None);
            }
            self.show_nothing_for_now(heap, index);
            return Ok(false);
        };
        let nothing = Nothing::undecoded(&view, &resources);
        // Plain buffer views are just a pool lookup and entry words. Only views that may
        // need an expensive texture-buffer promotion retain decoded backend snapshots.
        let mut cacheable = !self.fast_buffers
            || !matches!(&decoded, Some(Decoded::Buffer { addr, .. }) if *addr != 0)
            || typed_buffer(&view, &resources).is_some();
        let miss = self.miss_counter(miss, decoded.as_ref(), Some(&view), nothing);
        let Some(decoded) = decoded else {
            drop(resources);
            if nothing == Nothing::Unregistered && let crate::descriptor::View::Shader(key, _) = &view {
                self.discard_previous_sample(heap, index, Some(*key));
            }
            self.show_nothing_for_now(heap, index);
            return Ok(false);
        };
        let mut stamp = self.stamp_of(record, memory, epoch, &view, &decoded);
        let mut shown = None;
        if !matches!(decoded, Decoded::Buffer { .. }) {
            heap.title_views.borrow_mut().remove(&index);
        }
        match decoded {
            // A buffer view of address 0 (what D3D12 writes for a null view): the null view, and
            // mirrored like any other entry, whatever its size. Nothing is ever mapped at 0 here
            // (title addresses are this process's, and `apps/baremetal/build.rs` keeps page 0 as
            // `__PAGEZERO`), and no buffer object is at 0 (a resource at address 0 is refused), so
            // neither a pool nor a wrap of the title's pages can ever hold it. Taken for memory in
            // no pool, it was tried again after every change to the pool table, which world
            // streaming makes all the time. Not a view whose title pages are followed either.
            Decoded::Buffer { addr: 0, .. } => {
                stamp.fixed_null = matches!(view, crate::descriptor::View::Constant(..) | crate::descriptor::View::Placed(..));
                heap.title_views.borrow_mut().remove(&index);
                let null = self.null_view()?;
                self.backend.write_buffer(&heap.heap, index, &null.buf, null.ptr().cast_const(), 0);
                // No typed view over the null view: one pending from the entry's last record goes.
                heap.typed_pending.borrow_mut().set(index, false, false);
                heap.shows(index, None);
            }
            Decoded::Buffer { addr, size } => {
                // Resolve through pool pointers (including stitched spans) first, as on the
                // pre-merge host: a title VA in the pool table need not be mapped in this
                // process. Only a range the span contract cannot serve tries a direct wrap.
                // Keep the wrap's own signature instead of walking again to infer its origin.
                let alias = || self.title_alias(addr, u64::from(size)).map(|(b, p, sig)| (b, p, None, None, Some(sig)));
                let found = self.resolve_view(addr, u64::from(size)).map(|v| (v.buf, v.ptr, v.span, v.own, None));
                let (buf, ptr, own_key) = match found.map_or_else(|e| alias().ok_or(e), Ok) {
                    Ok((buf, ptr, span, own_key, wrapped)) => {
                        if own_key.is_some() {
                            // Short-lived host-memory wraps must never be retained in `mirror_cache`.
                            cacheable = false;
                        } else {
                            // Cross-mapping views benefit from caching their expensive validation.
                            cacheable |= span.is_some() || wrapped.is_some();
                        }
                        // One buffer over the pool holds the view: its snapshot can follow the view's own pages.
                        if cacheable && span.is_none() && wrapped.is_none() {
                            shown = Some((buf.clone(), ptr));
                        }
                        if let Some(span) = span {
                            let again = heap.spanned.borrow_mut().insert(index, span).is_some();
                            self.span_view_written(addr, u64::from(size));
                            self.trace_span_view(heap, index, addr, u64::from(size), again);
                        }
                        // A view one pool run holds is followed as a wrap is: the title maps
                        // other pool pages under the same addresses (memory it frees and takes
                        // again) and writes the same record, so nothing else mirrors it again
                        // where no bound table shows it. Memory outside the pool table (the
                        // host's own) has no signature; a span is followed by `refresh_spans`.
                        let sig = wrapped.or_else(|| {
                            (span.is_none() && own_key.is_none() && self.follow_pool_views)
                                .then(|| self.alias_signature(addr, u64::from(size)))
                                .flatten()
                        });
                        if let Some(sig) = sig {
                            let again = heap.title_views.borrow_mut().insert(index, (addr, u64::from(size), Some(sig))).is_some();
                            self.trace_view(heap, index, addr, u64::from(size), again, Self::traced_buffer(&buf));
                        } else {
                            heap.title_views.borrow_mut().remove(&index);
                        }
                        (buf, ptr, own_key)
                    }
                    Err(e) => {
                        // Tried again when the title maps memory (a null record is not a view).
                        let mut unmapped = heap.unmapped.borrow_mut();
                        if addr != 0 && size != 0 {
                            if unmapped.len() < UNMAPPED_ENTRIES {
                                unmapped.insert(index, (addr, u64::from(size)));
                            } else {
                                heap.waiting.borrow_mut().wait(index, addr);
                            }
                        }
                        drop(unmapped);
                        // Tried again once the pages under it change: a gap the title maps
                        // later, say ([`Self::follow_title_pages`]).
                        if addr != 0 && size != 0 {
                            let sig = self.alias_signature(addr, u64::from(size));
                            heap.title_views.borrow_mut().insert(index, (addr, u64::from(size), sig));
                        }
                        let null = self.null_view()?;
                        self.backend.write_buffer(
                            &heap.heap,
                            index,
                            &null.buf,
                            null.ptr().cast_const(),
                            0,
                        );
                        heap.typed_pending.borrow_mut().set(index, false, false);
                        // The null view has replaced whatever the cached record used to show.
                        heap.mirrored.borrow_mut().remove(&index);
                        heap.pending_mirror.borrow_mut().insert(
                            index,
                            (
                                stamp.record,
                                stamp.memory,
                                stamp.epoch.get(),
                            ),
                        );
                        heap.shows(index, None);
                        return Err(e.into());
                    }
                };
                #[cfg(target_vendor = "apple")]
                self.note_view(
                    if matches!(view, crate::descriptor::View::Unordered(..) | crate::descriptor::View::Placed(true, ..)) {
                        "a buffer view shaders can store through (unordered access)"
                    } else {
                        "a buffer view for reading (shader resource)"
                    },
                    addr,
                    size,
                );
                self.backend
                    .write_buffer(&heap.heap, index, &buf, ptr, size);
                let (is_typed, is_explicit) = match typed_buffer(&view, &resources) {
                    Some((_, _, explicit)) => (true, explicit),
                    None => (false, false),
                };
                if super::descriptors::tracing_formats() {
                    super::descriptors::note_untyped(heap.start, index, &view, is_typed);
                }
                heap.typed_pending
                    .borrow_mut()
                    .set(index, is_typed, is_explicit);
                heap.shows(index, None);
                heap.shows_own(index, own_key);
            }
            Decoded::Image {
                resource,
                dim,
                mips,
                slices,
                format,
                min_lod,
                swizzle,
            } => {
                let Some(Res::Texture(tex)) = resources.get(&resource) else {
                    if self.is_covered(resource) {
                        self.backend.clear_entry(&heap.heap, index);
                        heap.shows(index, None);
                        heap.emptied.borrow_mut().set(index);
                        heap.typed_pending.borrow_mut().set(index, false, false);
                        heap.pending_mirror.borrow_mut().remove(&index);
                        heap.mirrored.borrow_mut().insert(index, stamp);
                        return Ok(true);
                    }
                    // An evicted texture: made again at the next submission, which writes this
                    // entry then (registering bumps the epoch its retry waits for). Until then the
                    // entry shows nothing rather than what it showed before.
                    if self.evicted.borrow().contains(&resource) {
                        self.wanted.borrow_mut().push(resource);
                        self.backend.clear_entry(&heap.heap, index);
                        heap.shows(index, None);
                    }
                    // A view of no resource (D3D12's null descriptor): reads 0 and sizes 0, as the
                    // zeroed entry does, not as the view shown there before.
                    if resource == 0 {
                        self.backend.clear_entry(&heap.heap, index);
                        heap.shows(index, None);
                        heap.typed_pending.borrow_mut().set(index, false, false);
                        heap.pending_mirror.borrow_mut().remove(&index);
                        heap.mirrored.borrow_mut().insert(index, stamp);
                        return Ok(true);
                    }
                    return Ok(false);
                };
                // A depth texture: an unordered access view shows a plane of its writable twin
                // (in the plane's own format, whatever the view's), any other view the texture.
                let plane = self.twin_plane(resource, tex, &view);
                if plane.is_some() {
                    let uses = if matches!(view, crate::descriptor::View::Unordered(..) | crate::descriptor::View::Placed(true, ..)) { &heap.twin_uavs } else { &heap.twin_srvs };
                    uses.borrow_mut().insert(index, resource);
                } else if self.depths.borrow().contains_key(&resource) {
                    heap.depth_srvs.borrow_mut().insert(index, resource);
                }
                if matches!(view, crate::descriptor::View::Unordered(..) | crate::descriptor::View::Placed(true, ..)) {
                    self.unordered.borrow_mut().insert(resource);
                }
                let format = format.or_else(|| info_format(resource));
                // A view with an explicit dimension, slice range or component mapping but no mip
                // range is the whole texture with that override.
                let mips = mips.or((dim.is_some() || slices.is_some() || swizzle != ViewDesc::IDENTITY).then_some((0, u32::MAX)));
                match (mips, format) {
                    _ if plane.is_some() => {
                        let (texture, format) = plane.as_ref().expect("a plane");
                        let v = self.backend.create_texture_view(texture, &twin::plane_view(*format, mips, swizzle))?;
                        self.backend.write_texture(&heap.heap, index, &v, if twin::preserve_view() { min_lod } else { 0.0 });
                    }
                    (Some((first, count)), Some(format)) if count > 0 => {
                        let (dropped, host_mips) = self.dropped.borrow().get(&resource).copied().unwrap_or((0, 0));
                        let mips = super::textures::host_mip_range(first as usize, count as usize, dropped, host_mips);
                        let v = self.backend.create_texture_view(
                            tex,
                            &ViewDesc {
                                format,
                                dim,
                                mips,
                                slices: slices.map_or((0, usize::MAX), |(first, count)| {
                                    (first as usize, count as usize)
                                }),
                                swizzle,
                            },
                        )?;
                        let min_lod = super::descriptors::host_min_lod(min_lod, first, dropped);
                        self.backend.write_texture(&heap.heap, index, &v, min_lod);
                    }
                    _ => self.backend.write_texture(&heap.heap, index, tex, min_lod),
                }
                heap.typed_pending.borrow_mut().set(index, false, false);
                heap.shows(index, Some(resource));
                if self.keeps_mirrors() {
                    self.follow_image(heap, &mut stamp, resource);
                } else if matches!(view, crate::descriptor::View::Shader(..) | crate::descriptor::View::Placed(false, ..)) {
                    self.follow_sampled(heap, &mut stamp, resource);
                }
            }
            Decoded::Sampler { ref desc, lod_bias } => {
                let s = self.backend.create_sampler(desc)?;
                self.backend.write_sampler(&heap.heap, index, &s, lod_bias);
                heap.typed_pending.borrow_mut().set(index, false, false);
                heap.shows(index, None);
            }
        }
        if cacheable { self.cache_mirror(heap, index, &Rc::new(stamp.clone()), &view, &decoded, shown.as_ref()); }
        else if self.cache_mirrors && miss.reason.get() == mirror_cache::Miss::Cold {
            miss.reason.set(mirror_cache::Miss::Uncacheable);
        }
        // No cache snapshot can carry the proof into another slot.
        if self.disjoint_slots {
            self.follow_policy_image(heap, &mut stamp, &view, &decoded);
        }
        heap.mark_mirrored(index, stamp);
        Ok(true)
    }

    /// Minimum entries of each bound table checked at submission when a shader has no
    /// metadata for that table (or declares fewer entries).
    const TABLE_CHECK: usize = 16;

    /// Turns the collection of GPU-written texture keys on or off.
    pub(super) fn collect_written(&self, on: bool) {
        *self.written.borrow_mut() = on.then(Default::default);
    }

    pub(super) fn collecting_written(&self) -> bool {
        self.written.borrow().is_some()
    }

    /// The keys collected since the last call.
    pub(super) fn take_written(&self) -> Vec<usize> {
        self.note_written_epoch.set(self.note_written_epoch.get().wrapping_add(1).max(1));
        self.written.borrow_mut().as_mut().map_or_else(Vec::new, |w| w.drain().collect())
    }

    /// The textures dispatches prepared since the last call bound for unordered access, copy-back
    /// or not ([`Self::note_written`]).
    #[cfg(any(target_vendor = "apple", test))]
    pub(super) fn take_gpu_written(&self) -> Vec<usize> {
        self.note_written_epoch.set(self.note_written_epoch.get().wrapping_add(1).max(1));
        self.gpu_written.borrow_mut().drain().collect()
    }

    /// The texture the title has at `key` now (`own_light`).
    pub(super) fn own_shown(&self, key: usize) -> Option<Rc<B::Texture>> {
        match self.resources.borrow().get(&key)? {
            Res::Texture(texture) => Some(texture.clone()),
            _ => None,
        }
    }

    /// Notes `key` as [`Self::note_written`] does: a pass of ours writes it (`own_light`).
    pub(super) fn note_own_write(&self, key: usize) {
        if let Some(back) = self.written.borrow_mut().as_mut() {
            back.extend([key]);
        }
        self.gpu_written.borrow_mut().insert(key);
    }

    /// Notes `key` as a prepared dispatch's [`Self::note_written`] does.
    #[cfg(all(test, target_vendor = "apple"))]
    pub(super) fn note_written_key_for_test(&self, key: usize) {
        self.gpu_written.borrow_mut().insert(key);
    }

    /// Notes the textures the tables `root` binds hold unordered access views of: what a prepared
    /// dispatch may write. More than it does write (the shader may not use every entry).
    ///
    /// shortcut: a shader that indexes the descriptor heap itself, and pixel shader writes, are
    /// not seen; add them when a title texture needs it.
    fn note_written(&self, root: &[Option<Root<B>>], binding: Option<&Binding>) {
        let mut written = std::mem::take(&mut *self.note_written_scratch.borrow_mut());
        written.clear();
        for (slot, r) in root.iter().enumerate() {
            let Some(Root::Table(h, at)) = r else { continue };
            if h.kind != HeapKind::Resource {
                continue;
            }
            // `BAREMETAL_UAV_DECLARED_ONLY=1`: only the entries the shader's metadata declares for
            // this table, so a neighbour it never names keeps taking the title's uploads.
            let declared = super::textures::uav_declared_only()
                .then(|| table_declared_count(slot, binding))
                .flatten();
            let span = match declared {
                Some(n) => *at..(*at + n).min(h.count),
                None => Self::table_span(h, slot, *at, binding),
            };
            self.append_table_written_for_note(h, span, &mut written);
        }
        if !written.is_empty() {
            if let Some(back) = self.written.borrow_mut().as_mut() {
                back.extend(written.iter().copied());
            }
            self.gpu_written.borrow_mut().extend(written.iter().copied());
            written.clear();
        }
        *self.note_written_scratch.borrow_mut() = written;
    }

    /// The entries of the table bound at root `slot` from entry `at` that a submission checks
    /// ([`Self::remirror_tables`]): as many as the shader's table ranges reach, at least
    /// [`Self::TABLE_CHECK`], within the heap.
    pub(crate) fn table_span(h: &NativeHeap<B>, slot: usize, at: usize, binding: Option<&Binding>) -> std::ops::Range<usize> {
        at..(at + table_check_count(slot, binding, Self::TABLE_CHECK)).min(h.count)
    }

    /// The title's records of entries `span` of `h`: the whole span in one read (a system call),
    /// entry by entry only if part of it cannot be read. Never plain loads: an unreadable record
    /// reads as zeros.
    fn table_records(h: &NativeHeap<B>, span: std::ops::Range<usize>) -> Vec<[u8; 12]> {
        let step = Self::step(h.kind) as usize;
        let mut bytes = vec![0u8; span.len() * step];
        if super::safe_read((h.start + (span.start * step) as u64) as *const u8, &mut bytes) {
            bytes.chunks(step).map(|r| r[..12].try_into().expect("12 bytes")).collect()
        } else {
            span.map(|index| record_at(h.start + (index * step) as u64)).collect()
        }
    }

    /// The resources the records of the tables `lists`' draws and dispatches bind name now: the
    /// entries [`Self::remirror_tables`] mirrors when the lists are encoded, so a texture named
    /// there must be made before (the texture budget).
    pub(crate) fn resources_named<'a>(
        &self,
        lists: impl Iterator<Item = &'a NativeList<B>>,
    ) -> CacheSet<usize>
    where
        B: 'a,
    {
        let mut tables = Vec::with_capacity(1024);
        Self::each_table(lists, |h, span| tables.push((h.start, span.start, span.end, self.records_readable(h))));
        self.resources_named_from_tables(tables)
    }

    /// The tables of `lists`' draws and dispatches in resource heaps: `f` gets the heap and the entries.
    fn each_table<'a>(lists: impl Iterator<Item = &'a NativeList<B>>, mut f: impl FnMut(&NativeHeap<B>, std::ops::Range<usize>))
    where
        B: 'a,
    {
        for cmd in lists.flat_map(|l| &l.cmds) {
            let (root, binding) = match cmd {
                Cmd::Dispatch { root, pso, .. } => (root, pso.binding.as_ref()),
                Cmd::Draw { root, binding, .. } => (root, binding.as_deref()),
                Cmd::Own(mark) => {
                    let shown = mark.tables().filter(|(h, at)| h.kind == HeapKind::Resource && *at < h.count);
                    shown.for_each(|(h, at)| f(h, at..at + 1));
                    continue;
                }
                _ => continue,
            };
            for (slot, r) in root.iter().enumerate() {
                let Some(Root::Table(h, at)) = r else { continue };
                if h.kind == HeapKind::Resource {
                    let span = Self::table_span(h, slot, *at, binding);
                    if !span.is_empty() {
                        f(h, span);
                    }
                }
            }
        }
    }

    /// Whether tables are read in place where they can be (`BAREMETAL_BAKE_SCAN_FAST=1`).
    fn reads_in_place() -> bool {
        #[cfg(any(test, target_vendor = "apple"))]
        return super::textures::bake::scan_fast_mode() == super::textures::bake::FastMode::On;
        #[cfg(not(any(test, target_vendor = "apple")))]
        false
    }

    pub(crate) fn resources_named_from_tables(
        &self,
        mut tables: Vec<(u64, usize, usize, bool)>,
    ) -> CacheSet<usize> {
        if Self::reads_in_place() && tables.iter().all(|t| t.3) {
            return self.named_in_place(&tables);
        }
        tables.sort_unstable();
        tables.dedup();
        let mut named = CacheSet::default();
        let mut records = Vec::new();
        let mut views = None;
        let resources = self.resources.borrow();
        let step = Self::step(HeapKind::Resource) as usize;
        let mut scan = |heap: u64, start: usize, end: usize| {
            records.resize((end - start) * step, 0);
            if !super::safe_read((heap + (start * step) as u64) as *const u8, &mut records) {
                return false;
            }
            for record in records.chunks_exact(step).filter(|r| r[..12] != [0; 12]) {
                let record: [u8; 12] = record[..12].try_into().expect("12 bytes");
                let views = views.get_or_insert_with(crate::descriptor::view_records);
                named.extend(views.get(record).ok().and_then(|v| Self::named_by(v, &resources)));
            }
            true
        };
        let mut first = 0;
        while let Some(&(heap, start, mut end, _)) = tables.get(first) {
            let mut next = first + 1;
            // Overlapping tables across shaders may have different lengths but name the same
            // entries. Read their union once, falling back to each table if a page is unmapped.
            while let Some(&(next_heap, next_start, next_end, _)) = tables.get(next) {
                if next_heap != heap || next_start > end {
                    break;
                }
                end = end.max(next_end);
                next += 1;
            }
            if !scan(heap, start, end) && next - first > 1 {
                for &(heap, start, end, _) in &tables[first..next] {
                    scan(heap, start, end);
                }
            }
            first = next;
        }
        named
    }

    /// Whether any texture is given up under the texture budget and not made again.
    pub(crate) fn any_evicted(&self) -> bool {
        !self.evicted.borrow().is_empty()
    }

    /// Mirrors again entries whose record, mapping or resource identity changed since
    /// they were last mirrored. The title copies records into its shader-visible heaps with plain
    /// stores (the content draws' constant buffers, from frame ~700), which no device call reports,
    /// so their host entries stayed empty and the shaders read zeros.
    pub(in crate::native) fn remirror_tables(&self, root: &[Option<Root<B>>], binding: Option<&Binding>) {
        self.remirror_tables_with_batch(root, binding, None);
    }

    fn remirror_tables_with_batch(
        &self,
        root: &[Option<Root<B>>],
        binding: Option<&Binding>,
        batch: Option<&descriptor_batch::Check>,
    ) {
        // Inclusive of mirror() calls; report separately so they are not added twice to mirror.
        #[cfg(target_vendor = "apple")]
        let _remirror = Timer::counted(Metric::Remirror, Metric::Remirrors);
        let pool_gen = self.memory.generation();
        // `BAREMETAL_TRACE_DESCRIPTORS`: each entry mirrored again counted by why (#15).
        let trace = super::descriptor_trace::on();
        let program = binding.map_or("no binding", |b| &*b.name);
        let promote_typed = binding
            .is_some_and(|b| b.typed_buffers || b.ps.as_ref().is_some_and(|p| p.typed_buffers));
        let opened = self.typed_rule.opened(binding);
        let mut views = quick_run::Views::new();
        for (slot, r) in root.iter().enumerate() {
            let Some(Root::Table(h, at)) = r else { continue };
            let promote = TypedPromote::of(promote_typed, opened, slot, *at);
            let mut checked = 0;
            let mut causes = super::descriptor_trace::Causes::default();
            let step = Self::step(h.kind) as usize;
            let end = Self::table_span(h, slot, *at, binding).end;
            if end == *at && super::table_reach::mode() == super::table_reach::Mode::Declared { continue; }
            // The trace (#15): how far the shaders can read this table when they are all known,
            // what the draw needs of it (as far as they read, even past what is checked), and the
            // attempts past that bound.
            let reach = if trace {
                super::descriptor_trace::known_reach(h.kind == HeapKind::Resource, binding, slot)
            } else {
                None
            };
            let past_from = reach.map(|n| at.saturating_add(n).min(end));
            if trace {
                let needed_end = reach.map_or(end, |n| at.saturating_add(n).min(h.count));
                super::descriptor_trace::needed(h.start, (*at, needed_end));
            }
            let mut past = Vec::new();
            if heap_set_trace().is_some() {
                let frame = (crate::frame::current() as u32).saturating_add(1);
                let mut used = h.used.borrow_mut();
                if used.len() < end {
                    used.resize(h.count.max(end), 0);
                }
                used[*at..end].fill(frame);
            }
            let table = (h.start, Rc::as_ptr(h).cast(), *at, end);
            let dependencies = table_clean::Dependencies {
                memory: pool_gen, resources: self.resources_epoch.get(), spans: self.spans_made.get(),
            };
            let live = !matches!(h.records.get(), super::list::Records::Released);
            if super::table_reach::mode() == super::table_reach::Mode::Check { self.left_out(h, slot, *at, end, binding); }
            let mut gaps = self.clean_tables.gaps(table, dependencies);
            if !live {
                gaps.clear();
                gaps.push((*at, end));
            }
            // Off: a table not wholly clean is read whole, as before ranges were kept.
            if !self.table_ranges && !gaps.is_empty() {
                gaps.clear();
                gaps.push((*at, end));
            }
            if gaps.is_empty() {
                self.clean_tables.recycle(gaps);
                #[cfg(target_vendor = "apple")]
                if self.trace_mirrors {
                    frame_time::count(Metric::TableClean, 1);
                    frame_time::count(Metric::TableEntriesSkipped, end.saturating_sub(*at) as u64);
                }
                super::descriptor_trace::clean(h.start, slot, (*at, end));
                continue;
            }
            #[cfg(target_vendor = "apple")]
            if self.trace_mirrors { frame_time::count(Metric::TableScan, 1); }
            let mut complete = true;
            let mut whole_all = true;
            let mut reads_failed = 0;
            let guest_heap = self.guest_heap(h);
            #[cfg(target_vendor = "apple")]
            if self.trace_mirrors {
                let scanned: usize = gaps.iter().map(|g| g.1 - g.0).sum();
                frame_time::count(Metric::TableEntriesScanned, scanned as u64);
                frame_time::count(Metric::TableEntriesSkipped, (end - *at - scanned) as u64);
            }
            // Each part of the table not known clean is read on its own.
            for &(gap_at, gap_end) in &gaps {
            let (at, end) = (&gap_at, gap_end);
            // Plain loads where the heap's memory is known readable; otherwise the whole span in
            // one read (a system call each), entry by entry only if part of it cannot be read.
            let loads = self.records_readable(h);
            if loads && self.table_ahead.entries != 0 { self.look_ahead(h, *at, end); }
            let mut span = Vec::new();
            let whole = loads || {
                span.resize(end.saturating_sub(*at) * step, 0u8);
                #[cfg(target_vendor = "apple")]
                let _read = Timer::counted(Metric::SafeRead, Metric::SafeReads);
                super::safe_read((h.start + (*at * step) as u64) as *const u8, &mut span)
            };
            #[cfg(target_vendor = "apple")]
            if loads && self.trace_mirrors { frame_time::count(Metric::RecordLoads, 1); }
            let record_of = |index| self.scan_record(h, index, loads, (whole && !loads).then(|| {
                let offset = (index - *at) * step;
                &span[offset..offset + step]
            }), guest_heap);
            // One entry that needs it, mirrored: the quick path if it was classified for it.
            let mut mirror_entry = |index: usize, record: [u8; 12], read: bool, kind: Quick, res_gen: u64| {
                let handle = h.start + (index * step) as u64;
                // Asked before the mirror below replaces the stamp or the pending attempt.
                if trace {
                    causes.add(self.remirror_cause(h, index, read.then_some(record), pool_gen, res_gen));
                    if past_from.is_some_and(|from| index >= from) {
                        past.push(index);
                    }
                }
                if super::silent::on() {
                    super::silent::used("table-view", program, slot as u32);
                }
                let quick_done = self.mirror_quick(h, index, record, kind, pool_gen, res_gen);
                #[cfg(target_vendor = "apple")]
                if quick_done.is_some() && self.trace_mirrors { frame_time::count(Metric::Mirrors, 1); }
                // shortcut: views of resources the host has not realized yet are not made here
                // (`glue::mirror` does that for device writes); such an entry stays as it was.
                let result = if let Some(done) = quick_done {
                    done
                } else if self.cache_mirrors {
                    #[cfg(target_vendor = "apple")]
                    let _mirror = self.trace_mirrors.then(|| Timer::counted(Metric::Mirror, Metric::Mirrors));
                    self.mirror_record_typed(h, index, record, pool_gen, res_gen, promote.wants(index))
                } else {
                    self.mirror_bound_index(h, index)
                };
                match result {
                    Ok(true) => {
                        if trace { causes.made += 1; }
                    }
                    Ok(false) => {
                        if trace { causes.put_off += 1; }
                        h.pending_mirror
                            .borrow_mut()
                            .insert(index, (record, pool_gen, res_gen));
                    }
                    Err(e) => {
                        if trace { causes.failed += 1; }
                        complete = false;
                        tracing::debug!(error = %e, handle = format!("{handle:#x}"), "a table entry was not mirrored at submission");
                        // The entry keeps its old view for this submission (`BAREMETAL_TRACE_SILENT`).
                        if super::silent::on() {
                            super::silent::note("table-view", program, slot as u32, handle, "entry");
                        }
                    }
                }
                // Only mirror() records success. In particular a null view
                // after an unmapped-buffer failure must be retried once mapped.
                // The trace: what this attempt left holds the zeros of a failed read.
                if trace && !read {
                    super::descriptor_trace::attempted_unread(&h.unread, index, Self::trace_reference(h, index));
                }
            };
            // Every record of the table checked and, if changed, classified in one pass: the
            // stamps, the pending retries and the resources borrowed once, and one lock of the
            // view table, released before anything is written. Only the changed entries are
            // kept, each with the bytes read: the bytes classified are the bytes mirrored and
            // stamped. What the pass decided holds while the resource epoch is the one it was
            // decided under (a UAV mirrored here can create a twin and invalidate later SRVs of
            // the table): from the first entry after a change, the exact loop below takes over.
            let mut exact_from = *at;
            if whole && self.quick_mirrors(h) {
                let mut quick = self.quick.take();
                quick.clear();
                let classified = self.resources_epoch.get();
                let mode = self.quick_run.mode(trace);
                views.clear();
                let saved = (mode != mirror_cache::PrepMode::Off
                    && (h.addresses.borrow().is_some() || h.strides.borrow().is_some())).then_some(&mut views);
                if let Some(batch) = batch
                    && let Some(ordered) = self.clean_tables.ordered_slots(table, dependencies)
                {
                    let indices = batch.ordered_slots(table.1, ordered);
                    self.classify_changes::<true>(h, indices.iter().copied(), dependencies, &mut quick, saved, record_of);
                } else if loads && !guest_heap {
                    // A readable resource heap without guest descriptors needs only the ticket.
                    // Keep the single volatile load inside the loop and avoid returning a whole
                    // optional guest slot across a call for each entry in a contiguous range.
                    self.classify_changes::<false>(h, *at..end, dependencies, &mut quick, saved, |index| {
                        debug_assert!(index < h.count);
                        // SAFETY: records_readable covers the whole heap, and gaps are subsets
                        // of table_span, bounded by h.count. Use the same handle as scan_record.
                        (unsafe { record_loaded(h.start + (index * step) as u64) }, true, None)
                    });
                } else {
                    self.classify_changes::<true>(h, *at..end, dependencies, &mut quick, saved, record_of);
                }
                exact_from = self.run_quick(h, &quick, &views, (pool_gen, classified), mode, &promote, |(index, record, kind)| {
                    mirror_entry(index, record, true, kind, classified);
                }).unwrap_or(end);
                checked += (exact_from - *at) as u64;
                self.quick.replace(quick);
            }
            for index in exact_from..end {
                let (record, read, guest) = record_of(index);
                checked += 1;
                reads_failed += u64::from(!read);
                if self.guest_claim_or_clear(h, index, record, guest) {
                    self.forget_guest_stamp(h, index);
                    continue;
                }
                // A preceding UAV can create a twin and invalidate later SRVs in this table.
                let res_gen = self.resources_epoch.get();
                if (record == [0; 12] && !h.mirrored.borrow().contains_key(&index)
                    && !super::table_reach::emptied(h.pending_mirror.borrow().get(&index)))
                    || self.mirror_current(h, index, record, pool_gen, res_gen)
                    || h.pending_mirror.borrow().get(&index) == Some(&(record, pool_gen, res_gen))
                {
                    continue;
                }
                mirror_entry(index, record, read, Quick::General, res_gen);
            }
            whole_all &= whole;
            }
            self.clean_tables.recycle(gaps);
            // A UAV can create a twin during this scan; never certify earlier entries against
            // an epoch they were not checked against. Mapping changes likewise force a retry.
            if live && complete && whole_all && dependencies == (table_clean::Dependencies {
                memory: self.memory.generation(), resources: self.resources_epoch.get(), spans: self.spans_made.get(),
            }) { self.clean_tables.mark(table, dependencies); }
            causes.reads_failed = reads_failed;
            super::descriptor_trace::record(h.start, slot, (*at, end), checked, &causes);
            if let Some(from) = past_from {
                super::descriptor_trace::past_bound(h.start, (end - from) as u64, &past);
            }
        }
    }

    /// Why `remirror_tables` mirrors entry `index` of `h` again (`BAREMETAL_TRACE_DESCRIPTORS`,
    /// #15): its bytes (`None`: unreadable) against its pending attempt or its stamp, unless an
    /// unreadable attempt left those, then what made the stamp stale (`stamp_current`, at mappings
    /// `memory` and resource epoch `epoch`). Asked only about entries found changed, before they
    /// are mirrored.
    fn remirror_cause(&self, h: &NativeHeap<B>, index: usize, record: Option<[u8; 12]>, memory: u64, epoch: u64) -> super::descriptor_trace::Why {
        use super::descriptor_trace::{Stamp, left_unread, why};
        let after_unreadable = left_unread(&h.unread, index, Self::trace_reference(h, index));
        let pending = h.pending_mirror.borrow().get(&index).map(|p| p.0);
        let mirrored = h.mirrored.borrow();
        let stamp = mirrored.get(&index).map(|s| Stamp {
            record: &s.record,
            memory_moved: !s.fixed_null && s.memory != memory,
            resource_moved: s.resources.map(|(key, version)| self.resource_version(key) != version),
            epoch_moved: s.epoch.get() != epoch,
        });
        why(record.as_ref(), pending.as_ref(), stamp, after_unreadable)
    }

    /// What the next check of entry `index` of `h` compares its record with (the trace, #15).
    fn trace_reference(h: &NativeHeap<B>, index: usize) -> super::descriptor_trace::Reference {
        super::descriptor_trace::Reference {
            pending: h.pending_mirror.borrow().get(&index).copied(),
            stamp: h.mirrored.borrow().get(&index).map(|s| s.record),
        }
    }

    /// Promotes unmaterialized buffer entries to `texture_buffer` views lazily when the bound
    /// shader uses DXIL `TypedBuffer` operations: only the bound `Root::Table` spans (of them, by
    /// `BAREMETAL_TYPED_VIEWS`, only the entries it opens so), plus explicit (`stride == 0`) typed
    /// buffer views in `heap` when the shader also indexes `ResourceDescriptorHeap` directly.
    fn materialize_typed_buffers(
        &self,
        root: &[Option<Root<B>>],
        binding: Option<&Binding>,
        heap: Option<&Rc<NativeHeap<B>>>,
    ) {
        let any_typed = binding
            .is_none_or(|b| b.typed_buffers || b.ps.as_ref().is_some_and(|p| p.typed_buffers));
        if !any_typed {
            return;
        }
        let memory = self.memory.generation();
        type TypedSpec = (u64, u32, Format, bool);
        type PendingTyped = (usize, [u8; 12], Option<TypedSpec>);
        // A batch's cache misses, decoded under one lock of the view table (#13), not one lock
        // and copy of the view per entry. Cache hits come first and need no view, as before:
        // most entries hit, so decoding them all cost more than the locks it saved.
        let decode_typed = |h: &NativeHeap<B>, indices: &[usize], out: &mut Vec<PendingTyped>| {
            out.clear();
            for &index in indices {
                // The title supplied this live slot, and must not rewrite it while its command is
                // being prepared. entry_record bounds the index and reads only a readable heap.
                let record = self.entry_record(h, index);
                if !self.cached_typed(h, index, record, memory, self.resources_epoch.get()) {
                    out.push((index, record, None));
                }
            }
            if out.is_empty() {
                return;
            }
            let views = crate::descriptor::view_records();
            let resources = self.resources.borrow();
            for (_, record, typed) in out.iter_mut() {
                *typed = views.get(*record).ok().and_then(|view| {
                    match (decode(view, &resources), typed_buffer(view, &resources)) {
                        (Some(Decoded::Buffer { addr, size }), Some((format, writable, _))) => {
                            Some((addr, size, format, writable))
                        }
                        _ => None,
                    }
                });
            }
        };
        let promote = |h: &NativeHeap<B>, (index, record, typed): PendingTyped| {
            let Some((addr, size, format, writable)) = typed else { return };
            if self.cached_typed(h, index, record, memory, self.resources_epoch.get()) { return; }
            let resolved = self
                .resolve_view(addr, u64::from(size))
                .ok()
                .map(|v| (v.buf, v.ptr, v.own))
                .or_else(|| self.title_alias(addr, u64::from(size)).map(|(b, p, _)| (b, p, None)));
            if let Some((buf, ptr, own_key)) = resolved {
                let typed = self.backend.write_typed_buffer(
                    &h.heap,
                    index,
                    &buf,
                    ptr,
                    size,
                    format,
                    writable,
                );
                h.shows_own(index, own_key);
                self.typed_views.set(self.typed_views.get() + u64::from(typed));
                if own_key.is_none() {
                    self.cache_typed(h, index, record, typed);
                }
            }
        };
        let (mut indices, mut decoded) = (Vec::new(), Vec::new());
        let opened = self.typed_rule.opened(binding);
        for (slot, r) in root.iter().enumerate() {
            let Some(Root::Table(h, at)) = r else { continue };
            if h.kind != HeapKind::Resource {
                continue;
            }
            let check = table_check_count(slot, binding, Self::TABLE_CHECK);
            let end = (*at + check).min(h.count);
            if super::descriptors::tracing_formats() {
                super::descriptors::note_typed_use(h.start, *at, end, binding.map_or("?", |b| &b.name));
            }
            indices.clear();
            TypedPromote::of(true, opened, slot, *at).drain((*at, end), &mut h.typed_pending.borrow_mut(), &mut indices);
            decode_typed(h, &indices, &mut decoded);
            for entry in decoded.drain(..) {
                promote(h, entry);
            }
        }
        let heap_typed = binding.is_some_and(|b| {
            b.heap_typed_buffers || b.ps.as_ref().is_some_and(|p| p.heap_typed_buffers)
        }) && opened.is_none_or(|o| o.elsewhere);
        if heap_typed
            && let Some(h) = heap
            && h.typed_pending.borrow().has_explicit()
        {
            indices.clear();
            h.typed_pending.borrow_mut().drain_explicit(&mut indices);
            // Unlike a table's, such an entry may hold another record than when it was mirrored, and
            // shows that one's view from here on: with its stamp gone the next table mirrors it
            // again, also if the title has put the first record back by then.
            for &index in &indices {
                let record = self.entry_record(h, index);
                let mut mirrored = h.mirrored.borrow_mut();
                if mirrored.get(&index).is_some_and(|s| s.record != record) {
                    mirrored.remove(&index);
                }
            }
            decode_typed(h, &indices, &mut decoded);
            for entry in decoded.drain(..) {
                promote(h, entry);
            }
        }
    }

    /// The arguments of a translated title shader: its user-data block, then its root views.
    /// `threads`: the dispatch's thread counts, for a shader that reads them.
    fn translated_args(
        &self,
        root: &[Option<Root<B>>],
        b: &Binding,
        heap: Option<&Rc<NativeHeap<B>>>,
        threads: [u32; 3],
        quad_sample_mask: Option<u8>,
        p: &mut Prep<B>,
    ) -> Result<(), PrepError> {
        use baremetal_shader::emit::{DISPATCH_THREADS, QUAD_SAMPLE_MASK, ROOT_SRV_VIEW, ROOT_UAV_VIEW, ROOT_VIEW_OFFSET};
        use baremetal_shader::RootType;
        let set = |slot: u8| {
            root.get(usize::from(slot))
                .and_then(|r| r.as_ref())
                .ok_or_else(|| PrepError::never_set(slot))
        };
        let mut args = std::mem::take(&mut p.root);
        // Every draw and dispatch comes here (a draw twice, with its pixel stage): the user data is
        // written in place in one reservation, with no scratch vector, second copy or regrowth
        // for the view addresses after it (about 6.5 ms a world frame went to this loop, #23).
        args.0.reserve(b.dwords * 4 + b.views.len() * 8 + 8);
        if b.dwords > 0 {
            let block = args.zeroed_dwords(b.dwords);
            // A root view's SRV, UAV and offset dwords name one address: one pair lookup for them.
            // Keyed on the heap too, since the pair index depends on it (`heap.count`).
            let mut last_view: Option<(*const NativeHeap<B>, u64, (u32, u32))> = None;
            for u in &b.user_data {
                if u.slot == DISPATCH_THREADS {
                    args.set_dword(block, u.index as usize, threads.get(u.dword as usize).copied().unwrap_or(u32::MAX));
                    continue;
                }
                if u.slot == baremetal_shader::emit::FRAME_SECONDS {
                    args.set_dword(block, u.index as usize, super::exposure::step_bits());
                    continue;
                }
                if u.slot == QUAD_SAMPLE_MASK {
                    args.set_dword(block, u.index as usize, u32::from(quad_sample_mask.unwrap_or(0xf)));
                    continue;
                }
                let value = match (u.root, set(u.slot)?) {
                    (RootType::Constants, Root::Constants(c)) => {
                        c.get(u.dword as usize).copied().unwrap_or(0)
                    }
                    // The byte offset of the table's first entry in its heap.
                    (RootType::Table, Root::Table(h, at)) => (*at as u64 * Self::step(h.kind)) as u32,
                    (RootType::Descriptor, Root::View(a)) if u.dword < 2 => {
                        // The shader computes addresses from these dwords through the page table:
                        // outside every pool they read zeros (`BAREMETAL_TRACE_SILENT`).
                        if u.dword == 0 && super::silent::on() {
                            super::silent::used("root-address", &b.name, u32::from(u.slot));
                            if self.memory.mapping_at(*a).is_none() {
                                let class = super::silent::class(*a, self.has_own_buffer(*a));
                                super::silent::note("root-address", &b.name, u32::from(u.slot), *a, class);
                            }
                        }
                        (a >> (32 * u.dword)) as u32
                    }
                    // A view of the pool holding the root view, and the address's offset in it.
                    (RootType::Descriptor, Root::View(a))
                        if matches!(u.dword, ROOT_SRV_VIEW | ROOT_UAV_VIEW | ROOT_VIEW_OFFSET) =>
                    {
                        let heap = match &p.heap {
                            Some(h) => h.clone(),
                            None => match heap {
                                Some(h) => h.clone(),
                                None => self.host_heap()?,
                            },
                        };
                        p.heap = Some(heap.clone());
                        let (view, offset) = match last_view {
                            Some((h, at, found)) if std::ptr::eq(h, Rc::as_ptr(&heap)) && at == *a => found,
                            _ => {
                                let found = self.root_view_memo(&heap, *a);
                                last_view = Some((Rc::as_ptr(&heap), *a, found));
                                found
                            }
                        };
                        // The null view pair: the shader reads zeros there (`BAREMETAL_TRACE_SILENT`).
                        if u.dword != ROOT_VIEW_OFFSET && super::silent::on() {
                            super::silent::used("root-view", &b.name, u32::from(u.slot));
                            if view == addr::pair_index(heap.count as u32, 0) {
                                let class = super::silent::class(*a, self.has_own_buffer(*a));
                                super::silent::note("root-view", &b.name, u32::from(u.slot), *a, class);
                            }
                        }
                        match u.dword {
                            ROOT_SRV_VIEW => view,
                            ROOT_UAV_VIEW => view + 1,
                            _ => offset,
                        }
                    }
                    (kind, _) => {
                        return Err(format!(
                            "root parameter {} is not what the shader reads it as ({kind:?}, dword {})",
                            u.slot, u.dword
                        )
                        .into());
                    }
                };
                args.set_dword(block, u.index as usize, value);
            }
        }
        for &(slot, _) in &b.views {
            // The translator's own table, not a title root parameter: the strides of the views
            // in the heap the shader indexes.
            if slot == baremetal_shader::emit::VIEW_STRIDES {
                let heap = match (&p.heap, heap) {
                    (Some(h), _) | (None, Some(h)) => h.clone(),
                    (None, None) => {
                        let h = self.host_heap()?;
                        p.heap = Some(h.clone());
                        h
                    }
                };
                let pages = self.view_strides(&heap)?;
                let gpu = self.backend.gpu_address(&pages.buf, pages.ptr());
                p.bufs.push(pages.buf.clone());
                args = args.address(gpu);
                continue;
            }
            let Root::View(a) = set(slot)? else {
                return Err(format!("root parameter {slot} is not a root view").into());
            };
            let (buf, gpu) = self.root_buffer(*a)?;
            p.bufs.push(buf);
            args = args.address(gpu);
        }
        p.root = args;
        Ok(())
    }

    /// The pool buffer and GPU address of root view `a` ([`Self::resolve`] and `gpu_address`), kept
    /// with `BAREMETAL_ARGS_MEMO` for the next command that binds the same address.
    fn root_buffer(&self, a: u64) -> Result<(Rc<B::Buffer>, u64), PrepError> {
        let gpu = |buf: &Rc<B::Buffer>, ptr| self.backend.gpu_address(buf, ptr);
        if !self.args_memo_on {
            let (buf, ptr) = self.resolve(a, 1)?;
            let at = gpu(&buf, ptr);
            return Ok((buf, at));
        }
        self.forget_released();
        let mut memo = self.args_memo.borrow_mut();
        memo.revalidate(self.memory.generation(), self.contract.borrow().pairs.epoch);
        if let Some(hit) = memo.bufs.get(&a) {
            return Ok(hit.clone());
        }
        crate::native::freed::check(a, 1, "resolve");
        // Only a pool mapping is kept: a host-memory buffer or a span can change without the pool table.
        let Some((pool, ptr)) = self.memory.resolve(a, 1) else {
            drop(memo);
            let (buf, ptr) = self.resolve(a, 1)?;
            let at = gpu(&buf, ptr);
            return Ok((buf, at));
        };
        let buf = self.pool_buffer(pool.id, pool.base, pool.len, ptr as usize, 1)?;
        let made = (buf.clone(), gpu(&buf, ptr));
        memo.bufs.insert(a, made.clone());
        Ok(made)
    }

    /// [`Self::root_view`], kept with `BAREMETAL_ARGS_MEMO` (the pair of a pool is stable until a slot is released or reused).
    fn root_view_memo(&self, heap: &NativeHeap<B>, a: u64) -> (u32, u32) {
        if !self.args_memo_on {
            return self.root_view(heap, a);
        }
        let key = (a, heap.count);
        {
            let mut memo = self.args_memo.borrow_mut();
            memo.revalidate(self.memory.generation(), self.contract.borrow().pairs.epoch);
            if let Some(&hit) = memo.views.get(&key) {
                return hit;
            }
        }
        let found = self.root_view(heap, a);
        // A new pair slot is taken without an epoch change, so the epoch it is kept under is read after.
        let mut memo = self.args_memo.borrow_mut();
        memo.revalidate(self.memory.generation(), self.contract.borrow().pairs.epoch);
        memo.views.insert(key, found);
        found
    }

    /// A heap entry's dword of the view-stride table ([`super::descriptors::stride_word`]).
    pub(super) fn stride_word(&self, view: Option<&crate::descriptor::View>) -> u32 {
        view.map_or(0, |v| super::descriptors::stride_word(v, &self.resources.borrow()))
    }

    /// Writes entry `index`'s dwords of the view-stride table: its stride, and past the first
    /// `HEAP_VIEWS` its image metadata ([`super::descriptors::image_word`]).
    fn write_strides(&self, pages: &Pages<B>, index: usize, view: Option<&crate::descriptor::View>, decoded: Option<&Decoded>) {
        let image = view.map_or(0, |v| self.decoded_image_word(v, decoded));
        let kind = self.decoded_kind_word(decoded);
        Self::write_stride_words(pages, index, self.stride_word(view), image, kind);
    }

    /// [`super::descriptors::decoded_kind_word`], where the heap kind guard is on (0 elsewhere: no
    /// table section holds it).
    fn decoded_kind_word(&self, decoded: Option<&Decoded>) -> u32 {
        if !super::shaders::heap_kind_guard() {
            return 0;
        }
        let own = |key| texture_info_of(key).and_then(|i| i.desc()).map(|d| d.dim);
        super::descriptors::decoded_kind_word(decoded, &self.resources.borrow(), own)
    }

    fn decoded_image_word(&self, view: &crate::descriptor::View, decoded: Option<&Decoded>) -> u32 {
        super::descriptors::image_word(view, decoded, |key| self.dropped_count(key))
    }

    #[cfg(test)]
    fn image_word(&self, view: &crate::descriptor::View) -> u32 {
        self.decoded_image_word(view, self.decode_view(view).as_ref())
    }

    /// [`Self::write_strides`] with the dwords given: the stride, the image metadata, and the
    /// view kind where the table has its section (the heap kind guard).
    pub(super) fn write_stride_words(pages: &Pages<B>, index: usize, stride: u32, image: u32, kind: u32) {
        // Shaders read no view index past `HEAP_VIEWS`; the image words follow there.
        let views = baremetal_shader::emit::HEAP_VIEWS as usize;
        if index < views {
            pages.write_at(index, &[stride]);
            pages.write_at(views + index, &[image]);
            if pages.len() >= table_bytes(true) {
                pages.write_at(baremetal_shader::emit::VIEW_KINDS as usize + index, &[kind]);
            }
        }
    }

    /// The view-stride table of `heap` (the translator's root SRV `t255`, which a shader that
    /// takes a buffer view from the resource heap itself looks up before it reads the entry).
    /// One dword for every index a shader can compute (`HEAP_VIEWS`): the buffer view's element
    /// size at the title's entries, 0 elsewhere (the shader then reads the null buffer view); then
    /// as many for the image view metadata (minimum LOD clamps and 3D UAV ranges).
    /// Made at first use from the heap as the title's memory has it now and kept current by
    /// [`Self::mirror`] (also for a bound table's record the title zeroed with stores,
    /// [`Self::remirror_tables`]). shortcut: an entry the title copied or zeroed as bytes outside
    /// a bound table keeps its old dword until it is mirrored.
    fn view_strides(&self, heap: &NativeHeap<B>) -> Result<Rc<Pages<B>>, String> {
        if let Some(made) = &*heap.strides.borrow() {
            return Ok(made.clone());
        }
        self.write_null_buffers(heap)?;
        // A stride, then image metadata (then with the heap kind guard the view kind), for every
        // index a shader can compute.
        let pages = Rc::new(Pages::new(&self.backend, table_bytes(super::shaders::heap_kind_guard()))?);
        if super::shaders::heap_kind_guard() {
            self.write_null_textures(heap, &pages)?;
        }
        // Read in place, a chunk of the heap per lock of the view table (#13).
        self.each_view(heap, |index, view| {
            let decoded = self.decode_view(view);
            self.write_strides(&pages, index, Some(view), decoded.as_ref());
        });
        *heap.strides.borrow_mut() = Some(pages.clone());
        Ok(pages)
    }

    /// The page table of the pool-offset contract for `heap` and the pool table as it is now:
    /// rebuilt, into a buffer of its own, when a pool or a mapping changed since it was made.
    /// With views by use (`BAREMETAL_POOL_PAIRS=commands`): once a frame, what commands marked
    /// is forgotten so that each use is seen again, and chunks idle past the limit lose their
    /// views ([`super::live::Live::expire`]).
    fn tick_live(&self) {
        if super::options::memory_uses() {
            self.sweep_use_marks();
        }
        if let Some(live) = self.live.as_ref().filter(|l| l.uses())
            && live.set_frame(crate::frame::current())
        {
            self.marked.borrow_mut().clear();
            live.expire();
        }
    }

    /// With views by use: frees the pairs over chunks that have no view any more and puts the
    /// null view in their heap entries, so that no heap goes on naming the chunks' buffers (as
    /// for a released pool, `released_pools`): not at once but when the draws recorded while
    /// the chunk still had its view have run ([`super::live::Idle`]), since they read the
    /// entries when they run and a slot freed under them would show them another chunk.
    ///
    /// Where a view is over a run of pages, the same for the pairs of runs that are gone.
    fn free_idle_pairs(&self) {
        self.free_idle_pairs_at(crate::frame::current);
    }

    fn free_idle_pairs_at(&self, frame: impl FnOnce() -> u64) {
        let by_use = self.live.as_ref().filter(|l| l.uses());
        if by_use.is_none() && self.regions.is_none() {
            return;
        }
        self.tick_live();
        let (freed, contract_heap) = {
            let mut c = self.contract.borrow_mut();
            let runs = self.regions.as_ref().map(|r| r.borrow());
            // Membership in the run set changes with its generation. A new
            // pair extends keys or reuses a slot, which advances the epoch.
            // Take this stamp before releasing any pair below.
            let stamp = runs.as_ref().map(|r| (r.generation(), c.pairs.epoch, c.pairs.keys.len()));
            let mark = || self.backend.work_mark();
            let done = |m| self.backend.work_done(m);
            let free = if stamp.is_some() && self.idled_runs.get() == stamp {
                drop(runs);
                self.idling.borrow_mut().poll(frame(), mark, done)
            } else {
                let views = by_use.filter(|_| runs.is_none()).map(|live| live.views());
                let shown = |pool: usize, c: u64| {
                    views.as_ref().is_none_or(|v| v.get(&pool).is_none_or(|b| b.get((c / 64) as usize).is_some_and(|w| w >> (c % 64) & 1 != 0)))
                };
                let gone: Vec<addr::PairKey> = c.pairs.keys.iter().flatten().filter(|k| match (&runs, Pairs::region(k)) {
                    (Some(runs), Some((from, size))) => !runs.has(k.pool, from, size),
                    (Some(_), None) => false,
                    (None, _) => {
                        let (first, last) = c.pairs.chunks_of(k);
                        !(first..=last).any(|chunk| shown(k.pool, chunk))
                    }
                }).copied().collect();
                drop(runs);
                self.idled_runs.set(stamp);
                self.idling.borrow_mut().step(&gone, frame(), mark, done)
            };
            if free.is_empty() { return; }
            (c.pairs.release_keys(&free), c.heap.clone())
        };
        if freed.is_empty() {
            return;
        }
        let Ok(null) = self.null_view() else { return };
        let clear_pairs = |heap: &NativeHeap<B>| {
            let have = heap.pairs.get().1;
            for &n in freed.iter().filter(|&&n| (n as usize) < have) {
                let index = addr::pair_index(heap.count as u32, n) as usize;
                for i in [index, index + 1] {
                    self.backend.write_buffer(&heap.heap, i, &null.buf, null.ptr().cast_const(), 0);
                }
            }
        };
        for heap in self.heaps.borrow().iter() {
            clear_pairs(heap);
        }
        if let Some(heap) = &contract_heap {
            clear_pairs(heap);
        }
    }

    pub(super) fn memory_table(&self, heap: &NativeHeap<B>) -> Result<Rc<Pages<B>>, String> {
        self.tick_live();
        if !addr::fits(heap.count) {
            return Err(format!(
                "a resource heap of {} entries has no room for title memory views",
                heap.count
            ));
        }
        if let Some((g, t)) = &*heap.table.borrow()
            && *g == self.table_stamp(self.memory.generation())
            && heap.table_visibility.get() == self.table_visibility()
        {
            return Ok(t.clone());
        }
        #[cfg(target_vendor = "apple")]
        let _table = Timer::counted(Metric::MemoryTable, Metric::MemoryTables);
        // `BAREMETAL_MEMORY_TABLE_FAST=runs`: since the table was right, only mappings for the CPU changed.
        if let Some(table) = self.cpu_only_changes_keep(heap) {
            return Ok(table);
        }
        if let Some((view, before)) = self.follow_runs() {
            return self.memory_table_by_page(heap, &view, before);
        }
        let (generation, maps) = self.mapping_list();
        self.free_idle_pairs();
        let mut c = self.contract.borrow_mut();
        // With chunks: a view only where a chunk holds data. What is live is read once, with the
        // stamp taken before it: a chunk that becomes live meanwhile makes this table stale.
        if let Some(live) = &self.live {
            let pools = mapped_pools(&maps);
            let anew = live.sync(pools.into_iter());
            if !anew.is_empty() {
                self.marked.borrow_mut().retain(|k| !anew.contains(&k.0));
            }
            let stamp = self.table_stamp(generation);
            let bits = live.views();
            live.note_table();
            let is_live = |pool: usize, chunk: u64| {
                bits.get(&pool).is_none_or(|b| b.get((chunk / 64) as usize).is_some_and(|w| w >> (chunk % 64) & 1 != 0))
            };
            // `BAREMETAL_POOL_PAIRS=graphics`: memory the title did not map for the GPU has no
            // page in the table, as on the console no shader reaches it; a chunk of nothing but
            // such memory gets no view, and its pages are the system's to move out.
            let for_gpu: Vec<Mapping>;
            let mut visibility = 0;
            let maps: &[Mapping] = if graphics_pairs() {
                let (revision, cpu) = super::cpu_kind::cpu_only_snapshot(maps.iter().map(|m| m.at));
                visibility = revision;
                for_gpu = maps.iter().zip(cpu).filter_map(|(m, hidden)| (!hidden).then_some(*m)).collect();
                &for_gpu
            } else {
                &maps
            };
            let words = addr::build_live(maps, &mut c.pairs, heap.count as u32, &is_live);
            let table = Rc::new(Pages::new(&self.backend, words.len() * 4)?);
            table.write(&words);
            *heap.table.borrow_mut() = Some((stamp, table.clone()));
            heap.table_visibility.set(visibility);
            return Ok(table);
        }
        if self.memory_table_fast == super::command_verify::PrepMode::On {
            super::fast_trace::memory_table_built(false);
            let mut scratch = self.memory_table_scratch.borrow_mut();
            addr::build_fast_into(&maps, &mut c.pairs, heap.count as u32, &mut scratch);
            if self.memory_table_words_len.borrow().get(&heap.start).copied() == Some(scratch.len())
                && let Some((g, old)) = &mut *heap.table.borrow_mut()
                && old.words_equal(&scratch)
            {
                *g = generation;
                super::fast_trace::memory_table_built(true);
                return Ok(old.clone());
            }
            let need_bytes = scratch.len() * 4;
            let now = self.submissions.get();
            let max_bytes = need_bytes.max(65536).saturating_mul(2);
            let reused = {
                let mut retired = self.retired_tables.borrow_mut();
                retired
                    .iter()
                    .position(|(at, mark, t, _)| {
                        Rc::strong_count(t) == 1
                            && Rc::strong_count(&t.buf) == 1
                            && t.byte_len() >= need_bytes
                            && t.byte_len() <= max_bytes
                            && span_may_go(*at, *mark, now, |m| self.backend.work_done(m))
                    })
                    .map(|idx| retired.swap_remove(idx).2)
            };
            let table = match reused {
                Some(t) => {
                    t.write(&scratch);
                    super::fast_trace::memory_table_built(true);
                    t
                }
                None => {
                    let t = Rc::new(Pages::new(&self.backend, need_bytes)?);
                    t.write(&scratch);
                    t
                }
            };
            let prev = heap.table.borrow_mut().replace((generation, table.clone()));
            self.memory_table_words_len.borrow_mut().insert(heap.start, scratch.len());
            if let Some((_, old)) = prev {
                let mut retired = self.retired_tables.borrow_mut();
                retired.push((now, self.backend.work_mark(), old, None));
                if retired.len() > 6 {
                    retired.remove(0);
                }
            }
            return Ok(table);
        }
        let words = match self.memory_table_fast {
            super::command_verify::PrepMode::Off | super::command_verify::PrepMode::On => {
                addr::build(&maps, &mut c.pairs, heap.count as u32)
            }
            super::command_verify::PrepMode::Verify => {
                let legacy = addr::build(&maps, &mut c.pairs, heap.count as u32);
                let mut scratch = self.memory_table_scratch.borrow_mut();
                addr::build_fast_into(&maps, &mut c.pairs, heap.count as u32, &mut scratch);
                super::fast_trace::memory_table_verified(&legacy, &scratch);
                legacy
            }
        };
        let table = Rc::new(Pages::new(&self.backend, words.len() * 4)?);
        table.write(&words);
        // The table it replaces stays with the submissions that read it ([`Pages`]).
        *heap.table.borrow_mut() = Some((generation, table.clone()));
        Ok(table)
    }

    /// What the mapping list of generation `generation` says of the pools' pages, made once a
    /// generation: which pages the GPU can reach, and the mappings a page table is made of.
    pub(crate) fn page_view(&self, generation: u64, maps: &[Mapping]) -> Rc<PageView> {
        // `BAREMETAL_POOL_PAGES_HIDE`: which pages go without a view (both kinds unless set).
        let (hide_cpu, hide_free) = pages_hidden();
        if let Some((key, view)) = &*self.page_view.borrow()
            && *key == (generation, super::give_back::pager_generation())
            && view.visibility == if hide_cpu { super::cpu_kind::revision() } else { 0 }
        {
            return view.clone();
        }
        // A concurrent registration may have advanced the stamp since the probe.
        // Cache the generation returned under the same lock as these ranges.
        let (views_changed, views) = super::give_back::pager_views();
        let made_for = (generation, views_changed);
        let views = if hide_free { views } else { Vec::new() };
        let mode = page_chunks::Mode::read();
        let mut by_groups = None;
        if maps.len() >= 8192 {
            // The mapping slice may already be older than the live table.
            // Take only edits through this slice. Classify the dirty groups
            // in a single locked snapshot and check its visibility revision.
            let next = {
                let previous = self.page_view.borrow();
                let prior = previous.as_ref().and_then(|&((since, pager), ref view)| {
                    if pager != views_changed { return None; }
                    let mut edits = self.memory.idle_edits(since, generation)?;
                    let visibility = if hide_cpu {
                        let (revision, protection) = super::cpu_kind::changes_since(view.visibility)?;
                        edits.extend(protection);
                        revision
                    } else { 0 };
                    Some((view.as_ref(), edits, visibility))
                });
                let mut cache = self.page_chunks.borrow_mut();
                cache.mode = mode;
                cache.update(maps, &views, prior, |starts| {
                    if hide_cpu { super::cpu_kind::cpu_only_snapshot(starts.iter().copied()) }
                    else { (0, vec![false; starts.len()]) }
                })
            };
            if mode == page_chunks::Mode::Verify {
                by_groups = next;
            } else if let Some(next) = next {
                let view = Rc::new(next);
                *self.page_view.borrow_mut() = Some((made_for, view.clone()));
                return view;
            }
        } else {
            *self.page_chunks.borrow_mut() = page_chunks::Cache::default();
        }
        let (visibility, cpu_only) = if hide_cpu {
            super::cpu_kind::cpu_only_snapshot(maps.iter().map(|m| m.at))
        } else {
            (0, vec![false; maps.len()])
        };
        let (mut pieces, mut for_gpu, mut paged) = (Vec::with_capacity(maps.len()), Vec::with_capacity(maps.len()), FxHashSet::default());
        for (m, &cpu_only) in maps.iter().zip(&cpu_only) {
            // A pager's own view shows every page of its pool, handed out or not: it is no
            // one's way to a page, so it makes none reachable and has no page-table pages.
            if super::give_back::in_a_view(&views, m.at) {
                paged.insert(m.pool);
                continue;
            }
            pieces.push(super::regions::Piece { pool: m.pool, offset: m.offset, len: m.len, cpu_only });
            if !cpu_only {
                for_gpu.push(*m);
            }
        }
        // The patcher can retain this filtered list after the view itself goes away.
        // Avoid keeping the full reservation for a mostly hidden mapping list.
        if for_gpu.len() < for_gpu.capacity() / 2 {
            for_gpu.shrink_to_fit();
        }
        let view = Rc::new(PageView { visibility, reach: super::regions::reachable(&pieces), for_gpu: Rc::new(for_gpu), paged });
        // `verify`. A protection between the two walks says nothing of either.
        if by_groups.is_some_and(|v| v.visibility == visibility && !page_chunks::same(&v, &view)) {
            *self.page_chunks.borrow_mut() = page_chunks::Cache::default();
        }
        *self.page_view.borrow_mut() = Some((made_for, view.clone()));
        view
    }

    /// With views over runs of pages: the runs follow the mapping list and the chunks that hold
    /// data. Runs none of whose pages the GPU can reach any more go (their buffers with them:
    /// what still names one keeps it), and the pages no run holds get runs. Returns what the
    /// page table is made of and the part of its stamp that was read before what is live.
    fn follow_runs(&self) -> Option<(Rc<PageView>, FollowStamp)> {
        let (live, regions) = (self.live.as_ref()?, self.regions.as_ref()?);
        let (generation, maps) = self.mapping_list();
        let pools = mapped_pools(&maps);
        let anew = live.sync(pools.iter().copied());
        if !anew.is_empty() {
            self.marked.borrow_mut().retain(|k| !anew.contains(&k.0));
        }
        // The table must not acknowledge a scan or pager registration newer
        // than the views below. Only the host's runs are sampled after the follow.
        let before = FollowStamp {
            mapping: generation,
            live: live.generation(),
            pager: super::give_back::pager_generation(),
        };
        let bits = live.views();
        let view = self.page_view(generation, &maps);
        let (chunk, frame) = (live.chunk(), crate::frame::current());
        self.refresh_viewed_pages(&maps, frame);
        // `BAREMETAL_POOL_TEXTURE_PAGES=1`: pages only sampled textures lie on get no run, and a
        // run that holds one is cut around it once the title's count of them changed.
        let textures = super::texture_pages::on().then(|| self.texture_pages.borrow().hidden().clone());
        let counted = self.texture_pages_counted.get();
        // Only new runs leave those pages out unless `BAREMETAL_POOL_TEXTURE_PAGES_RECUT=1`: a run
        // cut again goes, but its buffer stays while heap entries, pair descriptors and page tables
        // still name it, and a phone at p2560 so piled up ~2.6 GB of run buffers past Metal's
        // working set (run 1797392410, out of memory) against ~0.5 GB without the switch.
        let recut = textures.is_some()
            && baremetal_core::switch_on!(baremetal_core::switches::POOL_TEXTURE_PAGES_RECUT)
            && counted != self.texture_pages_cut.get()
            && !self.keep_runs;
        let gone = {
            // The policy itself, in plain data (`follow`), as a capture replays it.
            let mut runs = regions.borrow_mut();
            let mut idle = self.runs_idle.borrow_mut();
            let pools = pools
                .iter()
                .map(|&(id, base, len)| super::follow::PoolIn {
                    id,
                    base,
                    len,
                    reach: view.reach.get(&id).map_or(&[][..], Vec::as_slice),
                    alive: if self.runs_by_mapping { None } else { bits.get(&id).map(Vec::as_slice) },
                    paged: view.paged.contains(&id),
                })
                .collect();
            let texture = |pool: usize, page: u64| textures.as_ref().is_some_and(|t| t.has(pool, page));
            let inputs = super::follow::FollowInputs {
                frame,
                counted,
                first_bound: crate::pipeline::first_bound(),
                generation,
                chunk,
                pools,
                texture: &texture,
                changed: &|since| self.memory.idle_changes(since, generation),
                pool_ranges: &|at, n| self.memory.pool_ranges(at, n),
                over: &|start, end| self.memory.mappings_over(start as usize, end as usize),
                wired_over: super::textures::shrink::wired_past_ceiling(),
            };
            let opts = super::follow::FollowOpts {
                stream_only: baremetal_core::switch_on!(baremetal_core::switches::POOL_RUNS_IDLE_STREAM_ONLY),
                stream: baremetal_core::pool_runs::stream_pool().map(|s| s.pool),
                keep_runs: self.keep_runs,
                recut,
                longest_cap: super::follow::longest_cap(),
            };
            super::pool_trace_sink::follow_pools(&mut idle, &mut runs, inputs, &opts)
        };
        if !gone.is_empty() {
            let mut windows = self.windows.borrow_mut();
            for key in &gone {
                // `BAREMETAL_POOL_RELEASE_GONE_RUNS`: the buffer is let go in steps (`gone_runs`).
                if let Some(buf) = windows.remove(key) {
                    super::pool_trace_sink::released(super::pool_trace_sink::key_of(&*buf));
                    self.gone_runs.borrow_mut().hold(key.0, buf);
                }
            }
        }
        if recut {
            self.texture_pages_cut.set(counted);
        }
        self.runs_fresh.set(frame);
        Some((view, before))
    }

    /// The title's count of the pool pages only sampled textures lie on (`texture_pages`): with
    /// `BAREMETAL_POOL_TEXTURE_PAGES=1` the runs leave them out from the next page table on.
    pub(crate) fn set_texture_pages(&self, pages: super::texture_pages::TexturePages) {
        if !self.texture_pages.borrow_mut().set(pages) {
            return;
        }
        self.texture_pages_changed();
    }

    /// A lookup reached, or a command named, bytes `[at, at + size)` of pool `id`: pages counted as
    /// a texture's get their view back (`BAREMETAL_POOL_TEXTURE_PAGES_OWNED`).
    #[inline]
    pub(crate) fn texture_pages_in_use(&self, id: usize, at: u64, size: u64) {
        if super::texture_pages::on() && super::texture_pages::owned() && self.texture_pages.borrow_mut().in_use(id, at, size) {
            self.texture_pages_changed();
        }
    }

    fn texture_pages_changed(&self) {
        self.texture_pages_counted.set(self.texture_pages_counted.get() + 1);
        if super::texture_pages::on() {
            self.runs_fresh.set(u64::MAX);
        }
    }

    /// Bytes of pool pages only sampled textures lie on, and of the runs' pages now.
    pub(crate) fn texture_pages_bytes(&self) -> (u64, u64) {
        let runs = self.regions.as_ref().map_or(0, |r| r.borrow().census().bytes);
        (self.texture_pages.borrow().hidden().bytes, runs)
    }

    /// The part of a page table's stamp that says which runs of pages there are.
    fn runs_stamp(&self) -> u64 {
        self.runs_stamp_at(super::give_back::pager_generation())
    }

    fn runs_stamp_at(&self, pager: u64) -> u64 {
        // Also which views are a pager's own: a table made before one was known shows it. And
        // with `BAREMETAL_POOL_TEXTURE_PAGES=1`, the title's count of the pages only sampled
        // textures lie on: a new count makes the table again, which cuts the runs first.
        let counted = if super::texture_pages::on() { self.texture_pages_counted.get() << 52 } else { 0 };
        // With `BAREMETAL_POOL_RUNS_IDLE=<frames>`, a page asked back or the time to look again.
        let counted = counted.wrapping_add(self.runs_idle.borrow().stamp() << 24);
        self.regions.as_ref().map_or(0, |r| (r.borrow().generation() + (pager << 40)).wrapping_add(counted).wrapping_mul(0xC2B2_AE3D_27D4_EB4F))
    }

    /// With views over runs of pages: the run that holds `[at, at + size)` of pool `id` for a
    /// command, or for a root view (`root`), which reads on from `at` no one knows how far
    /// ([`super::regions::Regions::reach`]). Where none of the pool's runs does, the range's
    /// chunks are live, as what a command is given is with chunks, and the runs first follow
    /// what is mapped and live: when a chunk just became live, else once a frame (the title
    /// maps pages all through a frame, and a view of what it just mapped is the common case).
    /// So the range gets the run its pages are in, and not one cut to the range, which would
    /// leave the pages around it to runs of their own.
    #[allow(clippy::too_many_arguments)]
    fn run_for(&self, regions: &RefCell<super::regions::Regions>, id: usize, base: usize, len: u64, at: u64, size: u64, root: bool) -> (u64, u64) {
        if let Some(run) = regions.borrow().held(id, at, size) {
            self.note_held_run(id, at, size, root);
            return run;
        }
        self.texture_pages_in_use(id, at, size);
        let frame = crate::frame::current();
        let newly = self.live.as_ref().is_some_and(|live| live.mark(id, base, len, at, size));
        if newly || self.runs_fresh.get() != frame {
            self.follow_runs();
        }
        let run = if root { regions.borrow_mut().reach(id, len, at, size, frame) } else { regions.borrow_mut().hold(id, len, at, size, frame) };
        self.runs_idle.borrow_mut().asked(id, at, frame);
        super::pool_trace_sink::ask(id, at, size, root);
        run
    }

    #[inline]
    fn note_held_run(&self, id: usize, at: u64, size: u64, root: bool) {
        self.texture_pages_in_use(id, at, size);
        self.runs_idle.borrow_mut().asked(id, at, crate::frame::current());
        super::pool_trace_sink::ask(id, at, size, root);
    }

    /// [`Self::memory_table`] where a view is over a run of pages: the table of the runs
    /// [`Self::follow_runs`] just brought up to date.
    fn memory_table_by_page(&self, heap: &NativeHeap<B>, view: &Rc<PageView>, before: FollowStamp) -> Result<Rc<Pages<B>>, String> {
        if let Some(live) = &self.live {
            live.note_table();
        }
        self.free_idle_pairs();
        let stamp = Self::table_stamp_with(before.mapping, self.runs_stamp_at(before.pager), before.live);
        // `BAREMETAL_POOL_RUNS_IDLE=<frames>`: a lookup into a page no run holds marks the page.
        let keep_blocks = self.runs_idle.borrow().on();
        // `BAREMETAL_MEMORY_TABLE_FAST=runs`: what the heap's table was built from, unchanged, gives it unbuilt
        // (after the idle pairs went). `use_marks` then keeps the last build's regions: the same words.
        if let Some(table) = self.unchanged_runs_table(heap, &self.table_inputs(heap, view, keep_blocks), stamp) {
            return Ok(table);
        }
        // `-patch`: only the regions whose mappings or runs changed are walked again (`table_patch`); the words stay the
        // patcher's, read from here on.
        let mut patcher = self.table_patch.borrow_mut();
        let mut scratch;
        let (words, history): (&[u32], _) = {
            let mut c = self.contract.borrow_mut();
            let runs = self.regions.as_ref().expect("views by page").borrow();
            let by_page = runs.by_page();
            match super::table_patch::Mode::now() {
                super::table_patch::Mode::Off => {
                    scratch = self.memory_table_scratch.borrow_mut();
                    addr::build_regions_skipping_into(
                        &view.for_gpu, &mut c.pairs, heap.count as u32, keep_blocks,
                        &|pool, at| by_page.find(pool, at), &|pool, at| by_page.next_start(pool, at), &mut scratch,
                    );
                    (scratch.as_slice(), None)
                }
                mode => {
                    let verify = mode == super::table_patch::Mode::Verify;
                    let (words, history) = patcher.build_tracked(&view.for_gpu, &by_page, &mut c.pairs, heap.count as u32, keep_blocks, verify);
                    (words, (!verify).then_some(history))
                }
            }
        };
        if super::options::memory_uses() {
            self.use_marks.borrow_mut().regions = super::use_marks::regions_of_blocks(words);
        }
        // The same words keep the table, others reuse a retired buffer; the inputs are taken after the build, which
        // may have made pairs.
        self.place_runs_table(heap, words, stamp, Some(self.table_inputs(heap, view, keep_blocks)), history)
    }

    /// For the memory trace: the pages of the pools the GPU can reach as the mapping list is
    /// now, and the runs that have a view (`None` without views by page).
    pub(crate) fn pages_census(&self) -> Option<(Rc<PageView>, Option<(super::regions::Census, u64)>)> {
        let live = self.live.as_ref()?;
        let (generation, maps) = self.mapping_list();
        let view = self.page_view(generation, &maps);
        let runs = self.regions.as_ref().map(|regions| {
            let (bits, chunk, runs) = (live.views(), live.chunk(), regions.borrow());
            let beyond = view
                .reach
                .iter()
                .map(|(&pool, reach)| {
                    let alive = bits.get(&pool).filter(|_| !self.runs_by_mapping);
                    runs.beyond(pool, &|page| {
                        let c = page * addr::PAGE / chunk;
                        super::regions::bit(reach, page) && alive.is_none_or(|b| b.get((c / 64) as usize).is_some_and(|w| w >> (c % 64) & 1 != 0))
                    })
                })
                .sum();
            (runs.census(), beyond)
        });
        Some((view, runs))
    }

    /// The memory of the null view (a page, shown with size 0), made at first use. Borrows the
    /// contract only for the call.
    /// What a view shows (a buffer's title address and size, a texture), against the resources
    /// the host knows now (`descriptors::decode`).
    pub(super) fn decode_view(&self, view: &crate::descriptor::View) -> Option<super::descriptors::Decoded> {
        super::descriptors::decode(view, &self.resources.borrow())
    }

    pub(super) fn null_view(&self) -> Result<Rc<Pages<B>>, String> {
        let mut c = self.contract.borrow_mut();
        if c.null.is_none() {
            c.null = Some(Rc::new(Pages::new(&self.backend, 1)?));
        }
        Ok(c.null.clone().expect("made above"))
    }

    /// The buffer of a shader whose 64-bit image atomics take lock words (`emit`, "Atomic
    /// locks"): `VIEW_WRITES_BYTES`, zeroed, made at first use and shared by every such shader.
    /// The translation frees each lock before its shader ends, so the words are all 0 again
    /// between uses; two shaders running at once only wait for each other on a shared word.
    pub(super) fn lock_words(&self) -> Result<Rc<Pages<B>>, String> {
        let mut c = self.contract.borrow_mut();
        if c.locks.is_none() {
            let bytes = baremetal_shader::emit::VIEW_WRITES_BYTES as usize;
            c.locks = Some(Rc::new(Pages::new(&self.backend, bytes)?));
        }
        Ok(c.locks.clone().expect("made above"))
    }

    /// What a shader that marks the pages its lookups reach is given last ([`Binding::memory_uses`]):
    /// the marks buffer, made larger when the page table has more blocks than it holds.
    fn use_mark_args(&self, p: &mut Prep<B>) -> Result<(), String> {
        let blocks = self.use_marks.borrow().regions.len();
        let marks = self.marks_for(blocks)?;
        self.marks_given(&marks);
        let gpu = self.backend.gpu_address(&marks.buf, marks.ptr());
        p.bufs.push(marks.buf.clone());
        p.root = std::mem::take(&mut p.root).address(gpu);
        Ok(())
    }

    /// The marks buffer, made again if a page table of `blocks` blocks has more entries than it.
    fn marks_for(&self, blocks: usize) -> Result<Rc<Pages<B>>, String> {
        let mut m = self.use_marks.borrow_mut();
        let need = super::use_marks::buffer_bytes(blocks);
        if m.buf.as_ref().is_none_or(|b| b.byte_len() < need) {
            m.buf = Some(Rc::new(Pages::new(&self.backend, need)?));
        }
        Ok(m.buf.clone().expect("made above"))
    }

    /// Every [`use_marks::look`](super::use_marks::look) frames: the pages marked since the last sweep, each noted
    /// with its run, and every `LINE_FRAMES` frames the measure line (`super::use_marks`).
    fn sweep_use_marks(&self) {
        use super::use_marks as um;
        let frame = crate::frame::current();
        let mut m = self.use_marks.borrow_mut();
        let now = std::time::Instant::now();
        let (every, stood) = um::look();
        if !um::due(frame, m.last_sweep, every, now, m.swept_at, stood) {
            return;
        }
        (m.last_sweep, m.swept_at) = (frame, Some(now));
        let Some(buf) = m.buf.clone() else { return };
        // SAFETY: the marks buffer's own shared memory, `byte_len` bytes; the GPU's stores of 1
        // race this read harmlessly (a mark missed now is made again at the page's next lookup).
        let words = unsafe { std::slice::from_raw_parts_mut(buf.ptr().cast::<u32>(), buf.byte_len() / 4) };
        let marked = um::take_marked(words);
        // The title's stream pool, by its number (the system layer says which, once it is made).
        let stream = baremetal_core::pool_runs::stream_pool();
        let runs = self.regions.as_ref().map(|r| r.borrow());
        let state = &mut *m;
        // `BAREMETAL_POOL_RUNS_IDLE=<frames>`: the marks keep pages, and bring back idle ones.
        let mut idle = self.runs_idle.borrow_mut();
        let mut traced = super::pool_trace_sink::marks();
        for (entry, wrote) in marked {
            let Some(address) = um::address_of(entry, &state.regions) else { continue };
            let Some((pool, ptr)) = self.memory.resolve(address, 1) else {
                state.seen.note(address, None, false, frame);
                continue;
            };
            let at = (ptr as usize).wrapping_sub(pool.base) as u64;
            let run = runs.as_ref().and_then(|r| r.find(pool.id, at)).map(|(from, len)| ((pool.id, from), len));
            let in_stream = stream.is_some_and(|s| s.pool == pool.id);
            state.seen.note(address, run, in_stream, frame);
            idle.marked(pool.id, at, run.is_some(), frame);
            view_holes::page(pool.id, at, run.is_some(), || self.texture_hides(pool.id, at));
            self.texture_pages_in_use(pool.id, at, 1);
            if wrote { idle.wrote(pool.id, at); }
            if let Some(t) = traced.as_mut() {
                t.push(super::pool_trace::Mark { pool: pool.id as u64, page: (at / super::regions::PAGE) as u32, held: run.is_some(), wrote });
            }
        }
        idle.swept(frame);
        self.say_view_holes();
        super::pool_trace_sink::sweep(frame, traced, || {
            (self.backend.allocated_bytes(), self.spans.borrow().keys().map(|&(_, size)| size as u64).sum())
        });
        if um::due(frame, state.last_line, um::LINE_FRAMES, now, state.lined_at, um::LINE_STOOD) {
            idle.say(frame);
            (state.last_line, state.lined_at) = (frame, Some(now));
            let census = runs.as_ref().map(|r| r.census());
            let all = census.map_or((0, 0), |c| (c.runs as usize, c.bytes));
            let (w8, w64) = (state.seen.since(frame.saturating_sub(7)), state.seen.since(frame.saturating_sub(63)));
            let (sum, count, most) = std::mem::take(&mut state.named);
            let named = (count > 0).then(|| ((sum / count) >> 20, most >> 20));
            // The stream pool's MiB in runs, against which its marked runs count.
            let stream_runs = stream.and_then(|s| Some(runs.as_ref()?.pool_bytes(s.pool)));
            tracing::info!(frame, "{}", um::line(&w8, &w64, all, stream_runs, named));
            state.seen.forget_before(frame.saturating_sub(63));
        }
    }

    /// What a shader with lock words is given last ([`Binding::atomic_locks`]): their address.
    fn lock_word_args(&self, p: &mut Prep<B>) -> Result<(), String> {
        let locks = self.lock_words()?;
        let gpu = self.backend.gpu_address(&locks.buf, locks.ptr());
        p.bufs.push(locks.buf.clone());
        p.root = std::mem::take(&mut p.root).address(gpu);
        Ok(())
    }

    /// Writes the view pairs the table names into `heap`'s reserved entries (those it lacks).
    pub(super) fn write_pairs(&self, heap: &NativeHeap<B>) -> Result<(), String> {
        let null = self.null_view()?;
        let c = self.contract.borrow();
        let (epoch, have) = heap.pairs.get();
        let want = c.pairs.keys.len() + 1;
        // The pairs it lacks, and of those it has the ones whose slots changed hands since it
        // wrote them: all of them where that is not known any more.
        let again: Vec<usize> = match c.pairs.changed_since(epoch) {
            _ if epoch == c.pairs.epoch => Vec::new(),
            Some(slots) if have != 0 => {
                let mut slots: Vec<usize> = slots.map(|slot| slot + 1).filter(|&n| n < have).collect();
                slots.sort_unstable();
                slots.dedup();
                slots
            }
            _ => (0..have).collect(),
        };
        for n in again.into_iter().chain(have..want) {
            let index = addr::pair_index(heap.count as u32, n as u32) as usize;
            // Pair 0, and a pair whose pool was released: the null view.
            let (buffer, ptr, size) = match n.checked_sub(1).and_then(|k| c.pairs.keys[k]) {
                None => (null.buf.clone(), null.ptr().cast_const(), 0),
                Some(key) => {
                    let (from, size) = c.pairs.span(&key);
                    // A run that is gone, whose pair waits for the work that may still name it
                    // ([`Self::free_idle_pairs`]): a buffer for this entry alone, as the run's
                    // own went with it.
                    let gone = match (&self.regions, Pairs::region(&key)) {
                        (Some(runs), Some((from, size))) => !runs.borrow().has(key.pool, from, size),
                        _ => false,
                    };
                    // In an entry this heap never wrote no draw of its own reads the run: the
                    // null view, and no buffer over pages that may be free by now.
                    let buffer = if gone && n >= have {
                        null.buf.clone()
                    } else if gone {
                        self.new_window(key.pool, from as usize, (key.base + from as usize) as *mut u8, size as usize, super::pool_trace::BufferKind::Pair)?
                    } else {
                        self.pair_buffer(key.pool, key.base, key.len as usize, from as usize, size as usize)?
                    };
                    if gone && n >= have {
                        (buffer, null.ptr().cast_const(), 0)
                    } else {
                        (buffer, (key.base + from as usize) as *const u8, size)
                    }
                }
            };
            // Both of the pair name the same bytes (the converter's descriptors are the same).
            for i in [index, index + 1] {
                self.backend.write_buffer(&heap.heap, i, &buffer, ptr, size);
            }
        }
        heap.pairs.set((c.pairs.epoch, want));
        Ok(())
    }

    /// The pair view and the offset in it of root view address `a` (see [`addr::root_view`]).
    fn root_view(&self, heap: &NativeHeap<B>, a: u64) -> (u32, u32) {
        #[cfg(test)]
        ROOT_VIEWS.with(|n| n.set(n.get() + 1));
        let mapping = self.memory.mapping_at(a);
        let mut c = self.contract.borrow_mut();
        // A view over a run of pages: the run that holds the address and what follows it in
        // its mapping, as far as a root view reaches with chunks.
        if let Some(regions) = &self.regions {
            let Some(m) = &mapping else { return (addr::pair_index(heap.count as u32, 0), 0) };
            let pool_at = m.offset + (a - m.at);
            let need = (m.offset + m.len - pool_at).clamp(1, super::regions::REACH);
            let run = self.run_for(regions, m.pool, m.base, m.pool_len, pool_at, need, true);
            // Past where the title's pages stop following the pool's, the run is cut with
            // `BAREMETAL_GPU_WRITE_GUARD`, said without (`write_guard::root_run`).
            let next = |t: u64| self.memory.mapping_at(t).map(|n| (n.pool, n.offset + (t - n.at), n.len - (t - n.at)));
            let run = match super::write_guard::root_run(m.pool, run, (pool_at, m.offset + m.len, m.at + m.len), &next) {
                Some(end) => {
                    let (frame, capped) = (crate::frame::current(), super::write_guard::on());
                    super::write_guard::said_root(m.base, m.pool, run, end, a, capped, frame);
                    if capped { regions.borrow_mut().exact(m.pool, m.pool_len, pool_at / addr::PAGE * addr::PAGE, end, frame) } else { run }
                }
                None => run,
            };
            return addr::region_root_view(m, &mut c.pairs, heap.count as u32, pool_at, run);
        }
        let view = addr::mapped_root_view(mapping.as_ref(), &mut c.pairs, heap.count as u32, a);
        // What the view's pair shows is given to a command: live, so that the table shows it too
        // and the scan does not take the pages the GPU brings in for the title's.
        if self.live.is_some()
            && let Some(m) = &mapping
            && let Some(Some(key)) = (view.0 as usize).checked_sub(heap.count).and_then(|n| (n / 2).checked_sub(1)).and_then(|n| c.pairs.keys.get(n))
        {
            self.mark_live(m.pool, m.base, m.pool_len as usize, c.pairs.start(key) as usize, c.pairs.chunk() as usize);
        }
        view
    }

    /// `[from, from + size)` of pool `id` is given to a command: its chunks are live
    /// ([`super::live`]). Nothing without windows.
    fn mark_live(&self, id: usize, base: usize, len: usize, from: usize, size: usize) {
        let Some(live) = &self.live else { return };
        self.tick_live();
        let chunk = live.chunk() as usize;
        if from >= len {
            return;
        }
        let (first, last) = ((from / chunk) as u64, ((from + size.max(1)).min(len) - 1) as u64 / chunk as u64);
        let mut marked = self.marked.borrow_mut();
        if (first..=last).all(|c| marked.contains(&(id, c))) {
            return;
        }
        live.mark(id, base, len as u64, from as u64, size as u64);
        marked.extend((first..=last).map(|c| (id, c)));
    }

    /// The title's own range `[addr, addr + len)` is given to a command through a wrap of the
    /// title's pages (an alias, a span): the chunks of the pools behind it are live.
    fn mark_title_live(&self, addr: u64, len: u64) {
        let Some(live) = &self.live else { return };
        for (pool, offset, n) in self.memory.pool_ranges(addr, len) {
            live.mark_known(pool, offset, n);
        }
    }

    /// A buffer over `len` bytes of a pool's memory at `ptr`, watched: the system layer gives
    /// pool pages back to the system (a hole in the pool's file), and not under a buffer the
    /// GPU may still keep in memory ([`super::give_back`]).
    /// [`Self::wrap_pool`] as a buffer the host holds (a run's, a window's, a pool's), at byte `at`
    /// of pool `pool`: one a pool trace counts (`pool_trace_sink`).
    fn new_window(&self, pool: usize, at: usize, ptr: *mut u8, len: usize, kind: super::pool_trace::BufferKind) -> Result<Rc<B::Buffer>, String> {
        let buf = Rc::new(self.wrap_pool(ptr, len)?);
        super::pool_trace_sink::made(super::pool_trace_sink::key_of(&*buf), kind, len as u64, (pool, at as u64));
        Ok(buf)
    }

    fn wrap_pool(&self, ptr: *mut u8, len: usize) -> Result<B::Buffer, String> {
        let gone = super::give_back::watch(vec![(ptr as usize, len)]);
        self.backend.wrap_watched(baremetal_backend::backend::Wrap::Memory(ptr, len), gone).map(|(buffer, _)| buffer)
    }

    /// The buffer of a view pair over `[from, from + size)` of pool `id`: with chunks, a buffer
    /// of exactly that range (a pair's own, beside the windows; it marks nothing live, as a pair
    /// is made for a chunk that is); without, the pool's buffer.
    fn pair_buffer(&self, id: usize, base: usize, len: usize, from: usize, size: usize) -> Result<Rc<B::Buffer>, String> {
        // A run's pair has the run's own buffer, whatever its length: asking as a command does
        // would make a run for it.
        if self.regions.is_none() && (self.live.is_none() || (from == 0 && size >= len)) {
            return self.pool_buffer(id, base, len, base + from, size);
        }
        Ok(match self.windows.borrow_mut().entry((id, from, size)) {
            std::collections::hash_map::Entry::Occupied(e) => e.get().clone(),
            std::collections::hash_map::Entry::Vacant(e) => e
                .insert(self.new_window(id, from, (base + from) as *mut u8, size, super::pool_trace::BufferKind::Run)?)
                .clone(),
        })
    }

    fn table_visibility(&self) -> u64 {
        let filtered = if self.regions.is_some() { pages_hidden().0 } else { self.live.is_some() && graphics_pairs() };
        if filtered { super::cpu_kind::revision() } else { 0 }
    }

    /// What a page table is stamped with: the pool table's generation, and with chunks the
    /// generation of what is live, so that a chunk that became live makes the table stale.
    fn table_stamp(&self, generation: u64) -> u64 {
        Self::table_stamp_with(generation, self.runs_stamp(), self.live.as_ref().map_or(0, |l| l.generation()))
    }

    fn table_stamp_with(generation: u64, runs: u64, live: u64) -> u64 {
        runs ^ generation ^ live.wrapping_mul(0x9E37_79B9_7F4A_7C15)
    }

    /// The chunks of the pools that hold data, for the memory trace ([`super::live::Census`]).
    pub(crate) fn live_census(&self) -> Option<(super::live::Census, u64, bool)> {
        self.live.as_ref().map(|l| (l.census(), l.chunk(), l.all()))
    }

    /// The pool table in title-address order, and its generation: made again only
    /// when the pool table changed.
    pub(crate) fn mapping_list(&self) -> (u64, Rc<Vec<Mapping>>) {
        if let Some((g, maps)) = &*self.maps.borrow()
            && *g == self.memory.generation()
        {
            return (*g, maps.clone());
        }
        // Only edit an exclusively held snapshot. A concurrent scan may still
        // need its original addresses and pool offsets.
        if let Some((generation, maps)) = self.maps.borrow_mut().as_mut()
            && let Some(old) = Rc::get_mut(maps)
            && let Some(next) = self.memory.refresh_gpu_mappings(*generation, old)
        {
            *generation = next;
            return (next, maps.clone());
        }
        let (generation, mappings) = self.memory.gpu_mappings();
        let maps = Rc::new(mappings);
        *self.maps.borrow_mut() = Some((generation, maps.clone()));
        (generation, maps)
    }

    /// What a shader that finds title memory through the page table is given besides its user data:
    /// the table (the last root parameter) and, in the heap it reads, the view pairs.
    fn memory_args(
        &self,
        heap: Option<&Rc<NativeHeap<B>>>,
        p: &mut Prep<B>,
    ) -> Result<(), String> {
        let heap = match heap {
            Some(h) => h.clone(),
            None => self.host_heap()?,
        };
        let table = self.memory_table(&heap)?;
        self.write_pairs(&heap)?;
        self.table_given(&heap, &table);
        let gpu = self.backend.gpu_address(&table.buf, table.ptr());
        p.bufs.push(table.buf.clone());
        p.root = std::mem::take(&mut p.root).address(gpu);
        p.heap = Some(heap);
        Ok(())
    }

    /// What a shader that reads views' title addresses or texture sizes from descriptors is given
    /// after the page table: the view addresses of the heap it reads.
    fn view_address_args(&self, heap: Option<&Rc<NativeHeap<B>>>, p: &mut Prep<B>) -> Result<(), String> {
        let heap = match (&p.heap, heap) {
            (Some(h), _) | (None, Some(h)) => h.clone(),
            (None, None) => self.host_heap()?,
        };
        let table = self.view_addresses(&heap)?;
        let gpu = self.backend.gpu_address(&table.buf, table.ptr());
        p.bufs.push(table.buf.clone());
        p.root = std::mem::take(&mut p.root).address(gpu);
        p.heap = Some(heap);
        Ok(())
    }

    /// The eight dwords of a heap entry in the view addresses (32 bytes, as a heap record): a
    /// view's title address in dword 0, then a texture view's size and array fields
    /// ([`crate::descriptor::texture_words`], with its texture bit in dword 1 bit 0) or a buffer
    /// view's address high (dword 1 bits 0-15), stride (bits 16-29), record count (dword 2) and a
    /// nominal format and type word (dword 3) ([`super::descriptors::buffer_words`]); zeros for a
    /// null view (address 0) and anything else.
    fn address_words(&self, view: Option<&crate::descriptor::View>) -> [u32; 8] {
        use crate::descriptor::View;
        let Some(view) = view else { return [0; 8] };
        let resources = self.resources.borrow();
        // Native keys can be opaque (including placed hashes), and records can outlive
        // registrations. texture_words dereferences object views: only pass real Resources.
        let texture = match view {
            View::Shader(r, _) | View::Unordered(r, _, _) => {
                !matches!(resources.get(r), Some(Res::Buffer(..)))
                    && crate::resource::is_resource(*r as crate::object::This)
            }
            _ => true, // Placed views carry their own description, not an object pointer.
        };
        if texture && let Some(words) = crate::descriptor::texture_words(view) {
            return words;
        }
        // A buffer's dword 3 keeps its type field (bits 28-31) below 8, an image's 8 and up: the
        // translator tells the two apart there. A null view reads all 0 (#545).
        match super::descriptors::buffer_words(view, |r| super::descriptors::registered_buffer(&resources, r)) {
            Some(w) if w[0] != 0 || w[1] & 0xFFFF != 0 => [w[0], w[1], w[2], w[3], 0, 0, 0, 0],
            _ => [0; 8],
        }
    }

    /// The view addresses of `heap` (the translator's root SRV `t1` of the memory space,
    /// `baremetal_shader::emit`, "View addresses"): per title entry, the eight dwords of the console
    /// descriptor as far as the host knows them ([`Self::address_words`]), so a shader that walks
    /// a BVH from its SRV's address, or sizes a texture from its descriptor, reads them. 32 bytes
    /// an entry. Made at first use from the heap as the title's memory has it now and kept
    /// current by [`Self::mirror`]. shortcut: an entry the title copied as bytes outside a bound
    /// table keeps its old words until it is mirrored.
    fn view_addresses(&self, heap: &NativeHeap<B>) -> Result<Rc<Pages<B>>, String> {
        if let Some(made) = &*heap.addresses.borrow() {
            return Ok(made.clone());
        }
        let pages = Rc::new(Pages::new(&self.backend, heap.count.max(1) * 32)?);
        // Read in place, a chunk of the heap per lock of the view table (#13).
        self.each_view(heap, |index, view| pages.write_at(8 * index, &self.address_words(Some(view))));
        *heap.addresses.borrow_mut() = Some(pages.clone());
        Ok(pages)
    }

    /// A resource heap of the host's own, for work that needs the view pairs and has no heap.
    fn host_heap(&self) -> Result<Rc<NativeHeap<B>>, String> {
        if let Some(h) = &self.contract.borrow().heap {
            return Ok(h.clone());
        }
        let heap = Rc::new(NativeHeap {
            heap: self.backend.create_heap(HeapKind::Resource, Self::resource_entries(0))?,
            kind: HeapKind::Resource,
            start: 0,
            count: 0,
            pairs: Default::default(),
            guest: Default::default(),
            table: Default::default(),
            table_visibility: Cell::new(0),
            strides: Default::default(),
            addresses: Default::default(),
            mirrored: RefCell::new(super::entries::Entries::new(0, self.dense_entries)),
            pending_mirror: RefCell::new(super::entries::Entries::new(0, self.dense_entries)),
            title_views: RefCell::new(super::list::TitleViews::new(0, self.dense_entries)),
            images: RefCell::new(super::list::Shown::new(0, self.dense_entries)),
            own_buffers: RefCell::new(super::list::OwnShown::new(0, self.dense_entries)),
            spanned: RefCell::new(super::entries::Entries::new(0, self.dense_entries)),
            unmapped: Default::default(),
            waiting: Default::default(),
            emptied: Default::default(),
            twin_uavs: RefCell::new(super::entries::Entries::sparse_spans(0, self.dense_entries)),
            twin_srvs: RefCell::new(super::entries::Entries::sparse_spans(0, self.dense_entries)),
            depth_srvs: RefCell::new(super::entries::Entries::sparse_spans(0, self.dense_entries)),
            used: Default::default(),
            typed_pending: Default::default(),
            records: Cell::new(super::list::Records::Title(None)),
            unread: Default::default(),
        });
        self.contract.borrow_mut().heap = Some(heap.clone());
        Ok(heap)
    }

    fn root_args(&self, root: &[Option<Root<B>>], p: &mut Prep<B>) -> Result<(), PrepError> {
        for (i, r) in root.iter().enumerate() {
            let args = std::mem::take(&mut p.root);
            p.root = match r
                .as_ref()
                .ok_or_else(|| PrepError::never_set(i))?
            {
                Root::Constants(w) => args.constants(w),
                Root::View(a) => {
                    let (buf, ptr) = self.resolve(*a, 1)?;
                    let gpu = self.backend.gpu_address(&buf, ptr);
                    p.bufs.push(buf);
                    args.address(gpu)
                }
                Root::Table(h, at) => args.address(self.backend.heap_address(&h.heap, *at)),
            };
        }
        Ok(())
    }

    /// `BAREMETAL_TRACE_TARGETS=1`: the root parameters of the first draws that have vertex buffers,
    /// and the title memory they name (descriptor words, then the first 64 bytes at the address a
    /// constant buffer descriptor holds).
    fn trace_draw(&self, root: &[Option<Root<B>>], binding: Option<&Binding>, dispatch: bool) {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
        if !env_set!("BAREMETAL_TRACE_TARGETS") || N[usize::from(dispatch)].fetch_add(1, Ordering::Relaxed) >= 6 {
            return;
        }
        self.trace_args(root, binding);
    }

    /// `BAREMETAL_TRACE_ROOT_SPAN[=<bytes>]`: each root SRV or UAV a translated shader binds whose
    /// title range stays linear in its pool for less than `<bytes>` (default 1 MiB) from its address:
    /// what the shader reaches past that is not what the title has there when it reads the root
    /// view through a pair view (`through = "pair"`), linear in the pool. Once per pipeline, root
    /// parameter and mapping; at most 2000 lines of each kind.
    /// Programs reading title memory (`through = "table"`) look each access up in the page table.
    fn trace_root_span(&self, root: &[Option<Root<B>>], binding: Option<&Binding>, groups: &[usize; 3]) {
        use baremetal_shader::emit::{ROOT_SRV_VIEW, ROOT_UAV_VIEW};
        static LIMIT: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        let Some(limit) = *LIMIT.get_or_init(|| {
            let v = std::env::var("BAREMETAL_TRACE_ROOT_SPAN").ok()?;
            Some(v.parse().ok().filter(|&n| n > 1).unwrap_or(1 << 20))
        }) else {
            return;
        };
        type Seen = [std::collections::HashSet<(Rc<str>, u8, u64)>; 2];
        thread_local! {
            static SORTED: RefCell<(u64, Vec<usize>)> = RefCell::default();
            static SEEN: RefCell<Seen> = RefCell::default();
        }
        let (generation, maps) = self.mapping_list();
        for b in binding.into_iter().chain(binding.and_then(|b| b.ps.as_deref())) {
            for u in &b.user_data {
                let (through, k) = match u.dword {
                    ROOT_SRV_VIEW | ROOT_UAV_VIEW => ("pair", 0),
                    0 if b.memory && u.root == baremetal_shader::RootType::Descriptor => ("table", 1),
                    _ => continue,
                };
                let Some(Some(Root::View(a))) = root.get(usize::from(u.slot)) else { continue };
                let run = SORTED.with_borrow_mut(|(g, sorted)| {
                    if *g != generation || sorted.len() != maps.len() {
                        *sorted = (0..maps.len()).collect();
                        sorted.sort_by_key(|&i| maps[i].at);
                        *g = generation;
                    }
                    addr::linear_run(&maps, sorted, *a, limit)
                });
                let Some((run, m, next)) = run.filter(|r| r.0 < limit) else { continue };
                if !SEEN.with_borrow_mut(|s| s[k].len() < 2000 && s[k].insert((b.name.clone(), u.slot, m.at))) {
                    continue;
                }
                // Whose bytes the pool offsets past the run are: what a pair view reaches there.
                let pool_end = m.offset + (a + run - m.at);
                let linear = maps.iter().find(|n| n.pool == m.pool && pool_end >= n.offset && pool_end - n.offset < n.len);
                tracing::info!(
                    pipeline = &*b.name,
                    slot = u.slot,
                    uav = u.dword == ROOT_UAV_VIEW,
                    through,
                    ?groups,
                    address = format!("{a:#x}"),
                    run = format!("{run:#x}"),
                    mapping = format!("{:#x}+{:#x} pool {} at {:#x}", m.at, m.len, m.pool, m.offset),
                    title_next = ?next.map(|n| format!("pool {} at {:#x}", n.pool, n.offset)),
                    pool_next_is = ?linear.map(|n| format!("{:#x}", n.at + (pool_end - n.offset))),
                    "a root view's range leaves its pool's linear run"
                );
            }
        }
    }

    /// The root parameters and binding [`Self::trace_draw`] logs, for any one draw.
    pub(super) fn trace_args(&self, root: &[Option<Root<B>>], binding: Option<&Binding>) {
        let read = |at: u64, n: usize| {
            let mut b = vec![0u8; n];
            let ok = super::safe_read(at as *const u8, &mut b);
            let words: Vec<String> = b.chunks(4).map(|w| format!("{:08x}", u32::from_le_bytes(w.try_into().unwrap()))).collect();
            format!("{}{}", if ok { "" } else { "UNREADABLE " }, words.join(" "))
        };
        for (i, r) in root.iter().enumerate() {
            match r {
                Some(Root::Constants(w)) => tracing::info!(slot = i, ?w, "draw root constants"),
                Some(Root::View(a)) => tracing::info!(slot = i, addr = format!("{a:#x}"), mem = read(*a, 64), "draw root view"),
                Some(Root::Table(h, at)) => {
                    let base = h.start + *at as u64 * Self::step(h.kind);
                    let d = read(base, 32 * 4);
                    tracing::info!(slot = i, heap_start = format!("{:#x}", h.start), index = at, kind = ?h.kind, descriptors = d, "draw root table");
                    // Copied out under one lock of the view table (#13).
                    for (k, view) in (0u64..).zip(self.entries_copied(h, *at, 4)) {
                        match view {
                            Some(crate::descriptor::View::Constant(a, n)) => tracing::info!(entry = k, addr = format!("{a:#x}"), size = n, mem = read(a, 64), "table constant buffer"),
                            Some(crate::descriptor::View::Shader(r, d)) => {
                                #[cfg(target_vendor = "apple")]
                                let info = crate::resource::texture_info(r as crate::object::This);
                                #[cfg(not(target_vendor = "apple"))]
                                let info: Option<super::textures::TextureInfo> = None;
                                let (nz, total) = info.as_ref().map_or((0, 0), |i| {
                                    let m = super::textures::read_memory(i.memory, i.size.min(1 << 22));
                                    (m.iter().filter(|&&b| b != 0).count(), m.len())
                                });
                                tracing::info!(entry = k, resource = format!("{r:#x}"), desc = ?d, texture = ?info.as_ref().map(|i| (i.format, i.width, i.height, i.memory as usize, i.size)), nonzero_bytes = nz, of = total, "table texture");
                            }
                            Some(crate::descriptor::View::Unordered(r, counter, d)) => {
                                let info = texture_info_of(r);
                                let buffer = self.resources.borrow().get(&r).map(|b| match b {
                                    Res::Buffer(a, n) => (*a, *n),
                                    _ => (0, 0),
                                });
                                tracing::info!(entry = k, resource = format!("{r:#x}"), counter, desc = ?d, texture = ?info.as_ref().map(|i| (i.format, i.width, i.height, i.memory as usize, i.size)), buffer = ?buffer, "table unordered view");
                            }
                            Some(crate::descriptor::View::Placed(_, res, d)) => {
                                let at = u64::from(d[10]) | u64::from(d[11]) << 32;
                                let mem = if res[0] == 1 { read(at, 128) } else { String::new() };
                                tracing::info!(entry = k, ?res, ?d, mem, "table placed view")
                            }
                            Some(v) => tracing::info!(entry = k, ?v, "table view"),
                            None => {}
                        }
                    }
                }
                None => {}
            }
        }
        if let Some(b) = binding {
            tracing::info!(dwords = b.dwords, user_data = ?b.user_data, views = ?b.views, ps = ?b.ps.as_ref().map(|p| p.user_data.clone()), "draw binding");
        }
    }

    /// The textures the first 32 entries from each of `root`'s tables name as unordered-access
    /// views (for traces of work whose program is not known: a table may be shorter).
    #[cfg(any(target_vendor = "apple", test))]
    pub(super) fn table_uav_textures(&self, root: &[Option<Root<B>>]) -> Vec<usize> {
        let tables = root.iter().flatten().filter_map(|r| match r {
            Root::Table(h, at) if h.kind == HeapKind::Resource => Some((h, *at)),
            _ => None,
        });
        let mut out: Vec<usize> = tables
            // Each table copied out under one lock of the view table (#13).
            .flat_map(|(h, at)| self.entries_copied(h, at, 32))
            .filter_map(|view| match view {
                Some(crate::descriptor::View::Unordered(r, _, _)) if texture_info_of(r).is_some() => Some(r),
                _ => None,
            })
            .collect();
        out.dedup();
        out
    }

    /// What `root` names, for `BAREMETAL_TRACE_FLOW`: its root views (`r<slot> <address>`) and, for
    /// each resource table, the entries the shader takes (`entries`: `(slot, count)` from its
    /// translation; 8 where that is not known): `<kind><slot>.<entry>` with kind `u` (unordered
    /// access), `s` (shader resource) or `c` (constants), then a buffer's title address and size
    /// or a texture's object, format and size.
    #[cfg(target_vendor = "apple")]
    pub(super) fn root_views(&self, root: &[Option<Root<B>>], entries: Option<&[(u8, usize)]>) -> Vec<String> {
        let resources = self.resources.borrow();
        let mut out = Vec::new();
        for (slot, r) in root.iter().enumerate() {
            match r {
                Some(Root::View(a)) => out.push(format!("r{slot} {a:#x}")),
                Some(Root::Constants(c)) => out.push(format!("k{slot} {:08x?}", &c[..c.len().min(16)])),
                Some(Root::Table(h, at)) if h.kind == HeapKind::Resource => {
                    let count = match entries {
                        Some(e) => e.iter().filter(|e| usize::from(e.0) == slot).map(|e| e.1).max().unwrap_or(0),
                        None => 8,
                    };
                    // Not past the heap's end; copied out under one lock of the view table (#13).
                    let (step, count) = (Self::step(HeapKind::Resource), count.min(h.count.saturating_sub(*at)));
                    for (k, view) in (0..count).zip(self.entries_copied(h, *at, count)) {
                        let Some(view) = view else { continue };
                        let kind = match &view {
                            crate::descriptor::View::Constant(..) => 'c',
                            crate::descriptor::View::Unordered(..) | crate::descriptor::View::Placed(true, ..) => 'u',
                            _ => 's',
                        };
                        match decode(&view, &resources) {
                            Some(Decoded::Buffer { addr, size, .. }) => out.push(format!("{kind}{slot}.{k} {addr:#x}+{size:#x}")),
                            Some(Decoded::Image { resource, mips, .. }) => {
                                let mip = mips.map_or(0, |m| m.0);
                                match &view {
                                    // A texture the title placed itself: its key is no object.
                                    crate::descriptor::View::Placed(_, res, d) => {
                                        let base = u64::from(d[10]) | u64::from(d[11]) << 32;
                                        let key = super::textures::placed_key(base, res);
                                        out.push(format!("{kind}{slot}.{k} placed tex {key:#x} at {base:#x} fmt {} {}x{} mip {mip}", d[0], res[4], res[6]));
                                    }
                                    _ => {
                                        let i = crate::resource::is_resource(resource as crate::object::This)
                                            .then(|| texture_info_of(resource))
                                            .flatten();
                                        let (f, w, h2, a) = i.map_or((0, 0, 0, 0), |i| (i.format, i.width, i.height, i.memory as usize));
                                        out.push(format!("{kind}{slot}.{k} tex {resource:#x} at {a:#x} fmt {f} {w}x{h2} mip {mip}"));
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// Pass trace: the textures `root`'s tables name: shader-resource ones, unordered-access ones, and
    /// how many of the entries hold no view at all. `limits`: entries per table slot (else 24).
    /// `binding`: the shader's, for which entries a submission mirrors ([`Self::table_span`]).
    #[cfg(target_vendor = "apple")]
    /// The views of each resource table at `root`: as many entries as `limits` gives its slot (24 when
    /// `limits` is empty). Past entry `reads_past`, only views the shader can write are listed.
    pub(super) fn pass_views(&self, root: &[Option<Root<B>>], limits: &[(u8, usize)], binding: Option<&Binding>, reads_past: usize) -> (Vec<String>, Vec<String>, usize, Vec<usize>) {
        use crate::descriptor::View;
        let (mut reads, mut writes, mut none, mut keys) = (Vec::new(), Vec::new(), 0usize, Vec::new());
        let d = |r: usize, i: Option<super::textures::TextureInfo>| match i {
            Some(i) => format!("{r:#x}:f{}:{}x{}@{:#x}", i.format, i.width, i.height, i.memory as usize),
            None => format!("{r:#x}:buf"),
        };
        // A shader-resource view's minimum LOD clamp (in the resource's mips), and its component
        // mapping when not the default.
        let clamp = |v: &[u32; 10]| {
            let map = if v[2] == 0x1688 { String::new() } else { format!(":map{:#x}", v[2]) };
            match super::descriptors::min_lod(v, 0) {
                0.0 => map,
                c => format!(":clamp{c}{map}"),
            }
        };
        for (slot, r) in root.iter().enumerate() {
            let Some(Root::Table(h, at)) = r else { continue };
            if h.kind != HeapKind::Resource {
                continue;
            }
            let n = listed_entries(limits, slot);
            // Not past the heap's end; entries the shader names beyond it are counted.
            let past = n.saturating_sub(h.count.saturating_sub(*at));
            if past > 0 {
                reads.push(format!("{slot}.past-heap={past}@{at}/{}", h.count));
            }
            let (step, count) = (Self::step(HeapKind::Resource), n.min(h.count.saturating_sub(*at)) as u64);
            // Copied out under one lock of the view table (#13).
            for (k, view) in (0..count).zip(self.entries_copied(h, *at, count as usize)) {
                let handle = h.start + (*at as u64 + k) * step;
                let (r0, w0, k0) = (reads.len(), writes.len(), keys.len());
                match view {
                    Some(View::Shader(r, desc)) => match texture_info_of(r) {
                        Some(i) => { keys.push(r); reads.push(format!("{slot}.{k}={}{}", d(r, Some(i)), desc.as_ref().map(clamp).unwrap_or_default())); }
                        // Named too, so a table entry the host cannot draw from shows in the trace.
                        None => {
                            let buffer = matches!(self.resources.borrow().get(&r), Some(Res::Buffer(..)));
                            reads.push(format!("{slot}.{k}={}", untextured_srv(r, buffer, desc)));
                        }
                    },
                    Some(View::Unordered(r, _, _)) => {
                        if texture_info_of(r).is_some() { keys.push(r); }
                        writes.push(format!("{slot}.{k}={}", d(r, texture_info_of(r))));
                    }
                    Some(View::Placed(u, res, v)) if res[0] > 1 => {
                        let address = u64::from(v[10]) | u64::from(v[11]) << 32;
                        let info = placed_info_of(address, &res);
                        // Named for `PASSTEX` (per-mip contents of formats it does not decode).
                        if info.is_some() && !u {
                            keys.push(super::textures::placed_key(address, &res));
                        }
                        let s = format!("{slot}.{k}=placed:{}{}", d(address as usize, info), if u { String::new() } else { clamp(v[..10].try_into().unwrap()) });
                        if u { writes.push(s) } else { reads.push(s) }
                    }
                    // A constant buffer view: its address, size and first dwords now (up to 512 bytes).
                    Some(View::Constant(a, size)) => {
                        let mut w = vec![0u8; (size as usize).clamp(4, 512) & !3];
                        let ok = a != 0 && super::safe_read(a as *const u8, &mut w);
                        let words: Vec<String> = w.chunks(4).map(|c| format!("{:08x}", u32::from_le_bytes(c.try_into().unwrap()))).collect();
                        reads.push(format!("{slot}.{k}=cbv:{a:#x}+{size}:{}", if ok { words.join(",") } else { "unreadable".into() }));
                    }
                    Some(v @ View::Placed(u, res, _)) => {
                        // Dimension 1 is a buffer, which the host reads as memory: its range and first dwords (up to 512 bytes).
                        let s = match res[0] {
                            1 => match super::descriptors::decode(&v, &self.resources.borrow()) {
                                Some(super::descriptors::Decoded::Buffer { addr, size }) => {
                                    let mut w = vec![0u8; (size as usize).clamp(4, 512) & !3];
                                    let ok = addr != 0 && super::safe_read(addr as *const u8, &mut w);
                                    let words: Vec<String> = w.chunks(4).map(|c| format!("{:08x}", u32::from_le_bytes(c.try_into().unwrap()))).collect();
                                    format!("{slot}.{k}=placed:buf:{addr:#x}+{size}:desc{:?}:{}", if let View::Placed(_, _, d) = &v { &d[..10] } else { &[][..] }, if ok { words.join(",") } else { "unreadable".into() })
                                }
                                _ => format!("{slot}.{k}=placed:buf"),
                            },
                            n => format!("{slot}.{k}=placed-dim{n}"),
                        };
                        if u { writes.push(s) } else { reads.push(s) }
                    }
                    Some(_) => {}
                    None => none += 1,
                }
                if !listed_read(k, reads_past) && reads.len() > r0 {
                    reads.truncate(r0);
                    keys.truncate(k0);
                    continue;
                }
                // Whether the host's mirror of the entry (what the GPU reads) was made from the
                // record title memory holds now (#43: the title copies records with plain stores).
                // A null view reads zeros whatever the mirror holds, so it gets no note; nor does an
                // entry past those a submission mirrors (the shader does not reach it).
                if !mirror_noted(k, slot, binding, Self::TABLE_CHECK) {
                    continue;
                }
                let entry = match reads.get_mut(r0..).and_then(|e| e.first_mut()) {
                    Some(e) => Some(e),
                    None => writes.get_mut(w0..).and_then(|e| e.first_mut()),
                };
                if let Some(e) = entry.filter(|e| !e.contains("=null"))
                    && let Some(m) = mirror_note(self.mirrored_record(handle), Some(record_read(handle)).filter(|r| r.1).map(|r| r.0))
                {
                    e.push_str(m)
                }
            }
        }
        (reads, writes, none, keys)
    }

    /// Pass trace: the table entries of a noted draw or dispatch as they are when it is submitted,
    /// against its `PASS` line (made when it was recorded). A `PASSSUB` line lists the entries that
    /// read differently now: the title rewrote them between recording and submitting.
    #[cfg(target_vendor = "apple")]
    fn pass_at_submit(&self, exec: u64, notes: &[(usize, String)], li: usize, ci: usize, c: &Cmd<B>) {
        // Only work that ran: a dropped draw's note reads its tables to other limits.
        let Some((_, note)) = notes.iter().find(|(at, n)| *at == ci && n.contains("out=\"ran")) else { return };
        let (root, limits, binding) = match c {
            Cmd::Draw { root, binding, .. } => {
                let mut limits: Vec<(u8, usize)> = Vec::new();
                // As the `PASS` note read them (`glue::pass_note`).
                if let Some(b) = binding {
                    limits.extend(b.table_entries.iter().copied());
                    if let Some(ps) = &b.ps {
                        limits.extend(ps.table_entries.iter().copied());
                    }
                    if limits.is_empty() {
                        limits.push((255, 0));
                    }
                }
                (root, limits, binding.as_deref())
            }
            Cmd::Dispatch { root, pso, .. } => (root, Vec::new(), pso.binding.as_ref()),
            _ => return,
        };
        let (reads, writes, _, _) = self.pass_views(root, &limits, binding, usize::MAX);
        let changed = changed_entries(note, reads.iter().chain(&writes));
        if !changed.is_empty() {
            eprintln!("PASSSUB exec={exec} li={li} ci={ci} changed={changed:?}");
        }
    }

    /// `BAREMETAL_TRACE_IC` ([`super::ic_trace`]): what entry `entry` of the resource table at root
    /// parameter `slot` names: a buffer view's title range, element size and typed format, or a
    /// texture view's resource.
    #[cfg(target_vendor = "apple")]
    pub(super) fn entry_view(&self, root: &[Option<Root<B>>], slot: usize, entry: u64) -> Option<EntryView> {
        let Some(Some(Root::Table(h, at))) = root.get(slot) else { return None };
        if h.kind != HeapKind::Resource || *at as u64 + entry >= h.count as u64 {
            return None;
        }
        let view = self.entry_view_of(h, *at + usize::try_from(entry).ok()?)?;
        let resources = self.resources.borrow();
        match decode(&view, &resources)? {
            Decoded::Buffer { addr, size } => {
                let format = typed_buffer(&view, &resources).map(|(f, ..)| f);
                let element = match format {
                    Some(f) => f.block().1 as u32,
                    None => super::descriptors::stride_word(&view, &resources) & baremetal_shader::emit::VIEW_STRIDE_BITS,
                };
                Some(EntryView::Buffer { addr, size, element: element.max(1), format })
            }
            Decoded::Image { resource, .. } => Some(EntryView::Image(resource)),
            Decoded::Sampler { .. } => None,
        }
    }

    /// For `BAREMETAL_TRACE_RECORD_WRITERS`: what the first 64 entries from each of `root`'s tables
    /// name: the title memory (start, size) of buffers viewed for unordered access, the textures
    /// viewed as shader resources, and the textures viewed for unordered access. A table may be
    /// shorter, so a neighbour's views can be counted in; views of memory without a resource
    /// object are left out.
    #[cfg(any(target_vendor = "apple", test))]
    #[allow(clippy::type_complexity)]
    pub(super) fn table_views(&self, root: &[Option<Root<B>>]) -> (Vec<(u64, u64)>, Vec<usize>, Vec<usize>) {
        use crate::descriptor::View;
        let (mut buffers, mut reads, mut writes) = (Vec::new(), Vec::new(), Vec::new());
        for r in root.iter().flatten() {
            let Root::Table(h, at) = r else { continue };
            if h.kind != HeapKind::Resource {
                continue;
            }
            // Copied out under one lock of the view table (#13).
            let step = Self::step(HeapKind::Resource);
            for view in self.entries_copied(h, *at, 64) {
                match view {
                    Some(View::Shader(r, _)) if texture_info_of(r).is_some() => reads.push(r),
                    Some(View::Unordered(r, _, _)) if texture_info_of(r).is_some() => writes.push(r),
                    Some(View::Unordered(r, _, _)) => {
                        if let Some((p, n)) = crate::resource::buffer_bytes(r as crate::object::This) {
                            buffers.push((p as u64, n));
                        }
                    }
                    _ => {}
                }
            }
        }
        (buffers, reads, writes)
    }

    /// `BAREMETAL_TRACE_CONTENT=<dir>`: for the first draws into a depth target, every texture and
    /// constant buffer their descriptor tables hold: its view, the fraction of its title memory
    /// that is non-zero, and (8-bit colour textures) the title memory detiled and the host
    /// texture, written as `<dir>/c<n>_<entry>_{title,host}.ppm`.
    #[inline(never)]
    fn trace_content(&self, root: &[Option<Root<B>>], vertex: &[(usize, u64, u32)], call: &baremetal_backend::resources::DrawCall, binding: Option<&Binding>, targets: &Targets<B>) {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        static SEEN: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        // `<dir>[,<seconds>[,<format>]]`: from that many seconds after the first draw on; with a
        // format, only the draws into render targets of that title format, boot passes included.
        static OPTIONS: std::sync::OnceLock<Option<(std::path::PathBuf, u64, Option<u32>)>> = std::sync::OnceLock::new();
        let Some((dir, after, only)) = OPTIONS.get_or_init(|| {
            let v = std::env::var_os("BAREMETAL_TRACE_CONTENT")?.to_string_lossy().into_owned();
            let mut parts = v.split(',');
            let dir = std::path::PathBuf::from(parts.next().unwrap_or_default());
            let after: u64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            Some((dir, after, parts.next().and_then(|s| s.parse().ok())))
        }) else {
            return;
        };
        let (after, only) = (*after, *only);
        let start = START.get_or_init(std::time::Instant::now);
        if start.elapsed().as_secs() < after {
            return;
        }
        let target = targets.color.first().and_then(|c| {
            self.resources.borrow().iter().find_map(|(k, r)| matches!(r, Res::Texture(t) if Rc::ptr_eq(t, c)).then_some(*k))
        });
        if let Some(f) = only
            && target.and_then(texture_info_of).map(|i| i.format) != Some(f)
        {
            return;
        }
        // The boot passes (a 3840-wide texture sampled, nothing else) are skipped.
        let boot = root.iter().any(|r| {
            let Some(Root::Table(h, at)) = r else { return false };
            let base = h.start + *at as u64 * Self::step(h.kind);
            self.entries_copied(h, *at, 8).into_iter().any(|view| match view {
                Some(crate::descriptor::View::Shader(r, _)) => texture_info_of(r).is_some_and(|i| i.width >= 3840),
                _ => false,
            })
        });
        // ... and the fullscreen triangle's (one 96-byte constant buffer and no texture).
        let plain = !root.iter().any(|r| {
            let Some(Root::Table(h, at)) = r else { return false };
            let base = h.start + *at as u64 * Self::step(h.kind);
            self.entries_copied(h, *at, 8).into_iter().any(|view| match view {
                Some(crate::descriptor::View::Shader(..) | crate::descriptor::View::Placed(..)) => true,
                Some(crate::descriptor::View::Constant(_, n)) => n != 96,
                _ => false,
            })
        });
        if only.is_none() && (boot || plain) {
            return;
        }
        let n = N.fetch_add(1, Ordering::Relaxed);
        if n >= 600 {
            return;
        }
        let ppm = |name: String, w: usize, h: usize, px: &[u8], bgra: bool| {
            let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
            out.extend(px.as_chunks::<4>().0.iter().flat_map(|p| if bgra { [p[2], p[1], p[0]] } else { [p[0], p[1], p[2]] }));
            let _ = std::fs::write(std::path::Path::new(&dir).join(name), out);
        };
        let kinds: Vec<String> = root
            .iter()
            .map(|r| match r {
                Some(Root::Constants(w)) => format!("constants{w:?}"),
                Some(Root::View(a)) => format!("view{a:#x}"),
                Some(Root::Table(_, at)) => format!("table@{at}"),
                None => "unset".into(),
            })
            .collect();
        let head = vertex.first().map(|&(_, a, _)| {
            let mut b = [0u8; 32];
            super::safe_read(a as *const u8, &mut b);
            b
        });
        let target = target.map(|k| format!("{k:#x}"));
        tracing::info!(draw = n, ?target, ?kinds, ?vertex, ?call, ?head, vs = ?binding.map(|b| (b.dwords, b.user_data.clone(), b.views.clone())), ps = ?binding.and_then(|b| b.ps.as_ref()).map(|p| (p.dwords, p.user_data.clone())), "content: draw");
        for (slot, r) in root.iter().enumerate() {
            let Some(Root::Table(h, at)) = r else { continue };
            let base = h.start + *at as u64 * Self::step(h.kind);
            // Copied out under one lock of the view table (#13).
            for (k, view) in (0u64..).zip(self.entries_copied(h, *at, 8)) {
                let (key, info, what) = match view {
                    Some(crate::descriptor::View::Constant(a, size)) => {
                        let mut b = vec![0u8; (size as usize).min(1 << 16)];
                        let ok = super::safe_read(a as *const u8, &mut b);
                        let nz = b.iter().filter(|&&x| x != 0).count();
                        let floats: Vec<f32> = b.as_chunks::<4>().0.iter().take(24).map(|w| f32::from_le_bytes(*w)).collect();
                        tracing::info!(draw = n, slot, entry = k, addr = format!("{a:#x}"), size, readable = ok, nonzero = nz, ?floats, "content: constant buffer");
                        continue;
                    }
                    Some(crate::descriptor::View::Shader(r, d)) => (r, texture_info_of(r), format!("srv {d:?}")),
                    Some(crate::descriptor::View::Placed(_, res, d)) if res[0] > 1 => {
                        let address = u64::from(d[10]) | u64::from(d[11]) << 32;
                        (super::textures::placed_key(address, &res), placed_info_of(address, &res), format!("placed {res:?}"))
                    }
                    _ => continue,
                };
                let Some(info) = info else {
                    tracing::info!(draw = n, slot, entry = k, what, "content: view without a texture");
                    continue;
                };
                let tiled = super::textures::read_memory(info.memory, info.size.min(1 << 26));
                let nz = tiled.iter().filter(|&&b| b != 0).count();
                tracing::info!(draw = n, slot, entry = k, key = format!("{key:#x}"), format = info.format, w = info.width, h = info.height, layers = info.depth_or_layers, flags = info.flags, at = format!("{:#x}", info.memory as usize), size = info.size, nonzero = nz, fraction = nz as f64 / tiled.len().max(1) as f64, what, "content: texture");
                // A single-channel 8-bit texture (A8, R8) is written as grey: the title's memory once,
                // the host texture at every draw (the last one standing).
                if matches!(info.format, 65 | 61) {
                    let (w, hh) = (info.width as usize, info.height as usize);
                    let grey = |px: &[u8]| px.iter().flat_map(|&v| [v, v, v, 255]).collect::<Vec<u8>>();
                    let mut px = vec![0u8; w * hh];
                    if !SEEN.lock().unwrap_or_else(|e| e.into_inner()).contains(&key) {
                        SEEN.lock().unwrap_or_else(|e| e.into_inner()).push(key);
                        if let Some(desc) = info.desc()
                            && let Ok(tmp) = self.backend.create_texture(&desc)
                            && super::textures::upload(&self.backend, &tmp, &info, &tiled).is_ok()
                        {
                            self.backend.read_texture(&tmp, 0, 0, &mut px, w, w * hh);
                            ppm(format!("{key:x}_title_{n}.ppm"), w, hh, &grey(&px), false);
                        }
                    }
                    if let Some(Res::Texture(t)) = self.resources.borrow().get(&key) {
                        let (_, w, hh) = self.top_level(key, w, hh);
                        let mut px = vec![0u8; w * hh];
                        self.backend.read_texture(t, 0, 0, &mut px, w, w * hh);
                        ppm(format!("{key:x}_host.ppm"), w, hh, &grey(&px), false);
                    }
                    continue;
                }
                if !matches!(info.format, 28 | 87 | 91 | 29) || SEEN.lock().unwrap_or_else(|e| e.into_inner()).contains(&key) {
                    continue;
                }
                SEEN.lock().unwrap_or_else(|e| e.into_inner()).push(key);
                let (w, hh) = (info.width as usize, info.height as usize);
                let bgra = matches!(info.format, 87 | 91);
                let mut px = vec![0u8; w * hh * 4];
                if let Some(desc) = info.desc()
                    && let Ok(tmp) = self.backend.create_texture(&desc)
                    && super::textures::upload(&self.backend, &tmp, &info, &tiled).is_ok()
                {
                    self.backend.read_texture(&tmp, 0, 0, &mut px, w * 4, w * hh * 4);
                    ppm(format!("c{n}_{k}_title.ppm"), w, hh, &px, bgra);
                }
                if let Some(Res::Texture(t)) = self.resources.borrow().get(&key) {
                    let (_, w, hh) = self.top_level(key, w, hh);
                    let mut px = vec![0u8; w * hh * 4];
                    self.backend.read_texture(t, 0, 0, &mut px, w * 4, w * hh * 4);
                    ppm(format!("c{n}_{k}_host.ppm"), w, hh, &px, bgra);
                }
            }
        }
    }

    /// For each of `cmds`, the twin copies to run before it (the twin, and whether into the depth
    /// texture), in order; a command that has any starts a pass (`cut`). A command uses the
    /// depth side of a texture as its depth target, as a copy's source or destination, or
    /// through a shader resource view in a table it binds; the twin side through an unordered
    /// access view in one. The side the commands leave newer is kept for the next submission.
    fn twin_copies_before(&self, cmds: &[&Cmd<B>], cut: &mut [bool]) -> Vec<Vec<TwinCopy<B>>> {
        #[cfg(target_vendor = "apple")]
        let _twin = Timer::new(Metric::Twin);
        match self.twin_fast {
            super::command_verify::PrepMode::Off => self.twin_copies_before_legacy(cmds, cut, true),
            super::command_verify::PrepMode::On => self.twin_copies_before_fast(cmds, cut, true),
            super::command_verify::PrepMode::Verify => {
                if self.twins.borrow().values().all(Option::is_none) {
                    return Vec::new();
                }
                let saved_newer: Vec<(Rc<Twin<B>>, u8)> = self
                    .twins
                    .borrow()
                    .values()
                    .flatten()
                    .map(|t| (t.clone(), t.newer.get()))
                    .collect();
                let saved_copies = self.twin_copies.get();
                let mut cut_legacy = cut.to_vec();
                let pre_legacy = self.twin_copies_before_legacy(cmds, &mut cut_legacy, false);
                let legacy_copies = self.twin_copies.get();
                let legacy_newer: Vec<u8> = saved_newer.iter().map(|(t, _)| t.newer.get()).collect();
                for (t, v) in &saved_newer {
                    t.newer.set(*v);
                }
                self.twin_copies.set(saved_copies);
                let pre_fast = self.twin_copies_before_fast(cmds, cut, true);
                let fast_copies = self.twin_copies.get();
                let fast_newer: Vec<u8> = saved_newer.iter().map(|(t, _)| t.newer.get()).collect();
                let same_pre = pre_legacy.len() == pre_fast.len()
                    && pre_legacy.iter().zip(&pre_fast).all(|(a, b)| {
                        a.len() == b.len()
                            && a.iter()
                                .zip(b)
                                .all(|((ta, da, wa), (tb, db, wb))| Rc::ptr_eq(ta, tb) && da == db && wa == wb)
                    });
                let same = same_pre
                    && cut == cut_legacy.as_slice()
                    && fast_copies == legacy_copies
                    && fast_newer == legacy_newer;
                if !same {
                    super::fast_trace::twin_fast_mismatch(
                        cmds.len(),
                        same_pre,
                        cut == cut_legacy.as_slice(),
                        fast_copies == legacy_copies,
                        fast_newer == legacy_newer,
                    );
                    cut.copy_from_slice(&cut_legacy);
                    for ((t, _), v) in saved_newer.iter().zip(legacy_newer) {
                        t.newer.set(v);
                    }
                    self.twin_copies.set(legacy_copies);
                    return pre_legacy;
                }
                pre_fast
            }
        }
    }

    fn twin_copies_before_legacy(&self, cmds: &[&Cmd<B>], cut: &mut [bool], trace: bool) -> Vec<Vec<TwinCopy<B>>> {
        let twins = self.twins.borrow();
        if !twins.values().any(Option::is_some) {
            return Vec::new();
        }
        let of_texture = |t: &Rc<B::Texture>| {
            twins.values().flatten().find(|w| Rc::ptr_eq(&w.depth, t) || self.backend.is_texture_view_of(t, &w.depth)).cloned()
        };
        let mut pre: Vec<Vec<TwinCopy<B>>> = vec![Vec::new(); cmds.len()];
        for (k, c) in cmds.iter().enumerate() {
            let mut out = Vec::new();
            let mut need = |t: &Rc<Twin<B>>, side: u8, writes: bool| {
                let was = t.newer.get();
                if let Some(to_depth) = t.need(side) {
                    out.push((t.clone(), to_depth, was));
                }
                if writes {
                    t.newer.set(side);
                }
            };
            let (root, binding, target) = match c {
                Cmd::Dispatch { root, pso, .. } => (Some(root), pso.binding.as_ref(), None),
                Cmd::Draw { root, binding, targets, .. } => (Some(root), binding.as_deref(), targets.depth.as_ref()),
                Cmd::Clear { color, depth, .. } => {
                    // An unordered access clear of a depth texture clears a plane of its twin.
                    if let Some((plane, _)) = color
                        && let Some(t) = twins.values().flatten().find(|w| w.planes.iter().any(|p| Rc::ptr_eq(&p.texture, plane))).cloned()
                    {
                        need(&t, twin::TWIN, true);
                    }
                    (None, None, depth.as_ref().map(|d| &d.0))
                }
                Cmd::CopyTexture { src, dst, .. } => {
                    if let Some(t) = of_texture(src) {
                        need(&t, twin::DEPTH, false);
                    }
                    (None, None, Some(dst))
                }
                Cmd::CopyTextureToBuffer { src, .. } => {
                    if let Some(t) = of_texture(src) {
                        need(&t, twin::DEPTH, false);
                    }
                    (None, None, None)
                }
                Cmd::CopyBufferToTexture { dst, .. } => (None, None, Some(dst)),
                #[cfg(target_vendor = "apple")]
                Cmd::Ambient { .. } | Cmd::Upscale { .. } | Cmd::Planes { .. } => (None, None, None),
                Cmd::Own(mark) => {
                    for (t, writes) in mark.taken.borrow().iter() {
                        if let Some((twin, side)) = self.twin_side(&twins, t) {
                            need(&twin, side, *writes);
                        }
                    }
                    (None, None, None)
                }
                Cmd::Copy { .. } | Cmd::Fill { .. } | Cmd::Write { .. } | Cmd::Barrier => (None, None, None),
            };
            // The depth target (or a copy's destination): the depth side, which the command may
            // write (a draw's depth state is not looked at: at worst one copy more).
            let target = target.and_then(of_texture);
            if let Some(t) = &target {
                need(t, twin::DEPTH, true);
            }
            for (slot, r) in root.into_iter().flatten().enumerate() {
                let Some(Root::Table(h, at)) = r else { continue };
                if h.kind != HeapKind::Resource {
                    continue;
                }
                let end = (*at + table_check_count(slot, binding, Self::TABLE_CHECK)).min(h.count);
                let of_key = |key: &usize| twins.get(key).and_then(Option::as_ref).filter(|t| !target.as_ref().is_some_and(|d| Rc::ptr_eq(d, t)));
                h.depth_srvs.borrow().for_each_in(*at..end, |_, key| {
                    if let Some(t) = of_key(key) {
                        need(t, twin::DEPTH, false);
                    }
                });
                h.twin_srvs.borrow().for_each_in(*at..end, |_, key| {
                    if let Some(t) = of_key(key) {
                        need(t, twin::TWIN, false);
                    }
                });
                h.twin_uavs.borrow().for_each_in(*at..end, |_, key| {
                    if let Some(t) = of_key(key) {
                        need(t, twin::TWIN, true);
                    }
                });
            }
            if !out.is_empty() {
                if trace {
                    self.trace_twin_copies(k, c, &out);
                }
                self.twin_copies.set(self.twin_copies.get() + out.len() as u64);
                cut[k] = true;
                pre[k] = out;
            }
        }
        pre
    }

    /// Makes the twin of depth texture `key` as an unordered view of it does, written last.
    #[cfg(test)]
    pub(super) fn written_twin_for_test(&self, key: usize, depth: &Rc<B::Texture>) {
        let view = crate::descriptor::View::Unordered(key, 0, Some([41, 4, 0, 0, 0, 0, 0, 0, 0, 0]));
        self.twin_plane(key, depth, &view).expect("a plane of the twin");
        self.twins.borrow()[&key].as_ref().expect("a twin").newer.set(twin::TWIN);
    }

    /// The twin `t` belongs to, and which side of it `t` is.
    fn twin_side(&self, twins: &CacheMap<usize, Option<Rc<Twin<B>>>>, t: &Rc<B::Texture>) -> Option<(Rc<Twin<B>>, u8)> {
        let is = |of: &Rc<B::Texture>| Rc::ptr_eq(of, t) || self.backend.is_texture_view_of(t, of);
        twins.values().flatten().find_map(|twin| {
            let side = if is(&twin.depth) { twin::DEPTH } else { twin::TWIN };
            (side == twin::DEPTH || twin.planes.iter().any(|p| is(&p.texture))).then(|| (twin.clone(), side))
        })
    }

    fn twin_copies_before_fast(&self, cmds: &[&Cmd<B>], cut: &mut [bool], trace: bool) -> Vec<Vec<TwinCopy<B>>> {
        let twins = self.twins.borrow();
        if !twins.values().any(Option::is_some) {
            return Vec::new();
        }
        super::fast_trace::twin_fast_pass(cmds.len());
        let mut tex_cache: CacheMap<usize, Option<Rc<Twin<B>>>> = CacheMap::default();
        let mut plane_cache: CacheMap<usize, Option<Rc<Twin<B>>>> = CacheMap::default();
        let mut pre: Vec<Vec<TwinCopy<B>>> = vec![Vec::new(); cmds.len()];
        for (k, c) in cmds.iter().enumerate() {
            let mut out = Vec::new();
            let mut need = |t: &Rc<Twin<B>>, side: u8, writes: bool| {
                let was = t.newer.get();
                if let Some(to_depth) = t.need(side) {
                    out.push((t.clone(), to_depth, was));
                }
                if writes {
                    t.newer.set(side);
                }
            };
            let mut of_tex = |t: &Rc<B::Texture>| -> Option<Rc<Twin<B>>> {
                tex_cache
                    .entry(Rc::as_ptr(t) as usize)
                    .or_insert_with(|| {
                        twins
                            .values()
                            .flatten()
                            .find(|w| Rc::ptr_eq(&w.depth, t) || self.backend.is_texture_view_of(t, &w.depth))
                            .cloned()
                    })
                    .clone()
            };
            let (root, binding, target) = match c {
                Cmd::Dispatch { root, pso, .. } => (Some(root), pso.binding.as_ref(), None),
                Cmd::Draw { root, binding, targets, .. } => (Some(root), binding.as_deref(), targets.depth.as_ref()),
                Cmd::Clear { color, depth, .. } => {
                    if let Some((plane, _)) = color
                        && let Some(t) = plane_cache
                            .entry(Rc::as_ptr(plane) as usize)
                            .or_insert_with(|| {
                                twins
                                    .values()
                                    .flatten()
                                    .find(|w| w.planes.iter().any(|p| Rc::ptr_eq(&p.texture, plane)))
                                    .cloned()
                            })
                            .as_ref()
                    {
                        need(t, twin::TWIN, true);
                    }
                    (None, None, depth.as_ref().map(|d| &d.0))
                }
                Cmd::CopyTexture { src, dst, .. } => {
                    if let Some(t) = of_tex(src) {
                        need(&t, twin::DEPTH, false);
                    }
                    (None, None, Some(dst))
                }
                Cmd::CopyTextureToBuffer { src, .. } => {
                    if let Some(t) = of_tex(src) {
                        need(&t, twin::DEPTH, false);
                    }
                    (None, None, None)
                }
                Cmd::CopyBufferToTexture { dst, .. } => (None, None, Some(dst)),
                #[cfg(target_vendor = "apple")]
                Cmd::Ambient { .. } | Cmd::Upscale { .. } | Cmd::Planes { .. } => (None, None, None),
                Cmd::Own(mark) => {
                    for (t, writes) in mark.taken.borrow().iter() {
                        if let Some((twin, side)) = self.twin_side(&twins, t) {
                            need(&twin, side, *writes);
                        }
                    }
                    (None, None, None)
                }
                Cmd::Copy { .. } | Cmd::Fill { .. } | Cmd::Write { .. } | Cmd::Barrier => (None, None, None),
            };
            let target = target.and_then(of_tex);
            if let Some(t) = &target {
                need(t, twin::DEPTH, true);
            }
            for (slot, r) in root.into_iter().flatten().enumerate() {
                let Some(Root::Table(h, at)) = r else { continue };
                if h.kind != HeapKind::Resource {
                    continue;
                }
                let end = (*at + table_check_count(slot, binding, Self::TABLE_CHECK)).min(h.count);
                if end <= *at {
                    continue;
                }
                // Cache texture lookups, but only visit bound descriptor ranges. A ring heap
                // retains pages after their last slot is cleared. Indexing every allocated page
                // per submission charges all later frames for the heap's high-water mark.
                let of_key = |key: &usize| twins.get(key).and_then(Option::as_ref).filter(|t| !target.as_ref().is_some_and(|d| Rc::ptr_eq(d, t)));
                h.depth_srvs.borrow().for_each_in(*at..end, |_, key| {
                    if let Some(t) = of_key(key) {
                        need(t, twin::DEPTH, false);
                    }
                });
                h.twin_srvs.borrow().for_each_in(*at..end, |_, key| {
                    if let Some(t) = of_key(key) {
                        need(t, twin::TWIN, false);
                    }
                });
                h.twin_uavs.borrow().for_each_in(*at..end, |_, key| {
                    if let Some(t) = of_key(key) {
                        need(t, twin::TWIN, true);
                    }
                });
            }
            if !out.is_empty() {
                if trace {
                    self.trace_twin_copies(k, c, &out);
                }
                self.twin_copies.set(self.twin_copies.get() + out.len() as u64);
                cut[k] = true;
                pre[k] = out;
            }
        }
        pre
    }

    /// `BAREMETAL_TRACE_TWIN=1`: each copy, and the kind of command it is for.
    fn trace_twin_copies(&self, k: usize, c: &Cmd<B>, out: &[TwinCopy<B>]) {
        if env_set!("BAREMETAL_TRACE_TWIN") {
            let kind = match c {
                Cmd::Dispatch { .. } => "dispatch",
                Cmd::Draw { .. } => "draw",
                Cmd::Clear { .. } => "clear",
                _ => "copy",
            };
            for (t, to_depth, _) in out {
                tracing::info!(submission = self.submissions.get(), command = k, kind, to_depth, size = ?t.size(), planes = t.planes.len(), "twin copy");
            }
        }
    }

    /// Visits records `1..n` of an `ExecuteIndirect` command ([`Cmd::Draw::records`]): each record
    /// resolves only its own indirect argument address and, when counted, its count index, sharing
    /// record 0's `Prep` without cloning it (#11).
    fn more_records(
        &self,
        cmd: &Cmd<B>,
        has_count: bool,
        mut visit: impl FnMut(Result<IndirectRecord<B>, PrepError>),
    ) {
        let (Cmd::Draw { indirect: Some(first), count, records: (stride, n), .. }
        | Cmd::Dispatch { indirect: Some(first), count, records: (stride, n), .. }) = cmd
        else {
            return;
        };
        if *n <= 1 {
            return;
        }
        let size = indirect_size(cmd);
        let base_count = has_count.then_some(*count).flatten().map(|(_, index)| index);
        for i in 1..*n {
            let entry = self
                .resolve_or_alias(first + u64::from(i) * u64::from(*stride), size)
                .map(|indirect| IndirectRecord {
                    indirect,
                    count_index: base_count.map(|index| index + i),
                });
            visit(entry);
        }
    }

    fn prep(&self, cmd: &Cmd<B>, ranges: &mut Vec<HeapRange>, check: &mut descriptor_batch::Check) -> Result<Prep<B>, PrepError> {
        let range_start = ranges.len();
        let work = matches!(cmd, Cmd::Dispatch { .. } | Cmd::Draw { .. });
        let mut room = work.then(|| self.room.borrow_mut());
        let mut p = Prep {
            root: room.as_mut().map(|r| r.args()).unwrap_or_default(),
            ps_root: None,
            bufs: room.as_mut().map(|r| r.bufs()).unwrap_or_default(),
            vertex: vec![],
            index: None,
            blit: vec![],
            indirect: None,
            count: None,
            heap: None,
            heap_all_stages: 0,
            heap_all_writes: false,
            heap_ranges: (range_start, range_start),
            heap_ranges_complete: true,
        };
        drop(room);
        { #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepForget); self.forget_released(); }
        match cmd {
            Cmd::Dispatch {
                root,
                pso,
                heaps,
                groups,
                threads,
                indirect,
                count,
                ..
            } => {
                if let Some(a) = indirect {
                    { #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepResolve); p.indirect = Some(self.resolve_or_alias(*a, 12)?); }
                }
                if let Some((a, index)) = count {
                    #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepResolve);
                    let (b, at) = self.resolve_or_alias(*a, 4)?;
                    p.count = Some((b, at, *index));
                }
                tracing::debug!(?groups, "dispatch");
                if env_set!("BAREMETAL_TRACE_TARGETS") {
                    static G: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                    if G.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 6 {
                        tracing::info!(?groups, threads = ?pso.threads, "dispatch");
                    }
                }
                { #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepTrace); self.trace_draw(root, pso.binding.as_ref(), true); }
                { #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepTrace); self.trace_root_span(root, pso.binding.as_ref(), groups); }
                { #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepRemirror); check.sync_tables(self, root, pso.binding.as_ref()); }
                super::descriptor_trace::heap_reads(heaps.0.as_ref().map(|h| h.start), pso.binding.as_ref());
                {
                    #[cfg(target_vendor = "apple")]
                    let _typed = Timer::new(Metric::Typed);
                    self.materialize_typed_buffers(root, pso.binding.as_ref(), heaps.0.as_ref());
                }
                #[cfg(target_vendor = "apple")]
                let args_timer = Timer::new(Metric::Args);
                match &pso.binding {
                Some(b) => {
                    {
                        #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepTranslated);
                        self.translated_args(root, b, heaps.0.as_ref(), *threads, None, &mut p)?;
                    }
                    if b.memory {
                        { #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepMemory); self.memory_args(heaps.0.as_ref(), &mut p)?; }
                    } else if let Some(h) = p.heap.clone() {
                        { #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepPairs); self.write_pairs(&h)?; }
                    }
                    if b.view_addresses {
                        { #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepViewAddr); self.view_address_args(heaps.0.as_ref(), &mut p)?; }
                    }
                    if b.atomic_locks {
                        { #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepLocks); self.lock_word_args(&mut p)?; }
                    }
                    if b.memory_uses {
                        self.use_mark_args(&mut p)?;
                    }
                    let bh = p.heap.clone().or_else(|| heaps.0.clone());
                    #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepRanges);
                    push_stage_heap_ranges(
                        &b.heap_access,
                        false,
                        root,
                        bh.as_ref(),
                        &mut p,
                        range_start,
                        ranges,
                    );
                    p.heap_ranges = (range_start, ranges.len());
                }
                None => {
                    { #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepRootArgs); self.root_args(root, &mut p)?; }
                    p.heap_all_stages = STAGE_FIRST;
                    p.heap_all_writes = true;
                }
            }
                #[cfg(target_vendor = "apple")]
                drop(args_timer);
            },
            Cmd::Draw {
                root,
                binding,
                heaps,
                vertex,
                index,
                call,
                targets,
                indirect,
                count,
                state,
                ..
            } => {
                if let Some(a) = indirect {
                    p.indirect = Some(self.resolve_or_alias(*a, indirect_size(cmd))?);
                }
                if let Some((a, index)) = count {
                    #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepResolve);
                    let (b, at) = self.resolve_or_alias(*a, 4)?;
                    p.count = Some((b, at, *index));
                }
                if !vertex.is_empty() {
                    { #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepTrace); self.trace_draw(root, binding.as_deref(), false); }
                }
                { #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepRemirror); check.sync_tables(self, root, binding.as_deref()); }
                super::descriptor_trace::heap_reads(heaps.0.as_ref().map(|h| h.start), binding.as_deref());
                {
                    #[cfg(target_vendor = "apple")]
                    let _typed = Timer::new(Metric::Typed);
                    self.materialize_typed_buffers(root, binding.as_deref(), heaps.0.as_ref());
                }
                self.trace_root_span(root, binding.as_deref(), &[0; 3]);
                self.trace_content(root, vertex, call, binding.as_deref(), targets);
                #[cfg(target_vendor = "apple")]
                let args_timer = Timer::new(Metric::Args);
                match binding {
                    Some(b) => {
                        {
                            #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepTranslated);
                            self.translated_args(root, b, heaps.0.as_ref(), [u32::MAX; 3], None, &mut p)?;
                        }
                        if b.memory {
                            { #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepMemory); self.memory_args(heaps.0.as_ref(), &mut p)?; }
                        }
                        if b.view_addresses {
                            { #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepViewAddr); self.view_address_args(heaps.0.as_ref(), &mut p)?; }
                        }
                        if b.atomic_locks {
                            { #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepLocks); self.lock_word_args(&mut p)?; }
                        }
                        if b.memory_uses {
                            self.use_mark_args(&mut p)?;
                        }
                        if let Some(ps) = &b.ps {
                            let vs_args = std::mem::replace(&mut p.root, self.room.borrow_mut().args());
                            {
                                #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepTranslated);
                                self.translated_args(
                                    root, ps, heaps.0.as_ref(), [u32::MAX; 3], state.quad_sample_mask, &mut p,
                                )?;
                            }
                            if ps.memory {
                                { #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepMemory); self.memory_args(heaps.0.as_ref(), &mut p)?; }
                            }
                            if ps.view_addresses {
                                { #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepViewAddr); self.view_address_args(heaps.0.as_ref(), &mut p)?; }
                            }
                            if ps.atomic_locks {
                                { #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepLocks); self.lock_word_args(&mut p)?; }
                            }
                            if ps.memory_uses {
                                self.use_mark_args(&mut p)?;
                            }
                            p.ps_root = Some(std::mem::replace(&mut p.root, vs_args));
                        }
                        if !b.memory && !b.ps.as_ref().is_some_and(|ps| ps.memory)
                            && let Some(h) = p.heap.clone()
                        {
                            { #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepPairs); self.write_pairs(&h)?; }
                        }
                    }
                    None => { #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepRootArgs); self.root_args(root, &mut p)?; }
                }
                if !matches!(call, DrawCall::Mesh { .. }) {
                    if !vertex.is_empty() {
                        p.vertex = self.room.borrow_mut().vertex();
                    }
                    for &(slot, address, size) in vertex {
                        #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepResolve);
                        let (buffer, ptr) = self.resolve_span(address, u64::from(size))?;
                        p.vertex.push((slot, buffer, ptr));
                    }
                    if matches!(call, DrawCall::Indexed { .. })
                        && let Some((a, size, _)) = index
                    {
                        { #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepResolve); p.index = Some(self.resolve_span(*a, u64::from(*size))?); }
                    }
                }
                match binding {
                    Some(b) => {
                        let bh = p.heap.clone().or_else(|| heaps.0.clone());
                        #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepRanges);
                        push_stage_heap_ranges(
                            &b.heap_access,
                            false,
                            root,
                            bh.as_ref(),
                            &mut p,
                            range_start,
                            ranges,
                        );
                        if let Some(ps_access) = b
                            .ps_heap_access
                            .as_ref()
                            .or_else(|| b.ps.as_ref().map(|ps| &ps.heap_access))
                        {
                            #[cfg(target_vendor = "apple")] let _t = Timer::new(Metric::PrepRanges);
                            push_stage_heap_ranges(
                                ps_access,
                                true,
                                root,
                                bh.as_ref(),
                                &mut p,
                                range_start,
                                ranges,
                            );
                        }
                        p.heap_ranges = (range_start, ranges.len());
                    }
                    None => {
                        p.heap_all_stages = STAGE_FIRST | STAGE_FRAGMENT;
                        p.heap_all_writes = true;
                    }
                }
                #[cfg(target_vendor = "apple")]
                drop(args_timer);
            }
            Cmd::Copy { dst, src, len } => {
                p.blit.push(self.resolve_or_alias(*src, *len as u64)?);
                p.blit.push(self.resolve_or_alias(*dst, *len as u64)?);
            }
            Cmd::Fill { dst, len, .. } => {
                let r = self.resolve_or_alias(*dst, *len as u64)?;
                if self.backend.traces_fills() {
                    self.backend.note_fill(r.1, self.describe_title(*dst, *len));
                }
                p.blit.push(r);
            }
            Cmd::Write { at, bytes, .. } => {
                let r = self.resolve_or_alias(*at, u64::from(*bytes))?;
                if self.backend.traces_fills() {
                    self.backend.note_fill(r.1, self.describe_title(*at, usize::from(*bytes)));
                }
                p.blit.push(r);
            }
            Cmd::CopyBufferToTexture { src, len, .. } => {
                p.blit.push(self.resolve_or_alias(*src, *len as u64)?);
            }
            Cmd::CopyTextureToBuffer { dst, len, .. } => {
                p.blit.push(self.resolve_or_alias(*dst, *len as u64)?);
            }
            #[cfg(target_vendor = "apple")]
            Cmd::Ambient { .. } | Cmd::Upscale { .. } | Cmd::Planes { .. } => {}
            Cmd::CopyTexture { .. } | Cmd::Clear { .. } | Cmd::Barrier | Cmd::Own(_) => {}
        }
        Ok(p)
    }

    #[cfg(target_vendor = "apple")]
    pub(super) fn drain_texture_gpu_writes(&self) {
        self.texture_gpu_writes.borrow_mut().drain(|mark| self.backend.work_done(mark));
    }

    /// `ExecuteCommandLists` plus the queue's waits and signals: resolve every title address, group
    /// the commands into compute, render and blit passes in order, and queue them. Never waits.
    pub fn execute(
        &self,
        queue: &B::Queue,
        lists: &[&NativeList<B>],
        waits: &[(&Rc<B::Fence>, u64)],
        signals: &[(&B::Fence, u64)],
    ) -> Result<(), String> {
        #[cfg(target_vendor = "apple")]
        let _execute = Timer::counted(Metric::Execute, Metric::Executes);
        let _counted = super::descriptor_trace::Submission;
        self.submissions.set(self.submissions.get() + 1);
        self.pay_held_fills();
        self.refresh_spans();
        self.flush_twin_remirror();
        #[cfg(target_vendor = "apple")]
        let released = Timer::new(Metric::Released);
        // Pools released since the last look are held from here (`forget_released`).
        self.forget_released();
        self.refresh_pending_own();
        #[cfg(target_vendor = "apple")]
        drop(released);
        // `BAREMETAL_SUBMIT_TIMING=1`: this submission's CPU time, entry to commit, split into
        // prep (everything before encoding: page following and per-command preparation) and
        // encode+commit (#461).
        let timing = env_set!("BAREMETAL_SUBMIT_TIMING");
        let t0 = timing.then(std::time::Instant::now);
        #[cfg(target_vendor = "apple")]
        let follow = Timer::new(Metric::Follow);
        self.follow_title_pages();
        #[cfg(target_vendor = "apple")]
        drop(follow);
        #[cfg(target_vendor = "apple")]
        let released = Timer::new(Metric::Released);
        self.let_go_of_pools();
        self.release_gone_runs();
        #[cfg(target_vendor = "apple")]
        drop(released);
        let _tables = self.clean_tables.begin(self.table_clean);
        self.prep_scope.set(self.prep_scope.get() + 1);
        // A draw or dispatch that reads a root parameter the title never set is dropped by itself:
        // refusing the whole piece for it also dropped the piece's value writes, and a queue that
        // waits for one of those then holds everything behind it for good. (What the console
        // gives a shader in a root slot the title set nothing in is not known. Slot 255 is not
        // one: it is the translator's view-stride table, which `translated_args` binds.) Any
        // other error drops its command alone too.
        // A dropped command still ends the pass it would have ended: the commands either side of it
        // that it kept apart stay in two passes (`cut`), so the backend still orders their
        // accesses to pool buffers. `BAREMETAL_TRACE_TARGETS=1` warns at the first drop of each kind.
        // `BAREMETAL_PASS_TIMING_BY_PROGRAM=1` (diagnostics, with `BAREMETAL_PASS_TIMING=1`): a
        // compute pass ends where the program changes, so the timing ranks programs, not passes.
        let by_program = env_set!("BAREMETAL_PASS_TIMING_BY_PROGRAM");
        let same = |a: &Cmd<B>, b: &Cmd<B>| match (a, b) {
            (Cmd::Dispatch { pso: x, .. }, Cmd::Dispatch { pso: y, .. }) => !by_program || Rc::ptr_eq(x, y),
            (
                Cmd::Copy { .. }
                | Cmd::Fill { .. }
                | Cmd::Write { .. }
                | Cmd::CopyTexture { .. }
                | Cmd::CopyBufferToTexture { .. }
                | Cmd::CopyTextureToBuffer { .. },
                Cmd::Copy { .. }
                | Cmd::Fill { .. }
                | Cmd::Write { .. }
                | Cmd::CopyTexture { .. }
                | Cmd::CopyBufferToTexture { .. }
                | Cmd::CopyTextureToBuffer { .. },
            ) => true,
            (Cmd::Draw { targets: x, pso: p, .. }, Cmd::Draw { targets: y, pso: q, .. }) => {
                x.same(y) && self.backend.render_pipeline_scratch_depth(p) == self.backend.render_pipeline_scratch_depth(q)
            }
            _ => false,
        };
        let trace = env_set!("BAREMETAL_TRACE_TARGETS");
        let most = lists.iter().map(|l| l.cmds.len()).sum();
        let mut cmds: Vec<&Cmd<B>> = Vec::with_capacity(most);
        let (mut preps, mut heap_ranges) = {
            let mut room = self.room.borrow_mut();
            (std::mem::take(&mut room.preps), std::mem::take(&mut room.heap_ranges))
        };
        preps.reserve(most);
        let mut slots: Vec<PrepSlot<B>> = Vec::with_capacity(most);
        // Whether a pass ends before the kept command of that index, and the commands dropped since
        // the last kept one.
        let mut cut: Vec<bool> = Vec::with_capacity(most);
        let mut cmd_barriers = Vec::with_capacity(most);
        let mut pending_barrier = BarrierBefore::None;
        let mut dropped: Vec<&Cmd<B>> = Vec::new();
        #[cfg(target_vendor = "apple")]
        let prep = Timer::new(Metric::Prep);
        let mut batch_check = self.batch_tables(lists);
        let mut replaced = super::value_writes::Replaced::of(lists);
        // The pass trace (`glue::pass_note`): its lines in queue order. Only lists recorded while
        // its window was open hold notes.
        let noted = lists.iter().any(|l| !l.notes.is_empty());
        let exec = if noted {
            static EXEC: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            EXEC.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        } else {
            0
        };
        if noted {
            for (li, l) in lists.iter().enumerate() {
                for (ci, note) in &l.notes {
                    eprintln!("PASS exec={exec} q={queue:p} li={li} ci={ci} {note}");
                }
            }
        }
        // `BAREMETAL_OWN_LIGHT`: the plan's marks, and the passes of ours that run (each with the
        // index of the kept command it is).
        let mut own = super::own_light::Step::default();
        let mut own_passes: Vec<(usize, baremetal_backend::own_light::OwnPass<B>)> = Vec::new();
        macro_rules! own_kept {
            ($at:expr, $ready:expr) => {
                for pass in $ready {
                    if let Ok(mut p) = self.prep($at, &mut heap_ranges, &mut batch_check) {
                        p.bufs.extend(pass.buffers.iter().map(|b| b.0.clone()));
                        own_passes.push((cmds.len(), pass));
                        cut.push(false);
                        cmd_barriers.push(BarrierBefore::None);
                        cmds.push($at);
                        slots.push(PrepSlot::base(preps.len()));
                        preps.push(p);
                    }
                }
            };
        }
        for (li, l) in lists.iter().enumerate() {
            static BOUNDARY_FREE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            if li > 0 && !*BOUNDARY_FREE.get_or_init(|| baremetal_core::switches::LIST_BOUNDARY_FREE.on()) {
                pending_barrier = BarrierBefore::Required;
            }
            for (ci, c) in l.cmds.iter().enumerate() {
            if own.busy()
                && let Some((at, ready)) = own.before(Some(c))
            {
                own_kept!(at, ready);
            }
            if let Cmd::Own(mark) = c {
                let ready = own.mark(self, c, mark);
                own_kept!(c, ready);
                continue;
            }
            if c.submit_barrier() {
                pending_barrier = pending_barrier.max(BarrierBefore::Title);
                continue;
            }
            // A value write a later one of this submission writes over.
            if matches!(c, Cmd::Write { .. }) && replaced.holds(li, ci) {
                continue;
            }
            #[cfg(target_vendor = "apple")]
            frame_time::count(Metric::Cmds, 1);
            // A draw or clear left with no target (the title's targets have formats the host does
            // not represent, so none was realized) cannot open a render pass: Metal gives no
            // encoder for the pass its pipeline was made for, and that refused the whole piece.
            // A draw of a pipeline the title made for no target is another matter: it writes
            // through unordered access views (the lighting rasterizes its light volumes into the
            // light masks so) and runs in a pass without attachments where the backend has them.
            let no_target = match c {
                Cmd::Draw { targets, pso, .. } => {
                    targets.color.is_empty() && targets.depth.is_none() && !self.backend.render_pipeline_targetless(pso)
                }
                Cmd::Clear { color, depth, .. } => color.is_none() && depth.is_none(),
                _ => false,
            };
            if no_target {
                self.no_targets.set(self.no_targets.get() + 1);
                static ONCE: std::sync::Once = std::sync::Once::new();
                if trace {
                    ONCE.call_once(|| {
                        tracing::warn!("native host drops work: a draw or clear with no render target the host represents (first time)");
                    });
                }
                dropped.push(c);
                continue;
            }
            // Reported from this one preparation: preparing again for the trace would mirror tables
            // and write view pairs twice.
            let prepared = {
                #[cfg(target_vendor = "apple")] let _kind = Timer::counted(
                    match c {
                        Cmd::Dispatch { .. } => Metric::PrepDispatch,
                        Cmd::Draw { .. } => Metric::PrepDraw,
                        _ => Metric::PrepOtherCmd,
                    },
                    match c {
                        Cmd::Dispatch { .. } => Metric::PrepDispatches,
                        Cmd::Draw { .. } => Metric::PrepDraws,
                        _ => Metric::PrepOthers,
                    },
                );
                self.prep(c, &mut heap_ranges, &mut batch_check)
            };
            #[cfg(target_vendor = "apple")]
            if noted {
                self.pass_at_submit(exec, &lists[li].notes, li, ci, c);
            }
            if noted && let Err(e) = &prepared {
                eprintln!("PASSFAIL exec={exec} li={li} ci={ci} err={e}");
            }
            match prepared {
                Ok(p) => {
                    // Only a dispatch that will run writes its views.
                    if let Cmd::Dispatch { root, pso, .. } = c {
                        #[cfg(target_vendor = "apple")]
                        let _note = Timer::new(Metric::NoteWritten);
                        self.note_written(root, pso.binding.as_ref());
                        // `BAREMETAL_TRACE_DISPATCH_INPUT`: the named shader's view, the
                        // title's beside the host's, now that this command's tables are mirrored.
                        #[cfg(target_vendor = "apple")]
                        if super::dispatch_note::on()
                            && let Some(binding) = pso.binding.as_ref()
                        {
                            super::dispatch_note::check(self, &binding.name, root);
                        }
                    }
                    let split = replaced.splits(c, pending_barrier.is_set());
                    cut.push(dropped.drain(..).any(|d| !same(d, c)) || split);
                    cmd_barriers.push(std::mem::take(&mut pending_barrier));
                    let prep_idx = preps.len();
                    let has_count = p.count.is_some();
                    cmds.push(c);
                    slots.push(PrepSlot::base(prep_idx));
                    preps.push(p);
                    // The other records of an `ExecuteIndirect`: share the preparation by index,
                    // resolving only each record's own indirect address and count index (#11).
                    #[cfg(target_vendor = "apple")]
                    let more_timer = Timer::new(Metric::MoreRecords);
                    self.more_records(c, has_count, |entry| match entry {
                        Ok(record) => {
                            cut.push(false);
                            cmd_barriers.push(BarrierBefore::None);
                            cmds.push(c);
                            slots.push(PrepSlot::record(prep_idx, record));
                        }
                        Err(e) => {
                            self.unmapped.set(self.unmapped.get() + 1);
                            tracing::debug!(error = %e, "native host drops a record at unmapped title memory");
                        }
                    });
                    #[cfg(target_vendor = "apple")]
                    drop(more_timer);
                }
                Err(e)
                    if e.cause == Cause::NeverSet
                        && matches!(c, Cmd::Draw { .. } | Cmd::Dispatch { .. }) =>
                {
                    self.unset_roots.set(self.unset_roots.get() + 1);
                    // Logged without a switch (the first of each root parameter): such work was
                    // dropped for a whole run unseen (every shader that reads root parameter 255,
                    // the view-stride table, before the host had one).
                    static SEEN: std::sync::Mutex<std::collections::BTreeSet<String>> = std::sync::Mutex::new(std::collections::BTreeSet::new());
                    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                    if seen.len() < 16 && seen.insert(e.to_string()) {
                        tracing::warn!(error = %e, "native host drops work: a draw or dispatch that reads a root parameter the title never set (first time for this parameter; counted as dropped_unset_root in \"native draws so far\")");
                    }
                    drop(seen);
                    dropped.push(c);
                }
                // The GPU cannot reach that memory, so the command is not encoded (no GPU fault),
                // but the rest of the piece still runs: refusing it all dropped its valid
                // dispatches, copies and value writes too, and the title read their buffers stale.
                Err(e) if e.cause == Cause::NotMapped => {
                    self.unmapped.set(self.unmapped.get() + 1);
                    // Logged without a switch, as the refused piece was: each one at debug level.
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!(error = %e, "native host drops work: a command names title memory outside every mapped pool (first time; each at debug level)");
                    });
                    tracing::debug!(error = %e, "native host drops a command at unmapped title memory");
                    if trace {
                        let kind = match c {
                            Cmd::Dispatch { .. } => "dispatch",
                            Cmd::Draw { .. } => "draw",
                            Cmd::Copy { .. } => "copy",
                            Cmd::Fill { .. } | Cmd::Write { .. } => "fill",
                            Cmd::CopyTexture { .. } => "texture copy",
                            Cmd::CopyBufferToTexture { .. } => "buffer to texture",
                            Cmd::CopyTextureToBuffer { .. } => "texture to buffer",
                            Cmd::Clear { .. } => "clear",
                            #[cfg(target_vendor = "apple")]
                            Cmd::Ambient { .. } => "ambient",
                            #[cfg(target_vendor = "apple")]
                            Cmd::Upscale { .. } => "upscale",
                            #[cfg(target_vendor = "apple")]
                            Cmd::Planes { .. } => "planes",
                            Cmd::Barrier => "barrier",
                            Cmd::Own(_) => "own light",
                        };
                        let mut kinds = self.unmapped_kinds.borrow_mut();
                        let key = format!("{kind}: {e}");
                        if kinds.len() < 512 || kinds.contains_key(&key) {
                            *kinds.entry(key).or_insert(0) += 1;
                        } else {
                            *kinds.entry("others".into()).or_insert(0) += 1;
                        }
                    }
                    lost_fill(c, &e);
                    dropped.push(c);
                }
                // Anything else the host cannot give one command (arguments that are not what the
                // shader reads, a heap without room for the view pairs, a buffer not made) drops
                // that command alone too: refusing the piece also dropped its value writes.
                Err(e) => {
                    self.failed.set(self.failed.get() + 1);
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!(error = %e, "native host drops work: a command the host could not prepare (first time; each at debug level)");
                    });
                    tracing::debug!(error = %e, "native host drops a command it could not prepare");
                    lost_fill(c, &e);
                    dropped.push(c);
                }
            }
            }
            if own.busy()
                && let Some((at, ready)) = own.before(None)
            {
                own_kept!(at, ready);
            }
        }

        #[cfg(target_vendor = "apple")]
        drop(prep);
        batch_check.report(self.submissions.get());
        self.settle_viewed_pages(&mut preps, &mut heap_ranges);
        self.translate_guests();

        // `BAREMETAL_TRACE_SPLIT_DRAWS`: a draw of a named pipeline runs in a pass of its own.
        #[cfg(target_vendor = "apple")]
        if let Some(split) = super::split_draws::asked() {
            super::split_draws::Split::cut(&mut cut, |k| {
                matches!(cmds[k], Cmd::Draw { binding: Some(b), .. } if split.names(&b.name))
            });
        }

        // Depth textures with a writable twin: before each command, the copies that bring the
        // side it uses up to date (`super::twin`), in a pass of their own.
        let pre = self.twin_copies_before(&cmds, &mut cut);

        // From here to the backend: the kept commands grouped into passes (`build`).
        #[cfg(target_vendor = "apple")]
        let build = Timer::new(Metric::Build);
        let mut groups = vec![];
        let mut i = 0;
        while i < cmds.len() {
            let mut j = i + 1;
            while j < cmds.len() && !cut[j] && same(cmds[i], cmds[j]) {
                j += 1;
            }
            groups.push(match cmds[i] {
                Cmd::Dispatch { .. } => Group::Compute(i, j),
                Cmd::Copy { .. }
                | Cmd::Fill { .. }
                | Cmd::Write { .. }
                | Cmd::CopyTexture { .. }
                | Cmd::CopyBufferToTexture { .. }
                | Cmd::CopyTextureToBuffer { .. } => Group::Blit(i, j),
                Cmd::Draw { .. } => Group::Render(i, j),
                Cmd::Clear { .. } => {
                    j = i + 1;
                    Group::Clear(i)
                }
                #[cfg(target_vendor = "apple")]
                Cmd::Ambient { .. } => Group::Ambient(i),
                #[cfg(target_vendor = "apple")]
                Cmd::Upscale { .. } => Group::Upscale(i),
                #[cfg(target_vendor = "apple")]
                Cmd::Planes { .. } => Group::Planes(i),
                Cmd::Own(_) => Group::Own(i),
                Cmd::Barrier => unreachable!(),
            });
            i = j;
        }

        // Every pool buffer the work reaches is resident for the queue's work from now on (once).
        // Each command's arguments go to its draw or dispatch, copied only while a later record of
        // the same command still needs them (a pair of allocations each command otherwise).
        let roots: Vec<Cell<(RootArgs, Option<RootArgs>)>> = preps.iter_mut()
            .map(|p| Cell::new((std::mem::take(&mut p.root), p.ps_root.take())))
            .collect();
        let take_roots = |k: usize| {
            let at = slots[k].prep;
            let held = roots[at].take();
            if slots.get(k + 1).is_some_and(|next| next.prep == at) {
                roots[at].set(held.clone());
            }
            held
        };
        let mut buffers: Vec<&B::Buffer> = Vec::with_capacity(preps.iter().map(|p| p.bufs.len() + 1).sum());
        for p in &preps {
            buffers.extend(p.bufs.iter().map(|b| &**b));
            buffers.extend(p.vertex.iter().map(|(_, buffer, _)| &**buffer));
            buffers.extend(p.index.iter().map(|b| &*b.0));
            buffers.extend(p.blit.iter().map(|b| &*b.0));
            buffers.extend(p.indirect.iter().map(|b| &*b.0));
            buffers.extend(p.count.iter().map(|b| &*b.0));
        }
        buffers.extend(slots.iter().filter_map(PrepSlot::extra_buffer));
        super::pool_trace_sink::named(buffers.iter().map(|b| super::pool_trace_sink::key_of(*b)), || {
            (self.backend.allocated_bytes(), self.spans.borrow().keys().map(|&(_, size)| size as u64).sum())
        });
        // `BAREMETAL_POOL_RUNS_IDLE`: what this submission names, for the measure line.
        if super::options::memory_uses() {
            let bytes = super::use_marks::distinct_bytes(&buffers, |b| self.backend.buffer_len(b));
            let mut m = self.use_marks.borrow_mut();
            m.named = (m.named.0 + bytes, m.named.1 + 1, m.named.2.max(bytes));
        }
        #[cfg(target_vendor = "apple")]
        let resident = Timer::new(Metric::Resident);
        if let Err(e) = self.backend.make_resident(queue, &buffers) {
            tracing::warn!(error = %e, "pool buffers were not made resident");
        }
        #[cfg(target_vendor = "apple")]
        drop(resident);

        #[cfg(target_vendor = "apple")]
        let track_hazards = baremetal_metal::gfx::track_compute_hazards();
        #[cfg(not(target_vendor = "apple"))]
        let track_hazards = false;
        let mut compute: Vec<Vec<Dispatch<'_, B>>> = groups
            .iter()
            .map(|g| match g {
                Group::Compute(a, b) => (*a..*b)
                    .map(|k| {
                        let Cmd::Dispatch {
                            pso,
                            heaps: h,
                            groups,
                            ..
                        } = cmds[k]
                        else {
                            unreachable!()
                        };
                        let entry = &slots[k];
                        let prep = &preps[entry.prep];
                        let (root, _) = take_roots(k);
                        Dispatch {
                            pipeline: &pso.pso,
                            resources: self.room.borrow_mut().resources(prep),
                            heaps: match &prep.heap {
                                Some(m) => Heaps {
                                    resource: Some(&m.heap),
                                    sampler: h.1.as_ref().map(|s| &s.heap),
                                },
                                None => heaps(h),
                            },
                            heap_access: HeapAccess {
                                all_stages: prep.heap_all_stages,
                                all_writes: prep.heap_all_writes,
                                ranges: &heap_ranges[prep.heap_ranges.0..prep.heap_ranges.1],
                                ranges_complete: prep.heap_ranges_complete,
                                guest_descriptors: false,
                                buffer_only: pso.binding.as_ref().is_some_and(|b| b.buffer_only),
                            },
                            root_heap_views: pso.binding.as_ref().filter(|_| track_hazards)
                                .and_then(|b| b.heap_access.bound_root_pairs(&root)),
                            root,
                            groups: *groups,
                            threads_per_group: pso.threads,
                            indirect: entry.indirect(prep.indirect.as_ref()),
                            count: entry.count(prep.count.as_ref()),
                            barrier_before: cmd_barriers[k],
                        }
                    })
                    .collect(),
                _ => vec![],
            })
            .collect();

        #[cfg(target_vendor = "apple")]
        let ambient: Vec<_> = groups.iter().map(|group| {
            let Group::Ambient(k) = group else { return None };
            let Cmd::Ambient { request, root, sky } = cmds[*k] else { unreachable!() };
            let image = match sky {
                Some(sky) => sky.clone(),
                None => {
                    let Some(texture) = request.output.and_then(|at| self.ambient_image(root, at, true)) else {
                        super::ambient::warn_missing(request.stage);
                        return None;
                    };
                    texture
                }
            };
            let [depth, fresh] = [request.depth, request.fresh]
                .map(|at| at.and_then(|at| self.ambient_image(root, at, false)));
            Some(AmbientPass { stage: request.stage, image, depth, fresh, constants: request.constants, gather: true })
        }).collect();
        #[cfg(target_vendor = "apple")]
        let upscale: Vec<_> = groups.iter().filter(|_| super::metalfx::on()).map(|group| {
            let Group::Upscale(k) = group else { return None };
            let Cmd::Upscale { constants, inputs, root } = cmds[*k] else { unreachable!() };
            super::metalfx::pass(*constants, inputs, root, |root, at, write| self.ambient_image(root, at, write))
        }).collect();
        #[cfg(target_vendor = "apple")]
        let planes = super::smooth::passes(self, groups.iter().map(|group| match group {
            Group::Planes(k) => Some(cmds[*k]),
            _ => None,
        }), |root, at| self.ambient_image(root, at, false));
        let mut passes: Vec<Pass<'_, B>> = vec![];
        // Each twin copy pass: its index and its command's.
        let mut copy_passes = vec![];
        for (n, g) in groups.iter().enumerate() {
            let first = match g {
                #[cfg(target_vendor = "apple")]
                Group::Ambient(a) | Group::Upscale(a) | Group::Planes(a) => *a,
                Group::Compute(a, _) | Group::Blit(a, _) | Group::Render(a, _) | Group::Clear(a) | Group::Own(a) => *a,
            };
            if let Some(copies) = pre.get(first).filter(|c| !c.is_empty()) {
                copy_passes.push((passes.len(), first));
                passes.push(Pass::Blit(
                    copies
                        .iter()
                        .flat_map(|(t, to_depth, _)| t.copy(*to_depth))
                        .collect(),
                ));
            }
            passes.push(match g {
                #[cfg(target_vendor = "apple")]
                Group::Ambient(_) => {
                    let Some(pass) = ambient[n].as_ref() else { continue };
                    Pass::Ambient(pass)
                }
                #[cfg(target_vendor = "apple")]
                Group::Upscale(_) => {
                    let Some(Some(pass)) = upscale.get(n) else { continue };
                    Pass::Upscale(pass)
                }
                #[cfg(target_vendor = "apple")]
                Group::Planes(_) => {
                    let Some(Some(pass)) = planes.get(n) else { continue };
                    Pass::Planes(pass)
                }
                Group::Own(k) => {
                    let Some((_, pass)) = own_passes.iter().find(|p| p.0 == *k) else { continue };
                    Pass::Own(pass)
                }
                Group::Compute(..) => Pass::Compute(&compute[n]),
                Group::Blit(a, b) => Pass::Blit(
                    (*a..*b)
                        .flat_map(|k| super::value_writes::parts(cmds[k]).map(move |part| (k, part)))
                        .map(|(k, part)| match cmds[k] {
                            Cmd::Write { .. } => {
                                let p = &preps[slots[k].prep].blit[0];
                                let (at, len, value) = part.expect("one of the write's fills");
                                BlitOp::Fill { dst: (&*p.0, p.1.wrapping_add(at)), len, value }
                            }
                            Cmd::Copy { len, .. } => {
                                let p = &preps[slots[k].prep].blit;
                                BlitOp::Copy {
                                    src: (&*p[0].0, p[0].1),
                                    dst: (&*p[1].0, p[1].1),
                                    len: *len,
                                }
                            }
                            Cmd::Fill { len, value, .. } => {
                                let p = &preps[slots[k].prep].blit[0];
                                BlitOp::Fill {
                                    dst: (&*p.0, p.1),
                                    len: *len,
                                    value: *value,
                                }
                            }
                            Cmd::CopyTexture {
                                src,
                                src_mip,
                                src_slice,
                                src_origin,
                                size,
                                dst,
                                dst_mip,
                                dst_slice,
                                dst_origin,
                            } => BlitOp::CopyTexture {
                                src: &**src,
                                src_mip: *src_mip,
                                src_slice: *src_slice,
                                src_origin: *src_origin,
                                size: *size,
                                dst: &**dst,
                                dst_mip: *dst_mip,
                                dst_slice: *dst_slice,
                                dst_origin: *dst_origin,
                            },
                            Cmd::CopyBufferToTexture {
                                len,
                                row_pitch,
                                slice_pitch,
                                size,
                                dst,
                                dst_mip,
                                dst_slice,
                                dst_origin,
                                ..
                            } => {
                                let p = &preps[slots[k].prep].blit[0];
                                BlitOp::CopyBufferToTexture {
                                    src: (&*p.0, p.1),
                                    len: *len,
                                    row_pitch: *row_pitch,
                                    slice_pitch: *slice_pitch,
                                    size: *size,
                                    dst: &**dst,
                                    dst_mip: *dst_mip,
                                    dst_slice: *dst_slice,
                                    dst_origin: *dst_origin,
                                }
                            }
                            Cmd::CopyTextureToBuffer {
                                src,
                                src_mip,
                                src_slice,
                                src_origin,
                                size,
                                len,
                                row_pitch,
                                slice_pitch,
                                ..
                            } => {
                                let p = &preps[slots[k].prep].blit[0];
                                BlitOp::CopyTextureToBuffer {
                                    src: &**src,
                                    src_mip: *src_mip,
                                    src_slice: *src_slice,
                                    src_origin: *src_origin,
                                    size: *size,
                                    dst: (&*p.0, p.1),
                                    len: *len,
                                    row_pitch: *row_pitch,
                                    slice_pitch: *slice_pitch,
                                }
                            }
                            _ => unreachable!(),
                        })
                        .collect(),
                ),
                Group::Clear(k) => match cmds[*k] {
                    Cmd::Clear {
                        color: Some((target, color)),
                        rects: Some(rects),
                        ..
                    } => Pass::ClearColorRects {
                        target,
                        color: *color,
                        rects,
                    },
                    Cmd::Clear { color, depth, .. } => Pass::Render(RenderPass {
                        color: color
                            .iter()
                            .map(|(t, c)| ColorTarget {
                                texture: &**t,
                                clear: Some(*c),
                            })
                            .collect(),
                        depth: depth.as_ref().map(|(t, d, s)| DepthTarget {
                            texture: &**t,
                            clear: *d,
                            clear_stencil: *s,
                        }),
                        draws: vec![],
                        barrier_before: cmd_barriers[*k].is_set(),
                    }),
                    _ => unreachable!(),
                },
                Group::Render(a, b) => {
                    let Cmd::Draw {
                        targets: Targets { color, depth },
                        ..
                    } = cmds[*a]
                    else {
                        unreachable!()
                    };
                    Pass::Render(RenderPass {
                        color: color
                            .iter()
                            .map(|t| ColorTarget {
                                texture: &**t,
                                clear: None,
                            })
                            .collect(),
                        depth: depth.as_ref().map(|t| DepthTarget {
                            texture: &**t,
                            clear: None,
                            clear_stencil: None,
                        }),
                        draws: (*a..*b)
                            .map(|k| {
                                let Cmd::Draw {
                                    pso,
                                    topology,
                                    heaps: h,
                                    state,
                                    call,
                                    ..
                                } = cmds[k]
                                else {
                                    unreachable!()
                                };
                                let entry = &slots[k];
                                let prep = &preps[entry.prep];
                                let (root, fragment_root) = take_roots(k);
                                let mut room = self.room.borrow_mut();
                                Draw {
                                    pipeline: &**pso,
                                    topology: *topology,
                                    state: *state,
                                    root,
                                    fragment_root,
                                    object_root: None,
                                    heaps: match &prep.heap {
                                        Some(m) => Heaps {
                                            resource: Some(&m.heap),
                                            sampler: h.1.as_ref().map(|s| &s.heap),
                                        },
                                        None => heaps(h),
                                    },
                                    heap_access: HeapAccess {
                                        all_stages: prep.heap_all_stages,
                                        all_writes: prep.heap_all_writes,
                                        ranges: &heap_ranges[prep.heap_ranges.0..prep.heap_ranges.1],
                                        ranges_complete: prep.heap_ranges_complete,
                                        guest_descriptors: false,
                                        buffer_only: false,
                                    },
                                    resources: room.resources(prep),
                                    vertex_buffers: room.streams(prep),
                                    index_buffer: prep.index.as_ref().map(|(b, p)| (&**b, *p)),
                                    call: *call,
                                    indirect: entry.indirect(prep.indirect.as_ref()),
                                    count: entry.count(prep.count.as_ref()),
                                }
                            })
                            .collect(),
                        barrier_before: cmd_barriers[*a].is_set(),
                    })
                }
            });
        }
        self.passes.set(self.passes.get() + passes.len() as u64);
        // A clear-only render pass goes into the render pass after it where the picture cannot
        // change; refused passes are mapped back to these before `after_submit` reads them.
        let (mut passes, folded) = baremetal_backend::clear_fold::fold_clear_passes(passes, |t| self.backend.target_extent(t));
        #[cfg(target_vendor = "apple")]
        drop(build);
        #[cfg(target_vendor = "apple")]
        let _backend = Timer::new(Metric::Backend);
        let t_encode = t0.map(|_| std::time::Instant::now());
        let gpu_waits: Vec<(&B::Fence, u64)> = waits.iter().map(|(f, v)| (&***f, *v)).collect();
        // What only the backend's answer decides (`submission`): taken before it is asked.
        let after = submission::AfterSubmit::new(
            &cmds,
            &groups,
            &pre,
            &copy_passes,
            waits,
            #[cfg(target_vendor = "apple")]
            super::textures::write_watch::GpuWrites::capture(&self.memory, &cmds),
        );
        let submitted = self.backend.submit_passes(
            queue,
            &PassSubmission {
                waits: &gpu_waits,
                passes: &passes,
                signals,
            },
        );
        if !own_passes.is_empty() && submitted.as_ref().map_or_else(|e| e.committed, |()| true) {
            super::own_light::ran(own_passes.iter().map(|p| &p.1));
        }
        if let Some(t0) = t0 {
            let total = t0.elapsed();
            let submit = t_encode.map(|t| t.elapsed()).unwrap_or_default();
            let prep = total.checked_sub(submit).unwrap_or_default();
            tracing::info!("{}", submit_timing_line(lists.len(), cmds.len(), prep, submit));
        }
        let submitted = submitted.map_err(|mut f| {
            f.refused = folded.refused(&f.refused);
            f
        });
        self.after_submit(after, &submitted);
        let mut room = self.room.borrow_mut();
        for pass in &mut passes {
            if let Pass::Render(pass) = pass {
                room.keep_draws(&mut pass.draws);
            }
        }
        drop(passes);
        compute.iter_mut().for_each(|dispatches| room.keep_dispatches(dispatches));
        drop(compute);
        room.keep_preps(preps, heap_ranges);
        submitted.map_err(|e| e.to_string())
    }

    /// Pays the held fills of submissions that never committed ([`Self::execute`]) whose waits
    /// are now reached, oldest first, and stops at the first whose waits are not. Returns how
    /// many submissions' fills it paid and how many are still held.
    pub fn pay_held_fills(&self) -> (usize, usize) {
        let mut held = self.held_fills.borrow_mut();
        let mut paid = 0;
        while let Some(front) = held.front() {
            if !front.waits.iter().all(|(f, v)| self.backend.completed(f) >= *v) {
                break;
            }
            let front = held.pop_front().expect("front exists");
            for &(dst, len, value) in &front.fills {
                match self.resolve_or_alias(dst, len as u64) {
                    Ok((_buffer, ptr)) => {
                        // SAFETY: the range lies inside title memory mapped now: it resolved.
                        unsafe { std::ptr::write_bytes(ptr as *mut u8, value, len) };
                        #[cfg(target_vendor = "apple")]
                        super::note_texture_write(dst as usize, len);
                    }
                    Err(e) => tracing::warn!("a held value write at {dst:#x} was dropped: {e}"),
                }
            }
            paid += 1;
        }
        if paid > 0 {
            std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
        }
        (paid, held.len())
    }

    /// Whether fills of a submission that never committed wait for a fence value.
    pub fn holds_fills(&self) -> bool {
        !self.held_fills.borrow().is_empty()
    }
}

/// What an unordered access clear writes ([`NativeHost::unordered_clear_target`]).
#[cfg(target_vendor = "apple")]
pub(crate) enum ClearTarget<B: GraphicsBackend> {
    /// The attachment and the host format a clear writes it in (`None`: not known, a texture
    /// the title did not describe).
    Texture(Rc<B::Texture>, Option<Format>),
    /// Clear through a scratch attachment and blit into this texture.
    StagedTexture(Rc<B::Texture>, Option<Format>),
    /// Title address and length.
    Buffer(u64, usize),
}

/// The host format of title texture `r`.
fn info_format(r: usize) -> Option<Format> {
    texture_info_of(r)?.desc().map(|d| d.format)
}

/// The title texture a view names (macOS only; the target trace's).
#[cfg(target_vendor = "apple")]
fn texture_info_of(r: usize) -> Option<super::textures::TextureInfo> {
    // A key that is no live resource object (a placed texture's, a released one) is not read.
    crate::resource::is_resource(r as crate::object::This).then(|| crate::resource::texture_info(r as crate::object::This)).flatten()
}

#[cfg(not(target_vendor = "apple"))]
fn texture_info_of(_: usize) -> Option<super::textures::TextureInfo> {
    None
}

/// The entries (`<slot>.<index>=<view>`) of `now` (at submission) that read otherwise than in
/// `note` (at recording), and those whose mirror is still not current (`:mir=`, see [`mirror_note`]). Only the mirror note
/// changing does not count: entries are mirrored when the work is submitted.
#[cfg(any(test, target_vendor = "apple"))]
fn changed_entries<'a>(note: &str, now: impl Iterator<Item = &'a String>) -> Vec<&'a String> {
    now.filter(|e| {
        e.contains(":mir=")
            || ![String::new(), ":mir=none".into(), ":mir=stale".into()].iter().any(|m| note.contains(&format!("\"{e}{m}\"")))
    })
    .collect()
}

/// The `BAREMETAL_SUBMIT_TIMING=1` line for one `ExecuteCommandLists` (#461): the submission's
/// CPU time from entry to commit, split into prep (page following and per-command preparation:
/// translation, descriptor remirror, memory syncs) and encode+commit.
fn submit_timing_line(
    lists: usize,
    cmds: usize,
    prep: std::time::Duration,
    submit: std::time::Duration,
) -> String {
    let ms = |d: std::time::Duration| d.as_secs_f64() * 1e3;
    format!(
        "submit timing: lists={lists} cmds={cmds} prep={:.1}ms encode_commit={:.1}ms total={:.1}ms",
        ms(prep),
        ms(submit),
        ms(prep + submit)
    )
}

#[test]
fn submit_timing_line_splits_prep_from_encode_commit() {
    use std::time::Duration;
    assert_eq!(
        submit_timing_line(2, 17, Duration::from_micros(1500), Duration::from_micros(300)),
        "submit timing: lists=2 cmds=17 prep=1.5ms encode_commit=0.3ms total=1.8ms"
    );
    assert_eq!(
        submit_timing_line(0, 0, Duration::ZERO, Duration::ZERO),
        "submit timing: lists=0 cmds=0 prep=0.0ms encode_commit=0.0ms total=0.0ms"
    );
}

#[test]
fn an_entry_rewritten_after_recording_is_listed_at_submit() {
    let note = r#"kind=draw rd=["1.29=0x10:f54:240x135@0xa0", "1.30=null:f34:dim4"] wr=[]"#;
    let now = ["1.29=0x10:f54:240x135@0xa0".to_owned(), "1.30=0x20:f34:1280x720@0xb0".to_owned()];
    assert_eq!(changed_entries(note, now.iter()), [&now[1]]);
    // A prefix of an entry is not that entry.
    assert_eq!(changed_entries(r#"rd=["1.3=0x2"]"#, ["1.3=0x".to_owned()].iter()).len(), 1);
    // Mirrored at submission as recorded: not listed. Still not current after it: listed.
    let note = r#"rd=["1.2=0x10:f28:64x64@0xa0:mir=none"]"#;
    assert!(changed_entries(note, ["1.2=0x10:f28:64x64@0xa0".to_owned()].iter()).is_empty());
    assert_eq!(changed_entries(note, ["1.2=0x10:f28:64x64@0xa0:mir=stale".to_owned()].iter()).len(), 1);
}

/// The pass trace's note on a table entry's mirror: `:mir=none` when the host never mirrored it,
/// `:mir=stale` when it mirrored another record than title memory holds now, nothing when they
/// agree or title memory cannot be read.
#[cfg(any(test, target_vendor = "apple"))]
fn mirror_note(mirrored: Option<[u8; 12]>, now: Option<[u8; 12]>) -> Option<&'static str> {
    match (mirrored, now?) {
        (None, _) => Some(":mir=none"),
        (Some(m), n) if m != n => Some(":mir=stale"),
        _ => None,
    }
}


/// Entries of a dispatch's tables the pass trace lists at most (`compute_pass_limits`).
#[cfg(any(test, target_vendor = "apple"))]
pub(super) const PASS_TABLE_CAP: usize = 4096;
/// Entries of a dispatch's tables past which the pass trace lists only views the shader can write.
#[cfg(any(test, target_vendor = "apple"))]
pub(super) const PASS_READS_LISTED: usize = 24;

/// What the pass trace lists of a dispatch's tables: every entry its shader declares
/// (`Binding::table_entries`), up to `PASS_TABLE_CAP` a table. Empty without a binding, which
/// lists 24 of each table as before (`listed_entries`).
#[cfg(any(test, target_vendor = "apple"))]
pub(super) fn compute_pass_limits(binding: Option<&Binding>) -> Vec<(u8, usize)> {
    binding.map(|b| b.table_entries.iter().map(|&(s, n)| (s, n.min(PASS_TABLE_CAP))).collect()).unwrap_or_default()
}

/// How many entries of the table at root `slot` the pass trace lists: the most `limits` gives that
/// slot, none for a slot it does not name, 24 when it names none.
#[cfg(any(test, target_vendor = "apple"))]
fn listed_entries(limits: &[(u8, usize)], slot: usize) -> usize {
    limits.iter().filter(|(s, _)| *s as usize == slot).map(|(_, n)| *n).max().unwrap_or(if limits.is_empty() { 24 } else { 0 })
}

/// Whether the pass trace lists entry `k` when the shader only reads it: below `reads_past`.
#[cfg(any(test, target_vendor = "apple"))]
fn listed_read(k: u64, reads_past: usize) -> bool {
    k < reads_past as u64
}

#[cfg(test)]
#[test]
fn a_dispatch_lists_every_table_entry_its_shader_declares_and_only_writes_past_24() {
    // Before, a dispatch listed 24 entries of each table: a view at entry 81 never showed.
    let b = Binding { table_entries: vec![(0, 179), (1, 9), (2, 1 << 20)], ..Binding::default() };
    let limits = compute_pass_limits(Some(&b));
    assert_eq!(listed_entries(&limits, 0), 179);
    assert_eq!(listed_entries(&limits, 1), 9);
    assert_eq!(listed_entries(&limits, 2), PASS_TABLE_CAP, "an unbounded range is capped, so the window does not stall");
    assert_eq!(listed_entries(&limits, 3), 0, "a table the shader declares nothing of");
    assert_eq!(listed_entries(&compute_pass_limits(None), 0), 24);
    assert!(listed_read(23, PASS_READS_LISTED));
    assert!(!listed_read(24, PASS_READS_LISTED), "past 24 only views the shader can write");
    assert!(listed_read(1 << 30, usize::MAX), "draws list reads as far as their limits go");
}

/// Whether the pass trace notes the mirror of entry `k` of the table at root `slot`: only entries
/// a submission mirrors (`NativeHost::table_span`, at least `floor`) are.
#[cfg(any(test, target_vendor = "apple"))]
fn mirror_noted(k: u64, slot: usize, binding: Option<&Binding>, floor: usize) -> bool {
    k < table_check_count(slot, binding, floor) as u64
}

#[cfg(test)]
#[test]
fn a_mirror_note_covers_only_the_entries_a_submission_mirrors() {
    assert!(mirror_noted(15, 0, None, 16));
    assert!(!mirror_noted(16, 0, None, 16), "a dispatch's entries 16..23 are listed but never mirrored");
    let b = Binding { table_entries: vec![(1, 20)], ..Binding::default() };
    assert!(mirror_noted(19, 1, Some(&b), 16));
    assert!(!mirror_noted(20, 1, Some(&b), 16));
    assert!(!mirror_noted(16, 0, Some(&b), 16), "another slot's range does not widen this one");
}

#[cfg(test)]
#[test]
fn a_mirror_note_names_entries_never_mirrored_or_mirrored_from_another_record() {
    let (a, b) = ([1u8; 12], [2u8; 12]);
    assert_eq!(mirror_note(None, Some(a)), Some(":mir=none"));
    assert_eq!(mirror_note(Some(a), Some(b)), Some(":mir=stale"));
    assert_eq!(mirror_note(Some(a), Some(a)), None);
    assert_eq!(mirror_note(Some(a), None), None);
}

/// The pass trace's name for a shader-resource view the host has no texture for: a buffer the host
/// knows (`<key>:buf`), a null resource with its view description's format and dimension
/// (`null:f<format>:dim<dimension>`, read as zeros), or anything else (`<key>:untracked`).
#[cfg(any(test, target_vendor = "apple"))]
fn untextured_srv(r: usize, buffer: bool, desc: Option<[u32; 10]>) -> String {
    match (r, desc) {
        (0, Some(d)) => format!("null:f{}:dim{}", d[0], d[1]),
        (0, None) => "null".into(),
        _ if buffer => format!("{r:#x}:buf"),
        _ => format!("{r:#x}:untracked"),
    }
}

#[cfg(target_vendor = "apple")]
#[test]
fn compatible_placed_srv_survives_until_its_replacement_is_registered() {
    let mut host = NativeHost::new(baremetal_metal::metal::Metal::new().unwrap());
    host.keep_placed_srv = true;
    let mut slot = [0u32; 8];
    let at = slot.as_mut_ptr() as u64;
    let heap = host.heap(HeapKind::Resource, at, 1).unwrap();
    let mut words = [0u32; 14];
    (words[0], words[8]) = (3, 28);
    let view = |address: u64, unordered| {
        let mut words = words;
        words[1] = address as u32;
        let mut d = [0u32; 16];
        (d[0], d[1], d[5], d[10], d[11]) = (28, 4, 1, address as u32, (address >> 32) as u32);
        if unordered {
            crate::descriptor::create_placed_uav(std::ptr::null(), &words, &d, at);
        } else {
            crate::descriptor::create_placed_srv(std::ptr::null(), &words, &d, at);
        }
        super::textures::placed_key(address, &words)
    };
    let texture = Rc::new(host.backend.create_texture(&TextureDesc::d2(Format::Rgba8Unorm, 16, 16)).unwrap());
    let old = view(0x40_0000, false);
    host.register_texture(old, &texture);
    assert!(host.mirror(at).unwrap());
    let next = view(0x50_0000, false);
    host.register_texture(next, &texture);
    host.evict_texture(next);
    assert!(!host.mirror(at).unwrap());
    assert_eq!(heap.shown(0), Some(old));
    assert_eq!(host.take_wanted(), [next]);

    // An unordered view cannot keep a read-only view in the slot.
    view(0x50_0000, true);
    assert!(!host.mirror(at).unwrap());
    assert_eq!(heap.shown(0), None);
    view(0x50_0000, false);
    host.register_texture(next, &texture);
    assert!(host.mirror(at).unwrap());
    assert_eq!(heap.shown(0), Some(next));
}

#[test]
fn the_pass_trace_names_views_without_a_texture_by_kind() {
    assert_eq!(untextured_srv(0, false, Some([34, 4, 0, 0, 0, 0, 0, 0, 0, 0])), "null:f34:dim4");
    assert_eq!(untextured_srv(0, false, None), "null");
    assert_eq!(untextured_srv(0x1000, true, None), "0x1000:buf");
    assert_eq!(untextured_srv(0x1000, false, None), "0x1000:untracked");
}

#[cfg(target_vendor = "apple")]
fn placed_info_of(address: u64, res: &[u32; 14]) -> Option<super::textures::TextureInfo> {
    crate::resource::placed_info(address, res)
}

#[cfg(not(target_vendor = "apple"))]
fn placed_info_of(_: u64, _: &[u32; 14]) -> Option<super::textures::TextureInfo> {
    None
}

/// Entries of a bound table at root `slot` to check for plain-store updates at submission:
/// at least `floor`, extended to cover any higher table entry declared or read by the bound
/// shader(s).
/// `BAREMETAL_TRACE_HEAP_SET=<frames>`: report what the heaps keep resident that no bound table has
/// named for that many frames (diagnostics; [`NativeHost::heap_set_report`]).
pub(crate) fn heap_set_trace() -> Option<u32> {
    static N: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("BAREMETAL_TRACE_HEAP_SET").ok().and_then(|v| v.trim().parse().ok()).filter(|&n| n > 0))
}

/// The entries of the table at root `slot` the shader's metadata declares (its own or its pixel
/// stage's, the larger), if it declares that table at all.
fn table_declared_count(slot: usize, binding: Option<&Binding>) -> Option<usize> {
    let slot = u8::try_from(slot).ok()?;
    let b = binding?;
    std::iter::once(b)
        .chain(b.ps.as_deref())
        .flat_map(|b| b.table_entries.iter())
        .filter(|&&(s, _)| s == slot)
        .map(|&(_, n)| n)
        .max()
}

fn table_check_count(slot: usize, binding: Option<&Binding>, floor: usize) -> usize {
    let mut count = floor;
    let Ok(slot) = u8::try_from(slot) else {
        return count;
    };
    // The binding keeps the longest range of its first slots, at least 16.
    if floor >= 16
        && super::table_reach::mode() == super::table_reach::Mode::Declared
        && let Some(n) = super::table_reach::declared(binding, slot)
    {
        return n;
    }
    if let Some(&n) = binding.and_then(|b| b.bake_meta().table_max_entries.get(usize::from(slot)))
        && floor >= 16
        && n < u16::MAX
    {
        return count.max(usize::from(n));
    }
    let mut scan = |b: &Binding| {
        for &(s, n) in &b.table_entries {
            if s == slot {
                count = count.max(n);
            }
        }
    };
    if let Some(b) = binding {
        scan(b);
        if let Some(ps) = &b.ps {
            scan(ps);
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_check_count_uses_shader_metadata_above_default() {
        assert_eq!(table_check_count(0, None, 16), 16);
        let vs = Binding {
            table_entries: vec![(0, 4), (2, 24)],
            ps: Some(Rc::new(Binding {
                table_entries: vec![(2, 30), (3, 19)],
                ..Binding::default()
            })),
            ..Binding::default()
        };
        assert_eq!(table_check_count(0, Some(&vs), 16), 16);
        assert_eq!(table_check_count(1, Some(&vs), 16), 16);
        assert_eq!(table_check_count(2, Some(&vs), 16), 30);
        assert_eq!(table_check_count(3, Some(&vs), 16), 19);
    }

    fn previous_snapshot(t: &super::super::memory::PoolTable) -> (u64, Rc<[Mapping]>, Vec<(usize, usize, u64)>) {
        let (generation, raw) = t.mappings();
        let maps: Rc<[Mapping]> = raw.iter().map(|(at, len, pool, offset)| Mapping {
            at: *at as u64, len: *len as u64, pool: pool.id,
            base: pool.base, pool_len: pool.len as u64, offset: *offset as u64,
        }).collect();
        let mut pools: Vec<_> = maps.iter().map(|m| (m.pool, m.base, m.pool_len)).collect();
        pools.sort_unstable();
        pools.dedup();
        (generation, maps, pools)
    }

    #[test]
    fn direct_gpu_snapshot_matches_old_results_and_preserves_prior_generations() {
        use super::super::memory::{PoolInfo, PoolObserver, PoolTable};
        let table = PoolTable::default();
        let check = || {
            let (g, expected, pools) = previous_snapshot(&table);
            let (generation, actual) = table.gpu_mappings();
            assert_eq!(generation, g);
            assert_eq!(actual.as_slice(), &*expected);
            assert_eq!(mapped_pools(&actual), pools);
        };
        check();
        let pool = |id| PoolInfo { id, base: 0x1000_0000 * id, len: 0x10_0000, memory_entry: None };
        for i in 0..256 {
            table.mapped(0x7000_0000 + i * 256, 192, &pool(1 + i % 3), i * 256);
        }
        check();
        let (_, saved) = table.gpu_mappings();
        table.mapped(0x7000_0010, 0x7810, &pool(4), 0);
        table.unmapped(0x7000_00f0, 32);
        check();
        table.pool_released(&pool(2));
        check();
        assert_eq!(saved.len(), 256);
        assert_eq!(saved[1].pool, 2);
    }

    #[test]
    #[ignore = "release microbenchmark comparing the same mapping snapshots"]
    fn bulk_mapping_benchmark() {
        use super::super::memory::{PoolInfo, PoolObserver, PoolTable};
        use std::{hint::black_box, time::Instant};
        for stride in [1, 256, 50_000] {
            let table = PoolTable::default();
            for i in 0..40_000usize {
                let id = 1 + i / stride % 16;
                let pool = PoolInfo { id, base: 0x1000_0000 * id, len: 0x1000_0000, memory_entry: None };
                table.mapped(0x7000_0000 + i * 4096, 4096, &pool, i * 4096);
            }
            let old = || previous_snapshot(&table);
            let new = || {
                let (g, maps) = table.gpu_mappings();
                let maps = Rc::new(maps);
                let pools = mapped_pools(&maps);
                (g, maps, pools)
            };
            let (a, b, c) = old();
            let (d, e, f) = new();
            assert_eq!((a, &b[..], c), (d, &e[..], f));
            let mut times = [vec![], vec![]];
            for n in 0..82 {
                let start = Instant::now();
                if n % 2 == 0 { black_box(old()); } else { black_box(new()); }
                times[n % 2].push(start.elapsed().as_nanos());
            }
            for t in &mut times { t.sort_unstable(); }
            println!("snapshot 40000 mappings, stride {stride}, ns old {} new {}", times[0][20], times[1][20]);
        }
    }

    /// The mappings are read from the pool table once per generation, not at every root view.
    #[test]
    fn the_mapping_list_is_read_again_only_when_the_pool_table_changes() {
        use super::super::memory::{PoolInfo, PoolObserver};
        let h = NativeHost::new(super::super::vertex_tests::Capture::default());
        let pool = PoolInfo { id: 1, base: 0x1000_0000, len: 0x10_0000, memory_entry: None };
        h.memory().mapped(0x7000_0000, 0x1_0000, &pool, 0);
        let (g, a) = h.mapping_list();
        let (_, b) = h.mapping_list();
        assert!(Rc::ptr_eq(&a, &b));
        h.memory().mapped(0x7001_0000, 0x1_0000, &pool, 0x1_0000);
        let (g2, c) = h.mapping_list();
        assert!(g2 != g && c.len() == 2);
    }

    #[test]
    fn large_page_views_use_only_edits_through_the_requested_generation() {
        use super::super::memory::{PoolInfo, PoolObserver};
        let h = NativeHost::new(super::super::vertex_tests::Capture::default());
        let n = 9000;
        let pool = PoolInfo { id: 7, base: 0x1000_0000, len: 1024 * n, memory_entry: None };
        let at = |i: usize| 0xc1_0000_0000usize + i * 1024;
        for i in 0..n { h.memory().mapped(at(i), 1024, &pool, i * 1024); }
        let (g0, first) = h.mapping_list();
        let saved = h.page_view(g0, &first);
        h.memory().mapped(at(2323), 1024, &pool, 0);
        let (g1, second) = h.mapping_list();
        h.memory().unmapped(at(8189) + 200, 42);
        let (g2, third) = h.mapping_list();
        let changed = h.page_view(g1, &second);
        let split = h.page_view(g2, &third);
        assert_eq!(&*saved.for_gpu, &*first);
        assert_eq!(&*changed.for_gpu, &*second);
        assert_eq!(&*split.for_gpu, &*third);
        assert_eq!(saved.for_gpu[2323].offset, 2323 * 1024);
        assert_eq!(changed.for_gpu[2323].offset, 0);
        assert_eq!(split.for_gpu.len(), n + 1);
        // Requesting an older snapshot cannot reuse a later generation's groups.
        assert_eq!(&*h.page_view(g0, &first).for_gpu, &*first);
    }

    #[test]
    fn mapping_list_only_updates_an_unshared_snapshot_in_place() {
        use super::super::memory::{PoolInfo, PoolObserver};
        let h = NativeHost::new(super::super::vertex_tests::Capture::default());
        let pool = PoolInfo { id: 1, base: 0x1000_0000, len: 0x10_0000, memory_entry: None };
        for i in 0..512 { h.memory().mapped(1024 * i, 1024, &pool, 1024 * i); }
        let (_, first) = h.mapping_list();
        h.memory().unmapped(0, 1024);
        let (_, second) = h.mapping_list();
        assert_eq!(first[0].at, 0);
        assert_eq!(second[0].at, 1024);
        let allocation = second.as_ptr();
        drop(second);
        h.memory().mapped(2048, 1024, &pool, 0);
        let (g, third) = h.mapping_list();
        assert_eq!(third.as_ptr(), allocation);
        assert_eq!(third[1].offset, 0);
        assert_eq!((g, (*third).clone()), h.memory().gpu_mappings());
    }

    #[test]
    fn root_view_looks_up_pool_table_without_rebuilding_mapping_list() {
        use super::super::memory::{PoolInfo, PoolObserver};
        let h = NativeHost::new(super::super::vertex_tests::Capture::default());
        let heap = h.heap(HeapKind::Resource, 0x1000, 8).unwrap();
        let pool = PoolInfo { id: 1, base: 0x1000_0000, len: 0x10_0000, memory_entry: None };
        h.memory().mapped(0x7000_0000, 0x1_0000, &pool, 0x2000);

        let (view, offset) = h.root_view(&heap, 0x7000_0180);
        assert_eq!((view, offset), (addr::pair_index(8, 1), 0x2180));
        assert!(h.maps.borrow().is_none(), "root_view should not snapshot all mappings");

        // Streaming maps another tile and bumps generation; root_view still avoids mapping_list().
        h.memory().mapped(0x7002_0000, 0x1_0000, &pool, 0x4000);
        assert_eq!(h.root_view(&heap, 0x7002_0040), (addr::pair_index(8, 1), 0x4040));
        assert_eq!(h.root_view(&heap, 0x7001_5000), (addr::pair_index(8, 0), 0));
        assert!(h.maps.borrow().is_none());
    }

    /// The user-data block is written in place, word for word what the scratch-vector form gave,
    /// and a root view's SRV, UAV and offset dwords share one pair lookup.
    #[test]
    fn translated_args_write_user_data_in_place_with_one_lookup_per_root_view() {
        use super::super::memory::{PoolInfo, PoolObserver};
        use baremetal_shader::emit::{DISPATCH_THREADS, QUAD_SAMPLE_MASK, ROOT_SRV_VIEW, ROOT_UAV_VIEW, ROOT_VIEW_OFFSET, UserData};
        use baremetal_shader::RootType;
        let h = NativeHost::new(super::super::vertex_tests::Capture::default());
        let heap = h.heap(HeapKind::Resource, 0x1000, 8).unwrap();
        let pool = PoolInfo { id: 1, base: 0x1000_0000, len: 0x10_0000, memory_entry: None };
        h.memory().mapped(0x7000_0000, 0x1_0000, &pool, 0x2000);
        let root = vec![Some(Root::View(0x7000_0180)), Some(Root::Constants(vec![7, 8]))];
        let ud = |index, slot, root, dword| UserData { index, slot, root, dword };
        let b = Binding {
            dwords: 9,
            user_data: vec![
                ud(0, 1, RootType::Constants, 1),
                ud(1, 0, RootType::Descriptor, ROOT_SRV_VIEW),
                ud(2, 0, RootType::Descriptor, ROOT_UAV_VIEW),
                ud(3, 0, RootType::Descriptor, ROOT_VIEW_OFFSET),
                ud(4, QUAD_SAMPLE_MASK, RootType::Constants, 0),
                ud(5, 0, RootType::Descriptor, 0),
                ud(6, 0, RootType::Descriptor, 1),
                ud(7, DISPATCH_THREADS, RootType::Constants, 1),
                ud(8, baremetal_shader::emit::FRAME_SECONDS, RootType::Constants, 0),
            ],
            ..Binding::default()
        };
        let mut p = Prep {
            root: RootArgs::default(),
            ps_root: None,
            bufs: vec![],
            vertex: vec![],
            index: None,
            blit: vec![],
            indirect: None,
            count: None,
            heap: None,
            heap_all_stages: 0,
            heap_all_writes: false,
            heap_ranges: (0, 0),
            heap_ranges_complete: true,
        };
        ROOT_VIEWS.with(|n| n.set(0));
        h.translated_args(&root, &b, Some(&heap), [4, 5, 6], Some(0b1010), &mut p).unwrap();
        assert_eq!(ROOT_VIEWS.with(Cell::get), 1, "one pair lookup for the root view's three dwords");
        let view = addr::pair_index(8, 1);
        let want = RootArgs::default().constants(&[8, view, view + 1, 0x2180, 0b1010, 0x7000_0180, 0, 5, super::super::exposure::step_bits()]);
        assert_eq!(p.root.0, want.0);
    }

    /// `BAREMETAL_ARGS_MEMO`: a second command binding the same root view reuses what the first
    /// resolved; another address, or a change of the pool table, resolves again.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn args_memo_reuses_a_root_view_until_its_inputs_change() {
        use super::super::memory::{PoolInfo, PoolObserver};
        use baremetal_shader::emit::{ROOT_SRV_VIEW, UserData};
        use baremetal_shader::RootType;
        let mut h = NativeHost::new(crate::native::host::mirror_tests::Recording::default());
        h.args_memo_on = true;
        let heap = h.heap(HeapKind::Resource, 0x1000, 8).unwrap();
        let mem = vec![0u8; 0x2_0000].into_boxed_slice();
        let pool = PoolInfo { id: 1, base: mem.as_ptr() as usize, len: mem.len(), memory_entry: None };
        h.memory().mapped(0x7000_0000, 0x1_0000, &pool, 0x2000);
        let b = Binding {
            dwords: 4,
            user_data: vec![UserData { index: 0, slot: 0, root: RootType::Descriptor, dword: ROOT_SRV_VIEW }],
            views: vec![(0, super::super::list::View::Cbv)],
            ..Binding::default()
        };
        let run = |a: u64| {
            let mut p = Prep {
                root: RootArgs::default(),
                ps_root: None,
                bufs: vec![],
                vertex: vec![],
                index: None,
                blit: vec![],
                indirect: None,
                count: None,
                heap: None,
                heap_all_stages: 0,
                heap_all_writes: false,
                heap_ranges: (0, 0),
                heap_ranges_complete: true,
            };
            ROOT_VIEWS.with(|n| n.set(0));
            h.translated_args(&[Some(Root::View(a))], &b, Some(&heap), [1; 3], None, &mut p).unwrap();
            (ROOT_VIEWS.with(Cell::get), p.root.0.clone())
        };
        let (first, args) = run(0x7000_0180);
        assert_eq!(first, 1);
        assert_eq!(run(0x7000_0180), (0, args.clone()), "the same root view is not looked up again");
        assert_eq!(run(0x7000_0240).0, 1, "another address is");
        h.memory().mapped(0x7002_0000, 0x1_0000, &pool, 0x1_0000);
        assert_eq!(run(0x7000_0180), (1, args), "a change of the pool table is looked up again");
    }

    #[test]
    fn a_pool_view_resolves_without_rebuilding_the_mapping_list() {
        use super::super::memory::{PoolInfo, PoolObserver};
        let h = NativeHost::new(super::super::vertex_tests::Capture::default());
        let mem = vec![0u8; 0x2_0000].into_boxed_slice();
        let base = mem.as_ptr() as usize;
        let pool = PoolInfo { id: 1, base, len: mem.len(), memory_entry: None };
        h.memory().mapped(0x7000_0000, 0x1_0000, &pool, 0x2000);

        let (_, ptr, _) = h.resolve_pool_followed(0x7000_0180, 16).unwrap().expect("mapped");
        assert_eq!(ptr as usize, base + 0x2180);
        assert!(h.maps.borrow().is_none(), "a resolve should not snapshot all mappings");

        // Streaming maps another range and changes the generation: the next resolve finds it,
        // still without a snapshot, and an address in neither range resolves to nothing.
        h.memory().mapped(0x7002_0000, 0x1_0000, &pool, 0x1_0000);
        let (_, ptr, _) = h.resolve_pool_followed(0x7002_0040, 16).unwrap().expect("mapped");
        assert_eq!(ptr as usize, base + 0x1_0040);
        assert!(h.resolve_pool_followed(0x7001_5000, 16).unwrap().is_none());
        // A view running past its mapping goes to the multi-mapping resolver.
        assert!(h.resolve_pool_followed(0x7000_fff8, 16).unwrap().is_none());
        assert!(h.maps.borrow().is_none());
    }

    /// The pools of a mapping list whichever way they are gathered, and the time of a list as a
    /// town's: 60,000 mappings, most of the streaming pool's pages with others' between them.
    #[test]
    fn pools_of_the_mappings_are_the_same_seen_or_sorted() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let maps: Vec<Mapping> = (0..60_000u64)
            .map(|i| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let pool = if seed % 5 < 3 { 20 } else { (seed >> 9) as usize % 41 };
                Mapping { at: i << 17, len: 1 << 16, pool, base: pool << 30, pool_len: 1 << 29, offset: (seed >> 20) % 8192 << 16 }
            })
            .collect();
        let time = |f: fn(&[Mapping]) -> Vec<(usize, usize, u64)>| {
            let t = std::time::Instant::now();
            (0..20).for_each(|_| { std::hint::black_box(f(std::hint::black_box(&maps))); });
            t.elapsed().as_secs_f64() * 50.0
        };
        assert_eq!(mapped_pools_seen(&maps), mapped_pools_sorted(&maps));
        assert_eq!(mapped_pools_seen(&[]), mapped_pools_sorted(&[]));
        println!("ms a list: sorted {:.3}, seen {:.3}", time(mapped_pools_sorted), time(mapped_pools_seen));
    }

    #[test]
    fn twin_copies_before_fast_matches_legacy() {
        let mut h = NativeHost::new(crate::native::host::mirror_tests::Recording::default());
        let desc = TextureDesc {
            render_target: true,
            unordered_access: true,
            ..TextureDesc::d2(Format::D32Float, 16, 16)
        };
        let depth = h.texture(&desc).unwrap();
        let other = h.texture(&TextureDesc::d2(Format::R32Float, 16, 16)).unwrap();
        let twin = Rc::new(Twin::new(&h.backend, &depth, &desc).unwrap());
        let plane = twin.planes[0].texture.clone();
        h.twins.borrow_mut().insert(101, Some(twin.clone()));
        // Cross a page boundary in a sparse heap with old, now-empty pages.
        let page = crate::descriptor::paged::PAGE;
        let start = page - 8;
        let heap = h.heap(HeapKind::Resource, 0x1000, page * 128).unwrap();
        for i in 2..128 {
            let index = i * page;
            heap.twin_uavs.borrow_mut().insert(index, 101);
            heap.twin_uavs.borrow_mut().remove(&index);
        }
        heap.depth_srvs.borrow_mut().insert(start + 2, 101);
        heap.twin_srvs.borrow_mut().insert(start + 4, 101);
        heap.twin_uavs.borrow_mut().insert(start + 20, 101);
        heap.twin_uavs.borrow_mut().insert(start + 25, 101); // Outside both bound ranges.
        let pso = Rc::new(ComputePso {
            pso: (),
            threads: [1, 1, 1],
            binding: Some(Binding { table_entries: vec![(0, 24)], ..Binding::default() }),
        });
        let c0 = Cmd::Dispatch {
            pso: pso.clone(),
            root: vec![Some(Root::Table(heap.clone(), start))],
            heaps: (Some(heap.clone()), None),
            groups: [1, 1, 1],
            threads: [u32::MAX; 3],
            indirect: None,
            count: None,
            records: (0, 1),
        };
        let c1 = Cmd::Clear { color: Some((plane.clone(), [0.0; 4])), depth: None, rects: None };
        let c2 = Cmd::Clear { color: None, depth: Some((depth.clone(), Some(1.0), None)), rects: None };
        let c3 = Cmd::CopyTexture {
            src: depth.clone(),
            src_mip: 0,
            src_slice: 0,
            src_origin: [0; 3],
            size: [16, 16, 1],
            dst: other,
            dst_mip: 0,
            dst_slice: 0,
            dst_origin: [0; 3],
        };
        let c4 = Cmd::Dispatch {
            pso,
            root: vec![Some(Root::Table(heap, start + 1))],
            heaps: (None, None),
            groups: [1, 1, 1],
            threads: [u32::MAX; 3],
            indirect: None,
            count: None,
            records: (0, 1),
        };
        let cmds = [&c0, &c1, &c2, &c3, &c4];
        let mut cut_legacy = vec![false; cmds.len()];
        h.twin_fast = super::super::command_verify::PrepMode::Off;
        let pre_legacy = h.twin_copies_before(&cmds, &mut cut_legacy);
        let newer_legacy = twin.newer.get();
        let copies_legacy = h.twin_copies();

        twin.newer.set(twin::DEPTH);
        h.twin_copies.set(0);
        let mut cut_fast = vec![false; cmds.len()];
        h.twin_fast = super::super::command_verify::PrepMode::On;
        let pre_fast = h.twin_copies_before(&cmds, &mut cut_fast);
        assert_eq!(cut_fast, cut_legacy);
        assert_eq!(twin.newer.get(), newer_legacy);
        assert_eq!(h.twin_copies(), copies_legacy);
        assert_eq!(pre_fast.len(), pre_legacy.len());
        for (a, b) in pre_fast.iter().zip(&pre_legacy) {
            assert_eq!(a.len(), b.len());
            for ((ta, da, wa), (tb, db, wb)) in a.iter().zip(b) {
                assert!(Rc::ptr_eq(ta, tb) && da == db && wa == wb);
            }
        }

        twin.newer.set(twin::DEPTH);
        h.twin_copies.set(0);
        let mut cut_verify = vec![false; cmds.len()];
        h.twin_fast = super::super::command_verify::PrepMode::Verify;
        let pre_verify = h.twin_copies_before(&cmds, &mut cut_verify);
        assert_eq!(cut_verify, cut_legacy);
        assert_eq!(twin.newer.get(), newer_legacy);
        assert_eq!(h.twin_copies(), copies_legacy);
        assert_eq!(pre_verify.len(), pre_legacy.len());
    }
}

#[cfg(test)]
#[path = "mirror_tests.rs"]
pub(super) mod mirror_tests;

#[cfg(test)]
#[path = "table_life_tests.rs"]
mod table_life_tests;

#[cfg(test)]
#[path = "table_study.rs"]
mod table_study;

#[cfg(test)]
#[path = "table_town_study.rs"]
mod table_town_study;

/// With windows, the length of the chunks of a pool that shaders computing addresses are given
/// views of ([`addr::Pairs::chunked`]) and that are live or not ([`super::live`]):
/// `BAREMETAL_POOL_CHUNK_MB`, a power of two, 64 unless set. A live chunk is pinned whole, so
/// shorter pins less; but there are 255 pairs. At 64 MiB the title's pools (7.7 GiB, the largest
/// 3,977 MiB) take 156 for the table if every chunk is live, and one more for each chunk with a
/// root view in its second half. Should they run out, `addr` says so once ("every title memory
/// view pair is taken") and 128 is the value to set.
/// `BAREMETAL_POOL_PAIRS=graphics`: of the chunks that hold data, shaders that compute addresses
/// get views only of memory the title mapped for the GPU ([`super::cpu_kind::gpu_access`]).
/// `BAREMETAL_POOL_PAIRS=pages`: a view is over a run of pages the GPU can reach, in a chunk
/// that holds data, and not over the chunk ([`super::regions`]); commands are given the runs'
/// buffers, and a heap has room for 65,535 pairs ([`addr::PAIRS_BY_PAGE`]).
fn graphics_pairs() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| pairs_asked("graphics"))
}

/// `BAREMETAL_POOL_PAGES_HIDE`: whether pages the title mapped for the CPU only, and pages only
/// a pager's own view shows, go without a view. Both unless the switch names fewer.
fn pages_hidden() -> (bool, bool) {
    static HIDE: std::sync::OnceLock<(bool, bool)> = std::sync::OnceLock::new();
    *HIDE.get_or_init(|| hidden(baremetal_core::switches::POOL_PAGES_HIDE.var().ok().as_deref()))
}

/// [`pages_hidden`] for the switch's value `asked`.
fn hidden(asked: Option<&str>) -> (bool, bool) {
    match asked {
        None => (true, true),
        Some(v) => (v.split(',').any(|w| w.trim() == "cpu"), v.split(',').any(|w| w.trim() == "free")),
    }
}

/// Whether `BAREMETAL_POOL_PAIRS` names `what` (its values can be joined by commas:
/// `graphics,commands`).
fn pairs_asked(what: &str) -> bool {
    baremetal_core::switches::POOL_PAIRS.var().is_ok_and(|v| v.split(',').any(|w| w.trim() == what))
}

fn pair_chunk() -> u64 {
    chunk_bytes(baremetal_core::switches::POOL_CHUNK_MB.var().ok().as_deref())
}

/// [`pair_chunk`] for the switch's value `asked`: between 1 MiB and 2 GiB, 64 MiB otherwise.
fn chunk_bytes(asked: Option<&str>) -> u64 {
    let mib = asked.and_then(|v| v.trim().parse::<u64>().ok()).filter(|n| (1..=2048).contains(n)).unwrap_or(64);
    mib.next_power_of_two() << 20
}

#[cfg(test)]
#[test]
fn the_pair_chunk_is_64_mib_unless_asked() {
    assert_eq!(chunk_bytes(None), 64 << 20);
    assert_eq!(chunk_bytes(Some("128")), 128 << 20);
    assert_eq!(chunk_bytes(Some("100")), 128 << 20);
    assert_eq!(chunk_bytes(Some("0")), 64 << 20);
    assert_eq!(chunk_bytes(Some("4096")), 64 << 20);
    assert_eq!(chunk_bytes(Some("x")), 64 << 20);
}

/// `BAREMETAL_POOL_WINDOW_MB=<n>`: the length in MiB of the windows title pools are wrapped by
/// ([`NativeHost::pool_buffer`]), taken up to a power of two; 0: whole pools. Unset: 32 on a
/// phone, where what the GPU pins is what the system runs out of, and whole pools elsewhere.
fn pool_window_bytes() -> usize {
    let asked = baremetal_core::switches::POOL_WINDOW_MB.var().ok();
    window_bytes(asked.as_deref(), cfg!(target_os = "ios"))
}

/// [`pool_window_bytes`] for the switch's value `asked` on a phone or not.
fn window_bytes(asked: Option<&str>, phone: bool) -> usize {
    const PHONE: usize = 32;
    let mib = match asked.map(str::trim) {
        Some(v) if !v.is_empty() => v.parse::<usize>().unwrap_or(if phone { PHONE } else { 0 }),
        _ if phone => PHONE,
        _ => 0,
    };
    if mib == 0 { 0 } else { mib.min(1 << 20).next_power_of_two() << 20 }
}

#[cfg(test)]
#[test]
fn the_pool_window_is_32_mib_on_a_phone_and_none_elsewhere_unless_asked() {
    assert_eq!(window_bytes(None, true), 32 << 20);
    assert_eq!(window_bytes(None, false), 0);
    assert_eq!(window_bytes(Some("0"), true), 0);
    assert_eq!(window_bytes(Some(" 16 "), false), 16 << 20);
    assert_eq!(window_bytes(Some("24"), true), 32 << 20);
    assert_eq!(window_bytes(Some(""), true), 32 << 20);
    assert_eq!(window_bytes(Some("many"), true), 32 << 20);
    assert_eq!(window_bytes(Some("many"), false), 0);
}

/// Bytes of a heap's view-stride table: a stride and an image metadata word for every index a
/// shader can compute (`HEAP_VIEWS`), and with the heap kind guard a view-kind word too
/// (`baremetal_shader::emit::VIEW_KINDS`).
pub(super) fn table_bytes(kind_guard: bool) -> usize {
    baremetal_shader::emit::HEAP_VIEWS as usize * if kind_guard { 12 } else { 8 }
}
