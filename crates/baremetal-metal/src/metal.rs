//! `ComputeBackend` on Metal: `MTLCommandQueue`s, `MTLSharedEvent` fences, DXIL through the Metal
//! Shader Converter, dispatch with a top-level argument buffer at slot 2 over zero-copy memory.

use crate::backend::{ComputeBackend, RootLayout, Submission};
use crate::msc::Msc;
use crate::resources::GraphicsBackend;
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_foundation::{NSString, NSURL};
use objc2_metal::*;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};

type Dev = Retained<ProtocolObject<dyn MTLDevice>>;

pub struct Metal {
    pub(crate) dev: Dev,
    /// Opened at creation when installed; shader compilation reports the error if absent.
    pub(crate) msc: Result<std::sync::Arc<Msc>, String>,
    /// Heap residency by `MTLResidencySet` (macOS 15+); off = `useResource` per encoder.
    pub(crate) residency_sets: bool,
    /// The title's pool buffers in one set on every queue too (`BAREMETAL_METAL_RESIDENCY_SETS=1`);
    /// off = named by the encoders that use them.
    pub(crate) pool_sets: bool,
    /// `pool-relief`: under memory pressure the pool set's idle members leave it (`pool_relief`).
    pub(crate) pool_relief: bool,
    /// What a heap's residency set may hold ([`crate::dense::SetLimit`], from the device's memory).
    pub(crate) set_limit: crate::dense::SetLimit,
    /// The set of the title's pool buffers, made when the first one is.
    pool_set: std::cell::RefCell<Option<Retained<ProtocolObject<dyn MTLResidencySet>>>>,
    /// Textures resident before the heap entries that show them.
    pub(crate) ahead: crate::ahead::Ahead,
    /// What the encoders did to make buffers resident, for the tests and the frame line.
    pub(crate) counts: std::cell::Cell<ResidencyCounts>,
    /// Compiled pipelines kept across runs, opened at the first pipeline (when the cache folder is set).
    pub(crate) archive: std::cell::OnceCell<Option<std::sync::Arc<crate::archive::Archive>>>,
    /// Compute pipelines being made on threads of their own (`create_compute_pipeline_within`),
    /// by their DXIL and layout.
    compiling: Compiling<(u64, Result<ComputeState, String>)>,
    /// Only initialized when the background compute worker uses this device.
    warm_compute: std::cell::OnceCell<std::sync::Arc<WarmStates>>,
    warm_last: std::cell::Cell<crate::ready_compute::Counts>,
    warm_used: std::cell::Cell<usize>,
    /// As `compiling`, the render and mesh pipelines (`create_render_pipeline_within`).
    pub(crate) compiling_render: Compiling<Result<(crate::gfx::RenderState, Option<crate::gfx::MeshDispatch>), String>>,
    /// `BAREMETAL_TRACE_GPU_FAILS`: label command buffers and encoders, report failures with them.
    pub(crate) trace_fails: bool,
    /// Whether traced command buffers are also made with encoder execution status: not with
    /// `BAREMETAL_TRACE_GPU_FAILS=names`, which keeps the labels and reports without changing how
    /// the GPU runs the work (the status option hid a hang that untraced runs showed).
    pub(crate) encoder_status: bool,
    /// An explicit command-buffer pass limit, including 0 for no limit.
    passes_per_buffer: Option<usize>,
    frame_overlap: bool,
    /// `BAREMETAL_METAL_REQUEST_RESIDENCY=1`: each heap's set asks to stay resident between the
    /// command buffers that use it (`requestResidency` after each commit), instead of being made
    /// resident again for each one.
    pub(crate) request_residency: bool,
    /// Command buffers `submit_passes` committed.
    pub(crate) committed: std::cell::Cell<u64>,
    /// Pipeline state pointer to name, kept only when tracing.
    pub(crate) trace_enc: std::cell::RefCell<Vec<String>>,
    /// Tracing: the gate buffers of the indirect dispatches encoded since the last commit.
    pub(crate) trace_args: std::cell::RefCell<crate::gate_trace::Records>,
    pub(crate) ambient: std::cell::RefCell<crate::gfx::ambient::Ambient>,
    /// What `BAREMETAL_OWN_LIGHT` has compiled and made.
    pub(crate) own: std::cell::RefCell<crate::gfx::own_pass::Own>,
    /// `BAREMETAL_UPSCALER=9-check`'s MetalFX candidates (#745).
    pub(crate) metalfx: std::cell::RefCell<crate::gfx::metalfx_check::Check>,
    /// `BAREMETAL_UPSCALER=9`'s MetalFX scaler (#745).
    pub(crate) metalfx_upscale: std::cell::RefCell<crate::gfx::metalfx_upscale::Upscale>,
    pub(crate) pipe_names: std::cell::RefCell<std::collections::HashMap<usize, String>>,
    /// `BAREMETAL_PASS_TIMING=1`: GPU time per pass (`pass_timing.rs`).
    pub(crate) pass_timing: Option<crate::pass_timing::PassTiming>,
    /// The sample buffer of the command buffer `submit_passes` is encoding, when timed.
    pub(crate) samples: std::cell::RefCell<Option<crate::pass_timing::Samples>>,
    /// The kernel that gates `ExecuteIndirect` records by a count (`gfx.rs`), made at first use.
    pub(crate) gate:
        std::cell::OnceCell<Result<Retained<ProtocolObject<dyn MTLComputePipelineState>>, String>>,
    /// The kernel that gates a render pass's records at once (`Metal::encode_gates`).
    pub(crate) gates:
        std::cell::OnceCell<Result<Retained<ProtocolObject<dyn MTLComputePipelineState>>, String>>,
    pub(crate) guest: crate::gfx::guest::Translator,
    /// Gate dispatches encoded so far ([`Self::gate_dispatches`]).
    pub(crate) gate_dispatches: std::cell::Cell<u64>,
    /// `BAREMETAL_TRACE_GATE=1`: the gates of dispatch records also keep, in this shared buffer, the
    /// largest record each let run and each stopped (`gfx.rs`, `GATE`), logged once a second.
    #[allow(clippy::type_complexity)]
    pub(crate) gate_stats: Option<(Retained<ProtocolObject<dyn MTLBuffer>>, std::cell::Cell<f64>)>,
    /// `BAREMETAL_TRACE_GATE=1`: the dispatches encoded since the last commit (`gfx.rs`, `CB_PIPES`).
    pub(crate) cb_pipes: std::cell::RefCell<Vec<crate::gfx::CbDispatch>>,
    /// `BAREMETAL_TRACE_GATE=1`: what the host said each fill about to be encoded writes, by the
    /// fill's pointer (`ComputeBackend::note_fill`), and the fills encoded since the last commit.
    pub(crate) fill_notes: std::cell::RefCell<std::collections::HashMap<usize, String>>,
    pub(crate) cb_fills: std::cell::RefCell<Vec<String>>,
    /// What heaps let go (resources, views, and dropped heaps), kept until the command buffers
    /// made before have finished, with the work mark then (`gfx.rs`, `Metal::keep_until_done`).
    pub(crate) kept_until_done: crate::gfx::KeptQueue,
    pub(crate) compute_pool_ranges: crate::gfx::compute_dependencies::PoolRanges,
    /// Every sampler made, by descriptor: a heap entry holds only the sampler's ID, which Metal
    /// hands to a new sampler once the old one is freed. Few distinct descriptors exist.
    #[allow(clippy::type_complexity)]
    pub(crate) samplers: std::cell::RefCell<
        Vec<(crate::resources::SamplerDesc, Retained<ProtocolObject<dyn MTLSamplerState>>)>,
    >,
    /// The depth-stencil state of a default descriptor, bound by a render encoder when a draw
    /// without one follows a draw with one (`gfx.rs`): made here, so encoding allocates none.
    pub(crate) default_depth: crate::gfx::DepthState,
    /// `BAREMETAL_TEXBUF_WINDOW=1`: read-only typed views that start in the same window of 256
    /// elements share one texture buffer (`write_typed_buffer`).
    pub(crate) texbuf_window: bool,
    /// The bound over the textures typed views are shown through ([`Buffer::views`]).
    pub(crate) buffer_views: std::cell::RefCell<crate::buffer_views::AllViews>,
    /// What Metal answered for each pixel format's texture buffer alignment, a constant of the
    /// device that `write_typed_buffer` needs for every typed view (`texbuf_alignment`).
    pub(crate) texbuf_alignments: std::cell::RefCell<Vec<(MTLPixelFormat, usize)>>,
    /// Whether the shaders this host runs add a typed view's element offset to their typed
    /// indices ([`Msc::converts_unaligned_typed`]): `write_typed_buffer` gives a view that
    /// starts inside a 16-byte unit a texture from the unit's start only then. Without it the
    /// shader reads and writes the elements before the view's own. That is so on a phone,
    /// whose libraries are converted on a PC by a converter that has no such switch.
    pub(crate) unaligned_typed: bool,
}

/// Whether a typed view that starts `skip_bytes` inside its texture buffer's alignment is
/// shown through a texture that starts at the alignment, with the view's element offset in
/// the entry: for a whole number of elements that the entry's eight bits hold, and not for a
/// view shaders can write where they do not add that offset (`adds_offset`). Such a shader
/// indexes from the texture's start, so it would store the view's first elements over the
/// bytes before the view, which are someone else's. (A phone's run ended on a list link in
/// title memory whose low bytes held a 1, in the frame a 16-bit view two bytes into its unit
/// first came into use; that this was such a store is not shown.) Else the entry is a raw
/// one, whose typed loads read 0 and whose typed stores are lost.
///
/// shortcut: a view shaders only read is still shown where they do not add the offset, and
/// they then read the elements before the view's own (wrong, as every phone run so far, and
/// harmless to memory). Right is a shader that adds the offset itself.
pub(crate) fn typed_view_fits(adds_offset: bool, writable: bool, skip_bytes: usize, elem_bytes: usize) -> bool {
    (adds_offset || !writable) && skip_bytes.is_multiple_of(elem_bytes) && skip_bytes / elem_bytes <= 255
}

/// `BAREMETAL_TEXBUF_WINDOW` as asked, but off (with a log line) when the converter does not
/// convert typed buffers with unaligned-typed support (`BAREMETAL_MSC_UNALIGNED_TYPED=0`, or a
/// converter without the symbol): the shader would then ignore the element offset the shared
/// texture relies on, and read the wrong elements of almost every typed view.
fn texbuf_window_on(asked: bool, unaligned_typed: bool) -> bool {
    if asked && !unaligned_typed {
        tracing::warn!("BAREMETAL_TEXBUF_WINDOW is off: the converter has no unaligned typed buffers (MSC_UNALIGNED_TYPED)");
    }
    asked && unaligned_typed
}

fn pass_limit(explicit: Option<usize>, overlap: bool, passes: usize) -> usize {
    explicit.unwrap_or_else(|| {
        // One extra commit at most. Keep short submissions batched (#23).
        if overlap && passes >= 16 { passes.div_ceil(2) } else { 0 }
    })
}

#[test]
fn frame_overlap_splits_only_long_submissions_once() {
    assert_eq!(pass_limit(None, false, 32), 0);
    assert_eq!(pass_limit(None, true, 15), 0);
    assert_eq!(pass_limit(None, true, 16), 8);
    assert_eq!(pass_limit(None, true, 17), 9);
    assert_eq!(pass_limit(Some(0), true, 32), 0);
    assert_eq!(pass_limit(Some(4), true, 32), 4);
}

type ComputeState = Retained<ProtocolObject<dyn MTLComputePipelineState>>;
/// Pipelines a `pipeline-compile` thread is making or has made, by what they are made of.
pub(crate) type Compiling<T> =
    std::cell::RefCell<std::collections::HashMap<[u8; 32], (std::sync::mpsc::Receiver<crate::archive::Sendable<T>>, std::sync::Arc<CompileDone>)>>;

/// Seconds since the first `Metal::new` (about process start), for the failure trace.
pub(crate) fn since_start() -> f64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_secs_f64()
}

/// Keep the watchdog marker live only while the heap's driver call is outstanding.
pub(crate) fn heap_publish(
    set: &ProtocolObject<dyn MTLResidencySet>,
    gone_run: bool,
    adds: u64,
    removes: u64,
    measured: Option<u64>,
) {
    residency_timed("heap_commit", Some(set), || {
        let _active = crate::heap_commit::begin(gone_run, adds, removes, measured);
        set.commit();
    });
}

