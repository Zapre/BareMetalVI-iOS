//! The seam baremetal-gpu's `host.rs` / `queue.rs` / `fence.rs` would call instead of D3D12, first
//! slice: queues, fences, compute pipelines from DXIL, compute dispatch over title memory.
//!
//! Platform neutral on purpose (no Metal types), so the D3D12 host can implement it too and the
//! title-facing objects (`queue.rs`, `fence.rs`, `hold.rs`) stay as they are. One submission is one
//! `ExecuteCommandLists` worth of work: waits, then dispatches in order, then signals. Nothing in it
//! waits for the GPU; completion is observed through fences.

/// How a dispatch's top-level argument buffer is laid out: root constants inline, root SRV/UAV/CBV
/// as 64-bit GPU addresses, in root-parameter order (what `IRCompiler` makes of a root signature).
#[derive(Default, Clone, Debug)]
pub struct RootArgs(pub Vec<u8>);

impl RootArgs {
    pub fn constants(mut self, words: &[u32]) -> Self {
        self.0.reserve(words.len() * 4);
        words.iter().for_each(|w| self.0.extend_from_slice(&w.to_le_bytes()));
        self
    }

    /// Appends `dwords` zeroed root-constant dwords and returns their byte offset, for a caller
    /// that writes them in place with [`Self::set_dword`] (no scratch vector, no second copy).
    pub fn zeroed_dwords(&mut self, dwords: usize) -> usize {
        let at = self.0.len();
        self.0.resize(at + dwords * 4, 0);
        at
    }

    /// Writes dword `index` of the block [`Self::zeroed_dwords`] put at byte offset `at`.
    /// Panics if `index` lies past the end of the arguments.
    pub fn set_dword(&mut self, at: usize, index: usize, value: u32) {
        let from = at + index * 4;
        self.0[from..from + 4].copy_from_slice(&value.to_le_bytes());
    }

    /// A root view (SRV, UAV or CBV): a GPU address, 8-byte aligned.
    pub fn address(mut self, gpu: u64) -> Self {
        self.0.resize(self.0.len().next_multiple_of(8), 0);
        self.0.extend(gpu.to_le_bytes());
        self
    }
}

/// `root` with the GPU address `gpu` at byte `offset` (zeros before it where `root` ends sooner), put
/// together in `room`.
pub fn with_address<'a>(room: &'a mut Vec<u8>, root: &[u8], offset: usize, gpu: u64) -> &'a [u8] {
    room.clear();
    room.extend_from_slice(root);
    if room.len() < offset + 8 {
        room.resize(offset + 8, 0);
    }
    room[offset..offset + 8].copy_from_slice(&gpu.to_le_bytes());
    room
}

/// One root parameter of a [`RootLayout`]: what a translated shader declares at a register.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RootParam {
    /// `dwords` root constants at `b<register>` of `space`: inline in the argument buffer.
    Constants { register: u32, space: u32, dwords: u32 },
    /// A root CBV (`b`), SRV (`t`) or UAV (`u`): a 64-bit GPU address in the argument buffer.
    Cbv { register: u32, space: u32 },
    Srv { register: u32, space: u32 },
    Uav { register: u32, space: u32 },
}

/// The root signature of translated shaders, which carry none: parameters in the order
/// [`RootArgs`] is filled in, descriptor heaps indexed directly. Without one a backend takes the
/// signature the shader itself embeds (DXIL compiled by dxc), or its own default layout.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct RootLayout {
    pub params: Vec<RootParam>,
    /// The shader reads the memory of a raw buffer view out of range as 0 and drops its writes
    /// (`D3D12` hardware does; Metal needs the converter told).
    pub bounds_checked: bool,
    /// Static samplers, `s<n>` at position n in space 0: the words of a
    /// `D3D12_STATIC_SAMPLER_DESC` up to `MaxLOD` (filter, address U, V, W, LOD bias as f32 bits,
    /// anisotropy, comparison, border, minimum and maximum LOD as f32 bits).
    pub static_samplers: Vec<[u32; 10]>,
}