/// `BAREMETAL_TRACE_RESIDENCY=1`: times residency-set calls and command buffer commits. Each call over
/// 50 ms is logged at once; once a second a summary gives count, total and longest per kind, with
/// the bytes and allocations of the last set seen. Lines up the host's calls with wired memory (#79).
pub(crate) fn residency_timed<R>(
    what: &'static str,
    set: Option<&ProtocolObject<dyn MTLResidencySet>>,
    f: impl FnOnce() -> R,
) -> R {
    use std::collections::BTreeMap;
    use std::sync::Mutex;
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    #[allow(clippy::type_complexity)]
    static SUM: Mutex<(f64, BTreeMap<&'static str, (u64, f64, f64)>, u64, usize)> = Mutex::new((0.0, BTreeMap::new(), 0, 0));
    if !*ON.get_or_init(|| baremetal_core::env_on("BAREMETAL_TRACE_RESIDENCY")) {
        return f();
    }
    let t = std::time::Instant::now();
    let r = f();
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    let size = set.map(|s| (s.allocatedSize(), s.allocationCount()));
    if ms > 50.0 {
        tracing::warn!(what, ms, t = since_start(), set_mb = size.map(|s| s.0 >> 20), allocations = size.map(|s| s.1), "residency: slow call");
    }
    let mut g = SUM.lock().unwrap();
    let e = g.1.entry(what).or_default();
    e.0 += 1;
    e.1 += ms;
    e.2 = e.2.max(ms);
    if let Some((b, n)) = size {
        (g.2, g.3) = (b, n);
    }
    let now = since_start();
    if now - g.0 >= 1.0 {
        let kinds = g.1.iter().map(|(k, (n, tot, max))| format!("{k} {n}x {tot:.0}/{max:.0}ms")).collect::<Vec<_>>().join(", ");
        tracing::info!(t = now, set_mb = g.2 >> 20, allocations = g.3, "residency: last {:.1} s: {kinds}", now - g.0);
        g.0 = now;
        g.1.clear();
    }
    r
}

/// Counters of residency work.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct ResidencyCounts {
    /// Descriptor entries actually written (identical entries do not count).
    pub entry_writes: u64,
    /// Heap-set `addAllocation` calls, including the heap buffer at creation.
    pub set_adds: u64,
    /// Heap-set `removeAllocation` calls (excludes Drop's `removeAllAllocations`).
    pub set_removes: u64,
    /// `useResource` calls on title buffers (compute, render and blit encoders).
    pub use_resource: u64,
    /// Resources named to encoders for descriptor heaps without sets.
    pub heap_resources: u64,
    /// The most entries naming a resource, and the most distinct allocations they name, seen in
    /// one heap named to an encoder.
    pub heap_entries: u64,
    pub heap_allocations: u64,
    /// The most bytes one heap's set held when it was committed (the heap buffer and everything
    /// its entries name: resident while a command buffer that uses the heap runs).
    pub heap_set_bytes: u64,
    /// Buffers added to the pool set.
    pub added: u64,
    /// Queues the pool set was added to.
    pub queues: u64,
    /// `requestResidency` calls on heaps' sets (`BAREMETAL_METAL_REQUEST_RESIDENCY`).
    pub requests: u64,
}

impl Metal {
    /// Whether residency sets are in use (macOS 15 and later, unless switched off).
    pub fn residency_sets(&self) -> bool {
        self.residency_sets
    }

    /// How many dispatches have gated `ExecuteIndirect` records so far: one for each record of a
    /// compute pass, one for all the records of a render pass.
    pub fn gate_dispatches(&self) -> u64 {
        self.gate_dispatches.get()
    }

    pub fn residency_counts(&self) -> ResidencyCounts {
        self.counts.get()
    }

    pub(crate) fn count(&self, f: impl FnOnce(&mut ResidencyCounts)) {
        let mut c = self.counts.get();
        f(&mut c);
        self.counts.set(c);
    }
}

/// Library file names are unique per process, not per backend: Metal keeps libraries by URL.
static LIBRARIES: AtomicU64 = AtomicU64::new(0);

/// Metal command queues this process made ([`queue_made`]).
static QUEUES: AtomicU64 = AtomicU64::new(0);

/// Command queues made in this process so far. The run that hung a 16 GB Mac's GPU (#20) was a
/// test binary that had made 80 queues within half a second.
pub fn queues_made() -> u64 {
    QUEUES.load(Ordering::Relaxed)
}

/// Counts one command queue made; from 64 on, warns at each power of two, since a game run makes
/// a handful and only parallel tests have come near 80.
pub(crate) fn queue_made() {
    let n = QUEUES.fetch_add(1, Ordering::Relaxed) + 1;
    if n >= 64 && n.is_power_of_two() {
        tracing::warn!(queues = n, "Metal command queues made in this process");
    }
}

pub struct Queue(
    pub(crate) Retained<ProtocolObject<dyn MTLCommandQueue>>,
    /// Whether the host orders its work: residency sets are in use (the heaps' own, and the
    /// pool's once it was added to the queue).
    pub(crate) std::cell::Cell<bool>,
    /// With sets, encoders no longer name what they reach through a heap or by address, and
    /// Metal's hazard tracking cannot see those accesses: command buffers wait for the one before
    /// through this event (and encoders within one through a fence), counted by `.3`; or, with
    /// `BAREMETAL_ORDER_ENCODERS=2`, through the queue's fence alone and no event wait
    /// (`gfx::order_chain::by_event`).
    /// A shared event, so that a command buffer the GPU fails can still be paid on the CPU.
    /// Without sets it counts only submissions that held their signals behind fills Metal would
    /// not re-encode, which the CPU pays (`submit_passes`, #478).
    pub(crate) Retained<ProtocolObject<dyn MTLSharedEvent>>,
    pub(crate) std::cell::Cell<u64>,
    /// With `BAREMETAL_QUEUE_DONE_WAITS=1` (off: the phone's Metal already runs a queue's command
    /// buffers in order, and its watchdog fails ones parked on an event wait behind a long one,
    /// `fill_order::chained`), an unordered queue's done event: each command buffer, at its end, waits for the one
    /// before it to have raised it, then raises it to its own count (`.5`), so it is raised in
    /// queue order and a value reached means every command buffer up to it has finished. The
    /// title's fence signals go between that wait and the raise: on the console a queue's signal
    /// follows every earlier command buffer of the queue, and Metal promises an event signal only
    /// after the work encoded before it in its own command buffer. A signal raised while an
    /// earlier command buffer still ran told the title that work was done; the title then hands
    /// the pages it used to something else (it recycles physical pages once the GPU is done with
    /// them), and the earlier work's late stores land there. With the queue ordered (`.1`), the
    /// order event (`.2`) does this, and more.
    pub(crate) Retained<ProtocolObject<dyn MTLSharedEvent>>,
    pub(crate) std::cell::Cell<u64>,
    /// `BAREMETAL_ORDER_ENCODERS=2`: the fence that chains the queue's encoders across its command
    /// buffers (`gfx::order_chain`).
    pub(crate) crate::gfx::QueueChain,
);
pub struct Fence(
    /// Initial shared event (kept for Epoch 0 and direct `Owed` test helpers).
    #[allow(dead_code)]
    pub(crate) Retained<ProtocolObject<dyn MTLSharedEvent>>,
    std::sync::Mutex<FenceState>,
);

struct FenceEpoch {
    event: Retained<ProtocolObject<dyn MTLSharedEvent>>,
    /// `0` for CPU-initialised epochs (`raw == value`); `1` for GPU-rewound epochs (`raw == 0`
    /// until the command buffer signals `first_target + 1`).
    offset: u64,
    first_target: u64,
    last_target: u64,
    waiters: Vec<u64>,
}

impl FenceEpoch {
    fn landed_value(&self) -> Option<u64> {
        let raw = self.event.signaledValue();
        if raw < self.offset {
            return None;
        }
        if raw >= (1 << 62) {
            return Some(self.last_target);
        }
        Some(raw - self.offset)
    }
}

struct FenceState {
    epochs: std::collections::VecDeque<FenceEpoch>,
    /// `(event, raw, want)` from superseded epochs whose waiters still wait on `event`.
    carry_waiters: Vec<(Retained<ProtocolObject<dyn MTLSharedEvent>>, u64, u64)>,
}

impl FenceState {
    fn gc_and_completed(&mut self) -> u64 {
        let mut landed_idx = 0;
        let mut current = 0;
        for (i, ep) in self.epochs.iter().enumerate() {
            if let Some(v) = ep.landed_value() {
                landed_idx = i;
                current = v;
            }
        }
        if landed_idx > 0 {
            self.epochs.drain(..landed_idx);
        }
        self.carry_waiters
            .retain(|(ev, raw, _)| ev.signaledValue() < *raw);
        current
    }

    fn retire_active_waiters(&mut self) {
        if let Some(ep) = self.epochs.back_mut() {
            let offset = ep.offset;
            for want in ep.waiters.drain(..) {
                let raw = want.saturating_add(offset);
                if ep.event.signaledValue() < raw {
                    self.carry_waiters.push((ep.event.clone(), raw, want));
                }
            }
        }
    }
}

impl Fence {
    pub(crate) fn new(
        event: Retained<ProtocolObject<dyn MTLSharedEvent>>,
        initial: u64,
    ) -> Fence {
        event.setSignaledValue(initial);
        let mut epochs = std::collections::VecDeque::with_capacity(2);
        epochs.push_back(FenceEpoch {
            event: event.clone(),
            offset: 0,
            first_target: initial,
            last_target: initial,
            waiters: Vec::new(),
        });
        Fence(
            event,
            std::sync::Mutex::new(FenceState {
                epochs,
                carry_waiters: Vec::new(),
            }),
        )
    }

    /// Returns the `(MTLSharedEvent, raw)` pairs a GPU signal of D3D12 `value` must signal,
    /// starting a fresh `MTLSharedEvent` epoch whenever `value` rewinds or repeats.
    pub(crate) fn encode_signal(
        &self,
        dev: &ProtocolObject<dyn MTLDevice>,
        value: u64,
    ) -> Result<Vec<(Retained<ProtocolObject<dyn MTLSharedEvent>>, u64)>, &'static str> {
        let mut s = self.1.lock().unwrap_or_else(|e| e.into_inner());
        s.gc_and_completed();
        let needs_new_epoch = s
            .epochs
            .back()
            .is_none_or(|ep| value <= ep.last_target);
        let mut out = Vec::with_capacity(2);
        if needs_new_epoch {
            s.retire_active_waiters();
            let ev = crate::gfx::track_event(
                dev.newSharedEvent().ok_or("newSharedEvent failed")?,
            );
            let raw = value.saturating_add(1);
            out.push((ev.clone(), raw));
            s.epochs.push_back(FenceEpoch {
                event: ev,
                offset: 1,
                first_target: value,
                last_target: value,
                waiters: Vec::new(),
            });
        } else {
            let ep = s.epochs.back_mut().unwrap();
            ep.last_target = value;
            ep.waiters.retain(|&w| w > value);
            out.push((ep.event.clone(), value.saturating_add(ep.offset)));
        }
        s.carry_waiters.retain(|(ev, raw, want)| {
            if value >= *want {
                if ev.signaledValue() < *raw {
                    out.push((ev.clone(), *raw));
                }
                false
            } else {
                ev.signaledValue() < *raw
            }
        });
        Ok(out)
    }

    /// Returns the `(MTLSharedEvent, raw)` a GPU or CPU wait for `want` must wait on, or `None`
    /// when `want` is already satisfied with no pending rewind or repeat at or below `want`.
    pub(crate) fn encode_wait(
        &self,
        want: u64,
    ) -> Option<(Retained<ProtocolObject<dyn MTLSharedEvent>>, u64)> {
        if want == 0 {
            return None;
        }
        let mut s = self.1.lock().unwrap_or_else(|e| e.into_inner());
        let current = s.gc_and_completed();
        if current >= want && s.epochs.iter().skip(1).all(|ep| ep.first_target > want) {
            return None;
        }
        let ep = s.epochs.back_mut()?;
        let raw = want.saturating_add(ep.offset);
        if ep.event.signaledValue() >= raw {
            return None;
        }
        if !ep.waiters.contains(&want) {
            ep.waiters.push(want);
        }
        Some((ep.event.clone(), raw))
    }
}
pub struct Pipeline(
    pub(crate) Retained<ProtocolObject<dyn MTLComputePipelineState>>,
    /// The shader's static samplers, which its argument buffer points at.
    pub(crate) Option<crate::gfx::StaticSamplers>,
    /// Whether the converter checks accesses against the buffer descriptor's length.
    pub(crate) bool,
);

/// A wrapped range of title memory.
pub struct Buffer {
    pub(crate) buf: Retained<ProtocolObject<dyn MTLBuffer>>,
    pub(crate) base: *const u8,
    /// Long-lived title pools can join the queue residency set. Host tables
    /// stay encoder-named so each command buffer retains their allocation.
    pub(crate) pool: bool,
    _compute_pool_range: Option<crate::gfx::compute_dependencies::PoolRange>,
    /// `buf.gpuAddress()`, asked once (0: not yet): fixed for the buffer's life, and a message
    /// send per heap entry otherwise.
    pub(crate) gpu: std::cell::Cell<u64>,
    /// The residency set it is in (so that dropping it leaves the set).
    pub(crate) resident: std::cell::RefCell<Option<Retained<ProtocolObject<dyn MTLResidencySet>>>>,
    /// Over title memory: what `BAREMETAL_WIRE_READY` keeps of its pages.
    title: Option<std::sync::Arc<crate::wire_ready::Range>>,
    /// The textures its typed views were shown through (`crate::buffer_views`).
    pub(crate) views: crate::buffer_views::Views,
}

/// Bytes of the title's pool buffers the host has let go of since launch (each [`Buffer`]'s last
/// reference), and who is told of each as it goes, with its address and bytes (the GPU host's pool
/// trace, `BAREMETAL_POOL_TRACE`): what leaves Metal's allocation, against what a policy let go.
pub static POOL_BUFFERS_FREED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static ON_POOL_BUFFER_FREED: std::sync::OnceLock<fn(usize, u64)> = std::sync::OnceLock::new();

impl Drop for Buffer {
    fn drop(&mut self) {
        if self.pool {
            crate::pool_relief::dropped(std::ptr::from_ref(self) as usize);
            let bytes = self.buf.length() as u64;
            POOL_BUFFERS_FREED.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
            if let Some(told) = ON_POOL_BUFFER_FREED.get() {
                told(std::ptr::from_ref(self) as usize, bytes);
            }
        }
        self.views.clear();
        if let Some(title) = &self.title {
            title.dropped();
        }
        if let Some(set) = self.resident.get_mut().take() {
            crate::wire_ready::left(self.title.as_ref());
            let Some(_changes) = crate::gfx::RESIDENCY.changes() else { return };
            set.removeAllocation(ProtocolObject::from_ref(&*self.buf));
            crate::wire_ready::set_commit();
            residency_timed("pool_commit", Some(&set), || set.commit());
        }
    }
}

impl Buffer {
    pub(crate) fn is_resident(&self) -> bool {
        self.resident.borrow().is_some()
    }

    /// An encoder is told of this buffer now, so its command buffer has it wired
    /// (`BAREMETAL_WIRE_READY`).
    pub(crate) fn named(&self) {
        crate::wire_ready::named(self.title.as_ref());
    }

    /// The allocation heap entries over this buffer name, raw or through a typed view of it (the
    /// key of a heap's ownership, `gfx::Heap`).
    pub fn allocation(&self) -> usize {
        allocation_of(&self.buf)
    }
}

fn allocation_of(buf: &ProtocolObject<dyn MTLBuffer>) -> usize {
    let allocation: &ProtocolObject<dyn MTLResource> = ProtocolObject::from_ref(buf);
    (allocation as *const ProtocolObject<dyn MTLResource>).cast::<()>() as usize
}

/// [`Buffer::title`] of a no-copy buffer over `[at, at + len)` (an alias: over the pools' `in_pools`),
/// whose deallocator sets `gone`.
fn title_range(
    buf: &ProtocolObject<dyn MTLBuffer>,
    at: *const u8,
    len: usize,
    in_pools: &[(usize, usize)],
    gone: Option<&std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> Option<std::sync::Arc<crate::wire_ready::Range>> {
    crate::wire_ready::made(allocation_of(buf), || crate::wire_ready::places(at as usize, len, in_pools), gone.cloned())
}

/// `MTLResidencySet` exists (macOS 15 and later).
/// Whether the system GPU runs 64-bit image atomics (an `InterlockedMax` on an R32G32_UINT
/// view): Apple8 GPUs (M2) and later. Apple7 (M1) lacks them, and pipelines that use them fail
/// at creation (#117). shortcut: the family is the test, as Apple's feature tables give it; Metal
/// has no query for the atomics themselves.
pub fn image_atomics_64() -> bool {
    static HAS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HAS.get_or_init(|| MTLCreateSystemDefaultDevice().is_some_and(|d| d.supportsFamily(MTLGPUFamily::Apple8)))
}

/// Whether the default GPU has raster order groups: pixels that overlap at a rasterizer-ordered
/// view run one after another.
pub fn raster_order_groups() -> bool {
    MTLCreateSystemDefaultDevice().is_some_and(|d| d.areRasterOrderGroupsSupported())
}

fn sets_supported(dev: &Dev) -> bool {
    dev.respondsToSelector(objc2::sel!(newResidencySetWithDescriptor:error:))
}

/// The Mac's memory in bytes (`hw.memsize`), 0 if it cannot be read.
fn physical_memory() -> u64 {
    let (mut bytes, mut len) = (0u64, size_of::<u64>());
    // SAFETY: `hw.memsize` is a 64-bit value, written into `bytes`.
    let read = unsafe {
        libc::sysctlbyname(c"hw.memsize".as_ptr(), (&raw mut bytes).cast(), &mut len, std::ptr::null_mut(), 0)
    };
    if read == 0 { bytes } else { 0 }
}

/// `(the heaps' residency sets, the pool's set on the queues)` for `BAREMETAL_METAL_RESIDENCY_SETS`
/// (`asked`) on a Mac with `memory` bytes.
///
/// What a descriptor heap names is resident through the heap's own set, given to each command
/// buffer that uses the heap, so residency follows the frame. Naming it to every encoder with
/// `useResource` instead (`0`) cost the kernel about 155 ms per drawing render pass in the title's
/// world, whose heap names 37,000 allocations. The title's pool buffers stay named by the
/// encoders that use them on Macs with at most 16 GiB (#8), even when sets are forced.
/// Adding a pool set to each queue pins title memory alongside the descriptor heaps.
///
/// Guess: the heaps' sets are safe from 32 GiB. The world's heap set holds 17 to 18 GB, more
/// than a 16 or 18 GB Mac has, and none has run it: until one has, a smaller Mac keeps
/// `useResource` unless `heap` asks for the sets.
///
/// From 48 GiB the pool's queue set is the default too (#530): named per encoder, the pool's
/// no-copy buffers over title memory are wired again for each command buffer, and once the
/// system has trimmed part of them (memory asked for elsewhere around the world's first scene
/// change) a 70pct run never recovers: about 1 GB goes in and out of residency every second and
/// the frame goes from about 270 to 360-540 ms. In the queue set they stay resident, and the GPU
/// memory in use is the same 22 GB. Guess: 32 to 47 GiB Macs keep the encoders' naming until
/// one has run the world with the set.
///
/// `pool[:<cap>[:<floor>]]`: the heaps' sets as `heap` gives them, and the pool's queue set on any
/// device, the phone included. An A/B for the world-entry stall: named per encoder, every command
/// buffer asks the kernel to wire the pool's buffers again in its submission, and the stuck
/// threads were in that submission. In the queue set they are wired once, on the host's commits.
fn residency_mode(asked: Option<&str>, supported: bool, memory: u64) -> (bool, bool) {
    match asked {
        Some("0") => (false, false),
        // `heap:<cap>[:<floor>]`: heap sets held to that many MiB (`crate::dense::SetLimit::for_switch`).
        Some(v) if v == "heap" || v.trim().starts_with("heap:") => (supported, false),
        Some(v) if v.trim() == "pool" || v.trim().starts_with("pool:") => (supported, supported),
        Some(v) if v.trim() == "pool-relief" || v.trim().starts_with("pool-relief:") => (supported, supported),
        Some(_) => (supported, supported && memory > 16 << 30),
        None => (supported && memory >= 32 << 30, supported && memory >= 48 << 30),
    }
}

impl Queue {
    /// The value the queue's order event has reached and the number of command buffers encoded
    /// with it: equal when every one of them has finished (when the host does not order, 0 and 0
    /// unless a submission held its signals, see `Queue`'s order event).
    pub fn order_state(&self) -> (u64, u64) {
        (self.2.signaledValue(), self.3.get())
    }
}

impl Metal {
    /// The system GPU and the installed converter (`BAREMETAL_MSC_DYLIB` overrides its path).
    /// Succeeds even if the converter is not installed so non-shader Metal operations still work;
    /// shader pipeline creation returns the load error instead of panicking.
    pub fn new() -> Result<Metal, String> {
        let dev = MTLCreateSystemDefaultDevice().ok_or("no Metal device")?;
        if baremetal_platform::mem::split_pool_requested() {
            baremetal_platform::mem::set_split_pool_check(crate::split_pool::check);
        }
        let pass_timing = crate::pass_timing::PassTiming::new(&dev);
        let asked = baremetal_core::switches::METAL_RESIDENCY_SETS.var().ok();
        let memory = physical_memory();
        let (residency_sets, pool_sets) = residency_mode(asked.as_deref(), sets_supported(&dev), memory);
        let pool_relief = pool_sets && asked.as_deref().is_some_and(|v| v.trim().starts_with("pool-relief"));
        crate::pool_relief::ON.store(pool_relief, std::sync::atomic::Ordering::Relaxed);
        let set_limit = crate::dense::SetLimit::for_switch(asked.as_deref(), memory);
        let cap_mb = if residency_sets && set_limit.bytes != u64::MAX { set_limit.bytes >> 20 } else { 0 };
        crate::gfx::SET_CAP_MB.store(cap_mb, std::sync::atomic::Ordering::Relaxed);
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            baremetal_core::progress::add_reporter("heap-commit", crate::heap_commit::reporter());
            let mode = match (residency_sets, pool_sets) {
                (false, _) => "useResource per encoder",
                (true, false) => "a set per heap",
                (true, true) => "a set per heap and the pool's on the queues",
            };
            let cap_mb = |b: u64| if b == u64::MAX { -1 } else { (b >> 20) as i64 };
            tracing::info!(
                mode,
                memory_gb = memory >> 30,
                set_cap_mb = cap_mb(set_limit.bytes),
                set_step_mb = cap_mb(set_limit.step),
                set_floor_mb = set_limit.floor >> 20,
                switch = asked.as_deref().unwrap_or("unset"),
                request_residency = baremetal_core::env_on("BAREMETAL_METAL_REQUEST_RESIDENCY"),
                pool_relief,
                "metal: residency of what descriptor heaps name (BAREMETAL_METAL_RESIDENCY_SETS: 0, heap, pool, pool-relief or 1)"
            );
        });
        // Whether a read-only alias of a pool's file can be wrapped and stays clean (one line).
        crate::ro_alias_probe::start();
        // Pipelines put off past a frame's budget compile side by side (`within`); Metal's
        // default is two at a time. macOS 13.3.
        if dev.respondsToSelector(objc2::sel!(setShouldMaximizeConcurrentCompilation:)) {
            dev.setShouldMaximizeConcurrentCompilation(true);
        }
        crate::gpu_clock::hold(&dev);
        let gate_stats = baremetal_core::env_on("BAREMETAL_TRACE_GATE")
            .then(|| dev.newBufferWithLength_options(4 * crate::gfx::GATE_STATS_WORDS, MTLResourceOptions::StorageModeShared))
            .flatten()
            .map(|b| {
                // SAFETY: a new shared buffer of that many bytes.
                unsafe { std::ptr::write_bytes(b.contents().as_ptr().cast::<u8>(), 0, 4 * crate::gfx::GATE_STATS_WORDS) };
                (b, std::cell::Cell::new(0.0))
            });
        let default_depth = crate::gfx::new_depth_state(&dev, &MTLDepthStencilDescriptor::new())
            .ok_or("Metal made no default depth-stencil state")?;
        let msc = Msc::try_open_default().map(std::sync::Arc::new);
        let unaligned_typed = msc.as_ref().is_ok_and(|m| m.converts_unaligned_typed());
        let texbuf_window = texbuf_window_on(baremetal_core::switches::TEXBUF_WINDOW.on(), unaligned_typed);
        Ok(Metal {
            dev,
            msc,
            residency_sets,
            pool_sets,
            pool_relief,
            set_limit,
            pool_set: Default::default(),
            ahead: Default::default(),
            counts: Default::default(),
            archive: Default::default(),
            compiling: Default::default(),
            warm_compute: Default::default(),
            warm_last: Default::default(),
            warm_used: Default::default(),
            compiling_render: Default::default(),
            trace_fails: {
                since_start();
                std::env::var_os("BAREMETAL_TRACE_GPU_FAILS").is_some()
            },
            encoder_status: std::env::var("BAREMETAL_TRACE_GPU_FAILS").map_or(true, |v| v.trim() != "names"),
            passes_per_buffer: baremetal_core::switches::PASSES_PER_BUFFER
                .var()
                .ok()
                .map(|v| v.parse().unwrap_or(0)),
            frame_overlap: baremetal_core::switches::FRAME_OVERLAP.on(),
            request_residency: baremetal_core::env_on("BAREMETAL_METAL_REQUEST_RESIDENCY"),
            committed: Default::default(),
            ambient: Default::default(),
            own: Default::default(),
            metalfx: Default::default(),
            metalfx_upscale: Default::default(),
            pipe_names: Default::default(),
            pass_timing,
            samples: Default::default(),
            trace_enc: Default::default(),
            trace_args: Default::default(),
            gate: Default::default(),
            gates: Default::default(),
            guest: Default::default(),
            gate_dispatches: Default::default(),
            gate_stats,
            cb_pipes: Default::default(),
            fill_notes: Default::default(),
            cb_fills: Default::default(),
            kept_until_done: Default::default(),
            compute_pool_ranges: Default::default(),
            samplers: Default::default(),
            default_depth,
            texbuf_window,
            buffer_views: Default::default(),
            texbuf_alignments: Default::default(),
            unaligned_typed,
        })
    }

    /// A test backend with both a Metal device and a working shader converter.
    pub fn for_shader_test() -> Option<Self> {
        let metal = crate::msc::test_resource(Self::new())?;
        crate::msc::test_resource(metal.msc())?;
        Some(metal)
    }

    pub(crate) fn msc(&self) -> Result<&Msc, String> {
        self.msc.as_deref().map_err(Clone::clone)
    }

    /// What makes compute pipeline states: all of it may go to another thread.
    pub(crate) fn compiler(&self) -> Result<Compiler, String> {
        Ok(Compiler { dev: self.dev.clone(), msc: self.msc.clone()?, archive: self.archive().cloned() })
    }

    /// Opens the pipeline archive now (it is otherwise opened at the first pipeline), loading its
    /// files: whether there is one.
    pub fn open_archive(&self) -> bool {
        self.archive().is_some()
    }

    /// The pipeline archive, if the cache is on.
    pub(crate) fn archive(&self) -> Option<&std::sync::Arc<crate::archive::Archive>> {
        // On whichever thread makes the first pipeline, a title's too: it has no autorelease pool.
        self.archive.get_or_init(|| objc2::rc::autoreleasepool(|_| crate::archive::Archive::open(&self.dev))).as_ref()
    }

    /// Pass timing on, whatever `BAREMETAL_PASS_TIMING` says (`pass_timing.rs`); off if the GPU
    /// cannot sample timestamps at stage boundaries.
    #[cfg(test)]
    pub(crate) fn with_pass_timing(mut self) -> Metal {
        self.pass_timing = crate::pass_timing::PassTiming::on(&self.dev);
        self
    }

    /// At most `n` passes of a submission in one command buffer (0: no limit).
    pub fn with_passes_per_buffer(mut self, n: usize) -> Metal {
        self.passes_per_buffer = Some(n);
        self
    }

    pub(crate) fn passes_per_buffer(&self, passes: usize) -> usize {
        pass_limit(self.passes_per_buffer, self.frame_overlap && self.pass_timing.is_none(), passes)
    }

    /// Command buffers committed for submissions so far.
    pub fn command_buffers(&self) -> u64 {
        self.committed.get()
    }

    /// All residency through `MTLResidencySet` (`true`: the heaps' sets and the pool's on the
    /// queues, where the system has sets) or `useResource` in every encoder (`false`).
    pub fn with_residency_sets(mut self, on: bool) -> Metal {
        self.residency_sets = on && sets_supported(&self.dev);
        self.pool_sets = self.residency_sets;
        self
    }

    /// Heaps' sets ask to stay resident (`BAREMETAL_METAL_REQUEST_RESIDENCY`).
    pub fn with_requested_residency(mut self, on: bool) -> Metal {
        self.request_residency = on;
        self
    }

    /// The heaps' sets alone, whatever the Mac's memory: what [`Metal::new`] chooses on a large one.
    pub fn with_heap_sets(mut self) -> Metal {
        self.residency_sets = sets_supported(&self.dev);
        self.pool_sets = false;
        self
    }

    /// Metal's own estimate of how much GPU memory this device can keep
    /// resident at once, in bytes (`recommendedMaxWorkingSetSize`).
    pub fn recommended_working_set(&self) -> u64 {
        self.dev.recommendedMaxWorkingSetSize()
    }
}