/// What [`ComputeBackend::wrap_watched`] wraps: the arguments of `wrap_title_memory`,
/// `wrap_title_span` or `wrap_title_alias`.
#[derive(Clone, Copy)]
pub enum Wrap<'a> {
    Memory(*mut u8, usize),
    Span(usize, &'a [(usize, *mut u8, usize)]),
    /// With where in their pools its pages are now, `(address, length)`: the title may map others at
    /// the address later, and the buffer keeps these.
    Alias(*mut u8, usize, &'a [(usize, usize)]),
}

/// Stage bit in [`HeapAccess::all_stages`] for compute, vertex, or mesh shaders.
pub const STAGE_FIRST: u8 = 1;
/// Stage bit in [`HeapAccess::all_stages`] for fragment shaders.
pub const STAGE_FRAGMENT: u8 = 2;

/// A contiguous `[start, end)` range of entries in `Heaps::resource` that a translated shader stage
/// may dereference (`writes`: through an unordered-access view; `fragment`: fragment stage on a
/// render pass, ignored on compute).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeapRange {
    pub start: usize,
    pub end: usize,
    pub writes: bool,
    pub fragment: bool,
    /// The legacy span of all pool-pair entries, used for residency and conservative ordering.
    pub pool_pairs: bool,
}

/// Which entries of `Heaps::resource` a draw or dispatch may reach when residency sets are off.
#[derive(Clone, Copy, Debug)]
pub struct HeapAccess<'a> {
    /// Stage mask (`STAGE_FIRST`, `STAGE_FRAGMENT`) of stages that index `Heaps::resource` without
    /// a static bound (bindless `ResourceDescriptorHeap`, dynamic table offset, or untranslated
    /// DXIL); `0` when every stage is bounded by `ranges`.
    pub all_stages: u8,
    /// Whether any stage in `all_stages` may write through an unbounded unordered-access view.
    pub all_writes: bool,
    /// Statically bounded entry ranges accessed by the command's stages.
    pub ranges: &'a [HeapRange],
    /// Every bounded heap access resolved to a range during submit preparation.
    pub ranges_complete: bool,
    /// This command can access GPU-translated descriptor slots.
    pub guest_descriptors: bool,
    /// The compute shader is known to use only buffers and samplers, even at dynamic heap indices.
    pub buffer_only: bool,
}

impl Default for HeapAccess<'_> {
    fn default() -> Self {
        HeapAccess {
            all_stages: STAGE_FIRST | STAGE_FRAGMENT,
            all_writes: true,
            ranges: &[],
            ranges_complete: false,
            guest_descriptors: false,
            buffer_only: false,
        }
    }
}

/// A recorded title barrier may be elided if the backend can prove independence. A required
/// boundary (such as an implicit list boundary) takes precedence when several markers coalesce.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum BarrierBefore {
    #[default]
    None,
    Title,
    Required,
}

impl BarrierBefore {
    pub fn is_set(self) -> bool {
        self != Self::None
    }
}

/// One `Dispatch` call: the pipeline, its root arguments, the memory it touches (for residency),
/// and the group counts and sizes.
pub struct Dispatch<'a, B: ComputeBackend + ?Sized> {
    pub pipeline: &'a B::Pipeline,
    pub root: RootArgs,
    /// Every title buffer the shader reaches through `root` (heap-referenced resources are made
    /// resident by the heaps themselves).
    pub resources: Vec<&'a B::Buffer>,
    pub heaps: Heaps<'a, B>,
    pub heap_access: HeapAccess<'a>,
    /// Bound root-view heap slots and their write flags, when every pool-pair index is known.
    pub root_heap_views: Option<Vec<(usize, bool)>>,
    pub groups: [usize; 3],
    pub threads_per_group: [usize; 3],
    /// `ExecuteIndirect`: the group counts are read on the GPU from this title address (three
    /// words) instead of `groups`. A record that asks for more than 2^22 groups in all
    /// dispatches nothing.
    pub indirect: Option<(&'a B::Buffer, *const u8)>,
    /// `ExecuteIndirect` with a count buffer: the count's title address and this record's index.
    /// The record runs only if the index is below the count, which the GPU reads when it runs.
    pub count: Option<(&'a B::Buffer, *const u8, u32)>,
    /// Whether the title recorded a barrier or pipeline sync since the previous dispatch of this
    /// pass, or the host placed an implicit list boundary here.
    pub barrier_before: BarrierBefore,
}

/// The descriptor heaps a draw or dispatch binds (`SetDescriptorHeaps`): slot 0 and slot 1.
pub struct Heaps<'a, B: ComputeBackend + ?Sized> {
    pub resource: Option<&'a B::Heap>,
    pub sampler: Option<&'a B::Heap>,
}