/// A metallib image to a library. shortcut: it goes through a file (no dispatch_data here); one
/// name per library, because Metal keeps libraries by URL. Use `newLibraryWithData` once dispatch2
/// is a dependency.
pub(crate) fn load_library(dev: &Dev, lib: &[u8]) -> Result<Retained<ProtocolObject<dyn MTLLibrary>>, String> {
    {
        let n = LIBRARIES.fetch_add(1, Ordering::Relaxed);
        let file =
            std::env::temp_dir().join(format!("baremetal-metal-{}-{n}.metallib", std::process::id()));
        std::fs::write(&file, lib).map_err(|e| e.to_string())?;
        let url = NSURL::fileURLWithPath(&NSString::from_str(file.to_str().unwrap()));
        let l = dev.newLibraryWithURL_error(&url);
        let _ = std::fs::remove_file(&file);
        let library = l.map_err(|e| e.localizedDescription().to_string())?;
        crate::memory_trace::record(crate::memory_trace::Activity::Library);
        Ok(library)
    }
}

type Job = Box<dyn FnOnce() + Send>;

/// Pipelines waiting for a `pipeline-compile` thread. The one asked for last goes first: it is
/// the one a frame may be waiting for, behind those earlier frames put off.
static JOBS: (std::sync::Mutex<Vec<Job>>, std::sync::Condvar) = (std::sync::Mutex::new(Vec::new()), std::sync::Condvar::new());

/// Runs `job` on one of the `pipeline-compile` threads, started at the first: the performance
/// cores but two, at the lowest priority of the default QoS class, like the shader prewarm pool.
/// Metal's compiler service runs a request at the QoS of the thread that sends it, so one thread
/// per core at the default priority took every core from the title's threads while a cold world
/// came into view, and the frame stopped until the backlog was gone (#605).
fn compile_later(job: Job) {
    static THREADS: std::sync::Once = std::sync::Once::new();
    THREADS.call_once(|| {
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        let threads = compile_threads(
            baremetal_core::switches::COMPILE_THREADS.var().ok().as_deref(),
            cfg!(target_os = "ios"),
            baremetal_platform::thread::pool_size(cores),
        );
        for _ in 0..threads {
            let _ = std::thread::Builder::new().name("pipeline-compile".into()).spawn(|| {
                baremetal_platform::thread::lower_priority();
                loop {
                    let mut jobs = JOBS.0.lock().unwrap_or_else(|e| e.into_inner());
                    let job = loop {
                        match jobs.pop() {
                            Some(job) => break job,
                            None => jobs = JOBS.1.wait(jobs).unwrap_or_else(|e| e.into_inner()),
                        }
                    };
                    drop(jobs);
                    // A job that panics drops its channel, so its lookup has an error at once;
                    // the thread goes on. Before, it ended with the job, and once every
                    // `pipeline-compile` thread had, no compile ever answered again.
                    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| objc2::rc::autoreleasepool(|_| job())));
                    if ran.is_err() {
                        tracing::error!("a pipeline compile panicked: its pipeline is refused for this run; the compile thread goes on");
                    }
                }
            });
        }
    });
    JOBS.0.lock().unwrap_or_else(|e| e.into_inner()).push(job);
    JOBS.1.notify_one();
}

/// How many `pipeline-compile` threads to start: `BAREMETAL_COMPILE_THREADS` (1 to 8), else 3 on
/// iOS, else `pool` (the performance cores but two, at least two). A phone has two performance
/// cores, so it had two threads, and a cold world frame's pipelines compiled two at a time at
/// most; the compiles themselves run in Metal's compiler service, outside the app's memory.
fn compile_threads(raw: Option<&str>, ios: bool, pool: usize) -> usize {
    match raw.and_then(|v| v.trim().parse::<usize>().ok()) {
        Some(n) => n.clamp(1, 8),
        None if ios => 3,
        None => pool,
    }
}

#[test]
fn the_compile_threads_are_three_on_a_phone_unless_set() {
    assert_eq!(compile_threads(None, true, 2), 3);
    assert_eq!(compile_threads(None, false, 6), 6);
    assert_eq!(compile_threads(Some(" 4 "), true, 2), 4);
    assert_eq!(compile_threads(Some("99"), false, 2), 8);
    assert_eq!(compile_threads(Some("0"), true, 2), 1);
    assert_eq!(compile_threads(Some("many"), true, 2), 3);
}

/// Set when a compile job ends, however it ends. Any number of lookups of the same pipeline can
/// wait on it, which a receiver (taken by one lookup) cannot do. It also knows when its job was
/// queued and when a `pipeline-compile` thread started it, to tell a compile that is slow from one
/// whose answer will never come ([`CompileDone::lost`]).
pub(crate) struct CompileDone {
    done: std::sync::Mutex<bool>,
    ready: std::sync::Condvar,
    queued: std::time::Instant,
    started: std::sync::Mutex<Option<std::time::Instant>>,
    /// The longest the job's compile may take ([`crate::archive::compile_deadline`]).
    deadline: std::time::Duration,
}

impl Default for CompileDone {
    fn default() -> Self {
        CompileDone::new(crate::archive::compile_deadline(std::time::Duration::ZERO))
    }
}

/// Past its compile deadline, what a started job may still take to answer (its conversion).
const ANSWER_GRACE: std::time::Duration = std::time::Duration::from_secs(60);
/// How long a job may wait for a `pipeline-compile` thread before it counts as lost.
const START_LOST: std::time::Duration = std::time::Duration::from_secs(600);

impl CompileDone {
    fn new(deadline: std::time::Duration) -> Self {
        CompileDone {
            done: std::sync::Mutex::new(false),
            ready: std::sync::Condvar::new(),
            queued: std::time::Instant::now(),
            started: std::sync::Mutex::new(None),
            deadline,
        }
    }

    fn is_done(&self) -> bool {
        *self.done.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A `pipeline-compile` thread started the job at `at`.
    fn start(&self, at: std::time::Instant) {
        *self.started.lock().unwrap_or_else(|e| e.into_inner()) = Some(at);
    }

    /// Why the job's answer will not come, at `now`: started and past its deadline by more than
    /// [`ANSWER_GRACE`] (its compile thread answers at the deadline at the latest), or not started
    /// [`START_LOST`] after it was queued. `None` for a job that is done or may still answer.
    fn lost(&self, now: std::time::Instant) -> Option<String> {
        if self.is_done() {
            return None;
        }
        match *self.started.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(at) => {
                let ran = now.saturating_duration_since(at);
                (ran > self.deadline + ANSWER_GRACE)
                    .then(|| format!("started {ran:.0?} ago, its deadline {:.0?}", self.deadline))
            }
            None => {
                let waited = now.saturating_duration_since(self.queued);
                (waited > START_LOST).then(|| format!("queued {waited:.0?} ago and never started"))
            }
        }
    }

    fn finish(&self) {
        *self.done.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.ready.notify_all();
    }
}

/// Marks its compile done when the job drops it, by panic too.
struct Finish(std::sync::Arc<CompileDone>);

impl Drop for Finish {
    fn drop(&mut self) {
        self.0.finish();
    }
}

/// Completion notification for a new render compile. Its result stays in the Metal cache.
pub struct RenderCompileWait {
    done: std::sync::Arc<CompileDone>,
    started: std::time::Instant,
    budget: std::time::Duration,
}

impl RenderCompileWait {
    pub fn wait(self) {
        // `BAREMETAL_PREWARM_YIELD`: the background warm-ups give way meanwhile.
        let _waiting = crate::title_wait::waiting();
        let left = self.budget.saturating_sub(self.started.elapsed());
        let done = self.done.done.lock().unwrap_or_else(|e| e.into_inner());
        let _ = self.done.ready.wait_timeout_while(done, left, |done| !*done);
    }
}

enum RenderWaitScope {
    Inline,
    Capture,
    Waiting(RenderCompileWait),
}

thread_local! {
    static RENDER_WAIT: std::cell::RefCell<RenderWaitScope> = const { std::cell::RefCell::new(RenderWaitScope::Inline) };
}

/// Captures the wait for a new mesh pipeline instead of waiting during pipeline lookup.
pub fn defer_render_compile<R>(lookup: impl FnOnce() -> R) -> (R, Option<RenderCompileWait>) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            RENDER_WAIT.replace(RenderWaitScope::Inline);
        }
    }
    assert!(RENDER_WAIT.with_borrow(|state| matches!(state, RenderWaitScope::Inline)));
    RENDER_WAIT.replace(RenderWaitScope::Capture);
    let _reset = Reset;
    let result = lookup();
    let wait = match RENDER_WAIT.replace(RenderWaitScope::Inline) {
        RenderWaitScope::Waiting(wait) => Some(wait),
        _ => None,
    };
    (result, wait)
}

/// `BAREMETAL_RENDER_COMPILE_OFFLOCK` (on unless `0`): new vertex/pixel render pipelines, like mesh
/// ones, hand their compile wait to the recording caller when it asks to capture it.
pub fn render_offlock() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("BAREMETAL_RENDER_COMPILE_OFFLOCK").as_deref() != Ok("0"))
}

/// `BAREMETAL_COMPUTE_COMPILE_OFFLOCK=1`: a new compute pipeline hands its compile wait to the
/// recording caller when it asks to capture it ([`defer_render_compile`]), as render ones do.
pub fn compute_offlock() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| baremetal_core::switches::COMPUTE_COMPILE_OFFLOCK.on())
}

/// Whether a new compute pipeline's compile wait would be handed to the recording caller now:
/// [`compute_offlock`], and the caller asked to capture it ([`defer_render_compile`]).
pub fn compute_hand_off() -> bool {
    compute_offlock() && RENDER_WAIT.with_borrow(|state| matches!(state, RenderWaitScope::Capture))
}

/// A transient lookup result whose compile wait will be collected by the recording caller.
pub fn render_compile_wait_pending() -> bool {
    RENDER_WAIT.with_borrow(|state| matches!(state, RenderWaitScope::Waiting(_)))
}

/// Hands the recording caller a wait for `done`, if it asked to capture one.
fn capture_render_wait(budget: std::time::Duration, done: &std::sync::Arc<CompileDone>) -> bool {
    if budget.is_zero() {
        return false;
    }
    RENDER_WAIT.with_borrow_mut(|state| {
        if !matches!(state, RenderWaitScope::Capture) {
            return false;
        }
        *state = RenderWaitScope::Waiting(RenderCompileWait { done: done.clone(), started: std::time::Instant::now(), budget });
        true
    })
}

/// What the job `start` gives makes, on a `pipeline-compile` thread, if it comes within `wait`.
/// `None` while it is still being made: the same `key` later picks it up, without waiting again
/// (its draws come many times a frame, and frames after the first would stall on it in turn).
pub(crate) fn within<T: 'static, J: FnOnce() -> T + Send + 'static>(
    compiling: &Compiling<T>,
    key: [u8; 32],
    wait: std::time::Duration,
    mesh: bool,
    start: impl FnOnce() -> Result<J, String>,
) -> Result<Option<T>, String> {
    within_until(compiling, key, wait, std::time::Duration::ZERO, mesh, false, start)
}

/// As [`within`], for a job whose compile may take as long as a caller waiting `longest` would
/// let it ([`crate::archive::compile_deadline`]), when that is longer than `wait`: the job is the
/// one that caller joins later, deadline and all.
pub(crate) fn within_until<T: 'static, J: FnOnce() -> T + Send + 'static>(
    compiling: &Compiling<T>,
    key: [u8; 32],
    wait: std::time::Duration,
    longest: std::time::Duration,
    mesh: bool,
    join_waits: bool,
    start: impl FnOnce() -> Result<J, String>,
) -> Result<Option<T>, String> {
    use std::sync::mpsc::RecvTimeoutError;
    let started = compiling.borrow_mut().remove(&key);
    let (rx, done, wait) = match started {
        Some((rx, done)) => {
            // A compile whose answer will not come is given up, loudly, and its pipeline
            // refused: kept, each later lookup took it as still compiling and put its work off,
            // with nothing in the log, for the rest of the run.
            if let Some(why) = done.lost(std::time::Instant::now()) {
                tracing::error!(why, "a pipeline compile was given up: its compile thread never answered; the pipeline is refused for this run");
                return Err(format!("its compile was given up with no answer ({why})"));
            }
            // Another lookup's compile is still running: a caller that records again defers on
            // it too, so its draw is not put off for want of a wait.
            if mesh && !done.is_done() && capture_render_wait(wait, &done) {
                compiling.borrow_mut().insert(key, (rx, done));
                return Ok(None);
            }
            // A compute dispatch is held for its pipeline (`join_waits`): joining a compile a
            // warm-up started waits as starting one does. With no wait, a dispatch was put off and
            // dropped 4 ms into its bind (launch 1797609684, frame 5936).
            (rx, done, if join_waits { wait } else { std::time::Duration::ZERO })
        }
        None => {
            let job = start()?;
            let (tx, rx) = std::sync::mpsc::channel();
            let done = std::sync::Arc::new(CompileDone::new(crate::archive::compile_deadline(wait.max(longest))));
            let finish = Finish(done.clone());
            compile_later(Box::new(move || {
                let _finish = finish;
                _finish.0.start(std::time::Instant::now());
                let _ = tx.send(crate::archive::Sendable(job()));
            }));
            if mesh && capture_render_wait(wait, &done) {
                compiling.borrow_mut().insert(key, (rx, done));
                return Ok(None);
            }
            (rx, done, wait)
        }
    };
    // A lookup that waits for its compile is a title thread's wait (`crate::title_wait`).
    let _waiting = (!wait.is_zero()).then(crate::title_wait::waiting);
    match rx.recv_timeout(wait) {
        Ok(made) => Ok(Some(made.0)),
        Err(RecvTimeoutError::Timeout) => {
            compiling.borrow_mut().insert(key, (rx, done));
            Ok(None)
        }
        Err(RecvTimeoutError::Disconnected) => Err("the pipeline's compile thread ended without a result".into()),
    }
}

#[test]
fn a_new_mesh_compile_can_be_waited_on_outside_the_lookup() {
    use std::sync::mpsc;
    use std::time::Duration;

    let compiling = Compiling::<u8>::default();
    let key = [1; 32];
    let budget = Duration::from_secs(3);
    let (release_worker, worker) = mpsc::channel();
    let (first, wait) = defer_render_compile(|| {
        within(&compiling, key, budget, true, || Ok(move || {
            worker.recv_timeout(budget).expect("lookup should return before the worker finishes");
            7
        }))
    });
    assert_eq!(first.unwrap(), None);
    assert!(!render_compile_wait_pending(), "capture is scoped to lookup");
    let wait = wait.expect("the new compile exposes a wait");

    let never_start = || -> Result<fn() -> u8, String> { panic!("already queued") };
    let (running, another_wait) = defer_render_compile(|| {
        within(&compiling, key, budget, true, never_start)
    });
    assert_eq!(running.unwrap(), None);
    let another_wait = another_wait.expect("a second lookup of a running compile defers on it too");

    release_worker.send(()).unwrap();
    wait.wait();
    another_wait.wait();
    assert_eq!(within(&compiling, key, Duration::ZERO, true, never_start).unwrap(), Some(7));
}

/// A compile job that panics answers its lookup with an error, and the `pipeline-compile` threads
/// go on: more panics than there are threads, then a compile that works still answers.
#[test]
fn a_compile_that_panics_answers_and_the_compile_threads_go_on() {
    use std::time::Duration;
    let compiling = Compiling::<u8>::default();
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    for n in 0..=baremetal_platform::thread::pool_size(cores) as u8 {
        let made = within(&compiling, [n; 32], Duration::from_secs(30), false, || Ok(|| -> u8 { panic!("a compile that panics") }));
        assert!(made.is_err_and(|e| e.contains("ended without a result")));
    }
    assert_eq!(within(&compiling, [0xff; 32], Duration::from_secs(30), false, || Ok(|| 9u8)), Ok(Some(9)));
}

/// A compile started with no wait for a later caller that waits 120 s has that caller's deadline,
/// not the plain 60 s: the caller joins it as it is.
#[test]
fn a_compile_started_for_a_longer_wait_keeps_that_deadline() {
    use std::time::Duration;
    let compiling = Compiling::<u8>::default();
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let job = move || {
        let _ = rx.recv();
        4u8
    };
    assert_eq!(within_until(&compiling, [2; 32], Duration::ZERO, Duration::from_secs(120), false, false, || Ok(job)), Ok(None));
    assert_eq!(compiling.borrow().get(&[2; 32]).map(|(_, d)| d.deadline), Some(Duration::from_secs(120)));
    drop(tx);
    let joined = within(&compiling, [2; 32], Duration::from_secs(30), false, || -> Result<fn() -> u8, String> { panic!("joined, not started again") });
    assert_eq!(joined, Ok(Some(4)));
    let plain = within(&compiling, [3; 32], Duration::ZERO, false, || Ok(|| 5u8));
    let deadline = compiling.borrow().get(&[3; 32]).map(|(_, d)| d.deadline);
    assert!(plain == Ok(Some(5)) || deadline == Some(crate::archive::compile_deadline(Duration::ZERO)));
}

/// A compile whose answer will not come is given up with an error, not taken as still compiling
/// for the rest of the run: one started past its deadline and grace, one never started.
#[test]
fn a_compile_with_no_answer_past_its_time_is_given_up() {
    use std::time::{Duration, Instant};
    let never_start = || -> Result<fn() -> u8, String> { panic!("already queued") };
    let compiling = Compiling::<u8>::default();
    let (_tx, rx) = std::sync::mpsc::channel();
    let done = std::sync::Arc::new(CompileDone::new(Duration::from_secs(120)));
    done.start(Instant::now() - Duration::from_secs(200));
    compiling.borrow_mut().insert([1; 32], (rx, done));
    // Started 200 s ago with a 120 s deadline: inside its grace, still compiling.
    assert_eq!(within(&compiling, [1; 32], Duration::ZERO, false, never_start), Ok(None));
    let (_, done) = compiling.borrow_mut().remove(&[1; 32]).unwrap();
    assert!(done.lost(Instant::now() + Duration::from_secs(60)).is_some_and(|why| why.contains("deadline 120s")));
    let (_tx, rx) = std::sync::mpsc::channel();
    let done = std::sync::Arc::new(CompileDone::new(Duration::from_secs(120)));
    done.start(Instant::now() - Duration::from_secs(181));
    compiling.borrow_mut().insert([1; 32], (rx, done));
    assert!(within(&compiling, [1; 32], Duration::ZERO, false, never_start).is_err_and(|e| e.contains("given up")));
    assert!(compiling.borrow().is_empty(), "given up, not kept");
    // Queued and never started.
    let queued = CompileDone { queued: Instant::now() - START_LOST - Duration::from_secs(1), ..CompileDone::new(Duration::from_secs(60)) };
    assert!(queued.lost(Instant::now()).is_some_and(|why| why.contains("never started")));
    // Done is never lost.
    queued.finish();
    assert_eq!(queued.lost(Instant::now()), None);
}

fn compile_key(dxil: &[u8], layout: Option<&RootLayout>) -> [u8; 32] {
    *blake3::Hasher::new().update(dxil).update(format!("{layout:?}").as_bytes()).finalize().as_bytes()
}

pub(crate) struct Compiler {
    pub(crate) dev: Dev,
    pub(crate) msc: std::sync::Arc<Msc>,
    pub(crate) archive: Option<std::sync::Arc<crate::archive::Archive>>,
}

// SAFETY: Metal's devices may be used from any thread; the converter and the archive are `Sync`.
unsafe impl Send for Compiler {}

/// The compiler-crash memo's key of a compute pipeline: its DXIL, and the converter target its
/// library was made for when there is one (`BAREMETAL_MSC_TARGET=1`, #745), so a crash with one
/// library does not refuse the other. Without a target the key is the DXIL's alone, as before.
fn crash_key(dxil: &[u8], target: Option<&str>) -> String {
    match target {
        Some(t) => crate::disk::key(&[dxil, t.as_bytes()]),
        None => crate::disk::key(&[dxil]),
    }
}

impl Compiler {
    /// DXIL to a compute pipeline state: converted, loaded, then from the archive or compiled,
    /// for at most `deadline` ([`crate::archive::compile_deadline`]).
    fn compute(&self, dxil: &[u8], layout: Option<&RootLayout>, deadline: std::time::Duration) -> Result<ComputeState, String> {
        // A pipeline that crashed Metal's compiler on an earlier run would only crash it again.
        let crash_key = crash_key(dxil, self.msc.target_key());
        if crate::disk::crashed(crash_key.as_bytes()) {
            return Err("Metal's compiler crashed on it on an earlier run".into());
        }
        let (_, lib) = self.msc.convert_with(dxil, None, layout, false).map_err(|e| e.to_string())?;
        let l = load_library(&self.dev, &lib)?;
        let name = l
            .functionNames()
            .iter()
            .next()
            .ok_or("converted library is empty")?;
        let f = l.newFunctionWithName(&name).ok_or("no function")?;
        let d = MTLComputePipelineDescriptor::new();
        d.setComputeFunction(Some(&f));
        let pso = match &self.archive {
            Some(a) => a.compute_within(&self.dev, &d, &crash_key, deadline),
            None => crate::archive::compile_compute(&self.dev, &d, &crash_key, None, deadline),
        }?;
        crate::memory_trace::record(crate::memory_trace::Activity::Compute);
        Ok(pso)
    }
}

// Same transfer as the result channel in within_until. Only owned, finished
// Metal pipeline states cross threads. The compiler and device stay paired.
type WarmStates = crate::ready_compute::Ready<(crate::archive::Sendable<ComputeState>, crate::disk::CrashStamp)>;

/// A separate worker fills the binary archive. The first dispatch may also
/// take its finished pipeline directly. Never register pending warm-up work
/// with the foreground compiler or keep the host alive from this worker.
pub struct ComputeWarmer(Compiler, std::sync::Weak<WarmStates>);

impl Metal {
    /// A [`ComputeWarmer`] for this device, its converter and pipeline archive.
    pub fn compute_warmer(&self) -> Result<ComputeWarmer, String> {
        let compiler = self.compiler()?;
        let ready = self.warm_compute.get_or_init(|| {
            let most = baremetal_core::switches::COMPUTE_READY_MOST.var().ok();
            std::sync::Arc::new(WarmStates::with(crate::ready_compute::Limits::from(most.as_deref())))
        });
        Ok(ComputeWarmer(compiler, std::sync::Arc::downgrade(ready)))
    }

    /// Release even when no new shader is being bound. Never run driver
    /// destructors on the thread delivering an OS memory warning.
    pub(crate) fn relieve_warm_compute(&self, wired_over: bool) {
        if let Some(ready) = self.warm_compute.get()
            && !ready.stopped()
            && ready.short(wired_over, crate::pressure::relief_asked_so_far() != 0, crate::pressure::raised_so_far() != 0)
        {
            ready.stop();
        }
    }

    /// Called alongside the periodic native draw totals, outside timing loops.
    pub fn report_warm_compute(&self, room: Option<usize>) {
        crate::render_warm::check_room(room);
        let Some(ready) = self.warm_compute.get() else { return };
        if !ready.stopped() {
            ready.check_room(room);
        }
        let c = ready.counts();
        if self.warm_last.replace(c) != c {
            tracing::info!(
                requested = c.requested, admitted = c.admitted, waiting = c.waiting,
                taken = c.taken, used = self.warm_used.get(), released = c.released,
                late = c.late, full = c.full, stopped = c.stopped, "metal: warm compute reuse"
            );
        }
    }

    /// The compute pipeline of `dxil`, converted and compiled on a `pipeline-compile` thread if
    /// it comes within `wait`; its compile may take as long as a wait of `longest` lets it.
    fn compute_within(
        &self,
        dxil: &[u8],
        layout: Option<&RootLayout>,
        wait: std::time::Duration,
        longest: std::time::Duration,
        fetch_wait: std::time::Duration,
    ) -> Result<Option<Pipeline>, String> {
        let deadline = crate::archive::compile_deadline(wait.max(longest));
        let key = compile_key(dxil, layout);
        if let Some(ready) = self.warm_compute.get()
            && !ready.stopped()
        {
            self.relieve_warm_compute(crate::pool_relief::wired_excess().is_some());
            let pending = self.compiling.borrow().contains_key(&key);
            if let Some((state, checked)) = ready.take(key, pending) {
                // Warm-up already checked this exact pipeline. Avoid a file
                // lookup under the title lock while the refusal list is unchanged.
                let msc = self.msc()?;
                if checked.recheck(|| crate::disk::crashed(crash_key(dxil, msc.target_key()).as_bytes())) {
                    return Err("Metal's compiler crashed on it on an earlier run".into());
                }
                let pipeline = Pipeline(state.0, self.static_samplers(layout)?, layout.is_some_and(|l| l.bounds_checked));
                self.warm_used.set(self.warm_used.get() + 1);
                return Ok(Some(pipeline));
            }
        }
        // Each job answers with the count of library arrivals as it was when its last try began,
        // having waited up to `fetch_wait` on its thread for a library on its way from the PC.
        let start = || {
            let (compiler, dxil, layout) = (self.compiler()?, dxil.to_vec(), layout.cloned());
            Ok(move || {
                crate::live_source::while_pending(
                    fetch_wait,
                    crate::live_source::arrivals,
                    crate::live_source::wait_for_arrival,
                    || compiler.compute(&dxil, layout.as_ref(), deadline),
                )
            })
        };
        let offlock = compute_offlock();
        let mut made = within_until(&self.compiling, key, wait, longest, offlock, true, start)?;
        // A "library pending" answer given before a library arrived may be out of date (an
        // off-lock job's answer is collected later): it is dropped and the pipeline made again.
        if let Some((seen, Err(e))) = &made
            && crate::live_source::stale_pending(e, *seen)
        {
            made = within_until(&self.compiling, key, wait, longest, offlock, true, start)?;
        }
        made.map(|(_, state)| Ok(Pipeline(state?, self.static_samplers(layout)?, layout.is_some_and(|l| l.bounds_checked)))).transpose()
    }
}

impl ComputeWarmer {
    /// Makes the compute pipeline of `dxil` with `layout`, from the archive or compiled (then
    /// added to it), within the plain compile deadline.
    pub fn warm(&self, dxil: &[u8], layout: Option<&RootLayout>) -> Result<(), String> {
        self.warm_with_room(dxil, layout, || None)
    }

    /// Sample the process headroom after state creation, before admission.
    pub fn warm_with_room(
        &self, dxil: &[u8], layout: Option<&RootLayout>, room: impl FnOnce() -> Option<usize>,
    ) -> Result<(), String> {
        // The worker is long lived. Drain temporary Metal and Foundation
        // objects on every iteration. Only the retained state can escape.
        objc2::rc::autoreleasepool(|_| {
            let checked = crate::disk::CrashStamp::capture();
            let state = self.0.compute(dxil, layout, crate::archive::compile_deadline(std::time::Duration::ZERO))?;
            if let Some(ready) = self.1.upgrade()
                && !ready.stopped()
            {
                let (asked, warned) = (crate::pressure::relief_asked_so_far() != 0, crate::pressure::raised_so_far() != 0);
                if ready.short(crate::pool_relief::wired_excess().is_some(), asked, warned) {
                    ready.stop();
                } else {
                    ready.offer(compile_key(dxil, layout), (crate::archive::Sendable(state), checked), room());
                }
            }
            Ok(())
        })
    }
}