impl<B: ComputeBackend + ?Sized> Default for Heaps<'_, B> {
    fn default() -> Self {
        Heaps {
            resource: None,
            sampler: None,
        }
    }
}

/// Work for one queue: wait for fence values, run dispatches in order, signal fence values.
pub struct Submission<'a, B: ComputeBackend + ?Sized> {
    pub waits: &'a [(&'a B::Fence, u64)],
    pub dispatches: &'a [Dispatch<'a, B>],
    pub signals: &'a [(&'a B::Fence, u64)],
}

pub trait ComputeBackend {
    /// `ID3D12CommandQueue`.
    type Queue;
    /// `ID3D12Fence`: a 64-bit value that only rises.
    type Fence;
    /// A GPU-visible view of title memory (a pool, wrapped once).
    type Buffer;
    /// A compute pipeline state.
    type Pipeline;
    /// A descriptor heap (`ID3D12DescriptorHeap`): resource (CBV/SRV/UAV) or sampler.
    type Heap;

    fn create_queue(&self) -> Result<Self::Queue, String>;
    fn create_fence(&self, initial: u64) -> Result<Self::Fence, String>;
    /// The longest buffer the device makes, in bytes (Metal's `maxBufferLength`: 6,144 MiB on an
    /// iPhone 17 Pro Max). A pool of title memory longer than this is wrapped in pieces
    /// ([`pool_piece`]).
    fn longest_buffer(&self) -> usize {
        usize::MAX
    }
    /// Wrap `ptr..ptr+len` (page-aligned) without copying; it stays mapped while the buffer lives.
    fn wrap_title_memory(&self, ptr: *mut u8, len: usize) -> Result<Self::Buffer, String>;
    /// Like [`Self::wrap_title_memory`], for short-lived host-owned buffer memory: stays
    /// encoder-named rather than joining a queue residency set, and stores `true` into `released`
    /// once the backend and every command buffer, view, or heap referencing it have let go of the
    /// buffer. The caller keeps `ptr..ptr+len` mapped until `released` is `true` and submitted
    /// work has finished.
    fn wrap_title_memory_tracked(
        &self,
        ptr: *mut u8,
        len: usize,
        released: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Self::Buffer, String> {
        let buf = self.wrap_title_memory(ptr, len)?;
        released.store(true, std::sync::atomic::Ordering::Release);
        Ok(buf)
    }
    /// A buffer over `len` bytes (a multiple of 64 KiB) that no single mapping holds: zero-filled
    /// memory in which each piece `(at, src, n)` (64 KiB multiples) shows the `n` bytes mapped at
    /// `src`, the same physical pages and not a copy, at offset `at`. Returns the buffer and
    /// where the host maps its bytes; that mapping lives as long as the GPU uses the buffer. The
    /// pieces are the pages as they are mapped now: mapping something else at `src` later does
    /// not change what the buffer shows. For title ranges whose pages come from several pools
    /// (a title maps 64 KiB physical pages into its reservations in any order, and makes buffer
    /// views across them).
    fn wrap_title_span(&self, _len: usize, _pieces: &[(usize, *mut u8, usize)]) -> Result<(Self::Buffer, *mut u8), String> {
        Err("this backend wraps single mappings only".into())
    }
    /// Wrap a transient title-address alias `ptr..ptr+len` (page-aligned) without copying: unlike
    /// [`Self::wrap_title_memory`] for long-lived physical-page pools, aliases stay encoder-named
    /// instead of joining a queue residency set so each command buffer retains them directly.
    fn wrap_title_alias(&self, ptr: *mut u8, len: usize) -> Result<Self::Buffer, String> {
        self.wrap_title_memory(ptr, len)
    }
    /// [`Self::wrap_title_memory`], [`Self::wrap_title_span`] or [`Self::wrap_title_alias`]
    /// ([`Wrap`]) of memory that may be given back to the system under the buffer once nothing
    /// uses it: `gone` is set when the buffer is gone for good, which is after the backend and
    /// every command buffer, view and heap that named it have let go of it. A GPU keeps a
    /// buffer's pages in memory while work that names it is in flight, so until then the pages
    /// are not the caller's to give back. A backend with no GPU behind it sets `gone` at once.
    fn wrap_watched(&self, wrap: Wrap<'_>, gone: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Result<(Self::Buffer, *mut u8), String> {
        gone.store(true, std::sync::atomic::Ordering::Release);
        match wrap {
            Wrap::Memory(ptr, len) => self.wrap_title_memory(ptr, len).map(|b| (b, ptr)),
            Wrap::Span(len, pieces) => self.wrap_title_span(len, pieces),
            Wrap::Alias(ptr, len, _) => self.wrap_title_alias(ptr, len).map(|b| (b, ptr)),
        }
    }
    /// The bytes of GPU memory the device holds for this process now, where the backend knows
    /// (Metal's `currentAllocatedSize`), for memory measurements.
    fn allocated_bytes(&self) -> u64 {
        0
    }
    /// A mark of the work submitted so far, for [`Self::work_done`]; `None` where the backend
    /// cannot tell when submitted work has finished (the caller then keeps its own bound).
    fn work_mark(&self) -> Option<u64> {
        None
    }
    /// Whether every piece of work submitted before `mark` ([`Self::work_mark`]) has finished on
    /// the GPU, completed or failed: what it read may be let go now.
    fn work_done(&self, _mark: u64) -> bool {
        true
    }
    /// Whether the backend has stopped giving work to the GPU for good (Metal: after a command
    /// buffer hung or faulted it, or the system revoked it): submissions are dropped from then on
    /// with nothing paid, so what queues hold will never run and the run is over.
    fn gpu_stopped(&self) -> bool {
        false
    }
    /// Lets go of backend objects retained for command buffers that have since finished, so their
    /// deallocators can run even when no new submission is made.
    fn reclaim_completed(&self) {}
    /// Whether [`Self::note_fill`] keeps what it is told (`BAREMETAL_TRACE_GATE=1` on Metal).
    fn traces_fills(&self) -> bool {
        false
    }
    /// What the fill about to be encoded at pointer `at` writes (title address, pool or span and
    /// offset), for the report of a command buffer that fails.
    fn note_fill(&self, _at: *const u8, _what: String) {}
    /// A zeroed buffer of the host's own (`len` bytes) and where the CPU writes it. It lives
    /// while the caller or work submitted with it holds it: memory the GPU reads after the
    /// caller let go (a page table that was replaced) must not be the caller's to free.
    fn host_buffer(&self, len: usize) -> Result<(Self::Buffer, *mut u8), String>;
    /// Makes `buffers` resident for everything submitted to `queue` from now on, so that dispatches
    /// and draws need not name them one by one (Metal: an `MTLResidencySet` of the title's pools,
    /// made once, committed when a pool joins, added to each queue once). Idempotent; a buffer
    /// leaves the set when it is dropped. The default does nothing (the backend names buffers per
    /// dispatch).
    fn make_resident(&self, _queue: &Self::Queue, _buffers: &[&Self::Buffer]) -> Result<(), String> {
        Ok(())
    }
    /// The bytes `buffer` holds, as the GPU's working set counts it (0 where the backend does not
    /// say): for the measure of buffers named per command buffer.
    fn buffer_len(&self, _buffer: &Self::Buffer) -> u64 {
        0
    }
    /// The memory `buffer` shows, where it is a wrap of memory and the backend keeps what it wraps:
    /// the address of its first byte in the host's address space and its length; `None` where the
    /// backend does not say. A view's GPU address is the buffer's plus the offset from that first
    /// byte ([`Self::gpu_address`]), so a pointer outside this range gives an address outside the
    /// buffer.
    fn buffer_range(&self, _buffer: &Self::Buffer) -> Option<(usize, usize)> {
        None
    }
    /// The GPU address of a title address inside `buffer` (`gpu = title + delta`).
    fn gpu_address(&self, buffer: &Self::Buffer, title: *const u8) -> u64;
    /// DXIL container (`baremetal_shader::emit` output) to a compute pipeline.
    fn create_compute_pipeline(&self, dxil: &[u8]) -> Result<Self::Pipeline, String>;
    /// The same for DXIL without a root signature, laid out as `layout` says.
    fn create_compute_pipeline_with(
        &self,
        dxil: &[u8],
        layout: &RootLayout,
    ) -> Result<Self::Pipeline, String>;
    /// As the two above, waiting at most `wait` for the pipeline: `None` while it is still being
    /// made, and the same call later picks it up. The default makes it at once, however long.
    fn create_compute_pipeline_within(
        &self,
        dxil: &[u8],
        layout: Option<&RootLayout>,
        _wait: std::time::Duration,
    ) -> Result<Option<Self::Pipeline>, String> {
        match layout {
            Some(l) => self.create_compute_pipeline_with(dxil, l),
            None => self.create_compute_pipeline(dxil),
        }
        .map(Some)
    }
    /// As [`Self::create_compute_pipeline_within`] with no wait, for a pipeline made ahead of its
    /// use: its compile may take as long as the use, which waits up to `longest`, would let it.
    fn start_compute_pipeline(
        &self,
        dxil: &[u8],
        layout: Option<&RootLayout>,
        _longest: std::time::Duration,
    ) -> Result<Option<Self::Pipeline>, String> {
        self.create_compute_pipeline_within(dxil, layout, std::time::Duration::ZERO)
    }
    /// Names a pipeline for diagnostics (`BAREMETAL_TRACE_GPU_FAILS`); the default does nothing.
    fn name_pipeline(&self, _p: &Self::Pipeline, _name: &str) {}
    /// Queue the work and return; never waits for the GPU.
    fn submit(&self, queue: &Self::Queue, work: &Submission<'_, Self>) -> Result<(), String>;
    /// `ID3D12Fence::Signal` from the CPU: queues waiting for `value` go on.
    fn signal(&self, fence: &Self::Fence, value: u64);
    /// `GetCompletedValue`.
    fn completed(&self, fence: &Self::Fence) -> u64;
    /// Block until the fence reaches `value`; false on timeout.
    fn wait(&self, fence: &Self::Fence, value: u64, timeout_ms: u64) -> bool;
    /// A closure that blocks the calling thread for up to `timeout_ms` until the fence reaches
    /// `value` (true when it did), usable after the caller let go of the backend and its lock;
    /// `None` when the backend can only be polled (the default).
    fn blocker(&self, _fence: &Self::Fence, _value: u64) -> Option<Box<dyn FnOnce(u64) -> bool>> {
        None
    }
}

/// What a piece of a pool starts on: the host's page size (16 KiB on Apple's arm64 devices).
const PIECE_ALIGN: usize = 1 << 14;

/// The piece of a pool of `len` bytes to wrap so that `[off, off + size)` of it is shown, as
/// `(start, length)`, where the device's longest buffer is `most` bytes. The whole pool where it
/// fits. Else the pool's first `most` bytes or its last: the two overlap, so every range lies in
/// one of them unless it starts before the last piece and ends after the first (in a pool of
/// 6.1 GiB on a device that makes 6,144 MiB, a range of more than 5.9 GiB) or the pool is more
/// than twice `most`. `None` for such a range. A range that runs past the pool's end is taken as
/// far as the pool goes.
pub fn pool_piece(len: usize, most: usize, off: usize, size: usize) -> Option<(usize, usize)> {
    if len <= most {
        return Some((0, len));
    }
    let most = most & !(PIECE_ALIGN - 1);
    if most == 0 || off >= len {
        return None;
    }
    let end = off.checked_add(size)?.min(len);
    if end <= most {
        return Some((0, most));
    }
    let start = (len - most).next_multiple_of(PIECE_ALIGN);
    (off >= start).then_some((start, len - start))
}

/// In the message of a conversion that failed only because its library is not here yet and was
/// asked for (a host that reads conversions made elsewhere, `baremetal_metal::live_source`): the
/// pipeline is put off, not refused, and made at a later use.
pub const LIBRARY_PENDING: &str = "its library was asked for from the PC";

/// The window of a pool of `len` bytes to wrap so that `[off, off + size)` of it is shown, as
/// `(start, length)`, where pools are wrapped a window at a time (`window` bytes, a power of
/// two; 0: whole pools). A GPU keeps a whole buffer in memory while a command uses any byte of
/// it, so a buffer over a 4 GiB pool pins 4 GiB for one vertex buffer; a window pins itself.
///
/// Windows of one length start half a length apart, so they overlap, and a range of up to half a
/// window lies whole in the one that starts at or before it. A longer range takes a window of
/// twice the length, and so on up to the whole pool. A caller that does not know how far a
/// shader reads from an address (a root view) passes 1 and is shown at least half a window from
/// it. `None` for a range that starts past the pool's end; one that runs past it is taken as far
/// as the pool goes. `(0, len)` is the whole pool.
pub fn pool_window(len: usize, window: usize, off: usize, size: usize) -> Option<(usize, usize)> {
    if off >= len {
        return None;
    }
    if window == 0 || len <= window {
        return Some((0, len));
    }
    let size = size.max(1).min(len - off);
    let mut span = window.next_power_of_two().max(2 * PIECE_ALIGN);
    while span / 2 < size {
        span = span.checked_mul(2)?;
    }
    if span >= len {
        return Some((0, len));
    }
    let start = off / (span / 2) * (span / 2);
    Some((start, span.min(len - start)))
}

/// Where the views of a pool's chunks are buffers of their own (one per chunk of `chunk` bytes,
/// each `reach` bytes longer than its chunk, and one more starting at each half chunk): the one
/// of those buffers that shows `[off, off + size)` of a pool of `len` bytes, as
/// `(start, length)`, so that a command is given the buffer a view already is and a page of the
/// pool is not counted against the GPU once for each. The buffer of the chunk the range starts
/// in if the range ends in it, else the one that starts at the half chunk at or before the
/// range. `None` for a range neither holds (longer than half a chunk and across a chunk's end)
/// or that starts past the pool's end: [`pool_window`] has a window for the first.
pub fn pool_chunk_window(len: usize, chunk: usize, reach: usize, off: usize, size: usize) -> Option<(usize, usize)> {
    if off >= len || chunk < 2 {
        return None;
    }
    let end = off + size.max(1).min(len - off);
    let member = |start: usize| (start, (len - start).min(chunk + reach));
    [off / chunk * chunk, off / (chunk / 2) * (chunk / 2)]
        .into_iter()
        .map(member)
        .find(|&(start, length)| end <= start + length)
}

#[cfg(test)]
mod pool_chunk_window_tests {
    use super::pool_chunk_window;

    const MIB: usize = 1 << 20;
    const CHUNK: usize = 64 * MIB;
    const REACH: usize = 64 << 10;

    #[test]
    fn a_range_inside_a_chunk_is_shown_by_the_chunks_own_buffer() {
        let len = 1000 * MIB;
        assert_eq!(pool_chunk_window(len, CHUNK, REACH, 0, 1), Some((0, CHUNK + REACH)));
        // In the second half of the chunk too: no buffer of a half chunk is made for it.
        assert_eq!(pool_chunk_window(len, CHUNK, REACH, 100 * MIB, 20 * MIB), Some((64 * MIB, CHUNK + REACH)));
        // A range longer than half a chunk, as long as it ends in the chunk (or in its reach).
        assert_eq!(pool_chunk_window(len, CHUNK, REACH, 70 * MIB, 58 * MIB), Some((64 * MIB, CHUNK + REACH)));
        assert_eq!(pool_chunk_window(len, CHUNK, REACH, 127 * MIB, MIB + REACH), Some((64 * MIB, CHUNK + REACH)));
    }

    #[test]
    fn a_range_across_a_chunks_end_is_shown_by_the_buffer_of_the_half_chunk() {
        let len = 1000 * MIB;
        assert_eq!(pool_chunk_window(len, CHUNK, REACH, 120 * MIB, 16 * MIB), Some((96 * MIB, CHUNK + REACH)));
        // Half a chunk always fits wherever it starts.
        for off in [0, 31 * MIB, 32 * MIB, 63 * MIB, 95 * MIB, 96 * MIB + 5] {
            let (start, length) = pool_chunk_window(len, CHUNK, REACH, off, 32 * MIB).unwrap();
            assert!(start <= off && off + 32 * MIB <= start + length, "{off}");
            assert_eq!(start % (CHUNK / 2), 0);
        }
        // Longer than that and across a chunk's end: neither buffer holds it.
        assert_eq!(pool_chunk_window(len, CHUNK, REACH, 60 * MIB, 40 * MIB), None);
        assert_eq!(pool_chunk_window(len, CHUNK, REACH, 0, 200 * MIB), None);
    }

    #[test]
    fn the_last_buffers_end_with_the_pool() {
        let len = 100 * MIB;
        assert_eq!(pool_chunk_window(len, CHUNK, REACH, 90 * MIB, MIB), Some((64 * MIB, 36 * MIB)));
        // A range that runs past the pool is taken as far as the pool goes.
        assert_eq!(pool_chunk_window(len, CHUNK, REACH, 99 * MIB, 5 * MIB), Some((64 * MIB, 36 * MIB)));
        assert_eq!(pool_chunk_window(len, CHUNK, REACH, 100 * MIB, 1), None);
        // A pool no longer than a chunk and its reach: the whole pool.
        assert_eq!(pool_chunk_window(40 * MIB, CHUNK, REACH, 39 * MIB, MIB), Some((0, 40 * MIB)));
        assert_eq!(pool_chunk_window(CHUNK + REACH, CHUNK, REACH, 5, 5), Some((0, CHUNK + REACH)));
    }
}

#[cfg(test)]
mod pool_window_tests {
    use super::pool_window;

    const MIB: usize = 1 << 20;

    #[test]
    fn no_window_or_a_small_pool_is_the_whole_pool() {
        assert_eq!(pool_window(4000 * MIB, 0, 123, 456), Some((0, 4000 * MIB)));
        assert_eq!(pool_window(20 * MIB, 32 * MIB, 5 * MIB, MIB), Some((0, 20 * MIB)));
        assert_eq!(pool_window(32 * MIB, 32 * MIB, 5 * MIB, MIB), Some((0, 32 * MIB)));
    }

    #[test]
    fn a_range_lies_whole_in_its_window_and_the_window_in_the_pool() {
        let (len, window) = (3977 * MIB, 32 * MIB);
        let mut seen = std::collections::BTreeSet::new();
        for off in (0..len).step_by(7 * MIB + 4096) {
            for size in [1, 4096, 3 * MIB, 16 * MIB, 16 * MIB + 1, 100 * MIB, 1900 * MIB, 3000 * MIB] {
                let (start, piece) = pool_window(len, window, off, size).unwrap();
                let end = (off + size).min(len);
                assert!(start <= off && end <= start + piece, "{off:#x}+{size:#x} in {start:#x}+{piece:#x}");
                assert!(start + piece <= len && start % (1 << 14) == 0);
                seen.insert((start, piece));
            }
        }
        // Small ranges take a window, not the pool.
        assert_eq!(pool_window(len, window, 100 * MIB + 5, 4096), Some((96 * MIB, 32 * MIB)));
        assert_eq!(pool_window(len, window, 111 * MIB, 16 * MIB), Some((96 * MIB, 32 * MIB)));
        // One byte more than half a window: the next length.
        assert_eq!(pool_window(len, window, 111 * MIB, 16 * MIB + 1), Some((96 * MIB, 64 * MIB)));
        // A range of half the pool or more: the pool.
        assert_eq!(pool_window(len, window, 5 * MIB, 3000 * MIB), Some((0, len)));
        assert!(seen.len() > 100);
    }

    #[test]
    fn an_address_of_unknown_reach_is_shown_half_a_window_on() {
        let (len, window) = (1024 * MIB, 32 * MIB);
        for off in [0, 1, 16 * MIB - 1, 16 * MIB, 31 * MIB, 500 * MIB + 77] {
            let (start, piece) = pool_window(len, window, off, 1).unwrap();
            assert!(start + piece - off > 16 * MIB, "{off:#x}");
        }
        // But for the pool's end.
        assert_eq!(pool_window(len, window, 1024 * MIB - 5, 1), Some((1008 * MIB, 16 * MIB)));
    }

    #[test]
    fn the_last_window_ends_with_the_pool_and_a_range_past_the_end_is_none() {
        let len = 100 * MIB + (1 << 16);
        assert_eq!(pool_window(len, 32 * MIB, 99 * MIB, 4 * MIB), Some((96 * MIB, 4 * MIB + (1 << 16))));
        assert_eq!(pool_window(len, 32 * MIB, len, 1), None);
        assert_eq!(pool_window(len, 32 * MIB, len + 5, 1), None);
    }

    #[test]
    fn a_window_that_is_no_power_of_two_is_taken_up_to_one() {
        assert_eq!(pool_window(1024 * MIB, 24 * MIB, 40 * MIB, 4096), Some((32 * MIB, 32 * MIB)));
        assert_eq!(pool_window(1024 * MIB, 1, 40 * MIB, 4096), Some((40 * MIB - (40 * MIB) % (1 << 14), 1 << 15)));
    }
}

#[cfg(test)]
mod pool_piece_tests {
    use super::pool_piece;

    const MIB: usize = 1 << 20;

    #[test]
    fn a_pool_the_device_can_wrap_is_one_piece() {
        assert_eq!(pool_piece(4096 * MIB, 6144 * MIB, 4000 * MIB, 96 * MIB), Some((0, 4096 * MIB)));
        assert_eq!(pool_piece(6144 * MIB, 6144 * MIB, 0, 6144 * MIB), Some((0, 6144 * MIB)));
        assert_eq!(pool_piece(1 << 16, usize::MAX, 0, 1), Some((0, 1 << 16)));
    }

    #[test]
    fn a_longer_pool_is_shown_by_its_first_part_or_its_last() {
        // The title's 6.1 GiB of physical pages on a phone whose longest buffer is 6,144 MiB.
        let (len, most) = (6246 * MIB + (1 << 16), 6144 * MIB);
        let high = len - most;
        assert_eq!(pool_piece(len, most, 0, 1), Some((0, most)));
        assert_eq!(pool_piece(len, most, most - 4096, 4096), Some((0, most)));
        // In both parts: the first.
        assert_eq!(pool_piece(len, most, high, 2048 * MIB), Some((0, most)));
        // Past the first part's end: the last.
        assert_eq!(pool_piece(len, most, most - 1, 2), Some((high, most)));
        assert_eq!(pool_piece(len, most, len - 1, 1), Some((high, most)));
        // A chunk and a page (what one pair of views shows) anywhere in the pool.
        for off in (0..len - (2049 * MIB)).step_by(64 * MIB) {
            let (start, piece) = pool_piece(len, most, off, 2048 * MIB + (1 << 16)).unwrap();
            assert!(start <= off && off + 2048 * MIB + (1 << 16) <= start + piece && piece <= most);
            assert_eq!(start % (1 << 14), 0);
        }
    }

    #[test]
    fn a_range_no_piece_holds_is_refused() {
        let (len, most) = (6246 * MIB, 6144 * MIB);
        assert_eq!(pool_piece(len, most, 0, len), None);
        assert_eq!(pool_piece(len, most, 50 * MIB, 6150 * MIB), None);
        // More than twice the longest buffer: the middle is in neither part.
        assert_eq!(pool_piece(20000 * MIB, most, 8000 * MIB, 1), None);
        assert_eq!(pool_piece(len, most, len, 1), None);
        assert_eq!(pool_piece(len, 100, 0, 1), None);
    }

    #[test]
    fn a_range_past_the_pools_end_is_taken_as_far_as_the_pool_goes() {
        let (len, most) = (6246 * MIB, 6144 * MIB);
        assert_eq!(pool_piece(len, most, len - MIB, 64 * MIB), Some((len - most, most)));
        assert_eq!(pool_piece(len, most, 0, usize::MAX), None);
    }

    #[test]
    fn a_piece_starts_on_a_host_page() {
        // A longest buffer that is no multiple of the page, and a pool that is.
        let (len, most) = (3 << 20, (2 << 20) + 100);
        let (start, piece) = pool_piece(len, most, len - 1, 1).unwrap();
        assert_eq!(start % (1 << 14), 0);
        assert!(piece <= most && start + piece == len);
    }
}