impl ComputeBackend for Metal {
    type Queue = Queue;
    type Fence = Fence;
    type Buffer = Buffer;
    type Pipeline = Pipeline;
    type Heap = crate::gfx::Heap;

    fn create_queue(&self) -> Result<Queue, String> {
        let q = self.dev.newCommandQueue().ok_or("newCommandQueue failed")?;
        queue_made();
        let order = crate::gfx::track_event(self.dev.newSharedEvent().ok_or("newSharedEvent failed")?);
        // With the heaps' sets alone the host orders the queue's work from the start; with the
        // pool's set too, from when that set joins the queue (`make_resident`).
        let ordered = self.residency_sets && !self.pool_sets;
        let done = crate::gfx::track_event(self.dev.newSharedEvent().ok_or("newSharedEvent failed")?);
        Ok(Queue(q, std::cell::Cell::new(ordered), order, std::cell::Cell::new(0), done, std::cell::Cell::new(0), Default::default()))
    }

    fn create_fence(&self, initial: u64) -> Result<Fence, String> {
        let e = crate::gfx::track_event(self.dev.newSharedEvent().ok_or("newSharedEvent failed")?);
        Ok(Fence::new(e, initial))
    }

    fn allocated_bytes(&self) -> u64 {
        self.dev.currentAllocatedSize() as u64
    }

    fn work_mark(&self) -> Option<u64> {
        Some(crate::gfx::work_mark())
    }

    fn work_done(&self, mark: u64) -> bool {
        crate::gfx::work_done(mark)
    }

    fn gpu_stopped(&self) -> bool {
        crate::revoked::holds()
    }

    fn reclaim_completed(&self) {
        self.let_go_of_done();
    }

    fn traces_fills(&self) -> bool {
        self.gate_stats.is_some()
    }

    fn note_fill(&self, at: *const u8, what: String) {
        let mut notes = self.fill_notes.borrow_mut();
        // Notes of fills never encoded (a dropped pass) must not pile up.
        if notes.len() >= 4096 {
            notes.clear();
        }
        notes.insert(at as usize, what);
    }

    fn longest_buffer(&self) -> usize {
        self.dev.maxBufferLength()
    }

    fn wrap_title_memory(&self, ptr: *mut u8, len: usize) -> Result<Buffer, String> {
        let p = NonNull::new(ptr.cast()).ok_or("null title memory")?;
        // SAFETY: the caller keeps `ptr..ptr+len` mapped while the buffer and its work live.
        let buf = unsafe {
            self.dev
                .newBufferWithBytesNoCopy_length_options_deallocator(
                    p,
                    len,
                    MTLResourceOptions::StorageModeShared,
                    None,
                )
        }
        .ok_or_else(|| refused_wrap(&self.dev, ptr, len))?;
        let compute_pool_range = self.compute_pool_ranges.track(&buf, ptr, len);
        Ok(Buffer {
            title: title_range(&buf, ptr, len, &[], None),
            buf,
            base: ptr,
            pool: true,
            _compute_pool_range: compute_pool_range,
            gpu: Default::default(),
            resident: Default::default(),
            views: Default::default(),
        })
    }

    /// The deallocator sets `gone`: Metal runs it when the buffer is deallocated, which is after
    /// the last command buffer that named it has let go of it.
    fn wrap_watched(
        &self,
        wrap: baremetal_backend::backend::Wrap<'_>,
        gone: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<(Buffer, *mut u8), String> {
        use baremetal_backend::backend::Wrap;
        // Wait-free signal only, as for `wrap_title_memory_tracked`: a Metal thread may run it.
        let signal = gone.clone();
        let mut in_pools: &[(usize, usize)] = &[];
        let (ptr, len, pool, stitched) = match wrap {
            Wrap::Memory(ptr, len) => (ptr, len, true, false),
            Wrap::Alias(ptr, len, pages) => {
                in_pools = pages;
                (ptr, len, false, false)
            }
            Wrap::Span(len, pieces) => {
                let (ptr, len) = crate::mem::Stitch::new(len, pieces)?.into_raw();
                (ptr, len, false, true)
            }
        };
        let range = (ptr as usize, len);
        let free = move || {
            if stitched {
                // SAFETY: the stitch made above, which only this buffer used.
                unsafe { crate::mem::Stitch::free(range.0 as *mut u8, range.1) };
            }
        };
        let dealloc = block2::RcBlock::new(move |_: NonNull<std::ffi::c_void>, _: usize| {
            free();
            signal.store(true, Ordering::Release);
        });
        let made = NonNull::new(ptr.cast()).and_then(|p| {
            // SAFETY: the caller keeps a title range mapped while the buffer and its work live;
            // a stitched range is mapped until the deallocator runs.
            unsafe {
                self.dev.newBufferWithBytesNoCopy_length_options_deallocator(
                    p,
                    len,
                    MTLResourceOptions::StorageModeShared,
                    Some(&dealloc),
                )
            }
        });
        let Some(buf) = made else {
            // No buffer was made: nothing will run the deallocator.
            free();
            gone.store(true, Ordering::Release);
            return Err(refused_wrap(&self.dev, ptr, len));
        };
        // As the unwatched wraps: only a pool's own memory joins the queue's pool set.
        let compute_pool_range = if pool { self.compute_pool_ranges.track(&buf, ptr, len) } else { None };
        Ok((
            Buffer {
                title: title_range(&buf, ptr, len, in_pools, Some(&gone)),
                buf,
                base: ptr,
                pool,
                _compute_pool_range: compute_pool_range,
                gpu: Default::default(),
                resident: Default::default(),
                views: Default::default(),
            },
            ptr,
        ))
    }
    fn wrap_title_memory_tracked(
        &self,
        ptr: *mut u8,
        len: usize,
        released: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Buffer, String> {
        let p = NonNull::new(ptr.cast()).ok_or("null title memory")?;
        let done = released.clone();
        // Wait-free signal only: the deallocator can run on a Metal GCD thread, so it must never
        // take host locks or invoke title allocators.
        let dealloc = block2::RcBlock::new(move |_: NonNull<std::ffi::c_void>, _: usize| {
            done.store(true, Ordering::Release);
        });
        // SAFETY: the caller keeps `ptr..ptr+len` mapped until `released` becomes true.
        let buf = unsafe {
            self.dev
                .newBufferWithBytesNoCopy_length_options_deallocator(
                    p,
                    len,
                    MTLResourceOptions::StorageModeShared,
                    Some(&dealloc),
                )
        }
        .ok_or_else(|| refused_wrap(&self.dev, ptr, len))?;
        Ok(Buffer {
            title: title_range(&buf, ptr, len, &[], Some(&released)),
            buf,
            base: ptr,
            // Short-lived host buffers stay encoder-named instead of joining the queue pool set,
            // so each command buffer retains the allocation directly and `Buffer::drop` never
            // mutates `pool_set` while prior work is still in flight.
            pool: false,
            _compute_pool_range: None,
            gpu: Default::default(),
            resident: Default::default(),
            views: Default::default(),
        })
    }

    fn wrap_title_span(&self, len: usize, pieces: &[(usize, *mut u8, usize)]) -> Result<(Buffer, *mut u8), String> {
        let (ptr, len) = crate::mem::Stitch::new(len, pieces)?.into_raw();
        let p = NonNull::new(ptr.cast()).ok_or("null stitched memory")?;
        // The range is unmapped when Metal lets go of the buffer (work in flight keeps it).
        let range = (ptr as usize, len);
        let free = block2::RcBlock::new(move |_: NonNull<std::ffi::c_void>, _: usize| {
            // SAFETY: the stitch made above, which only this buffer used.
            unsafe { crate::mem::Stitch::free(range.0 as *mut u8, range.1) };
        });
        // SAFETY: `ptr..ptr+len` is mapped until the deallocator runs.
        let buf = unsafe {
            self.dev.newBufferWithBytesNoCopy_length_options_deallocator(
                p,
                len,
                MTLResourceOptions::StorageModeShared,
                Some(&free),
            )
        };
        let Some(buf) = buf else {
            // SAFETY: no buffer was made over the range.
            unsafe { crate::mem::Stitch::free(ptr, len) };
            return Err("newBufferWithBytesNoCopy refused a stitched range".into());
        };
        Ok((
            Buffer {
                title: title_range(&buf, ptr, len, &[], None),
                buf,
                base: ptr,
                // Transient stitched spans stay encoder-named instead of joining `pool_set`, so
                // each command buffer retains the buffer directly until Metal's Stitch deallocator runs.
                pool: false,
                _compute_pool_range: None,
                gpu: Default::default(),
                resident: Default::default(),
                views: Default::default(),
            },
            ptr,
        ))
    }

    fn wrap_title_alias(&self, ptr: *mut u8, len: usize) -> Result<Buffer, String> {
        let p = NonNull::new(ptr.cast()).ok_or("null title alias")?;
        // SAFETY: the caller keeps `ptr..ptr+len` mapped while the buffer and its work live.
        let buf = unsafe {
            self.dev
                .newBufferWithBytesNoCopy_length_options_deallocator(
                    p,
                    len,
                    MTLResourceOptions::StorageModeShared,
                    None,
                )
        }
        .ok_or("newBufferWithBytesNoCopy refused the alias range (alignment or size)")?;
        Ok(Buffer {
            title: title_range(&buf, ptr, len, &[], None),
            buf,
            base: ptr,
            // Transient virtual-address aliases stay encoder-named instead of joining `pool_set`
            // so `prune_aliases` / `forget_released` never mutate `pool_set` behind in-flight work.
            pool: false,
            _compute_pool_range: None,
            gpu: Default::default(),
            resident: Default::default(),
            views: Default::default(),
        })
    }

    fn host_buffer(&self, len: usize) -> Result<(Buffer, *mut u8), String> {
        let buf = self
            .dev
            .newBufferWithLength_options(len, MTLResourceOptions::StorageModeShared)
            .ok_or("no host buffer")?;
        let base = buf.contents().as_ptr().cast::<u8>();
        let buffer = Buffer {
            title: None,
            buf,
            base,
            pool: false,
            _compute_pool_range: None,
            gpu: Default::default(),
            resident: Default::default(),
            views: Default::default(),
        };
        Ok((buffer, base))
    }

    fn buffer_len(&self, buffer: &Buffer) -> u64 {
        buffer.buf.length() as u64
    }

    fn buffer_range(&self, buffer: &Buffer) -> Option<(usize, usize)> {
        Some((buffer.base as usize, buffer.buf.length()))
    }

    fn make_resident(&self, queue: &Queue, buffers: &[&Buffer]) -> Result<(), String> {
        // Before the set's commit below, or the command buffers that name them, has one wired.
        let unwired = buffers.iter().filter(|b| !b.is_resident());
        crate::wire_ready::submission(unwired.filter_map(|b| Some((b.pool && self.pool_sets, b.title.as_ref()?))));
        if !self.pool_sets {
            return Ok(());
        }
        let set = {
            let mut slot = self.pool_set.borrow_mut();
            match &*slot {
                Some(s) => s.clone(),
                None => {
                    let s = crate::gfx::track_residency_set(
                        self.dev
                            .newResidencySetWithDescriptor_error(&MTLResidencySetDescriptor::new())
                            .map_err(|e| e.localizedDescription().to_string())?,
                    );
                    *slot = Some(s.clone());
                    s
                }
            }
        };
        // Release unused compute states before taking the residency locks.
        let wired_over = self.pool_relief && crate::pool_relief::wired_excess().is_some();
        if wired_over {
            self.relieve_warm_compute(true);
        }
        let Some(_changes) = crate::gfx::RESIDENCY.changes() else {
            return Err("GPU residency has stopped".into());
        };
        let mut joined = false;
        // `pool-relief`: this submission starts; under a new pressure the members no submission
        // named lately, whose work is done, leave the set first (`pool_relief`).
        let mut members = self.pool_relief.then(|| crate::pool_relief::MEMBERS.lock().unwrap_or_else(|e| e.into_inner()));
        let submission = members.as_mut().map(|m| {
            let n = m.begin(crate::gfx::work_mark());
            let due = m.due_window(crate::pressure::relief_asked_so_far(), crate::pressure::gpu_failures_so_far(), wired_over, std::time::Instant::now());
            if let Some(window) = due {
                let (mut left, mut bytes) = (0usize, 0u64);
                for key in m.idle(window, crate::gfx::work_done) {
                    // SAFETY: a member's buffer is alive: its drop takes it out of the members
                    // under this lock first (`pool_relief::dropped`).
                    let b = unsafe { &*(key as *const Buffer) };
                    set.removeAllocation(ProtocolObject::from_ref(&*b.buf));
                    b.resident.borrow_mut().take();
                    crate::wire_ready::left(b.title.as_ref());
                    m.gone(key);
                    left += 1;
                    bytes += b.buf.length() as u64;
                }
                if left > 0 {
                    set.commit();
                    tracing::info!(left, mib = bytes >> 20, idle_submissions = window, wired_over, "metal: pool set relief: under memory pressure, pool buffers no submission named lately left the queues' set (BAREMETAL_METAL_RESIDENCY_SETS=pool-relief); they join it again when named");
                }
            }
            n
        });
        for b in buffers.iter().filter(|b| b.pool) {
            if let (Some(m), Some(n)) = (members.as_mut(), submission) {
                m.named(std::ptr::from_ref(*b) as usize, n);
            }
            if b.is_resident() {
                continue;
            }
            set.addAllocation(ProtocolObject::from_ref(&*b.buf));
            *b.resident.borrow_mut() = Some(set.clone());
            if let Some(title) = &b.title {
                title.joined();
            }
            self.count(|c| c.added += 1);
            joined = true;
        }
        drop(members);
        if joined {
            set.commit();
        }
        if !queue.1.replace(true) {
            queue.0.addResidencySet(&set);
            if let Some(ahead) = self.ahead_set() {
                queue.0.addResidencySet(ahead);
            }
            self.count(|c| c.queues += 1);
        }
        drop(_changes);
        self.ahead_round();
        Ok(())
    }

    fn gpu_address(&self, b: &Buffer, title: *const u8) -> u64 {
        let mut gpu = b.gpu.get();
        if gpu == 0 {
            gpu = b.buf.gpuAddress();
            b.gpu.set(gpu);
        }
        gpu + (title as usize - b.base as usize) as u64
    }

    fn name_pipeline(&self, p: &Pipeline, name: &str) {
        if self.trace_fails || self.gate_stats.is_some() || self.pass_timing.is_some() || crate::gfx::indirect_trace().is_some() {
            let key = Retained::as_ptr(&p.0) as *const u8 as usize;
            self.pipe_names.borrow_mut().insert(key, name.to_string());
        }
    }

    fn create_compute_pipeline(&self, dxil: &[u8]) -> Result<Pipeline, String> {
        let _pool = crate::gfx::SubmitPool::push();
        let deadline = crate::archive::compile_deadline(std::time::Duration::ZERO);
        Ok(Pipeline(self.compiler()?.compute(dxil, None, deadline)?, self.static_samplers(None)?, false))
    }

    fn create_compute_pipeline_with(
        &self,
        dxil: &[u8],
        layout: &RootLayout,
    ) -> Result<Pipeline, String> {
        let _pool = crate::gfx::SubmitPool::push();
        let deadline = crate::archive::compile_deadline(std::time::Duration::ZERO);
        Ok(Pipeline(self.compiler()?.compute(dxil, Some(layout), deadline)?, self.static_samplers(Some(layout))?, layout.bounds_checked))
    }

    /// Converted and compiled on a `pipeline-compile` thread, so pipelines put off past `wait`
    /// are made side by side while the frame goes on. A compile `wait` outlasts may take as long
    /// (`archive::compile_deadline`): its caller holds the frame for it.
    fn create_compute_pipeline_within(
        &self,
        dxil: &[u8],
        layout: Option<&RootLayout>,
        wait: std::time::Duration,
    ) -> Result<Option<Pipeline>, String> {
        // Handed to the recording thread, a compile waits for its library on its own thread.
        let fetch_wait = if compute_offlock() { crate::live_source::COMPILE_WAITS } else { std::time::Duration::ZERO };
        self.compute_within(dxil, layout, wait, wait, fetch_wait)
    }

    /// Started with no wait, as a compile whose dispatch will wait `longest` for it may take:
    /// one cut at the plain deadline was refused for the run when that dispatch joined it.
    fn start_compute_pipeline(
        &self,
        dxil: &[u8],
        layout: Option<&RootLayout>,
        longest: std::time::Duration,
    ) -> Result<Option<Pipeline>, String> {
        self.compute_within(dxil, layout, std::time::Duration::ZERO, longest, std::time::Duration::ZERO)
    }

    fn submit(&self, queue: &Queue, work: &Submission<'_, Self>) -> Result<(), String> {
        use crate::resources::{Pass, PassSubmission};
        self.submit_passes(
            queue,
            &PassSubmission {
                waits: work.waits,
                passes: &[Pass::Compute(work.dispatches)],
                signals: work.signals,
            },
        )
        .map_err(|e| e.to_string())
    }

    fn signal(&self, fence: &Fence, value: u64) {
        let mut s = fence.1.lock().unwrap_or_else(|e| e.into_inner());
        s.gc_and_completed();
        let can_advance_in_place = s.epochs.len() == 1
            && s.epochs.back().is_some_and(|ep| {
                let raw = value.saturating_add(ep.offset);
                ep.event.signaledValue() <= raw
            });
        if can_advance_in_place {
            let ep = s.epochs.back_mut().unwrap();
            let raw = value.saturating_add(ep.offset);
            if ep.event.signaledValue() < raw {
                ep.event.setSignaledValue(raw);
            }
            ep.last_target = ep.last_target.max(value);
            ep.waiters.retain(|&w| w > value);
        } else {
            while !s.epochs.is_empty() {
                s.retire_active_waiters();
                s.epochs.pop_back();
            }
            if let Some(ev) = self.dev.newSharedEvent() {
                let ev = crate::gfx::track_event(ev);
                ev.setSignaledValue(value);
                s.epochs.push_back(FenceEpoch {
                    event: ev,
                    offset: 0,
                    first_target: value,
                    last_target: value,
                    waiters: Vec::new(),
                });
            }
        }
        s.carry_waiters.retain(|(ev, raw, want)| {
            if value >= *want {
                if ev.signaledValue() < *raw {
                    ev.setSignaledValue(*raw);
                }
                false
            } else {
                ev.signaledValue() < *raw
            }
        });
    }

    fn completed(&self, fence: &Fence) -> u64 {
        fence
            .1
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .gc_and_completed()
    }

    fn wait(&self, fence: &Fence, value: u64, timeout_ms: u64) -> bool {
        let Some((event, raw)) = fence.encode_wait(value) else {
            return true;
        };
        event.waitUntilSignaledValue_timeoutMS(raw, timeout_ms)
    }

    fn blocker(&self, fence: &Fence, value: u64) -> Option<Box<dyn FnOnce(u64) -> bool>> {
        let Some((event, raw)) = fence.encode_wait(value) else {
            return Some(Box::new(|_| true));
        };
        Some(Box::new(move |ms| event.waitUntilSignaledValue_timeoutMS(raw, ms)))
    }
}

#[cfg(test)]
mod tests {
    /// The window switch needs the converter's unaligned typed buffers; without them it is off.
    #[test]
    fn a_typed_view_inside_a_unit_needs_shaders_that_add_its_offset() {
        // The title's own cases: 16-bit elements 2 bytes in, floats 4 and 8 bytes in.
        for (skip_bytes, elem) in [(2, 2), (4, 4), (8, 4)] {
            assert!(typed_view_fits(true, true, skip_bytes, elem) && typed_view_fits(true, false, skip_bytes, elem));
            assert!(!typed_view_fits(false, true, skip_bytes, elem), "a phone's shaders would store before the view");
            assert!(typed_view_fits(false, false, skip_bytes, elem), "read only: wrong elements, no harm to memory");
        }
        assert!(!typed_view_fits(true, false, 2, 4), "inside an element");
        assert!(typed_view_fits(true, true, 255 * 4, 4) && !typed_view_fits(true, true, 256 * 4, 4));
    }

    #[test]
    fn texbuf_window_needs_unaligned_typed_buffers() {
        assert!(super::texbuf_window_on(true, true));
        assert!(!super::texbuf_window_on(true, false));
        assert!(!super::texbuf_window_on(false, true));
        assert!(!super::texbuf_window_on(false, false));
    }

    /// A compute pipeline's crash memo is apart with a converter target, and as before without
    /// one, so default runs keep what earlier runs remembered (#745).
    #[test]
    fn the_crash_key_holds_the_converter_target() {
        let dxil = &b"dxil"[..];
        assert_eq!(super::crash_key(dxil, None), crate::disk::key(&[dxil]));
        let apple9 = super::crash_key(dxil, Some("min-gpu-family 1009 macos 26.0.0"));
        assert_ne!(apple9, super::crash_key(dxil, None));
        assert_ne!(apple9, super::crash_key(dxil, Some("min-gpu-family 1010 macos 26.0.0")));
    }

    /// `blocker` sleeps in the kernel until another thread signals the fence's event, times
    /// out when nothing does, and is satisfied at once for a value already reached.
    #[test]
    fn blocker_waits_for_the_event_without_polling() {
        let Ok(metal) = Metal::new() else { return };
        let fence = metal.create_fence(0).unwrap();
        let t = std::time::Instant::now();
        assert!(!metal.blocker(&fence, 5).unwrap()(30), "nothing signals it");
        assert!(t.elapsed() >= std::time::Duration::from_millis(25));

        struct SendEvent(Retained<ProtocolObject<dyn MTLSharedEvent>>);
        // SAFETY: `MTLSharedEvent` may be signalled from any thread.
        unsafe impl Send for SendEvent {}
        let event = SendEvent(fence.0.clone());
        let block = metal.blocker(&fence, 5).unwrap();
        let t = std::time::Instant::now();
        let signaller = std::thread::spawn(move || {
            let event = event;
            std::thread::sleep(std::time::Duration::from_millis(60));
            event.0.setSignaledValue(5);
        });
        assert!(block(5000), "woken by the signal");
        let waited = t.elapsed();
        assert!(waited >= std::time::Duration::from_millis(50) && waited < std::time::Duration::from_secs(2), "{waited:?}");
        signaller.join().unwrap();
        assert!(metal.blocker(&fence, 5).unwrap()(0), "already reached");
    }

    /// Every queue `create_queue` makes is counted (#20).
    #[test]
    fn command_queues_are_counted() {
        let Some(metal) = crate::msc::test_resource(Metal::new()) else { return };
        let before = queues_made();
        let _queues = [metal.create_queue().unwrap(), metal.create_queue().unwrap()];
        assert!(queues_made() >= before + 2);
    }

    /// Pipeline compiles run below the title's threads: Metal's compiler service takes the QoS of
    /// the thread that asks, and a pool at the default priority starved the frame (#605).
    #[test]
    fn pipeline_compiles_run_at_the_lowest_default_priority() {
        let (tx, rx) = std::sync::mpsc::channel();
        compile_later(Box::new(move || {
            let _ = tx.send((
                std::thread::current().name().map(str::to_owned),
                baremetal_platform::thread::current_qos(),
            ));
        }));
        let (name, qos) = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("a compile thread ran the job");
        assert_eq!(name.as_deref(), Some("pipeline-compile"));
        assert_eq!(qos, (baremetal_platform::thread::QOS_CLASS_DEFAULT, -15));
    }

    use super::*;
    use crate::backend::{Dispatch, RootArgs};
    use crate::mem::{Region, page_size};

    /// `dst[i] = src[i] * k.x + k.y` for `numthreads(64)`, root signature
    /// `RootConstants(num32BitConstants=2, b0), SRV(t0), UAV(u0)` (the `--demo` shader, compiled by dxc;
    /// our own HLSL, not a title shader).
    const AFFINE: &[u8] = include_bytes!("../tests/affine.dxil");
    const N: usize = 4096;

    fn backend() -> Option<Metal> {
        if !std::path::Path::new(crate::msc::DEFAULT_DYLIB).exists()
            && std::env::var_os("BAREMETAL_MSC_DYLIB").is_none()
        {
            crate::msc::skip_or_fail("Metal Shader Converter not installed");
            return None;
        }
        Metal::for_shader_test()
    }

    /// Three arrays in one zero-copy buffer: a, b, c.
    struct Mem {
        region: Region,
        buf: Buffer,
        part: usize,
    }

    impl Mem {
        fn new(m: &Metal) -> Mem {
            let part = (N * 4).next_multiple_of(page_size());
            let region = Region::new(3 * part, None).unwrap();
            let buf = m.wrap_title_memory(region.ptr, region.len).unwrap();
            Mem { region, buf, part }
        }
        fn at(&self, i: usize) -> *mut u32 {
            // SAFETY: i < 3, inside the region.
            unsafe { self.region.ptr.add(i * self.part).cast() }
        }
        fn gpu(&self, m: &Metal, i: usize) -> u64 {
            m.gpu_address(&self.buf, self.at(i).cast())
        }
        fn set(&self, i: usize, f: impl Fn(usize) -> u32) {
            // SAFETY: the GPU is idle or not yet submitted when tests call this.
            (0..N).for_each(|j| unsafe { self.at(i).add(j).write_volatile(f(j)) });
        }
        fn get(&self, i: usize, j: usize) -> u32 {
            // SAFETY: tests read after the fence wait.
            unsafe { self.at(i).add(j).read_volatile() }
        }
    }

    /// `out = in * mul + add` over a root signature of constants, SRV, UAV.
    fn step<'a>(
        m: &Metal,
        p: &'a Pipeline,
        mem: &'a Mem,
        (src, dst): (usize, usize),
        (mul, add): (u32, u32),
    ) -> Dispatch<'a, Metal> {
        Dispatch {
            pipeline: p,
            root: RootArgs::default()
                .constants(&[mul, add])
                .address(mem.gpu(m, src))
                .address(mem.gpu(m, dst)),
            resources: vec![&mem.buf],
            heaps: Default::default(),
            heap_access: Default::default(),
            root_heap_views: None,
            groups: [N / 64, 1, 1],
            threads_per_group: [64, 1, 1],
            indirect: None,
            count: None,
            barrier_before: crate::backend::BarrierBefore::Required,
        }
    }

    /// The D3D12 pattern of the title: queue A dispatches and signals fence N; queue B waits for N
    /// and dispatches over the same memory; the CPU waits. B is submitted first, so it is the fence
    /// and not the submission order that makes the result right.
    #[test]
    fn queue_b_waits_for_queue_a_over_the_same_buffer() {
        let Some(m) = backend() else { return };
        let _flight = crate::gfx::FLIGHTS_IN_TESTS.read().unwrap_or_else(|e| e.into_inner());
        let (qa, qb) = (m.create_queue().unwrap(), m.create_queue().unwrap());
        let fence = m.create_fence(0).unwrap();
        let done = m.create_fence(0).unwrap();
        let p = m.create_compute_pipeline(AFFINE).unwrap();
        let mem = Mem::new(&m);
        mem.set(0, |i| i as u32);

        // B: c = b * 3, after fence reaches 7; signals `done` 1.
        let b_work = [step(&m, &p, &mem, (1, 2), (3, 0))];
        m.submit(
            &qb,
            &Submission {
                waits: &[(&fence, 7)],
                dispatches: &b_work,
                signals: &[(&done, 1)],
            },
        )
        .unwrap();
        assert!(!m.wait(&done, 1, 50), "B ran before A signalled");
        assert_eq!(m.completed(&fence), 0);

        // A: b = a * 2 + 1; signals fence 7.
        let a_work = [step(&m, &p, &mem, (0, 1), (2, 1))];
        m.submit(
            &qa,
            &Submission {
                waits: &[],
                dispatches: &a_work,
                signals: &[(&fence, 7)],
            },
        )
        .unwrap();
        assert!(m.wait(&done, 1, 5000), "timed out");
        assert!(m.completed(&fence) >= 7);
        let ok = (0..N).all(|i| mem.get(2, i) == (i as u32 * 2 + 1) * 3);
        assert!(ok, "c[i] must be (a[i]*2+1)*3");
    }

    /// `ID3D12Fence::Signal` from the CPU releases a queue that waits (a title Signal / `hold.rs`).
    #[test]
    fn cpu_signal_releases_a_waiting_queue() {
        let Some(m) = backend() else { return };
        let _flight = crate::gfx::FLIGHTS_IN_TESTS.read().unwrap_or_else(|e| e.into_inner());
        let q = m.create_queue().unwrap();
        let (gate, done) = (m.create_fence(0).unwrap(), m.create_fence(0).unwrap());
        let p = m.create_compute_pipeline(AFFINE).unwrap();
        let mem = Mem::new(&m);
        mem.set(0, |i| i as u32);
        let w = [step(&m, &p, &mem, (0, 1), (5, 7))];
        m.submit(
            &q,
            &Submission {
                waits: &[(&gate, 1)],
                dispatches: &w,
                signals: &[(&done, 1)],
            },
        )
        .unwrap();
        assert!(!m.wait(&done, 1, 50));
        m.signal(&gate, 1);
        assert!(m.wait(&done, 1, 5000));
        assert!((0..N).all(|i| mem.get(1, i) == i as u32 * 5 + 7));
    }

    /// Many submissions in flight over several queues, chained by fence values, one CPU wait: a
    /// frame's worth of the pattern above (35 submissions, alternating queues, `x = x * 1 + 1`).
    #[test]
    fn many_submissions_in_flight_one_wait() {
        let Some(m) = backend() else { return };
        let _flight = crate::gfx::FLIGHTS_IN_TESTS.read().unwrap_or_else(|e| e.into_inner());
        const SUBS: u64 = 64;
        let queues: Vec<_> = (0..4).map(|_| m.create_queue().unwrap()).collect();
        let chain = m.create_fence(0).unwrap();
        let p = m.create_compute_pipeline(AFFINE).unwrap();
        let mem = Mem::new(&m);
        mem.set(0, |_| 0);
        // Ping-pong between arrays 0 and 1: each step adds 1 to what the previous step wrote.
        let works: Vec<_> = (0..SUBS)
            .map(|s| {
                let (src, dst) = if s % 2 == 0 { (0, 1) } else { (1, 0) };
                [step(&m, &p, &mem, (src, dst), (1, 1))]
            })
            .collect();
        let t = std::time::Instant::now();
        // In order (a queue runs its command buffers in order, so reversing would deadlock): only the
        // fence makes queue k+1 wait for queue k.
        for s in 0..SUBS {
            let waits = [(&chain, s)];
            let signals = [(&chain, s + 1)];
            m.submit(
                &queues[s as usize % queues.len()],
                &Submission {
                    waits: &waits,
                    dispatches: &works[s as usize],
                    signals: &signals,
                },
            )
            .unwrap();
        }
        assert!(
            m.wait(&chain, SUBS, 10_000),
            "timed out at {}",
            m.completed(&chain)
        );
        eprintln!(
            "{SUBS} dependent submissions over 4 queues: {:?}",
            t.elapsed()
        );
        // SUBS is even: the last write is array 0.
        assert!((0..N).all(|i| mem.get(0, i) == SUBS as u32));
    }

    /// The heaps' sets are the default only from 32 GiB (the world's set holds 17 to 18 GB) and the
    /// pool's queue set only from 48 GiB, `heap` forces the heaps' sets alone on any Mac, `0` names
    /// everything per encoder and `1` adds the pool's queue set above 16 GiB.
    #[test]
    fn the_default_residency_mode_follows_the_macs_memory() {
        const GIB: u64 = 1 << 30;
        assert_eq!(residency_mode(None, true, 18 * GIB), (false, false));
        assert_eq!(residency_mode(None, true, 32 * GIB), (true, false));
        assert_eq!(residency_mode(None, true, 48 * GIB), (true, true));
        assert_eq!(residency_mode(None, false, 64 * GIB), (false, false));
        assert_eq!(residency_mode(Some("heap"), true, 16 * GIB), (true, false));
        assert_eq!(residency_mode(Some("heap"), false, 16 * GIB), (false, false));
        assert_eq!(residency_mode(Some("heap:5500"), true, 11 * GIB), (true, false), "heap sets held to a limit");
        assert_eq!(residency_mode(Some("heap:5500"), true, 64 * GIB), (true, false), "no pool set either");
        assert_eq!(residency_mode(Some("0"), true, 64 * GIB), (false, false));
        assert_eq!(residency_mode(Some("pool:16384:0"), true, 12 * GIB), (true, true), "the pool's set on a phone too");
        assert_eq!(residency_mode(Some(" pool "), true, 8 * GIB), (true, true));
        assert_eq!(residency_mode(Some("pool"), false, 64 * GIB), (false, false), "no sets, no pool set");
        assert_eq!(residency_mode(Some("pool-relief:16384:0"), true, 12 * GIB), (true, true), "relief is a pool set too");
        assert_eq!(residency_mode(Some("1"), true, 16 * GIB), (true, false));
        assert_eq!(residency_mode(Some("1"), true, 24 * GIB), (true, true));
        assert!(physical_memory() >= GIB);
    }

    #[test]
    fn missing_msc_returns_error_instead_of_panicking() {
        let mut m = Metal::new().expect("Metal device available on macOS");
        m.msc = crate::msc::Msc::open("/nonexistent/libmetalirconverter.dylib").map(std::sync::Arc::new);
        // Non-shader operations still succeed without MSC.
        let q = m.create_queue().unwrap();
        let f = m.create_fence(0).unwrap();
        m.signal(&f, 1);
        assert_eq!(m.completed(&f), 1);
        drop(q);
        // Shader conversion returns an Err instead of panicking.
        assert!(m.create_compute_pipeline(AFFINE).is_err());
    }

    #[test]
    fn recommended_working_set_is_nonzero_on_real_hardware() {
        let m = Metal::new().expect("Metal device available on macOS");
        assert!(m.recommended_working_set() > 0);
    }

    /// A pipeline still compiling when the wait ends is not an error: the same call later picks
    /// it up, and nothing is compiled twice.
    #[test]
    fn a_pipeline_still_compiling_is_picked_up_later() {
        let Some(m) = backend() else { return };
        let none = std::time::Duration::ZERO;
        let (tx, rx) = std::sync::mpsc::channel();
        m.compiling.borrow_mut().insert(compile_key(AFFINE, None), (rx, Default::default()));
        assert!(m.create_compute_pipeline_within(AFFINE, None, none).unwrap().is_none());
        // Not waited for again, whatever the frame has left.
        let asked = std::time::Instant::now();
        assert!(m.create_compute_pipeline_within(AFFINE, None, std::time::Duration::from_secs(30)).unwrap().is_none());
        assert!(asked.elapsed() < std::time::Duration::from_secs(10));
        let deadline = crate::archive::compile_deadline(std::time::Duration::ZERO);
        tx.send(crate::archive::Sendable((crate::live_source::arrivals(), m.compiler().unwrap().compute(AFFINE, None, deadline)))).unwrap();
        assert!(m.create_compute_pipeline_within(AFFINE, None, none).unwrap().is_some());
        assert!(m.compiling.borrow().is_empty());
        // One nothing has started is compiled on its own thread and waited for.
        let other = include_bytes!("../tests/fixtures/heap_rw.dxil");
        assert!(m.create_compute_pipeline_within(other, None, std::time::Duration::MAX).unwrap().is_some());
        assert!(m.compiling.borrow().is_empty());
    }

    /// A fence rewound to 0 on the CPU or GPU and signalled to 1 again keeps waiting for each new
    /// command buffer even though `MTLSharedEvent.signaledValue` only increases.
    #[test]
    fn rewound_and_repeated_fence_signals_order_work_across_cycles() {
        let Some(m) = backend() else { return };
        let _flight = crate::gfx::FLIGHTS_IN_TESTS.read().unwrap_or_else(|e| e.into_inner());
        let (qa, qb) = (m.create_queue().unwrap(), m.create_queue().unwrap());
        let (gate, fence, done) = (
            m.create_fence(0).unwrap(),
            m.create_fence(5).unwrap(),
            m.create_fence(0).unwrap(),
        );
        assert_eq!(m.completed(&fence), 5);
        let p = m.create_compute_pipeline(AFFINE).unwrap();
        let mem = Mem::new(&m);

        for round in 1..=2u32 {
            mem.set(0, |i| i as u32 + round);
            mem.set(1, |_| 0);
            mem.set(2, |_| 0);
            m.signal(&gate, 0);
            m.signal(&fence, 0);
            m.signal(&done, 0);
            assert_eq!(m.completed(&fence), 0, "round {round}: CPU rewind");

            let a_work = [step(&m, &p, &mem, (0, 1), (2, round))];
            let b_work = [step(&m, &p, &mem, (1, 2), (3, 0))];
            m.submit(
                &qa,
                &Submission {
                    waits: &[(&gate, 1)],
                    dispatches: &a_work,
                    signals: &[(&fence, 1)],
                },
            )
            .unwrap();
            m.submit(
                &qb,
                &Submission {
                    waits: &[(&fence, 1)],
                    dispatches: &b_work,
                    signals: &[(&done, 1)],
                },
            )
            .unwrap();
            assert!(!m.wait(&fence, 1, 30), "round {round}: fence fired while gated");
            assert!(!m.wait(&done, 1, 30), "round {round}: consumer ran before producer");
            assert_eq!(m.completed(&fence), 0);

            m.signal(&gate, 1);
            assert!(m.wait(&done, 1, 5000), "round {round}: timed out");
            assert_eq!(m.completed(&fence), 1);
            assert!((0..N).all(|i| mem.get(2, i) == ((i as u32 + round) * 2 + round) * 3));
        }

        // Pipelined GPU rewind: Queue A rewinds `fence` to 0, then gated work signals 1 again.
        m.signal(&gate, 0);
        m.signal(&done, 0);
        mem.set(2, |_| 0);
        m.submit(&qa, &Submission { waits: &[], dispatches: &[], signals: &[(&fence, 0)] }).unwrap();
        let a_work = [step(&m, &p, &mem, (0, 1), (4, 1))];
        let b_work = [step(&m, &p, &mem, (1, 2), (2, 0))];
        m.submit(&qa, &Submission { waits: &[(&gate, 1)], dispatches: &a_work, signals: &[(&fence, 1)] }).unwrap();
        m.submit(&qb, &Submission { waits: &[(&fence, 1)], dispatches: &b_work, signals: &[(&done, 1)] }).unwrap();
        assert!(!m.wait(&done, 1, 30), "consumer skipped pipelined GPU rewind");
        m.signal(&gate, 1);
        assert!(m.wait(&done, 1, 5000));
        assert!((0..N).all(|i| mem.get(2, i) == ((i as u32 + 2) * 4 + 1) * 2));

        // Consumer encodes Wait(1) before Producer queues Signal(0) then gated Signal(1):
        // Signal(0) must not wake Wait(1) prematurely, and Signal(1) must wake it across epochs.
        m.signal(&gate, 0);
        m.signal(&fence, 0);
        m.signal(&done, 0);
        mem.set(1, |_| 0);
        mem.set(2, |_| 0);
        let a_work = [step(&m, &p, &mem, (0, 1), (5, 3))];
        let b_work = [step(&m, &p, &mem, (1, 2), (2, 0))];
        m.submit(&qb, &Submission { waits: &[(&fence, 1)], dispatches: &b_work, signals: &[(&done, 1)] }).unwrap();
        m.submit(&qa, &Submission { waits: &[], dispatches: &[], signals: &[(&fence, 0)] }).unwrap();
        m.submit(&qa, &Submission { waits: &[(&gate, 1)], dispatches: &a_work, signals: &[(&fence, 1)] }).unwrap();
        assert!(!m.wait(&done, 1, 30), "Signal(0) woke pre-queued Wait(1) prematurely");
        m.signal(&gate, 1);
        assert!(m.wait(&done, 1, 5000), "carried waiter did not wake on Signal(1)");
        assert!((0..N).all(|i| mem.get(2, i) == ((i as u32 + 2) * 5 + 3) * 2));
    }
}

/// Why Metal refused to wrap `len` bytes at `ptr`, as far as can be told: a range longer than
/// the device's longest buffer (6,144 MiB on an iPhone 17 Pro Max, less than the 6.1 GiB
/// physical pool the title asks for), else its alignment or size.
fn refused_wrap(dev: &Dev, ptr: *mut u8, len: usize) -> String {
    let most = dev.maxBufferLength();
    if len > most {
        format!(
            "newBufferWithBytesNoCopy refused {} MiB at {ptr:p}: longer than this device's longest buffer ({} MiB); \
             a pool of title memory must be no longer than that to be shown to the GPU",
            len >> 20,
            most >> 20
        )
    } else {
        format!("newBufferWithBytesNoCopy refused {len} bytes at {ptr:p} (alignment or size; the longest buffer is {} MiB)", most >> 20)
    }
}
