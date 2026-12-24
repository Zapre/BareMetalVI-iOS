//! CPU-only host regressions: mirror stamps must follow precisely the resources and mappings
//! they resolved, without repeating backend writes for an unchanged entry.
use super::super::memory::{PoolInfo, PoolObserver};
use super::*;
use baremetal_backend::backend::{ComputeBackend, RootLayout, Submission};
use baremetal_backend::guest_descriptor::GuestEntry;

#[path = "policy_slot_tests.rs"]
mod policy_slot_tests;
#[path = "mirror_keep_tests.rs"]
mod mirror_keep_tests;
#[path = "long_study.rs"]
mod long_study;
#[path = "sea_draw_tests.rs"]
mod sea_draw_tests;

#[derive(Default)]
pub(in crate::native) struct Recording {
    /// `Some`: heap entries go into plain words by index, as Metal's argument buffer takes them,
    /// and not into the maps below (one heap; `table_study`).
    pub(in crate::native) flat: RefCell<Option<Vec<Flat>>>,
    /// The value of every fence signal submitted (and not refused), in order (#486).
    pub(in crate::native) signalled: RefCell<Vec<u64>>,
    textures: std::cell::Cell<usize>,
    guest_calls: RefCell<Vec<(Vec<GuestEntry>, u32, bool)>>,
    accept_guest: Cell<bool>,
    guest_feedback: RefCell<Option<Vec<(u32, GuestSlot)>>>,
    host_buffers: Cell<usize>,
    pub(in crate::native) writes: std::cell::Cell<u64>,
    pub(super) replays: std::cell::Cell<u64>,
    views: RefCell<Vec<(usize, ViewDesc)>>,
    pub(super) details: RefCell<HashMap<(usize, usize), EntryDetail>>,
    pub(super) capture_details: Cell<bool>,
    /// What the title's threads do as the host writes entries: at that count of [`Self::writes`], earliest last.
    #[allow(clippy::type_complexity)]
    meanwhile: RefCell<Vec<(u64, Box<dyn FnOnce()>)>>,
    wraps: RefCell<Vec<(usize, usize)>>,
    /// Where each alias of the title's mapping was said to have its pages in the pools.
    alias_pages: RefCell<Vec<Vec<(usize, usize)>>>,
    spans: RefCell<Vec<SpanPieces>>,
    /// Each span's pieces by its address, which no two share and nothing reads.
    span_pieces: RefCell<std::collections::BTreeMap<usize, SpanPieces>>,
    /// Work tracking, when set: the mark of the work submitted so far, and the mark below which
    /// all work has finished.
    pub(in crate::native) work: Cell<Option<(u64, u64)>>,
    reclaims: Cell<u64>,
    flush_calls: Cell<u64>,
    gone_flushes: Cell<u64>,
    /// Per-heap tracked buffer ownership mirroring Metal's `dense` / `retired` / `kept_until_done`.
    heap_bufs: RefCell<HashMap<(usize, usize), Rc<ReleaseToken>>>,
    retired_bufs: RefCell<HashMap<usize, Vec<Rc<ReleaseToken>>>>,
    kept_until_done: RefCell<std::collections::VecDeque<(Option<u64>, Vec<Rc<ReleaseToken>>)>>,
    flushes: Cell<u64>,
    /// Texture uploads: host texture, level, slice, and whether every byte was zero.
    uploads: RefCell<Vec<(usize, usize, usize, bool)>>,
    /// When set, what a GPU reading heap entries at any moment could tell is kept (`steps`).
    pub(in crate::native) keep_steps: Cell<bool>,
    /// What `reside_ahead` answers.
    pub(in crate::native) ahead: Cell<bool>,
    /// Answers `reside_ahead` instead, given the textures with their bytes and whether they wait
    /// (`textures/swap_order_tests.rs`).
    #[allow(clippy::type_complexity)]
    pub(in crate::native) set: RefCell<Option<Box<dyn FnMut(&[(Rc<usize>, u64)], bool) -> Vec<bool>>>>,
    /// Host bytes of each texture made while `set` is there.
    pub(in crate::native) sizes: RefCell<HashMap<usize, u64>>,
    /// Texture uploads and entries written, in order.
    pub(in crate::native) steps: RefCell<Vec<Step>>,
    /// Texels uploaded, by host texture, level and slice.
    pub(in crate::native) texels: RefCell<HashMap<(usize, usize, usize), Vec<u8>>>,
    /// The buffer each entry names, by heap and index (`entries_naming`).
    named: RefCell<HashMap<(usize, usize), Named>>,
    /// What reached the GPU, in order: submissions with passes, and presents (`take_shown`).
    shown: RefCell<Vec<Shown>>,
    /// A one-texel picture of each texture: the colour its last whole clear gave it.
    colours: RefCell<HashMap<usize, [f64; 4]>>,
    /// When set, `create_queue` / `create_fence` / `submit_passes` fail (#532).
    pub(in crate::native) refuse_queues: Cell<bool>,
    pub(in crate::native) refuse_textures: Cell<bool>,
    pub(in crate::native) refuse_fences: Cell<bool>,
    pub(in crate::native) refuse_submits: Cell<bool>,
    /// When set, a submission commits without its blit passes (#20).
    pub(in crate::native) refuse_blits: Cell<bool>,
    /// When set, a submission's fence signals complete as it is submitted, and the submissions
    /// that carried passes are counted in `passes_submitted`.
    pub(in crate::native) complete_on_submit: Cell<bool>,
    pub(in crate::native) passes_submitted: Cell<usize>,
    /// Every command buffer committed (not refused), in order: its passes and the values it
    /// signals at its end.
    pub(in crate::native) buffers: RefCell<Vec<(usize, Vec<u64>)>>,
}
/// One step of host textures becoming what heap entries show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::native) enum Step {
    /// A level of this host texture was uploaded.
    Filled(usize),
    /// A heap entry was written to show this host texture.
    Entry(usize),
    /// This host texture is resident for all work from here on (`reside_ahead`).
    Resident(usize),
}
/// One thing the recording backend was handed that the owner can see the result of.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::native) enum Shown {
    /// A submission with this many passes.
    Work(usize),
    /// A present of these textures, first under the others, and the screen it gives where every
    /// one of them has a colour: the first as it is, each later one blended over by its alpha
    /// (straight), as `PresentBackend::present` promises.
    Present(Vec<usize>, Option<[f64; 4]>),
}

impl Recording {
    /// What reached the GPU since the last call, in order.
    pub(in crate::native) fn take_shown(&self) -> Vec<Shown> {
        self.shown.take()
    }

    /// The texture a view was made of, or the texture itself.
    pub(in crate::native) fn whole(&self, t: usize) -> usize {
        match t & (1usize << 63) {
            0 => t,
            _ => self.views.borrow().get((t & !(1usize << 63)) - 1).map_or(t, |v| v.0),
        }
    }
}

/// A heap entry of [`Recording::flat`]: its words and what they name.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(in crate::native) struct Flat(pub [u64; 3], pub usize);
impl Recording {
    #[inline]
    fn flat_write(&self, i: usize, words: [u64; 3], names: usize) -> bool {
        let mut flat = self.flat.borrow_mut();
        let Some(flat) = flat.as_mut() else { return false };
        self.writes.set(self.writes.get() + 1);
        flat[i] = Flat(words, names);
        true
    }
}
struct ReleaseToken(Arc<AtomicBool>);
impl Drop for ReleaseToken {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}
pub(in crate::native) struct RecordedBuffer {
    _memory: Option<Box<[u32]>>,
    release: Option<Rc<ReleaseToken>>,
    /// What a wrap of title memory shows: its first byte and its length (`buffer_range`).
    wraps: Option<(usize, usize)>,
    /// Goes with the buffer ([`Named::alive`]).
    alive: Rc<()>,
}
/// The buffer an entry names: its address, what it wraps, and whether it is still there.
#[derive(Clone, Debug)]
pub(in crate::native) struct Named {
    buffer: usize,
    wraps: Option<(usize, usize)>,
    alive: std::rc::Weak<()>,
}
impl PartialEq for Named {
    fn eq(&self, other: &Self) -> bool { self.wraps == other.wraps }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::native) enum EntryDetail {
    Buffer(Option<(Format, bool)>),
    Image(Option<ViewDesc>, u32),
    Sampler(SamplerDesc, u32),
    Clear,
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::native) struct RecordedEntry(usize, u32, Option<Rc<EntryDetail>>, Option<Named>);
impl PartialEq<(usize, u32)> for RecordedEntry {
    fn eq(&self, other: &(usize, u32)) -> bool { (self.0, self.1) == *other }
}
type Heap = RefCell<HashMap<usize, (usize, u32)>>;
/// Where the spans' buffers are said to be.
const SPANS_AT: usize = 0x1000_0000_0000;
/// Offset in the span, pool memory, bytes.
type SpanPieces = Vec<(usize, usize, usize)>;
impl Recording {
    /// The texture uploads recorded since the last call.
    pub(in crate::native) fn take_texture_uploads(&self) -> Vec<(usize, usize, usize, bool)> {
        self.uploads.take()
    }
    fn name(&self, heap: &Heap, index: usize, named: Option<Named>) {
        let at = (heap as *const Heap as usize, index);
        match named {
            Some(named) => { self.named.borrow_mut().insert(at, named); }
            None => { self.named.borrow_mut().remove(&at); }
        }
    }
    /// An entry is written: the title's threads go on.
    fn wrote(&self) {
        self.writes.set(self.writes.get() + 1);
        while self.meanwhile.borrow().last().is_some_and(|m| m.0 <= self.writes.get()) {
            let (_, act) = self.meanwhile.borrow_mut().pop().unwrap();
            act();
        }
    }
    fn detail(&self, heap: &Heap, index: usize, detail: EntryDetail) {
        if self.capture_details.get() { self.details.borrow_mut().insert((heap as *const _ as usize, index), detail); }
    }
    fn replace_slot_buf(&self, heap: &Heap, index: usize, next: Option<Rc<ReleaseToken>>) {
        let hid = heap as *const Heap as usize;
        let old = match next {
            Some(tok) => self.heap_bufs.borrow_mut().insert((hid, index), tok),
            None => self.heap_bufs.borrow_mut().remove(&(hid, index)),
        };
        if let Some(old) = old {
            self.retired_bufs.borrow_mut().entry(hid).or_default().push(old);
        }
    }
}

impl DescriptorBackend for Recording {
    type Descriptor = RecordedEntry;
    fn take_guest_feedback(&self, _: &Heap) -> GuestFeedback {
        GuestFeedback {
            rejected: self.guest_feedback.borrow_mut().take().unwrap_or_default(),
            ..GuestFeedback::default()
        }
    }

    fn translate_guest(&self, _: &Heap, job: &GuestJob<'_, RecordedBuffer>) -> Vec<u32> {
        self.guest_calls.borrow_mut().push((job.entries.to_vec(), job.pairs_first, job.verify));
        if self.accept_guest.get() {
            Vec::new()
        } else {
            job.entries.iter().map(|entry| entry.index).collect()
        }
    }

    fn reside_ahead(&self, textures: &[Rc<usize>], waits: bool) -> Vec<bool> {
        let resident = match &mut *self.set.borrow_mut() {
            Some(set) => {
                let sizes = self.sizes.borrow();
                let asked: Vec<_> = textures.iter().map(|t| (t.clone(), sizes.get(&**t).copied().unwrap_or(0))).collect();
                set(&asked, waits)
            }
            None => vec![self.ahead.get(); textures.len()],
        };
        if self.keep_steps.get() {
            let made = textures.iter().zip(&resident).filter(|(_, resident)| **resident);
            self.steps.borrow_mut().extend(made.map(|(t, _)| Step::Resident(**t)));
        }
        resident
    }

    fn argument_words(&self, heap: &Heap, index: usize) -> Option<[u64; 3]> {
        let (address, size) = heap.borrow().get(&index).copied().unwrap_or_default();
        if let Some(EntryDetail::Buffer(Some(_))) =
            self.details.borrow().get(&(heap as *const Heap as usize, index))
        {
            return Some([address as u64, 1, u64::from(size) | (1 << 32)]);
        }
        Some([address as u64, 0, u64::from(size)])
    }

    fn capture_descriptor(&self, heap: &Heap, index: usize) -> Self::Descriptor {
        if let Some(flat) = &*self.flat.borrow() {
            return RecordedEntry(flat[index].0[0] as usize, flat[index].0[2] as u32, None, None);
        }
        let (a, b) = heap.borrow()[&index];
        let detail = self.capture_details.get().then(|| Rc::new(self.details.borrow()[&(heap as *const _ as usize, index)]));
        RecordedEntry(a, b, detail, self.named.borrow().get(&(heap as *const Heap as usize, index)).cloned())
    }
    fn write_descriptor(&self, heap: &Heap, index: usize, entry: &Self::Descriptor) {
        if self.flat_write(index, [entry.0 as u64, 0, u64::from(entry.1)], 1) { return; }
        self.wrote();
        self.replays.set(self.replays.get() + 1);
        heap.borrow_mut().insert(index, (entry.0, entry.1));
        self.replace_slot_buf(heap, index, None);
        if let Some(detail) = &entry.2 { self.detail(heap, index, **detail); }
        self.name(heap, index, entry.3.clone());
    }
    fn names_any(&self, entry: &Self::Descriptor, buffers: &[Rc<RecordedBuffer>]) -> bool {
        entry.3.as_ref().is_some_and(|n| n.alive.strong_count() != 0 && buffers.iter().any(|b| Rc::as_ptr(b) as usize == n.buffer))
    }
    fn same_descriptor(&self, a: &Self::Descriptor, b: &Self::Descriptor) -> Option<bool> {
        (a == b).then_some(true)
    }
}

impl ComputeBackend for Recording {
    type Queue = ();
    type Fence = std::cell::Cell<u64>;
    type Buffer = RecordedBuffer;
    type Pipeline = ();
    type Heap = Heap;
    fn create_queue(&self) -> Result<(), String> {
        if self.refuse_queues.get() {
            return Err("no queue for the test".to_string());
        }
        Ok(())
    }
    fn create_fence(&self, v: u64) -> Result<Self::Fence, String> {
        if self.refuse_fences.get() {
            return Err("no fence for the test".to_string());
        }
        Ok(v.into())
    }
    fn wrap_title_memory(&self, p: *mut u8, n: usize) -> Result<RecordedBuffer, String> {
        self.wraps.borrow_mut().push((p as usize, n));
        Ok(RecordedBuffer { _memory: None, release: None, wraps: Some((p as usize, n)), alive: Rc::default() })
    }
    fn buffer_len(&self, b: &RecordedBuffer) -> u64 {
        b.wraps.map_or(0, |(_, len)| len as u64)
    }
    fn buffer_range(&self, b: &RecordedBuffer) -> Option<(usize, usize)> {
        b.wraps
    }
    fn wrap_title_memory_tracked(
        &self,
        p: *mut u8,
        n: usize,
        released: Arc<AtomicBool>,
    ) -> Result<RecordedBuffer, String> {
        self.wraps.borrow_mut().push((p as usize, n));
        Ok(RecordedBuffer { _memory: None, release: Some(Rc::new(ReleaseToken(released))), wraps: Some((p as usize, n)), alive: Rc::default() })
    }
    fn wrap_watched(&self, wrap: baremetal_backend::backend::Wrap<'_>, gone: Arc<AtomicBool>) -> Result<(RecordedBuffer, *mut u8), String> {
        use baremetal_backend::backend::Wrap;
        gone.store(true, std::sync::atomic::Ordering::Release);
        match wrap {
            Wrap::Memory(p, n) => self.wrap_title_memory(p, n).map(|b| (b, p)),
            Wrap::Span(n, pieces) => self.wrap_title_span(n, pieces),
            Wrap::Alias(p, n, pages) => {
                self.alias_pages.borrow_mut().push(pages.to_vec());
                self.wrap_title_alias(p, n).map(|b| (b, p))
            }
        }
    }
    fn reclaim_completed(&self) {
        self.reclaims.set(self.reclaims.get() + 1);
        let mut kept = self.kept_until_done.borrow_mut();
        while kept.front().is_some_and(|(mark, _)| mark.is_none_or(|m| self.work_done(m))) {
            kept.pop_front();
        }
    }
    fn wrap_title_span(&self, n: usize, pieces: &[(usize, *mut u8, usize)]) -> Result<(RecordedBuffer, *mut u8), String> {
        let pieces: SpanPieces = pieces.iter().map(|&(at, p, len)| (at, p as usize, len)).collect();
        self.spans.borrow_mut().push(pieces.clone());
        let base = SPANS_AT + self.spans.borrow().len() * SPAN_LIMIT;
        self.span_pieces.borrow_mut().insert(base, pieces);
        Ok((RecordedBuffer { _memory: None, release: None, wraps: None, alive: Rc::default() }, base as *mut u8))
    }
    fn work_mark(&self) -> Option<u64> {
        self.work.get().map(|(mark, _)| mark)
    }
    fn work_done(&self, mark: u64) -> bool {
        self.work.get().is_none_or(|(_, done)| mark <= done)
    }
    fn host_buffer(&self, len: usize) -> Result<(RecordedBuffer, *mut u8), String> {
        self.host_buffers.set(self.host_buffers.get() + 1);
        let mut memory = vec![0u32; len.div_ceil(4)].into_boxed_slice();
        let ptr = memory.as_mut_ptr().cast();
        Ok((
            RecordedBuffer {
                _memory: Some(memory),
                release: None,
                wraps: None,
                alive: Rc::default(),
            },
            ptr,
        ))
    }
    fn gpu_address(&self, _: &RecordedBuffer, p: *const u8) -> u64 {
        p as u64
    }
    fn create_compute_pipeline(&self, _: &[u8]) -> Result<(), String> {
        unreachable!()
    }
    fn create_compute_pipeline_with(&self, _: &[u8], _: &RootLayout) -> Result<(), String> {
        unreachable!()
    }
    fn submit(&self, _: &(), _: &Submission<'_, Self>) -> Result<(), String> {
        unreachable!()
    }
    fn signal(&self, f: &Self::Fence, v: u64) {
        f.set(v);
    }
    fn completed(&self, f: &Self::Fence) -> u64 {
        f.get()
    }
    fn wait(&self, f: &Self::Fence, v: u64, _: u64) -> bool {
        f.get() >= v
    }
}

impl ResourceBackend for Recording {
    type Texture = usize;
    type Sampler = SamplerDesc;
    fn create_heap(&self, _: HeapKind, _: usize) -> Result<Heap, String> {
        Ok(Heap::default())
    }
    fn heap_address(&self, h: &Heap, i: usize) -> u64 {
        h as *const Heap as u64 + i as u64 * 32
    }
    fn write_buffer(&self, h: &Heap, i: usize, b: &RecordedBuffer, p: *const u8, n: u32) {
        if self.flat_write(i, [p as u64, 0, u64::from(n)], b as *const RecordedBuffer as usize) { return; }
        self.wrote();
        h.borrow_mut().insert(i, (p as usize, n));
        self.replace_slot_buf(h, i, b.release.clone());
        self.name(h, i, Some(Named { buffer: b as *const RecordedBuffer as usize, wraps: b.wraps, alive: Rc::downgrade(&b.alive) }));
        self.detail(h, i, EntryDetail::Buffer(None));
    }
    fn entries_naming(&self, h: &Heap, buffers: &[Rc<RecordedBuffer>]) -> Vec<usize> {
        let (heap, ids) = (h as *const Heap as usize, buffers.iter().map(|b| Rc::as_ptr(b) as usize).collect::<Vec<_>>());
        let mut found: Vec<usize> =
            self.named.borrow().iter().filter(|(at, b)| at.0 == heap && ids.contains(&b.buffer)).map(|(at, _)| at.1).collect();
        found.sort_unstable();
        found
    }
    fn buffer_words(&self, _: &RecordedBuffer, p: *const u8, n: u32) -> Option<[u64; 3]> {
        Some([p as u64, 0, u64::from(n)])
    }
    fn write_buffer_words(&self, h: &Heap, i: usize, b: &RecordedBuffer, w: [u64; 3], n: u32) {
        self.write_buffer(h, i, b, w[0] as *const u8, n);
    }
    fn write_typed_buffer(&self, h: &Heap, i: usize, b: &RecordedBuffer, p: *const u8, n: u32, f: Format, writable: bool) -> bool {
        self.write_buffer(h, i, b, p, n);
        self.detail(h, i, EntryDetail::Buffer(Some((f, writable))));
        true
    }
    fn write_texture(&self, h: &Heap, i: usize, t: &usize, lod: f32) {
        if self.flat_write(i, [*t as u64, 0, u64::from(u32::MAX)], 2) { return; }
        self.wrote();
        let (source, view) = if *t & (1usize << 63) != 0 {
            let (source, view) = self.views.borrow()[(*t & !(1usize << 63)) - 1];
            (source, Some(view))
        } else { (*t, None) };
        if self.keep_steps.get() {
            self.steps.borrow_mut().push(Step::Entry(source));
        }
        h.borrow_mut().insert(i, (source, u32::MAX));
        self.replace_slot_buf(h, i, None);
        self.name(h, i, None);
        self.detail(h, i, EntryDetail::Image(view, lod.to_bits()));
    }
    fn write_sampler(&self, h: &Heap, i: usize, s: &SamplerDesc, bias: f32) {
        self.wrote();
        h.borrow_mut().insert(i, (0, u32::MAX - 1));
        self.replace_slot_buf(h, i, None);
        self.name(h, i, None);
        self.detail(h, i, EntryDetail::Sampler(*s, bias.to_bits()));
    }
    fn clear_entry(&self, h: &Heap, i: usize) {
        if self.flat_write(i, [0; 3], 0) { return; }
        self.wrote();
        h.borrow_mut().insert(i, (0, 0));
        self.replace_slot_buf(h, i, None);
        self.name(h, i, None);
        self.detail(h, i, EntryDetail::Clear);
    }
    fn flush_gone_heap(&self, h: &Heap) {
        self.gone_flushes.set(self.gone_flushes.get() + 1);
        self.flush_heap(h);
    }
    fn flush_heap(&self, h: &Heap) {
        self.flush_calls.set(self.flush_calls.get() + 1);
        let hid = h as *const Heap as usize;
        if let Some(gone) = self.retired_bufs.borrow_mut().remove(&hid)
            && !gone.is_empty()
        {
            self.flushes.set(self.flushes.get() + 1);
            self.kept_until_done.borrow_mut().push_back((self.work_mark(), gone));
        }
    }
    fn create_texture(&self, desc: &TextureDesc) -> Result<usize, String> {
        if self.refuse_textures.get() {
            return Err("no texture for the test".to_string());
        }
        self.textures.set(self.textures.get() + 1);
        if self.set.borrow().is_some() {
            self.sizes.borrow_mut().insert(self.textures.get(), super::super::textures::host_texture_bytes(desc));
        }
        Ok(self.textures.get())
    }
    fn texture_bytes(&self, t: &usize) -> u64 {
        self.sizes.borrow().get(t).copied().unwrap_or(0)
    }
    fn create_texture_view(&self, t: &usize, view: &ViewDesc) -> Result<usize, String> {
        let mut views = self.views.borrow_mut();
        let key = (*t, *view);
        let index = views.iter().position(|v| *v == key).unwrap_or_else(|| { views.push(key); views.len() - 1 });
        Ok((1usize << 63) | (index + 1))
    }
    fn create_texture_over_memory(
        &self,
        _: &RecordedBuffer,
        _: *const u8,
        _: &TextureDesc,
        _: usize,
    ) -> Result<usize, String> {
        unreachable!()
    }
    fn linear_alignment(&self, _: Format) -> usize {
        unreachable!()
    }
    fn upload_texture(&self, t: &usize, mip: usize, slice: usize, texels: &[u8], _: usize, _: usize) {
        self.uploads.borrow_mut().push((*t, mip, slice, texels.iter().all(|&b| b == 0)));
        if self.keep_steps.get() {
            self.steps.borrow_mut().push(Step::Filled(*t));
            self.texels.borrow_mut().insert((*t, mip, slice), texels.to_vec());
        }
    }
    fn read_texture(&self, t: &usize, mip: usize, slice: usize, out: &mut [u8], _: usize, _: usize) {
        assert!(self.keep_steps.get(), "texels are kept only with `keep_steps`");
        match self.texels.borrow().get(&(*t, mip, slice)) {
            Some(texels) => out.copy_from_slice(texels),
            None => out.fill(0),
        }
    }
    fn create_sampler(&self, desc: &SamplerDesc) -> Result<SamplerDesc, String> {
        Ok(*desc)
    }
}

impl GraphicsBackend for Recording {
    type RenderPipeline = ();
    fn create_render_pipeline(&self, _: &RenderPipelineDesc<'_>) -> Result<(), String> {
        unreachable!()
    }
    fn submit_passes(&self, _: &(), work: &PassSubmission<'_, Self>) -> Result<(), SubmitFailure> {
        if self.refuse_submits.get() {
            return Err(SubmitFailure::uncommitted("refused for the test"));
        }
        if self.refuse_blits.get() {
            let refused = (0..work.passes.len())
                .filter(|&n| matches!(work.passes[n], Pass::Blit(_)))
                .collect();
            return Err(SubmitFailure {
                committed: true,
                refused,
                error: "refused for the test".into(),
            });
        }
        self.buffers.borrow_mut().push((work.passes.len(), work.signals.iter().map(|&(_, v)| v).collect()));
        for &(f, v) in work.signals {
            self.signalled.borrow_mut().push(v);
            if self.complete_on_submit.get() {
                f.set(f.get().max(v));
            }
        }
        if self.complete_on_submit.get() && !work.passes.is_empty() {
            self.passes_submitted.set(self.passes_submitted.get() + 1);
        }
        // The one-texel pictures: a whole clear gives its target the colour.
        for pass in work.passes {
            if let Pass::Render(pass) = pass {
                for target in &pass.color {
                    if let Some(colour) = target.clear {
                        self.colours.borrow_mut().insert(self.whole(*target.texture), colour);
                    }
                }
            }
        }
        if !work.passes.is_empty() {
            self.shown.borrow_mut().push(Shown::Work(work.passes.len()));
        }
        Ok(())
    }
}

impl PresentBackend for Recording {
    type Surface = ();
    fn create_surface(&self, _: *mut std::ffi::c_void) -> Result<(), String> { Ok(()) }
    fn present(&self, _: &(), _: &(), sources: &[&usize]) -> Result<(), String> {
        let sources: Vec<usize> = sources.iter().map(|t| self.whole(**t)).collect();
        let colours = self.colours.borrow();
        let mut screen: Option<[f64; 4]> = None;
        for (n, source) in sources.iter().enumerate() {
            let Some(&top) = colours.get(source) else {
                screen = None;
                break;
            };
            screen = Some(match screen {
                Some(under) if n > 0 => {
                    let a = top[3];
                    [0, 1, 2, 3].map(|c| if c < 3 { top[c] * a + under[c] * (1.0 - a) } else { 1.0 })
                }
                // The first source is drawn as it is: its alpha hides nothing.
                _ => [top[0], top[1], top[2], 1.0],
            });
        }
        self.shown.borrow_mut().push(Shown::Present(sources, screen));
        Ok(())
    }
}

/// Fresh descriptor slots, repeated view identities: the world's ring-heap workload.
#[test]
#[ignore = "CPU benchmark: run --release --ignored --nocapture"]
fn fresh_ring_mirror_benchmark() {
    use Recording as Capture;
    use mirror_cache::PrepMode;
    use std::hint::black_box;
    use std::time::Instant;
    const N: usize = 100_000;
    const M: usize = 2_000;
    let mut samples = [Vec::new(), Vec::new()];
    for _ in 0..7 {
        for (samples, mode) in samples.iter_mut().zip([PrepMode::Off, PrepMode::On]) {
            let mut h = NativeHost::new(Capture::default());
            h.quick_run = quick_run::Switch::new(mode);
            let mut bytes = vec![0u32; 32768];
            let pool = PoolInfo {
                id: 1,
                base: bytes.as_mut_ptr() as usize,
                len: bytes.len() * 4,
                memory_entry: None,
            };
            h.memory.mapped(0x7000_0000, pool.len, &pool, 0);
            let mut records = vec![0u32; N * 8];
            let start = records.as_mut_ptr() as u64;
            let heap = h.heap(HeapKind::Resource, start, N).unwrap();
            for i in 0..N {
                crate::descriptor::record(
                    start + (i * 32) as u64,
                    crate::descriptor::View::Constant(0x7000_0000 + ((i % M) * 32) as u64, 32),
                );
            }
            let before = Instant::now();
            for at in (0..N).step_by(NativeHost::<Capture>::TABLE_CHECK) {
                h.remirror_tables(black_box(&[Some(Root::Table(heap.clone(), at))]), None);
            }
            samples.push(before.elapsed().as_nanos() as f64 / N as f64);
            assert_eq!(h.backend.writes.get(), N as u64);
            for i in 0..N {
                assert_eq!(heap.heap.borrow()[&i], (pool.base + (i % M) * 32, 32));
            }
        }
    }
    for (name, mut samples) in ["off", "on"].into_iter().zip(samples) {
        samples.sort_by(f64::total_cmp);
        println!(
            "fresh ring {name} N={N} M={M}: median {:.1} ns/mirror; samples {samples:.1?}",
            samples[3]
        );
    }
}

#[test]
fn quick_run_matches_ordered_mirrors_on_a_mixed_ring() {
    use crate::descriptor::View;
    use mirror_cache::PrepMode;
    const N: usize = 300;
    const BASE: u64 = 0x7000_0000;
    const SECOND: u64 = BASE + 0x10000;
    let mut records = vec![0u32; N * 8];
    let start = records.as_mut_ptr() as u64;
    let key = start as usize;
    let pool = PoolInfo {
        id: 1,
        base: 0x3000_0000,
        len: 65536,
        memory_entry: None,
    };
    for entry_mode in [EntryMode::Off, EntryMode::On] {
        // Compare direct ticket loads with a full copied span over the same slots.
        let hosts = [
            (PrepMode::Off, true),
            (PrepMode::On, true),
            (PrepMode::Verify, true),
            #[cfg(any(target_vendor = "apple", windows))]
            (PrepMode::On, false),
        ].map(|(mode, loads)| {
            let mut h = NativeHost::new(Recording::default());
            h.record_loads = loads;
            h.quick_run = quick_run::Switch::new(mode);
            h.entry_mode.set(entry_mode);
            h.memory.mapped(BASE as usize, pool.len, &pool, 0);
            h.memory.mapped(SECOND as usize, pool.len, &pool, 0);
            h.register_buffer(key, BASE, pool.len as u64);
            let heap = h.heap(HeapKind::Resource, start, N).unwrap();
            heap.records.set(super::super::list::Records::Owned);
            assert_eq!(h.records_readable(&heap), loads);
            h.view_addresses(&heap).unwrap();
            h.view_strides(&heap).unwrap();
            let root = [Some(Root::Table(heap.clone(), 0))];
            (h, heap, root)
        });
        let binding = Binding {
            table_entries: vec![(0, N)],
            ..Binding::default()
        };
        for pass in 0..3 {
            for i in 0..N {
                let at = start + i as u64 * 32;
                match (i + pass) % 6 {
                    0 => crate::descriptor::record(at, View::Shader(key, None)),
                    1 => {
                        crate::descriptor::record(at, View::Constant(BASE + i as u64 * 32, 32))
                    }
                    2 => {
                        crate::descriptor::record(at, View::Constant(SECOND + i as u64 * 32, 32))
                    }
                    3 => records[i * 8..][..3].copy_from_slice(&[0xdead_beef, 1, 2]),
                    4 => {
                        let mut res = [0; 14];
                        res[0] = 3;
                        crate::descriptor::record(at, View::Placed(false, res, [0; 16]));
                    }
                    _ => records[i * 8..][..3].fill(0),
                }
            }
            for (h, _, root) in &hosts {
                h.remirror_tables(root, Some(&binding));
            }
            let (reference, want, _) = &hosts[0];
            for (h, heap, _) in &hosts[1..] {
                assert_eq!(h.backend.writes.get(), reference.backend.writes.get());
                assert_eq!(h.quick_mirrored.get(), reference.quick_mirrored.get());
                assert_eq!(h.quick_run.differences(), 0);
                for index in 0..N {
                    assert_eq!(
                        heap.heap.borrow().get(&index),
                        want.heap.borrow().get(&index)
                    );
                    assert_eq!(
                        heap.mirrored.borrow().get(&index),
                        want.mirrored.borrow().get(&index)
                    );
                    assert_eq!(
                        heap.pending_mirror.borrow().get(&index),
                        want.pending_mirror.borrow().get(&index)
                    );
                    assert_eq!(
                        heap.title_views.borrow().get(&index),
                        want.title_views.borrow().get(&index)
                    );
                }
                for (a, b, count) in [
                    (&heap.addresses, &want.addresses, 8 * N),
                    (
                        &heap.strides,
                        &want.strides,
                        2 * baremetal_shader::emit::HEAP_VIEWS as usize,
                    ),
                ] {
                    let (a, b) = (a.borrow(), b.borrow());
                    // SAFETY: these are the initialized dwords allocated by view_addresses / view_strides.
                    let words = |p: &Pages<Recording>| unsafe {
                        std::slice::from_raw_parts(p.ptr().cast::<u32>(), count)
                    };
                    assert_eq!(words(a.as_deref().unwrap()), words(b.as_deref().unwrap()));
                }
            }
            assert!(want.pending_mirror.borrow().len() >= 100);
            assert!(
                want.mirrored
                    .borrow()
                    .get(&(6 - pass))
                    .is_some_and(|s| s.quick_buffer)
            );
        }
    }
    crate::descriptor::forget(key);
}

/// Fresh ring entries while the title keeps mapping pages elsewhere, as streaming does in the
/// world: every table is checked under a new pool-table generation, among a few thousand
/// mappings.
#[test]
#[ignore = "CPU benchmark: run --release --ignored --nocapture"]
fn fresh_ring_while_streaming_benchmark() {
    use std::hint::black_box;
    use std::time::Instant;
    const N: usize = 20_000;
    const M: usize = 2_000;
    const MAPS: usize = 4_096;
    let mut samples = Vec::new();
    for _ in 0..7 {
        let h = NativeHost::new(Recording::default());
        let mut bytes = vec![0u32; 32768];
        let pool = PoolInfo { id: 1, base: bytes.as_mut_ptr() as usize, len: bytes.len() * 4, memory_entry: None };
        h.memory.mapped(0x7000_0000, pool.len, &pool, 0);
        // Streamed pages of another pool, one page each; never resolved here.
        let other = PoolInfo { id: 2, base: 0x2000_0000, len: (MAPS + 1) * 0x1000, memory_entry: None };
        for i in 0..MAPS {
            h.memory.mapped(0x9000_0000 + i * 0x2000, 0x1000, &other, i * 0x1000);
        }
        let mut records = vec![0u32; N * 8];
        let start = records.as_mut_ptr() as u64;
        let heap = h.heap(HeapKind::Resource, start, N).unwrap();
        for i in 0..N {
            crate::descriptor::record(start + (i * 32) as u64,
                crate::descriptor::View::Constant(0x7000_0000 + ((i % M) * 32) as u64, 32));
        }
        let before = Instant::now();
        for at in (0..N).step_by(NativeHost::<Recording>::TABLE_CHECK) {
            // A streamed page mapped again between tables: a new generation each time.
            h.memory.mapped(0x8000_0000, 0x1000, &other, MAPS * 0x1000);
            h.remirror_tables(black_box(&[Some(Root::Table(heap.clone(), at))]), None);
        }
        samples.push(before.elapsed().as_nanos() as f64 / N as f64);
        assert_eq!(h.backend.writes.get(), N as u64);
    }
    samples.sort_by(f64::total_cmp);
    println!("fresh ring while streaming N={N} M={M} maps={MAPS}: median {:.1} ns/mirror; samples {samples:.1?}", samples[3]);
}

/// Stable bound tables between draws, with a first scan at each submission boundary.
#[test]
#[ignore = "CPU benchmark: run --release --ignored --nocapture"]
fn repeated_table_benchmark() {
    use std::{hint::black_box, time::Instant};
    let h = NativeHost::new(Recording::default());
    let records = [0u32; 128];
    let start = records.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 16).unwrap();
    for i in 0..16 { crate::descriptor::record(start + i * 32, crate::descriptor::View::Constant(0, 256)); }
    let roots = [Some(Root::Table(heap, 0))];
    let _tables = h.clean_tables.begin(h.table_clean);
    let mut samples = Vec::new();
    for _ in 0..7 {
        let now = Instant::now();
        for _ in 0..100_000 { h.remirror_tables(black_box(&roots), None); }
        samples.push(now.elapsed().as_nanos() as f64 / 100_000.0);
    }
    samples.sort_by(f64::total_cmp);
    println!("repeated table 16 entries: median {:.1} ns/call; samples {samples:.1?}", samples[3]);
}

/// Same table scan for all passes; registration and validation are outside the timed region.
#[test]
#[ignore = "CPU benchmark: run --release --ignored --nocapture"]
fn dense_table_workloads_benchmark() {
    use std::{hint::black_box, time::Instant};
    const TABLES: usize = 2048;
    // What the recording backend's own entry write (a hash map insert) costs in these numbers.
    let mut alone = Vec::new();
    for _ in 0..7 {
        let (backend, heap, buffer) = (Recording::default(), Heap::default(), RecordedBuffer { _memory: None, release: None, wraps: None, alive: Rc::default() });
        let now = Instant::now();
        for i in 0..TABLES * 16 {
            backend.write_buffer(black_box(&heap), i, &buffer, (0x3000_0000 + i * 32) as *const u8, 32);
        }
        alone.push(now.elapsed().as_nanos() as f64 / (TABLES * 16) as f64);
    }
    alone.sort_by(f64::total_cmp);
    println!("recording backend write alone: {:.1} ns/entry", alone[3]);
    for (name, width, fresh, constant) in [("distinct raw", 16, 16, false), ("distinct CBV", 16, 16, true), ("mixed 12 fresh + 80 clean", 92, 12, true)] {
        let n = TABLES * width;
        let mut records = vec![0u32; n * 8];
        let start = records.as_mut_ptr() as u64;
        for i in 0..n {
            let address = 0x7000_0000 + (i * 32) as u64;
            let view = if constant { crate::descriptor::View::Constant(address, 32) } else {
                let mut res = [0; 14]; res[0] = 1;
                let mut d = [0; 16];
                d[1] = 1; d[6] = 8; d[8] = 1; d[10] = address as u32; d[11] = (address >> 32) as u32;
                crate::descriptor::View::Placed(false, res, d)
            };
            crate::descriptor::record(start + (i * 32) as u64, view);
        }
        let binding = Binding { table_entries: vec![(0, width)], ..Binding::default() };
        let mut samples = Vec::new();
        for _ in 0..7 {
            let h = NativeHost::new(Recording::default());
            h.memory.mapped(0x7000_0000, n * 32, &PoolInfo { id: 1, base: 0x3000_0000, len: n * 32, memory_entry: None }, 0);
            let heap = h.heap(HeapKind::Resource, start, n).unwrap();
            // Prime just the clean suffix; fresh prefixes have no stamp or backend entry.
            if fresh < width {
                for i in (0..n).filter(|i| i % width >= fresh) { h.mirror(start + (i * 32) as u64).unwrap(); }
            }
            let now = Instant::now();
            for at in (0..n).step_by(width) {
                h.remirror_tables(black_box(&[Some(Root::Table(heap.clone(), at))]), Some(&binding));
            }
            samples.push(now.elapsed().as_nanos() as f64 / (TABLES * fresh) as f64);
            assert_eq!(h.backend.writes.get(), n as u64);
            for i in 0..n { assert_eq!(heap.heap.borrow()[&i], (0x3000_0000 + i * 32, 32)); }
        }
        samples.sort_by(f64::total_cmp);
        println!("{name}: {:.1} ns/fresh entry ({:.1} ns/table); samples {samples:.1?}", samples[3], samples[3] * fresh as f64);
    }
}

/// `BAREMETAL_DENSE_ENTRIES`: a host with the dense state, the quick mirrors, the pool list and
/// plain record loads against the reference host, over the same title records: after every
/// step the same backend entries and writes, stamps, pending retries and per-entry notes.
#[cfg(target_vendor = "apple")] // reads the heap's records where the kernel says its pages are readable
#[test]
fn dense_quick_mirrors_match_the_reference_host_through_random_writes() {
    use crate::descriptor::View;
    const N: usize = 700; // three pages of entry state, the last one short
    const A: u64 = 0x7000_0000;
    const B: u64 = 0x7100_0000;
    const BUFFER: usize = 0x5000_0010;
    const TEXTURE: usize = 0x5000_0020;
    let mut records = vec![0u32; N * 8];
    let start = records.as_mut_ptr() as u64;
    let pools = [
        PoolInfo { id: 1, base: 0x3000_0000, len: 65536, memory_entry: None },
        PoolInfo { id: 2, base: 0x3100_0000, len: 65536, memory_entry: None },
        PoolInfo { id: 3, base: 0x3200_0000, len: 65536, memory_entry: None },
    ];
    let hosts: Vec<_> = [true, false].into_iter().map(|dense| {
        let mut h = NativeHost::new(Recording::default());
        (h.dense_entries, h.record_loads, h.fast_buffers, h.cache_mirrors, h.table_clean) = (dense, true, true, true, true);
        let heap = h.heap(HeapKind::Resource, start, N).unwrap();
        h.memory.mapped(A as usize, 65536, &pools[0], 0);
        h.memory.mapped(B as usize, 65536, &pools[1], 0);
        h.register_buffer(BUFFER, A + 0x1000, 4096);
        let texture = h.texture(&TextureDesc::d2(Format::Rgba8Unorm, 8, 8)).unwrap();
        h.register_texture(TEXTURE, &texture);
        (h, heap)
    }).collect();
    assert!(hosts[0].0.records_readable(&hosts[0].1) && !hosts[1].0.records_readable(&hosts[1].1));
    // Everything the host keeps of a heap, with host-made buffers (the null view) by one name.
    let state = |(h, heap): &(NativeHost<Recording>, Rc<NativeHeap<Recording>>)| {
        let entries: Vec<_> = (0..N).map(|i| heap.heap.borrow().get(&i).map(|&(p, n)| {
            let named = n >= u32::MAX - 1 || (0x3000_0000..0x3300_0000).contains(&p) || (0x7000_0000..0x8000_0000).contains(&p);
            (if named { p } else { 1 }, n)
        })).collect();
        let pending = heap.typed_pending.borrow();
        let notes: Vec<_> = (0..N).map(|i| (
            // The optimization hint describes how the stamp was written, not its dependencies.
            heap.mirrored.borrow().get(&i).map(|stamp| MirrorStamp { quick_buffer: false, ..stamp.clone() }),
            heap.pending_mirror.borrow().get(&i).copied(),
            heap.title_views.borrow().get(&i).copied(),
            heap.spanned.borrow().get(&i).copied(),
            heap.unmapped.borrow().contains_key(&i),
            (pending.contains(i), pending.is_explicit(i)),
            heap.shown(i),
        )).collect();
        // The stride and address tables once made (the second half of the run).
        let words = |pages: &Option<Rc<Pages<Recording>>>, n: usize| pages.as_ref().map(|pages| {
            // SAFETY: both tables hold at least a dword (four for addresses) an entry of the heap.
            unsafe { std::slice::from_raw_parts(pages.ptr().cast::<u32>(), n) }.to_vec()
        });
        let tables = (words(&heap.strides.borrow(), N), words(&heap.addresses.borrow(), 4 * N));
        (entries, notes, tables, h.backend.writes.get(), h.backend.replays.get(), h.resources_epoch.get())
    };
    let placed = |address: u64, raw: bool| {
        let mut res = [0; 14];
        res[0] = 1;
        let mut d = [0; 16];
        (d[1], d[6], d[10], d[11]) = (1, 8, address as u32, (address >> 32) as u32);
        if raw { d[8] = 1 } else { d[7] = 4 }
        View::Placed(false, res, d)
    };
    let mut seed = 0x243f6a8885a308d3u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed as usize
    };
    let mut dead = 0x6000_0000usize;
    for step in 0..1500 {
        // A few records rewritten, in a run or scattered (also across the page boundaries).
        let (first, run) = (next() % N, next() % 3 == 0);
        let written: Vec<usize> = (0..1 + next() % 24).map(|k| if run { (first + k) % N } else { next() % N }).collect();
        for &i in &written {
            let handle = start + (i * 32) as u64;
            let offset = (next() % 128 * 256) as u64;
            match next() % 13 {
                0 | 1 => crate::descriptor::record(handle, View::Constant(A + offset, 256)),
                2 => crate::descriptor::record(handle, View::Constant(B + offset, 64)),
                3 => crate::descriptor::record(handle, View::Constant(0, 256)),
                4 => crate::descriptor::record(handle, View::Constant(0x7f00_0000 + offset, 64)),
                5 => crate::descriptor::record(handle, placed(A + offset, true)),
                6 => crate::descriptor::record(handle, placed(B + offset, false)),
                7 => crate::descriptor::record(handle, View::Shader(BUFFER, None)),
                8 => crate::descriptor::record(handle, View::Shader(TEXTURE, None)),
                9 => crate::descriptor::record(handle, View::Shader(0x5000_0030, None)),
                // Bytes that are no record, an empty record, and a record of a released view.
                10 => records[i * 8..][..3].copy_from_slice(&[0xdead_beef, 1, 2]),
                11 => records[i * 8..][..3].fill(0),
                _ => {
                    dead += 16;
                    crate::descriptor::record(handle, View::Shader(dead, None));
                    crate::descriptor::forget(dead);
                }
            }
        }
        // The title's world changes now and then: a pool remapped or unmapped, a buffer gone
        // and back, a new submission (its clean marks and readability scope).
        let change = next() % 40;
        let (table, width, device) = (next() % N, 1 + next() % 92, next() % 3 == 0);
        for (h, heap) in &hosts {
            match change {
                0 => h.memory.unmapped(B as usize, 65536),
                1 => h.memory.mapped(B as usize, 65536, &pools[1 + step % 2], 0),
                2 => h.forget_resource(BUFFER),
                3 => h.register_buffer(BUFFER, A + 0x1000 + (step as u64 % 4) * 256, 4096),
                _ => {}
            }
            if step == 700 {
                h.view_strides(heap).unwrap();
                h.view_addresses(heap).unwrap();
            }
            h.prep_scope.set(h.prep_scope.get() + 1);
            let _scope = h.clean_tables.begin(step % 5 != 0);
            if device {
                for &i in &written {
                    let _ = h.mirror(start + (i * 32) as u64);
                }
            }
            let binding = Binding { table_entries: vec![(0, width)], ..Binding::default() };
            let roots = [Some(Root::Table(heap.clone(), table))];
            for _ in 0..2 {
                h.remirror_tables(&roots, Some(&binding));
            }
        }
        assert!(state(&hosts[0]) == state(&hosts[1]), "step {step}: the dense host differs from the reference");
    }
    let (quick, reference) = (hosts[0].0.quick_mirrored.get(), hosts[1].0.quick_mirrored.get());
    assert!(quick > 5_000 && reference == 0, "the quick path must carry the buffer and no-view records: {quick}, {reference}");
    assert!(hosts[0].0.backend.writes.get() > 5_000);
}

/// Tables that overlap within one preparation, with the title writing between preparations: the
/// host that keeps clean entries as ranges ends as the one that reads every table whole.
#[test]
fn overlapping_tables_in_a_preparation_match_whole_table_reads() {
    use crate::descriptor::View;
    const N: usize = 300;
    const A: u64 = 0x7000_0000;
    let mut records = vec![0u32; N * 8];
    let start = records.as_mut_ptr() as u64;
    let pool = PoolInfo { id: 1, base: 0x3000_0000, len: 65536, memory_entry: None };
    let hosts: Vec<_> = [true, false].into_iter().map(|clean| {
        let mut h = NativeHost::new(Recording::default());
        (h.record_loads, h.cache_mirrors, h.table_clean) = (true, true, clean);
        let heap = h.heap(HeapKind::Resource, start, N).unwrap();
        h.memory.mapped(A as usize, 65536, &pool, 0);
        (h, heap)
    }).collect();
    let mut seed = 0x9e3779b97f4a7c15u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed as usize
    };
    for step in 0..400 {
        for _ in 0..1 + next() % 12 {
            let i = next() % N;
            let handle = start + (i * 32) as u64;
            if next() % 6 == 0 {
                records[i * 8..][..3].fill(0);
            } else {
                crate::descriptor::record(handle, View::Constant(A + (next() % 128 * 256) as u64, 256));
            }
        }
        let tables: Vec<_> = (0..2 + next() % 8).map(|_| (next() % N, 1 + next() % 40)).collect();
        for (h, heap) in &hosts {
            h.prep_scope.set(h.prep_scope.get() + 1);
            let _scope = h.clean_tables.begin(h.table_clean);
            for &(at, width) in &tables {
                let binding = Binding { table_entries: vec![(0, width)], ..Binding::default() };
                h.remirror_tables(&[Some(Root::Table(heap.clone(), at))], Some(&binding));
            }
        }
        let state = |(h, heap): &(NativeHost<Recording>, Rc<NativeHeap<Recording>>)| {
            let entries: Vec<_> = (0..N).map(|i| (heap.heap.borrow().get(&i).copied(), heap.mirrored.borrow().get(&i).map(|s| s.record))).collect();
            (entries, h.backend.writes.get())
        };
        assert!(state(&hosts[0]) == state(&hosts[1]), "step {step}: ranges differ from whole-table reads");
    }
}

/// Descriptor reads for tables and traces go through the safe record read (#19): an entry past
/// the heap's end, or in memory the title can no longer read, names no view and does not fault.
#[cfg(unix)] // maps and protects pages with mmap and mprotect
#[test]
fn entry_views_past_the_heap_or_in_unreadable_memory_are_none() {
    use crate::descriptor::View;
    unsafe extern "C" {
        fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut u8;
        fn mprotect(addr: *mut u8, len: usize, prot: i32) -> i32;
        fn munmap(addr: *mut u8, len: usize) -> i32;
    }
    const PAGE: usize = 1 << 14;
    // SAFETY: an anonymous private mapping (PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON).
    let memory = unsafe { mmap(std::ptr::null_mut(), 2 * PAGE, 3, 0x1002, -1, 0) };
    assert!(!memory.is_null() && memory as isize != -1);
    // SAFETY: the second page of the mapping made above: nothing past the heap is readable.
    assert_eq!(unsafe { mprotect(memory.add(PAGE), PAGE, 0) }, 0);
    let start = memory as u64;
    let h = NativeHost::new(Recording::default());
    let count = PAGE / 32;
    let heap = h.heap(HeapKind::Resource, start, count).unwrap();
    crate::descriptor::record(start, View::Constant(0x7000_0000, 256));
    assert!(matches!(h.entry_view_of(&heap, 0), Some(View::Constant(0x7000_0000, 256))));
    assert!(h.entry_view_of(&heap, count).is_none(), "past the heap's end");
    // A table at the heap's last entry: the trace reads 64 entries from there, none past the heap.
    let last = [Some(Root::Table(heap.clone(), count - 1))];
    assert_eq!(h.table_views(&last), (Vec::new(), Vec::new(), Vec::new()));
    assert!(h.table_uav_textures(&last).is_empty());
    // The heap's own page taken away: the next preparation reads through the kernel, no fault.
    // SAFETY: the first page of the mapping made above (PROT_NONE).
    assert_eq!(unsafe { mprotect(memory, PAGE, 0) }, 0);
    h.prep_scope.set(1);
    assert!(h.entry_view_of(&heap, 0).is_none(), "unreadable memory");
    assert_eq!(h.table_texture(&[Some(Root::Table(heap.clone(), 0))], 0, 0), None);
    // SAFETY: the mapping made above, which nothing else names.
    assert_eq!(unsafe { munmap(memory, 2 * PAGE) }, 0);
}

/// Plain record loads only while the heap's memory is known readable: asked of the kernel once
/// a preparation for title memory, never after the title released the heap.
#[cfg(unix)] // maps and protects pages with mmap and mprotect
#[test]
fn record_loads_follow_the_heaps_memory() {
    use super::super::list::Records;
    unsafe extern "C" {
        fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut u8;
        fn mprotect(addr: *mut u8, len: usize, prot: i32) -> i32;
        fn munmap(addr: *mut u8, len: usize) -> i32;
    }
    const LEN: usize = 2 << 14; // two 16 KiB pages
    // SAFETY: an anonymous private mapping (PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON).
    let memory = unsafe { mmap(std::ptr::null_mut(), LEN, 3, 0x1002, -1, 0) };
    assert!(!memory.is_null() && memory as isize != -1);
    let start = memory as u64;
    assert!(crate::native::readable(start, LEN as u64));
    assert!(crate::native::readable(start + 100, 12));
    assert!(!crate::native::readable(0x10, 12), "nothing is mapped in page zero");
    assert!(!crate::native::readable(u64::MAX - 4, 12));

    let mut h = NativeHost::new(Recording::default());
    (h.dense_entries, h.record_loads, h.fast_buffers) = (true, true, true);
    h.memory.mapped(0x7000_0000, 65536, &PoolInfo { id: 1, base: 0x3000_0000, len: 65536, memory_entry: None }, 0);
    let count = LEN / 32;
    let heap = h.heap(HeapKind::Resource, start, count).unwrap();
    let last = count - 1;
    let roots = [Some(Root::Table(heap.clone(), last))];
    let write = |n: u64| crate::descriptor::record(start + (last * 32) as u64, crate::descriptor::View::Constant(0x7000_0000 + n * 256, 256));
    write(1);
    h.remirror_tables(&roots, None);
    assert_eq!(heap.heap.borrow()[&last], (0x3000_0100, 256));
    assert_eq!(heap.records.get(), Records::Title(Some((0, true))));
    // The second page is taken away: the next preparation asks again and reads through the
    // kernel, which fails without a fault; the entry keeps what it showed.
    write(2);
    // SAFETY: the second half of the mapping made above (PROT_NONE).
    assert_eq!(unsafe { mprotect(memory.add(LEN / 2), LEN / 2, 0) }, 0);
    assert!(!crate::native::readable(start, LEN as u64) && crate::native::readable(start, (LEN / 2) as u64));
    h.prep_scope.set(1);
    // The trace says so (#15): an unreadable record is not taken for new bytes.
    let c = super::super::descriptor_trace::capture(|| h.remirror_tables(&roots, None));
    let unreadable = super::super::descriptor_trace::Why::Unreadable as usize;
    assert_eq!((c.causes.total(), c.causes.why[unreadable], c.causes.reads_failed), (1, 1, 1));
    assert_eq!(c.causes.total(), c.causes.made + c.causes.put_off + c.causes.failed);
    assert_eq!(heap.records.get(), Records::Title(Some((1, false))));
    assert_eq!(heap.heap.borrow()[&last], (0x3000_0100, 256));
    assert!(h.mirror(start + (last * 32) as u64).is_ok());
    // Readable again in a later preparation: the record written meanwhile is mirrored.
    // SAFETY: as above (PROT_READ | PROT_WRITE).
    assert_eq!(unsafe { mprotect(memory.add(LEN / 2), LEN / 2, 3) }, 0);
    h.prep_scope.set(2);
    h.remirror_tables(&roots, None);
    assert_eq!(heap.heap.borrow()[&last], (0x3000_0200, 256));
    assert!(h.records_readable(&heap));
    // Memory the heap object owns needs no query; a released heap is never loaded from again,
    // though a recorded list may still bind it after its memory is gone.
    heap.records.set(Records::Owned);
    h.prep_scope.set(3);
    assert!(h.records_readable(&heap));
    assert_eq!(heap.records.get(), Records::Owned);
    h.drop_heap(start);
    assert_eq!(heap.records.get(), Records::Released);
    // SAFETY: the mapping made above, which nothing else names.
    assert_eq!(unsafe { munmap(memory, LEN) }, 0);
    assert!(!h.records_readable(&heap));
    h.remirror_tables(&roots, None);
    assert_eq!(heap.heap.borrow()[&last], (0x3000_0200, 256));
    // The switches: either one keeps every read in the kernel.
    for (dense, loads) in [(false, true), (true, false)] {
        let mut h = NativeHost::new(Recording::default());
        (h.dense_entries, h.record_loads) = (dense, loads);
        let slots = [0u32; 8];
        let heap = h.heap(HeapKind::Resource, slots.as_ptr() as u64, 1).unwrap();
        heap.records.set(Records::Owned);
        assert!(!h.records_readable(&heap));
    }
}

/// The textures a dispatch may write are read from the same records with plain loads (a heap
/// known readable) and through the kernel (loads off, or a released heap): the same keys.
#[test]
fn written_views_are_the_same_with_plain_loads_and_kernel_reads() {
    use super::super::list::Records;
    use crate::descriptor::View;
    let mut slots = vec![0u32; 4 * 8];
    let start = slots.as_mut_ptr() as u64;
    let mut res = [0; 14];
    res[0] = 4; // mips
    let mut d = [0; 16];
    (d[10], d[11]) = (0x4000_0000, 1);
    crate::descriptor::record(start, View::Unordered(0x5e00_0010, 0, None));
    crate::descriptor::record(start + 32, View::Placed(true, res, d));
    crate::descriptor::record(start + 64, View::Shader(0x5e00_0020, None)); // read only: not noted
    let want: std::collections::HashSet<usize> =
        [0x5e00_0010, super::super::textures::placed_key(0x1_4000_0000, &res)].into();
    for (loads, records) in [(true, Records::Owned), (false, Records::Owned), (true, Records::Released)] {
        let mut h = NativeHost::new(Recording::default());
        (h.dense_entries, h.record_loads) = (true, loads);
        let heap = h.heap(HeapKind::Resource, start, 4).unwrap();
        heap.records.set(records);
        assert_eq!(h.records_readable(&heap), loads && records == Records::Owned);
        let locks = crate::descriptor::VIEW_LOCKS.with(|n| n.get());
        h.note_written(&[Some(Root::Table(heap.clone(), 0))], None);
        // Decoded in place: one lock of the view table for the table, no copy of its views.
        assert_eq!(crate::descriptor::VIEW_LOCKS.with(|n| n.get()) - locks, 1, "loads {loads}, {records:?}");
        let got: std::collections::HashSet<usize> = h.take_gpu_written().into_iter().collect();
        assert_eq!(got, want, "loads {loads}, {records:?}");
    }
}

/// An unreadable record leaves its entry compared with the zeros the check saw: once the page is
/// readable again, with nothing written meanwhile, the next check is not taken for new bytes (#15).
#[cfg(unix)] // maps and protects pages with mmap and mprotect
#[test]
fn the_check_after_an_unreadable_record_is_not_taken_for_new_bytes() {
    use super::super::descriptor_trace::{Why, capture};
    unsafe extern "C" {
        fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut u8;
        fn mprotect(addr: *mut u8, len: usize, prot: i32) -> i32;
        fn munmap(addr: *mut u8, len: usize) -> i32;
    }
    const LEN: usize = 2 << 14; // two 16 KiB pages
    // SAFETY: an anonymous private mapping (PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON).
    let memory = unsafe { mmap(std::ptr::null_mut(), LEN, 3, 0x1002, -1, 0) };
    assert!(!memory.is_null() && memory as isize != -1);
    let start = memory as u64;
    let mut h = NativeHost::new(Recording::default());
    (h.dense_entries, h.record_loads, h.fast_buffers) = (true, true, true);
    h.memory.mapped(0x7000_0000, 65536, &PoolInfo { id: 1, base: 0x3000_0000, len: 65536, memory_entry: None }, 0);
    let count = LEN / 32;
    let heap = h.heap(HeapKind::Resource, start, count).unwrap();
    let last = count - 1;
    let roots = [Some(Root::Table(heap.clone(), last))];
    crate::descriptor::record(start + (last * 32) as u64, crate::descriptor::View::Constant(0x7000_0100, 256));
    h.remirror_tables(&roots, None);
    assert_eq!(heap.heap.borrow()[&last], (0x3000_0100, 256));
    let c = capture(|| {
        // The second page is taken away and given back, its record never written meanwhile.
        // SAFETY: the second half of the mapping made above (PROT_NONE).
        assert_eq!(unsafe { mprotect(memory.add(LEN / 2), LEN / 2, 0) }, 0);
        h.prep_scope.set(1);
        h.remirror_tables(&roots, None);
        assert_eq!(heap.unread.borrow().len(), 1, "the heap holds what the attempt left");
        // SAFETY: as above (PROT_READ | PROT_WRITE).
        assert_eq!(unsafe { mprotect(memory.add(LEN / 2), LEN / 2, 3) }, 0);
        h.prep_scope.set(2);
        h.remirror_tables(&roots, None);
        // Mirrored from its record again: current at the next check.
        h.prep_scope.set(3);
        h.remirror_tables(&roots, None);
    });
    let why = |w: Why| c.causes.why[w as usize];
    assert_eq!((why(Why::Unreadable), why(Why::AfterUnreadable), why(Why::Bytes)), (1, 1, 0));
    assert_eq!((c.causes.total(), c.causes.reads_failed), (2, 1));
    assert!(heap.unread.borrow().is_empty(), "asked at the next attempt");
    assert_eq!(c.causes.total(), c.causes.made + c.causes.put_off + c.causes.failed);
    assert_eq!(heap.heap.borrow()[&last], (0x3000_0100, 256));
    h.drop_heap(start);
    // SAFETY: the mapping made above, which nothing else names.
    assert_eq!(unsafe { munmap(memory, LEN) }, 0);
}

/// The pool list: views alternating over more pools than it holds resolve as the pool table
/// does, and a change of the table drops every remembered mapping.
#[test]
fn the_pool_list_resolves_alternating_pools_and_follows_the_table() {
    for dense in [true, false] {
        let mut h = NativeHost::new(Recording::default());
        h.dense_entries = dense;
        let pools: Vec<_> = (0..6).map(|i| PoolInfo { id: 1 + i, base: 0x3000_0000 + (i << 24), len: 65536, memory_entry: None }).collect();
        for (i, pool) in pools.iter().enumerate() {
            h.memory.mapped(0x7000_0000 + (i << 20), 65536, pool, 0);
        }
        let mut seed = 0x9e3779b97f4a7c15u64;
        for n in 0..4000 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            // Mostly two or three pools, as a ring heap's views; sometimes any, a gap or an end.
            let pool = if n % 7 == 0 { seed as usize % 6 } else { seed as usize % 3 };
            let at = 0x7000_0000 + ((pool as u64) << 20) + (seed >> 16) % 65536;
            let len = [0, 1, 64, 65536][(seed >> 40) as usize % 4];
            let found = h.resolve_pool_cached(at, len).unwrap().map(|(_, ptr)| ptr);
            assert_eq!(found, h.memory.resolve(at, len).map(|(_, p)| p), "view {n}: {at:#x}+{len:#x}");
            if n % 500 == 499 {
                let moved = PoolInfo { id: 100 + n, base: 0x5000_0000 + (n << 16), len: 65536, memory_entry: None };
                h.memory.mapped(0x7000_0000, 65536, &moved, 0);
                assert_eq!(h.resolve_pool_cached(0x7000_0010, 16).unwrap().unwrap().1 as usize, moved.base + 16);
            }
        }
        for i in 1..6u64 {
            assert!(h.resolve_pool_cached(0x7000_0000 + (i << 20), 16).unwrap().is_some());
        }
        let held = h.last_pool.borrow().hits.iter().flatten().count();
        assert_eq!(held, if dense { POOL_WAYS } else { 1 });
        h.memory.pool_released(&pools[1]);
        h.forget_released();
        assert_eq!(h.last_pool.borrow().hits.iter().flatten().count(), 0);
        assert!(h.resolve_pool_cached(0x7010_0000, 16).unwrap().is_none());
    }
}

#[test]
fn unrelated_resources_do_not_rewrite_a_mirrored_table_entry() {
    let h = NativeHost::new(Recording::default());
    let (texture, other) = (Rc::new(11), Rc::new(22));
    let (key, unrelated) = (Rc::as_ptr(&texture) as usize, Rc::as_ptr(&other) as usize);
    h.register_texture(key, &texture);
    let mut slot = [0u32; 8];
    let handle = slot.as_mut_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, handle, 1).unwrap();
    crate::descriptor::create_srv(std::ptr::null_mut(), key as _, std::ptr::null(), handle);
    let roots = [Some(Root::Table(heap.clone(), 0))];
    h.remirror_tables(&roots, None);
    assert_eq!(h.backend.writes.get(), 1);

    h.register_texture(unrelated, &other);
    h.remirror_tables(&roots, None);
    assert_eq!(h.backend.writes.get(), 1, "an unrelated registration only revalidates");
    assert_eq!(heap.mirrored.borrow()[&0].epoch.get(), h.resources_epoch.get(), "the next scan is cheap again");
    h.release_resource(unrelated);
    h.remirror_tables(&roots, None);
    h.register_buffer(unrelated, 0x1000, 256);
    h.remirror_tables(&roots, None);
    h.forget_resource(unrelated);
    h.remirror_tables(&roots, None);
    assert_eq!(h.backend.writes.get(), 1, "unrelated buffers and removals are also irrelevant");
    assert_eq!(heap.heap.borrow()[&0], (11, u32::MAX));
    crate::descriptor::forget(key);
}

#[test]
fn a_texture_key_replacement_and_release_follow_the_new_texture() {
    let h = NativeHost::new(Recording::default());
    let texture = Rc::new(11);
    let key = Rc::as_ptr(&texture) as usize;
    h.register_texture(key, &texture);
    let mut slot = [0u32; 8];
    let handle = slot.as_mut_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, handle, 1).unwrap();
    crate::descriptor::create_srv(std::ptr::null_mut(), key as _, std::ptr::null(), handle);
    let roots = [Some(Root::Table(heap.clone(), 0))];
    h.remirror_tables(&roots, None);
    let record = record_at(handle);
    let first_version = h.resource_version(key);

    h.register_texture(key, &Rc::new(22));
    h.remirror_tables(&roots, None);
    assert_eq!(h.backend.writes.get(), 2, "replacement without release invalidates too");
    assert_eq!(heap.heap.borrow()[&0], (22, u32::MAX));
    h.release_resource(key);
    assert_eq!(heap.heap.borrow()[&0], (0, 0), "released textures clear their entries immediately");
    assert_eq!(h.resource_version(key), 0);
    h.remirror_tables(&roots, None);
    assert_eq!(h.backend.writes.get(), 3, "an absent resource must not restore its old texture");
    h.register_texture(key, &Rc::new(33));
    assert!(h.resource_version(key) > first_version);
    h.remirror_tables(&roots, None);
    assert_eq!(h.backend.writes.get(), 4);
    assert_eq!(heap.heap.borrow()[&0], (33, u32::MAX));
    assert_eq!(record_at(handle), record, "resource identity, not descriptor bytes, changed");
    crate::descriptor::forget(key);
}

#[test]
fn a_device_mirror_skips_identical_records_but_writes_a_changed_record() {
    let h = NativeHost::new(Recording::default());
    let (a, b) = (Rc::new(11), Rc::new(22));
    let (key_a, key_b) = (Rc::as_ptr(&a) as usize, Rc::as_ptr(&b) as usize);
    h.register_texture(key_a, &a);
    h.register_texture(key_b, &b);
    let mut slot = [0u32; 8];
    let handle = slot.as_mut_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, handle, 1).unwrap();
    let write = |key| crate::descriptor::create_srv(std::ptr::null_mut(), key as _, std::ptr::null(), handle);
    write(key_a);
    assert!(h.mirror(handle).unwrap());
    let record = record_at(handle);
    write(key_a);
    assert_eq!(record_at(handle), record, "writing the same view preserves the record");
    assert!(h.mirror(handle).unwrap());
    assert_eq!(h.backend.writes.get(), 1);
    write(key_b);
    assert_ne!(record_at(handle), record);
    assert!(h.mirror(handle).unwrap());
    assert_eq!(h.backend.writes.get(), 2);
    assert_eq!(heap.heap.borrow()[&0], (22, u32::MAX));
    crate::descriptor::forget(key_a);
    crate::descriptor::forget(key_b);
}

#[test]
fn placed_texture_stamps_follow_the_placement_key_and_keep_the_pool_generation() {
    let h = NativeHost::new(Recording::default());
    let mut slot = [0u32; 8];
    let handle = slot.as_mut_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, handle, 1).unwrap();
    let mut res = [0u32; 14];
    res[0] = 3;
    let mut view = [0u32; 16];
    (view[0], view[1], view[5], view[10]) = (28, 4, 1, 0x7000_0000);
    let key = super::super::textures::placed_key(u64::from(view[10]), &res);
    h.register_texture(key, &Rc::new(11));
    crate::descriptor::create_placed_srv(std::ptr::null_mut(), &res, &view, handle);
    let roots = [Some(Root::Table(heap.clone(), 0))];
    h.remirror_tables(&roots, None);
    h.register_texture(1, &Rc::new(99));
    h.remirror_tables(&roots, None);
    assert_eq!(h.backend.writes.get(), 1);
    h.register_texture(key, &Rc::new(22));
    h.remirror_tables(&roots, None);
    assert_eq!(h.backend.writes.get(), 2);
    assert_eq!(heap.heap.borrow()[&0], (22, u32::MAX));
    h.memory.unmapped(0x7000_0000, 65536);
    h.remirror_tables(&roots, None);
    assert_eq!(h.backend.writes.get(), 3, "placed images still depend on pool mappings");
}

#[test]
fn placed_image_classification_agrees_with_full_decode() {
    use crate::descriptor::View;
    let h = NativeHost::new(Recording::default());
    let resources = h.resources.borrow();
    for writable in [false, true] {
        for dim in 2..=11 {
            for (format, fallback) in [(28, 0xffff), (0, 28), (0xffff, 28), (0, 0xffff)] {
                for count in [0, 1, u32::MAX] {
                    let mut res = [0; 14];
                    (res[0], res[8]) = (if dim == 8 { 4 } else { 3 }, fallback);
                    let mut d = [0; 16];
                    (d[0], d[1], d[10], d[11]) = (format, dim, 0x3456_0000, 0x12);
                    if writable {
                        (d[3], d[4]) = (1, count);
                    } else {
                        (d[5], d[7]) = (count, count);
                    }
                    let view = View::Placed(writable, res, d);
                    let quick = NativeHost::<Recording>::classify(Ok(&view), &resources, false);
                    match decode(&view, &resources) {
                        Some(Decoded::Image { resource, .. }) => {
                            assert_eq!(resource, super::super::textures::placed_key(0x12_3456_0000, &res));
                            assert!(matches!(quick, Quick::General), "{view:?} -> {quick:?}");
                        }
                        None => assert!(matches!(quick, Quick::Nothing { kind: Nothing::Unknown, zero_words: false }),
                            "{view:?} -> {quick:?}"),
                        other => panic!("placed image decoded as {other:?}"),
                    }
                }
            }
        }
    }
}

#[test]
fn placed_image_cache_replays_auxiliary_words_and_follows_replacement() {
    use baremetal_shader::emit::{HEAP_VIEWS, VIEW_INTEGER, VIEW_KINDS, VIEW_KIND_2D, VIEW_MIN_LOD_STEPS};
    use crate::descriptor::{View, record, texture_words};
    let mut h = NativeHost::new(Recording::default());
    h.cache_mirrors = true;
    h.backend.capture_details.set(true);
    let mut records = [[0u32; 8]; 16];
    let start = records.as_mut_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, records.len()).unwrap();
    let addresses = Rc::new(Pages::new(&h.backend, records.len() * 32).unwrap());
    let strides = Rc::new(Pages::new(&h.backend, table_bytes(true)).unwrap());
    *heap.addresses.borrow_mut() = Some(addresses.clone());
    *heap.strides.borrow_mut() = Some(strides.clone());
    let check = |i: usize, view: &View, stride: u32, image: u32, kind: u32| {
        // SAFETY: the recording backend has no GPU readers. Each slot has eight
        // address words and a word in all three sections of the full stride table.
        let words = unsafe { std::slice::from_raw_parts(addresses.ptr().cast::<u32>().add(i * 8), 8) };
        assert_eq!(words, texture_words(view).unwrap(), "address slot {i}");
        let side = [0, HEAP_VIEWS, VIEW_KINDS].map(|base| {
            // SAFETY: the allocated table includes the kind section.
            unsafe { strides.ptr().cast::<u32>().add(base as usize + i).read() }
        });
        assert_eq!(side, [stride, image, kind], "metadata slot {i}");
    };
    let mut res = [0; 14];
    (res[0], res[4], res[6], res[7], res[8]) = (3, 128, 64, (5 << 16) | 1, 42);
    let mut d = [0; 16];
    (d[0], d[1], d[4], d[5], d[7]) = (42, 4, 1, 4, 2.5f32.to_bits());
    (d[10], d[11]) = (0x3456_0000, 0x12);
    let key = super::super::textures::placed_key(0x12_3456_0000, &res);
    let srv = View::Placed(false, res, d);
    record(start, srv.clone());
    record(start + 32, srv.clone());
    let roots = [Some(Root::Table(heap.clone(), 0))];
    for (texture, skipped, replays) in [(101, 2, 1), (102, 0, 2)] {
        let old = h.resource_version(key);
        h.register_texture(key, &Rc::new(texture));
        h.set_dropped_levels(key, skipped, 5 - skipped);
        let version = h.resource_version(key);
        assert!(version > old);
        h.remirror_tables(&roots, None);
        let trimmed = skipped == 2 && baremetal_core::switch_on!(baremetal_core::switches::TEXTURE_TRIMMED_LOD);
        let image = if trimmed { VIEW_MIN_LOD_STEPS / 2 } else { 3 * VIEW_MIN_LOD_STEPS / 2 };
        assert_eq!(h.image_word(&srv), image);
        let kind = if super::super::shaders::heap_kind_guard() { VIEW_KIND_2D } else { 0 };
        for i in 0..2 {
            let stamps = heap.mirrored.borrow();
            let stamp = stamps.get(&i).unwrap();
            assert_eq!(stamp.resources, Some((key, version)));
            assert_eq!(stamp.record, record_at(start + i as u64 * 32));
            assert_eq!(heap.shown(i), Some(key));
            assert_eq!(heap.heap.borrow()[&i], (texture, u32::MAX));
            check(i, &srv, VIEW_INTEGER, image, kind);
        }
        assert_eq!(h.backend.capture_descriptor(&heap.heap, 0), h.backend.capture_descriptor(&heap.heap, 1));
        assert_eq!(h.backend.replays.get(), replays);
    }

    // The full writer updates metadata even for refused views. In particular
    // a volume UAV's W range comes from its description before format validation.
    for (i, writable) in [(2, false), (3, true)] {
        let mut bad = d;
        bad[0] = 0xffff;
        if writable {
            res[0] = 4;
            (bad[1], bad[2], bad[3], bad[4]) = (8, 1, 2, 3);
        }
        let view = View::Placed(writable, res, bad);
        assert!(h.decode_view(&view).is_none());
        let handle = start + i as u64 * 32;
        record(handle, view.clone());
        NativeHost::<Recording>::write_stride_words(&strides, i, 11, 22, 33);
        assert!(!h.mirror_record(&heap, i, record_at(handle), h.memory.generation(), h.resources_epoch.get()).unwrap());
        assert!(!heap.mirrored.borrow().contains_key(&i));
        assert_eq!(heap.shown(i), None);
        let volume = writable && baremetal_core::switch_on!(baremetal_core::switches::VOLUME_UAV_RANGE);
        let image = if volume { 2 | (3 << 16) } else { 0 };
        assert_eq!(h.image_word(&view), image);
        check(i, &view, 0, image, 0);
    }
    std::hint::black_box(records);
}

#[test]
fn a_buffer_resource_version_follows_its_address_and_forgetting_it() {
    let h = NativeHost::new(Recording::default());
    let mut bytes = vec![0u32; 16384];
    let pool = PoolInfo { id: 1, base: bytes.as_mut_ptr() as usize, len: 65536, memory_entry: None };
    h.memory.mapped(0x7000_0000, pool.len, &pool, 0);
    let key = bytes.as_ptr() as usize;
    h.register_buffer(key, 0x7000_0000, 256);
    let mut slot = [0u32; 8];
    let handle = slot.as_mut_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, handle, 1).unwrap();
    crate::descriptor::create_srv(std::ptr::null_mut(), key as _, std::ptr::null(), handle);
    let roots = [Some(Root::Table(heap.clone(), 0))];
    h.remirror_tables(&roots, None);
    h.register_texture(1, &Rc::new(99));
    h.remirror_tables(&roots, None);
    assert_eq!(h.backend.writes.get(), 1);
    h.register_buffer(key, 0x7000_0100, 512);
    h.remirror_tables(&roots, None);
    assert_eq!(h.backend.writes.get(), 2);
    assert_eq!(heap.heap.borrow()[&0], (pool.base + 256, 512));
    let version = h.resource_version(key);
    h.forget_resource(key);
    assert_eq!(h.resource_version(key), 0);
    h.register_buffer(key, 0x7000_0200, 128);
    assert!(h.resource_version(key) > version);
    h.remirror_tables(&roots, None);
    assert_eq!(h.backend.writes.get(), 3);
    assert_eq!(heap.heap.borrow()[&0], (pool.base + 512, 128));
    crate::descriptor::forget(key);
}

#[test]
fn a_uav_with_a_counter_keeps_the_global_resource_dependency() {
    let h = NativeHost::new(Recording::default());
    let (texture, counter) = (Rc::new(11), Box::new(0u32));
    let (key, counter_key) = (Rc::as_ptr(&texture) as usize, &*counter as *const u32 as usize);
    h.register_texture(key, &texture);
    h.register_buffer(counter_key, 0x1000, 4);
    let mut slot = [0u32; 8];
    let handle = slot.as_mut_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, handle, 1).unwrap();
    let mut view = [0u32; 10];
    (view[0], view[1]) = (28, 4);
    crate::descriptor::create_uav(std::ptr::null_mut(), key as _, counter_key as _, &view, handle);
    let roots = [Some(Root::Table(heap.clone(), 0))];
    h.remirror_tables(&roots, None);
    assert_eq!(h.backend.writes.get(), 1);
    h.register_buffer(counter_key, 0x2000, 4);
    h.remirror_tables(&roots, None);
    assert_eq!(h.backend.writes.get(), 2, "both resources can change a counter UAV");
    crate::descriptor::forget(key);
    crate::descriptor::forget(counter_key);
}

#[test]
fn unchanged_uav_follows_remaps_and_recovers_after_an_unmapped_attempt() {
    let h = NativeHost::new(Recording::default());
    let mut old = vec![0u32; 16384];
    let mut new = vec![0u32; 16384];
    let pool = |id, base| PoolInfo {
        id,
        base,
        len: 65536,
        memory_entry: None,
    };
    let (a, b) = (
        pool(1, old.as_mut_ptr() as usize),
        pool(2, new.as_mut_ptr() as usize),
    );
    let address = 0x7000_0000usize;
    h.memory.pool_created(&a);
    h.memory.pool_created(&b);
    h.memory.mapped(address, 65536, &a, 0);
    let mut slots = [0u32; 8];
    let handle = slots.as_mut_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, handle, 1).unwrap();
    let mut res = [0u32; 14];
    res[0] = 1;
    let mut view = [0u32; 16];
    (view[1], view[4], view[8], view[10]) = (1, 1, 1, address as u32);
    crate::descriptor::create_placed_uav(std::ptr::null_mut(), &res, &view, handle);
    let roots = [Some(Root::Table(heap.clone(), 0))];
    let write = |value: u32| {
        h.remirror_tables(&roots, None);
        let (ptr, size) = heap.heap.borrow()[&0];
        if size >= 4 {
            // SAFETY: the recording backend's non-null view resolves into the live vectors.
            unsafe {
                (ptr as *mut u32).write(value);
            }
        }
    };
    write(11);
    assert_eq!((old[0], new[0]), (11, 0));
    let record = record_at(handle);
    h.memory.mapped(address, 65536, &b, 0);
    write(22);
    assert_eq!(record_at(handle), record, "title descriptor did not change");
    assert_eq!(
        (old[0], new[0]),
        (11, 22),
        "recycled memory must not receive the next UAV write"
    );
    h.memory.unmapped(address, 65536);
    write(33);
    assert_eq!((old[0], new[0]), (11, 22));
    assert!(
        !heap.mirrored.borrow().contains_key(&0),
        "failed mirrors are not successful cache entries"
    );
    h.memory.mapped(address, 65536, &a, 0);
    write(44);
    assert_eq!((old[0], new[0]), (44, 22));
}

/// A slot the title writes a record into that cannot be made into a view (a zeroed descriptor,
/// bytes that are no view) stops showing its earlier buffer view: a store through it reaches
/// nothing, not the pages the earlier view was made over (which the title may have handed out at
/// another address since). The record is mirrored again once it is a view.
#[test]
fn a_slot_whose_new_record_is_no_view_stops_writing_its_earlier_buffer() {
    let h = NativeHost::new(Recording::default());
    let mut pages = vec![0u32; 16384];
    let pool = PoolInfo { id: 1, base: pages.as_mut_ptr() as usize, len: 65536, memory_entry: None };
    let address = 0x7000_0000usize;
    h.memory.pool_created(&pool);
    h.memory.mapped(address, 65536, &pool, 0);
    let mut slots = [0u32; 8];
    let handle = slots.as_mut_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, handle, 1).unwrap();
    let mut res = [0u32; 14];
    res[0] = 1;
    let mut view = [0u32; 16];
    (view[1], view[4], view[8], view[10]) = (1, 1, 1, address as u32);
    let place = || crate::descriptor::create_placed_uav(std::ptr::null_mut(), &res, &view, handle);
    let roots = [Some(Root::Table(heap.clone(), 0))];
    let write = |value: u32| {
        h.remirror_tables(&roots, None);
        let (ptr, size) = heap.heap.borrow().get(&0).copied().unwrap_or((0, 0));
        if size >= 4 {
            // SAFETY: the recording backend's non-null view resolves into the live vector.
            unsafe { (ptr as *mut u32).write(value) };
        }
    };
    place();
    write(11);
    assert_eq!(pages[0], 11);
    // The title writes bytes that are no view (floats) into the slot.
    // SAFETY: the slot is this test's array.
    unsafe { (handle as *mut [u32; 3]).write([0x3f1c_09bf, 0x3eaf_8af7, 0xbe19_9a31]) };
    write(22);
    assert_eq!(pages[0], 11, "no store through the slot's earlier view");
    // A zeroed descriptor, after a view: the same.
    place();
    write(33);
    assert_eq!(pages[0], 33);
    // SAFETY: as above.
    unsafe { (handle as *mut [u32; 3]).write([0; 3]) };
    write(44);
    assert_eq!(pages[0], 33, "a zeroed slot reaches nothing");
    // A view again: mirrored again.
    place();
    write(55);
    assert_eq!(pages[0], 55);
}

#[test]
fn submitted_table_buffer_owns_memory_after_more_than_eight_remaps() {
    let h = NativeHost::new(Recording::default());
    let heap = h.host_heap().unwrap();
    let first = h.memory_table(&heap).unwrap();
    first.write(&[0x1234abcd]);
    let ptr = first.ptr();
    // A backend submission retains the buffer, not the Pages wrapper.
    let submitted = first.buf.clone();
    let wrapper = Rc::downgrade(&first);
    drop(first);
    for _ in 0..12 {
        h.memory.unmapped(0x7000_0000, 65536);
        h.memory_table(&heap).unwrap();
    }
    assert!(
        wrapper.upgrade().is_none(),
        "no arbitrary retired-table queue"
    );
    assert!(submitted._memory.is_some());
    // SAFETY: the retained buffer owns the allocation at ptr.
    assert_eq!(unsafe { ptr.cast::<u32>().read() }, 0x1234abcd);
}

#[test]
fn forgetting_a_texture_keeps_retained_entries_until_the_resource_is_replaced() {
    let h = NativeHost::new(Recording::default());
    let texture = Rc::new(11);
    let key = Rc::as_ptr(&texture) as usize;
    h.register_texture(key, &texture);
    let mut slot = [0u32; 8];
    let handle = slot.as_mut_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, handle, 1).unwrap();
    crate::descriptor::create_srv(std::ptr::null_mut(), key as _, std::ptr::null(), handle);
    let roots = [Some(Root::Table(heap.clone(), 0))];
    h.remirror_tables(&roots, None);
    let record = record_at(handle);
    h.remirror_tables(&roots, None);
    assert_eq!(h.backend.writes.get(), 1, "an unchanged entry does not rewrite the backend");
    h.forget_resource(key);
    assert_eq!(heap.heap.borrow()[&0], (11, u32::MAX), "upstream forget retains the heap view");
    h.remirror_tables(&roots, None);
    assert_eq!(heap.heap.borrow()[&0], (11, u32::MAX));
    h.register_texture(key, &Rc::new(22));
    h.remirror_tables(&roots, None);
    assert_eq!(record_at(handle), record);
    assert_eq!(heap.heap.borrow()[&0], (22, u32::MAX));
    crate::descriptor::forget(key);
}

#[test]
fn shared_depth_keys_use_one_twin_and_colour_reads_follow_its_planes() {
    let h = NativeHost::new(Recording::default());
    let desc = TextureDesc::d2(Format::D32FloatS8, 8, 8);
    let depth = h.texture(&desc).unwrap();
    let keys = [0x123400, 0x123401];
    for key in keys {
        h.register_texture(key, &depth);
        h.register_depth(key, &depth, &desc);
    }
    let srv = crate::descriptor::View::Shader(keys[1], Some([41, 4, 0, 0, 0, 1, 0, 0, 0, 0]));
    assert!(h.twin_plane(keys[1], &depth, &srv).is_none(), "a colour read alone makes no twin");
    let uav = crate::descriptor::View::Unordered(keys[0], 0, Some([56, 4, 0, 0, 0, 0, 0, 0, 0, 0]));
    let version = h.resource_version(keys[1]);
    let (write, format) = h.twin_plane(keys[0], &depth, &uav).unwrap();
    assert_eq!(format, Format::R32Float, "console 16-bit depth with stencil uses host float depth");
    assert!(h.resource_version(keys[1]) > version, "existing aliases are remirrored after twin creation");
    let (read, _) = h.twin_plane(keys[1], &depth, &srv).unwrap();
    assert!(Rc::ptr_eq(&read, &write));
    let stencil = crate::descriptor::View::Unordered(keys[1], 0, Some([62, 4, 0, 1, 0, 0, 0, 0, 0, 0]));
    let (stencil, format) = h.twin_plane(keys[1], &depth, &stencil).unwrap();
    assert_eq!(format, Format::R8Uint);
    assert!(!Rc::ptr_eq(&stencil, &write));
    assert_eq!(h.backend.textures.get(), 3, "one depth texture and its two planes");
    assert_eq!(h.backend.host_buffers.get(), 0, "mirroring twin views allocates no scratch buffer");
    let twins = h.twins.borrow();
    assert!(Rc::ptr_eq(twins[&keys[0]].as_ref().unwrap(), twins[&keys[1]].as_ref().unwrap()));
    let twin = twins[&keys[0]].as_ref().unwrap();
    assert_eq!(twin.need(twin::TWIN), Some(false));
    twin.newer.set(twin::TWIN);
    assert_eq!(twin.need(twin::DEPTH), Some(true));
    assert_eq!(twin.copy(true).len(), 2, "one copy for each of depth and stencil");
}

/// Follow every copy through remapping, a gap (the whole view becomes null), and recovery.
#[test]
fn copied_wraps_follow_remaps_and_gaps_with_one_comparison_walk() {
    let h = NativeHost::new(Recording::default());
    const PAGE: usize = 16384;
    const VA: usize = 0x7100_0000;
    let pool = PoolInfo { id: 1, base: 0x1000_0000, len: 4 * PAGE, memory_entry: None };
    h.memory.mapped(VA, PAGE, &pool, 0);
    h.memory.mapped(VA + PAGE, PAGE, &pool, 2 * PAGE);
    let records = [0u32; 24];
    let start = records.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 3).unwrap();
    let mut resource = [0u32; 14];
    resource[0] = 1;
    let mut view = [0u32; 16];
    (view[1], view[6], view[8], view[10]) = (1, 64, 1, (VA + PAGE - 128) as u32);
    for i in 0..3 {
        crate::descriptor::create_placed_srv(std::ptr::null(), &resource, &view, start + 32 * i);
        assert!(h.mirror(start + 32 * i).unwrap());
    }
    let walks = || SIGNATURES.with(|n| n.replace(0));
    h.memory.pool_created(&PoolInfo { id: 2, base: 0x2000_0000, len: PAGE, memory_entry: None });
    walks();
    h.follow_title_pages();
    assert_eq!(walks(), 1);
    let old = h.aliases.borrow()[&(VA as u64, (VA + 2 * PAGE) as u64)].3.clone();
    let writes = h.backend.writes.get();
    h.memory.mapped(VA + PAGE, PAGE, &pool, 3 * PAGE);
    h.follow_title_pages();
    assert_eq!(walks(), if h.cache_mirrors { 2 } else { 4 }, "one comparison walk; cached copies reuse the first fresh wrap validation");
    assert_eq!(h.backend.writes.get() - writes, 3);
    let aliases = h.aliases.borrow();
    let (signature, _, _, new) = &aliases[&(VA as u64, (VA + 2 * PAGE) as u64)];
    assert!(!Rc::ptr_eq(&old, new));
    // Each wrap knows where its own pages lie in the pool, whatever the title maps there later
    // (`baremetal_metal::wire_ready` looks at them there).
    let [first, second] = [2, 3].map(|n| vec![(pool.base, PAGE), (pool.base + n * PAGE, PAGE)]);
    assert_eq!(*h.backend.alias_pages.borrow(), [first, second]);
    assert!(heap.title_views.borrow().values().all(|v| v.2 == Some(*signature)));
    drop(aliases);
    h.memory.unmapped(VA + PAGE, PAGE);
    h.follow_title_pages();
    assert!(heap.heap.borrow().values().all(|v| v.1 == 0), "a wrap with a gap is entirely null, not a partial span");
    assert_eq!(heap.title_views.borrow().len(), 3, "the null copies still follow their pages");
    assert!(heap.spanned.borrow().is_empty());
    walks();
    assert_eq!(h.alias_signature(VA as u64, (2 * PAGE) as u64), None);
    assert_eq!(h.alias_signature(VA as u64, (2 * PAGE) as u64), None);
    assert_eq!(walks(), 2, "standalone signature reads are fresh, including gaps");
    h.memory.mapped(VA + PAGE, PAGE, &pool, PAGE);
    assert!(h.alias_signature(VA as u64, (2 * PAGE) as u64).is_some());
    assert_eq!(walks(), 1);
    h.execute(&(), &[], &[], &[]).unwrap();
    assert!(heap.heap.borrow().values().all(|v| v.1 == 256), "all copies recover when the gap is mapped");
    // The recovered range is now one contiguous pool run, which is followed too.
    let signature = h.alias_signature(VA as u64, (2 * PAGE) as u64);
    assert!(signature.is_some() && heap.title_views.borrow().len() == 3);
    assert!(heap.title_views.borrow().values().all(|v| v.2 == signature), "a view one pool run holds follows its pages");
    assert!(heap.spanned.borrow().is_empty());
}

/// A view one pool run holds is followed on both mirror paths (the quick one takes its mapping's
/// signature, the general one walks), with the same signature, and is mirrored again when the
/// title maps another pool page under it; `BAREMETAL_FOLLOW_POOL_VIEWS=0` follows none.
#[test]
fn a_pool_run_view_is_followed_by_the_quick_and_the_general_mirror_alike() {
    const PAGE: usize = 65536;
    const VA: usize = 0x7200_0000;
    let pool = PoolInfo { id: 1, base: 0x1000_0000, len: 4 * PAGE, memory_entry: None };
    for (dense, follow) in [(true, true), (false, true), (true, false)] {
        let mut h = NativeHost::new(Recording::default());
        (h.dense_entries, h.follow_pool_views) = (dense, follow);
        h.memory.mapped(VA, PAGE, &pool, 0);
        let records = [0u32; 8];
        let start = records.as_ptr() as u64;
        let heap = h.heap(HeapKind::Resource, start, 1).unwrap();
        let mut resource = [0u32; 14];
        resource[0] = 1;
        let mut view = [0u32; 16];
        (view[1], view[6], view[8], view[10]) = (1, 64, 1, (VA + 256) as u32);
        crate::descriptor::create_placed_srv(std::ptr::null(), &resource, &view, start);
        assert!(h.mirror(start).unwrap());
        assert_eq!(h.quick_mirrored.get(), u64::from(dense), "dense {dense}");
        let followed = heap.title_views.borrow().get(&0).copied();
        if !follow {
            assert_eq!(followed, None);
            continue;
        }
        let signature = h.alias_signature((VA + 256) as u64, 256);
        assert!(signature.is_some());
        assert_eq!(followed, Some(((VA + 256) as u64, 256, signature)), "dense {dense}");
        // The same record, another pool page under it: mirrored again, at the new page.
        let at = heap.heap.borrow()[&0].0;
        h.memory.mapped(VA, PAGE, &pool, 2 * PAGE);
        h.follow_title_pages();
        assert_eq!(heap.heap.borrow()[&0].0, at + 2 * PAGE, "dense {dense}: the entry kept the old pool page");
        assert_eq!(heap.title_views.borrow().get(&0).unwrap().2, h.alias_signature((VA + 256) as u64, 256));
        h.drop_heap(start);
    }
}

/// The title VA is a page-table key, not necessarily a pointer this process can dereference.
/// The merge tried wrap_title_memory(VA, ...) here before trying the pool-backed span.
#[test]
fn a_two_pool_view_uses_pool_pointers_and_keeps_replaced_spans() {
    let h = NativeHost::new(Recording::default());
    const PAGE: usize = 65536;
    const VA: usize = 0x23_4560_0000;
    let pools: Vec<_> = (0..3).map(|i| PoolInfo {
        id: i + 11, base: 0x1000_4000 + i * 2 * PAGE, len: 2 * PAGE, memory_entry: None,
    }).collect();
    h.memory.mapped(VA, PAGE, &pools[0], PAGE);
    h.memory.mapped(VA + PAGE, PAGE, &pools[1], 0);
    let records = [0u32; 8];
    let start = records.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 1).unwrap();
    let mut resource = [0u32; 14];
    resource[0] = 1;
    let mut view = [0u32; 16];
    let at = (VA + PAGE - 8) as u64;
    (view[1], view[4], view[8], view[10], view[11]) = (1, 64, 1, at as u32, (at >> 32) as u32);
    crate::descriptor::create_placed_uav(std::ptr::null(), &resource, &view, start);
    assert!(h.mirror(start).unwrap());
    assert!(h.backend.wraps.borrow().is_empty(), "a logical title VA must never reach the no-copy wrapper");
    assert_eq!(h.backend.spans.borrow()[0], [(0, pools[0].base + PAGE, PAGE), (PAGE, pools[1].base, PAGE)]);
    let key = (VA, 2 * PAGE);
    let old = Rc::downgrade(&h.spans.borrow()[&key].buf);
    assert_eq!(heap.heap.borrow()[&0], (h.spans.borrow()[&key].base as usize + PAGE - 8, 256));
    assert!(heap.title_views.borrow().is_empty());

    // No descriptor rewrite or bound table: the next submission must refresh the span itself.
    h.memory.mapped(VA + PAGE, PAGE, &pools[2], 0);
    h.execute(&(), &[], &[], &[]).unwrap();
    assert_eq!(h.backend.spans.borrow()[1], [(0, pools[0].base + PAGE, PAGE), (PAGE, pools[2].base, PAGE)]);
    assert_eq!(heap.spanned.borrow()[&0], (key, h.spans.borrow()[&key].version));
    assert!(old.upgrade().is_some(), "the old buffer outlives the heap rewrite");

    h.memory.unmapped(VA + PAGE, PAGE);
    h.execute(&(), &[], &[], &[]).unwrap();
    assert_eq!(h.backend.spans.borrow()[2], [(0, pools[0].base + PAGE, PAGE)]);
    assert_eq!(heap.heap.borrow()[&0], (h.spans.borrow()[&key].base as usize + PAGE - 8, 256));
    h.memory.unmapped(VA, PAGE);
    h.execute(&(), &[], &[], &[]).unwrap();
    assert_eq!(heap.heap.borrow()[&0].1, 0, "a span without its starting page is null");
    assert!(heap.spanned.borrow().is_empty());
}

/// Following the title's pages through the heap's address index (`TitleViews::near`) mirrors
/// again exactly the views a walk of every view would (`BAREMETAL_FOLLOW_CHANGED=0`: each whose
/// signature now differs from the one it was written with), over ~2,000 views of mixed lengths
/// (some of 16 MiB and more) and random mappings and unmappings, while testing far fewer views.
/// Between looks the title writes some views again at other addresses, which the index takes in
/// only at the next look. Every mapping is one page, so a change never alters the signature of a
/// view outside it (cutting a longer mapping does, and only the full walk sees that: by design).
#[test]
fn following_through_the_address_index_mirrors_the_views_a_full_walk_does() {
    const PAGE: usize = 65536;
    const PAGES: usize = 1024;
    const VA: usize = 0x7_4000_0000;
    const VIEWS: usize = 2000;
    let pool = PoolInfo { id: 1, base: 0x1000_0000, len: 2 * PAGES * PAGE, memory_entry: None };
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let h = NativeHost::new(Recording::default());
    for k in 0..PAGES {
        h.memory.mapped(VA + k * PAGE, PAGE, &pool, k * PAGE);
    }
    let records = vec![0u32; 8 * VIEWS];
    let start = records.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, VIEWS).unwrap();
    let mut resource = [0u32; 14];
    resource[0] = 1;
    // Writes entry `i` with a random view and mirrors it (a new address, most of the time).
    let write = |i: u64, next: &mut dyn FnMut() -> u64| {
        let len = match next() % 100 {
            0..3 => (16 << 20) + (next() % (8 << 20)),
            3..10 => (1 << 20) + next() % (3 << 20),
            10..30 => (64 << 10) + next() % (900 << 10),
            _ => 16 + next() % (64 << 10),
        } & !3;
        let addr = VA as u64 + ((next() % (PAGES * PAGE) as u64) & !255);
        let mut view = [0u32; 16];
        (view[1], view[6], view[8], view[10], view[11]) = (1, (len / 4) as u32, 1, addr as u32, (addr >> 32) as u32);
        crate::descriptor::create_placed_srv(std::ptr::null(), &resource, &view, start + 32 * i);
        let _ = h.mirror(start + 32 * i);
    };
    for i in 0..VIEWS as u64 {
        write(i, &mut next);
    }
    h.follow_title_pages();
    let followed = heap.title_views.borrow().len();
    assert!(followed > VIEWS / 2 && heap.title_views.borrow().values().any(|v| v.1 >= 16 << 20), "{followed} views followed");
    let (mut visits, mut walk, mut mirrored) = (0, 0, 0);
    for step in 0..300 {
        // Views the title writes again between looks, most at another address: the index learns
        // of them only at the next look (`TitleViews::near`), and must find them there.
        for _ in 0..next() % 40 {
            write(next() % VIEWS as u64, &mut next);
        }
        // A few changes between looks, as several pumps' worth of streaming.
        for _ in 0..1 + next() % 4 {
            let k = (next() % PAGES as u64) as usize;
            let run = 1 + (next() % 4) as usize;
            let unmap = next() % 3 == 0;
            for page in k..(k + run).min(PAGES) {
                let offset = (next() % (2 * PAGES) as u64) as usize * PAGE;
                match unmap {
                    true => h.memory.unmapped(VA + page * PAGE, PAGE),
                    false => h.memory.mapped(VA + page * PAGE, PAGE, &pool, offset),
                }
            }
        }
        // What the full walk mirrors again.
        let views = heap.title_views.borrow();
        let expected: Vec<usize> = views
            .iter()
            .filter(|&(_, &(addr, len, was))| NativeHost::<Recording>::alias_range(addr, len).and_then(|_| h.alias_signature(addr, len)) != was)
            .map(|(i, _)| i)
            .collect();
        walk += views.len() as u64;
        drop(views);
        FOLLOW_VISITS.with(|v| v.set(0));
        h.follow_title_pages();
        visits += FOLLOW_VISITS.with(Cell::get);
        let got = FOLLOW_MIRRORED.with(|m| m.take());
        assert_eq!(got, expected, "step {step}");
        mirrored += got.len();
    }
    assert!(mirrored > 300, "{mirrored} views mirrored again");
    assert!(visits * 4 < walk, "the index tested {visits} views, a full walk {walk}");
}

/// `BAREMETAL_POOL_RELEASE_REWRITE`: an entry of the title's that names a gone run's buffer is
/// mirrored again, over the runs there are now, only in a round that finds no work in flight; the
/// buffer then goes. With work in flight the host writes no entry (build 202612162237 did, and
/// work committed before the rewrite followed a buffer its pass had not named), and the buffer
/// waits. Without the switch it waits whatever the GPU does, as before.
#[test]
fn an_entry_naming_a_gone_run_is_mirrored_again_only_with_no_work_in_flight() {
    use crate::native::release_views::Rewrite;
    const MIB: usize = 1 << 20;
    for (mode, window, rewriting) in [("1", 4, true), ("0", 4, false), ("paced", 64, false), ("paced", 128, true)] {
        let mut h = NativeHost::new(Recording::default());
        // Only lengths are recorded, so these windows allocate no title memory.
        h.window = window * MIB;
        *h.gone_runs.borrow_mut() = gone_runs::GoneRuns::new(true).configured(Some(std::ffi::OsStr::new(mode)));
        gone_runs::REWRITE_LOOKS.with(|l| l.borrow_mut().clear());
        // Work is tracked: mark 10 is the next command buffer's, and 5 of them have finished.
        h.backend.work.set(Some((10, 5)));
        let pool = PoolInfo { id: 1, base: 0x3000_0000, len: 2 * window * MIB, memory_entry: None };
        h.memory.mapped(0x7000_0000, pool.len, &pool, 0);
        h.forget_released();
        let mut records = [0u32; 64];
        let start = records.as_mut_ptr() as u64;
        // In the paced rewrite case another heap also covers the record.
        let earlier = (mode == "paced" && rewriting)
            .then(|| h.heap(HeapKind::Resource, start + 32, 2).unwrap());
        let heap = h.heap(HeapKind::Resource, start, 8).unwrap();
        crate::descriptor::record(start + 32, crate::descriptor::View::Constant(0x7000_0100, 0x100));
        if earlier.is_some() {
            assert!(h.mirror_index(&heap, 1));
        } else {
            assert!(h.mirror(start + 32).unwrap());
        }
        let (run, _) = h.resolve_pool_cached(0x7000_0100, 0x100).unwrap().unwrap();
        assert_eq!(h.backend.entries_naming(&heap.heap, std::slice::from_ref(&run)), [1], "the entry names the run's buffer");

        // The run goes as `follow_runs` lets one go: out of the map of buffers, held for the steps.
        let key = h.windows.borrow().iter().find(|(_, b)| Rc::ptr_eq(b, &run)).map(|(k, _)| *k).expect("the run's buffer");
        let gone = h.windows.borrow_mut().remove(&key).unwrap();
        h.gone_runs.borrow_mut().hold(key.0, gone);
        let writes = h.backend.writes.get();
        let held = Rc::strong_count(&run);

        // It waits its frames, then for the work made until then (mark 10).
        for frame in 0..=2 {
            h.release_gone_runs_at(frame);
        }
        // That work finishes while later work (below mark 20) is in flight: the round finds the
        // buffer named and writes nothing.
        h.backend.work.set(Some((20, 10)));
        h.release_gone_runs_at(3);
        assert_eq!(h.backend.writes.get(), writes, "no entry is written under work in flight");
        assert_eq!(h.backend.gone_flushes.get(), 0);
        assert_eq!(h.backend.entries_naming(&heap.heap, std::slice::from_ref(&run)), [1]);
        let looks = gone_runs::REWRITE_LOOKS.with(|l| l.borrow().clone());
        assert_eq!(looks, [(false, Rewrite::Later)]);

        // Everything made so far has finished by the round the buffer comes up in again.
        h.backend.work.set(Some((20, 20)));
        for frame in 4..=8 {
            h.release_gone_runs_at(frame);
        }
        let looks = gone_runs::REWRITE_LOOKS.with(|l| l.borrow().clone());
        assert_eq!(h.backend.gone_flushes.get(), u64::from(mode == "paced" && rewriting));
        if rewriting {
            assert_eq!(looks.last(), Some(&(true, Rewrite::Now)));
            assert_eq!(h.backend.writes.get(), writes + 1, "the entry is mirrored again, once");
            assert!(h.backend.entries_naming(&heap.heap, std::slice::from_ref(&run)).is_empty(), "over another buffer");
            // The view still shows the same title memory.
            assert_eq!(heap.heap.borrow()[&1].1, 0x100);
            assert!(Rc::strong_count(&run) < held, "and the host has let the gone run's buffer go");
        } else {
            assert!(looks.iter().all(|l| l.1 == Rewrite::Later));
            assert_eq!(h.backend.writes.get(), writes, "no rewrite below the threshold or when off");
            assert_eq!(h.backend.entries_naming(&heap.heap, std::slice::from_ref(&run)), [1]);
            assert_eq!(Rc::strong_count(&run), held, "and the buffer an entry names stays");
        }
        assert!(earlier.is_none_or(|other| other.heap.borrow().is_empty()));
        std::hint::black_box(records);
    }
}

/// A replaced span buffer is let go once the work submitted before it was replaced has finished,
/// however many submissions that takes: a count of submissions let it go (and its alias be
/// unmapped) while command buffers that read it were still queued (docs/hang-notes.md). A backend
/// that cannot tell keeps the count.
#[test]
fn a_replaced_span_waits_for_the_work_submitted_before_it() {
    for tracked in [true, false] {
        let h = NativeHost::new(Recording::default());
        if tracked {
            h.backend.work.set(Some((7, 0)));
        }
        const PAGE: usize = 65536;
        const VA: usize = 0x23_4560_0000;
        let pools: Vec<_> = (0..3).map(|i| PoolInfo {
            id: i + 11, base: 0x1000_4000 + i * 2 * PAGE, len: 2 * PAGE, memory_entry: None,
        }).collect();
        h.memory.mapped(VA, PAGE, &pools[0], PAGE);
        h.memory.mapped(VA + PAGE, PAGE, &pools[1], 0);
        let records = [0u32; 8];
        let start = records.as_ptr() as u64;
        let _heap = h.heap(HeapKind::Resource, start, 1).unwrap();
        let mut resource = [0u32; 14];
        resource[0] = 1;
        let mut view = [0u32; 16];
        let at = (VA + PAGE - 8) as u64;
        (view[1], view[4], view[8], view[10], view[11]) = (1, 64, 1, at as u32, (at >> 32) as u32);
        crate::descriptor::create_placed_uav(std::ptr::null(), &resource, &view, start);
        assert!(h.mirror(start).unwrap());
        let key = (VA, 2 * PAGE);
        let old = Rc::downgrade(&h.spans.borrow()[&key].buf);
        h.memory.mapped(VA + PAGE, PAGE, &pools[2], 0);
        // Many more submissions than the count while the earlier work has not finished.
        for _ in 0..2 * SPAN_GRACE {
            h.execute(&(), &[], &[], &[]).unwrap();
        }
        assert_eq!(old.upgrade().is_some(), tracked, "tracked {tracked}: kept while the earlier work runs");
        if tracked {
            h.backend.work.set(Some((9, 7)));
            h.execute(&(), &[], &[], &[]).unwrap();
            assert!(old.upgrade().is_none(), "let go once the work before it finished");
        }
    }
}

/// A released pool's buffer, and the pool's own mapping (`memory::let_go_of_pool`), are let go
/// once the work submitted before the host heard of the release has finished: a buffer over a
/// pool is reached by heap entries and the residency set, which retain nothing, so queued work
/// could write a pool the title had freed (docs/hang-notes.md). A backend that cannot tell lets go
/// at once, as before.
#[test]
fn a_released_pool_waits_for_the_work_submitted_before_it() {
    for tracked in [true, false] {
        let h = NativeHost::new(Recording::default());
        if tracked {
            h.backend.work.set(Some((7, 0)));
        }
        const VA: usize = 0x23_4570_0000;
        let pool = PoolInfo { id: 31 + tracked as usize, base: 0x1000_4000, len: 1 << 16, memory_entry: None };
        h.memory.pool_created(&pool);
        h.memory.mapped(VA, 1 << 16, &pool, 0);
        let buf = Rc::downgrade(&h.resolve(VA as u64, 64).unwrap().0);
        crate::native::memory::LET_GO.with(|l| l.borrow_mut().clear());
        h.memory.pool_released(&pool);
        for _ in 0..8 {
            h.execute(&(), &[], &[], &[]).unwrap();
        }
        let gone = crate::native::memory::LET_GO.with(|l| l.borrow().clone());
        if tracked {
            assert!(buf.upgrade().is_some(), "the buffer is kept while the earlier work runs");
            assert!(gone.is_empty(), "and the pool's mapping");
            h.backend.work.set(Some((9, 7)));
            h.execute(&(), &[], &[], &[]).unwrap();
        }
        assert!(buf.upgrade().is_none(), "tracked {tracked}: let go once the work before it finished");
        assert_eq!(crate::native::memory::LET_GO.with(|l| l.borrow().clone()), [pool.id]);
    }
}

#[test]
fn a_pool_goes_by_its_mark_or_at_once_without_one() {
    assert!(!pool_may_go(Some(5), |m| m <= 4));
    assert!(pool_may_go(Some(5), |m| m <= 5));
    assert!(pool_may_go(None, |_| unreachable!()));
}

#[test]
fn a_span_goes_by_its_mark_or_without_one_by_the_count() {
    assert!(!span_may_go(0, Some(5), 1000, |m| m <= 4));
    assert!(span_may_go(0, Some(5), 1, |m| m <= 5));
    assert!(!span_may_go(10, None, 10 + SPAN_GRACE - 1, |_| unreachable!()));
    assert!(span_may_go(10, None, 10 + SPAN_GRACE, |_| unreachable!()));
}

/// The cullers' buffer address includes dword 1's low 16 bits. The root SRV must point to
/// this table, and a later mirrored descriptor write must update it in place.
#[test]
fn view_addresses_bind_and_refresh_nonzero_buffer_high_words() {
    let h = NativeHost::new(Recording::default());
    let records = [0u32; 16];
    let start = records.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 2).unwrap();
    let mut texture = [0u32; 14];
    (texture[0], texture[4], texture[6], texture[7], texture[9]) = (3, 64, 32, 1 | 1 << 16, 1);
    let mut image = [0u32; 16];
    (image[0], image[1], image[5]) = (28, 4, 1);
    crate::descriptor::create_placed_srv(std::ptr::null(), &texture, &image, start);
    let mut buffer = [0u32; 14];
    buffer[0] = 1;
    let mut view = [0u32; 16];
    (view[1], view[6], view[8], view[10], view[11]) = (1, 64, 1, 0x3450_0000, 0x12);
    crate::descriptor::create_placed_srv(std::ptr::null(), &buffer, &view, start + 32);
    let mut p = Prep {
        root: RootArgs::default(), ps_root: None, bufs: vec![], vertex: vec![],
        index: None, blit: vec![], indirect: None, count: None, heap: None,
        heap_all_stages: 0, heap_all_writes: false, heap_ranges: (0, 0),
        heap_ranges_complete: true,
    };
    h.view_address_args(Some(&heap), &mut p).unwrap();
    let table = heap.addresses.borrow().as_ref().unwrap().clone();
    assert_eq!(p.root.0, (table.ptr() as u64).to_le_bytes());
    assert!(Rc::ptr_eq(&p.bufs[0], &table.buf), "the submission retains the address table");
    // SAFETY: the table owns two 32-byte entries and no backend work reads or writes it.
    let words = || unsafe { std::slice::from_raw_parts(table.ptr().cast::<u32>(), 16).to_vec() };
    // #545's entries: the texture's address (placed at 0) and texture bit, size and array fields;
    // the buffer's address, stride and record count and dword 3 (`descriptors::buffer_words`).
    assert_eq!(words()[..8], [0, 0xC000_0001, 0x0007_C00F, 0x9000_0FAC, 0, 4 << 20, 0, 0]);
    assert_eq!(words()[8..], [0x3450_0000, 0x12, 256, 0x3101_6FAC, 0, 0, 0, 0]);
    view[11] = 0x23;
    h.memory.mapped(0x23_3450_0000, 65536, &PoolInfo {
        id: 1, base: 0x1000_0000, len: 65536, memory_entry: None,
    }, 0);
    crate::descriptor::create_placed_srv(std::ptr::null(), &buffer, &view, start + 32);
    assert!(h.mirror(start + 32).unwrap());
    assert_eq!(&words()[8..], [0x3450_0000, 0x23, 256, 0x3101_6FAC, 0, 0, 0, 0]);
    crate::descriptor::create_cbv(std::ptr::null(), &[0, 0, 256, 0], start + 32);
    assert!(h.mirror(start + 32).unwrap());
    // A null view reads all 0 (#545).
    assert_eq!(&words()[8..], [0; 8]);
}

/// A ray-tracing structure SRV (dimension 11, null resource) gets its `Location` in the view
/// address table (#54); a null `Location` reads all 0.
#[test]
fn an_acceleration_structure_view_has_its_location_in_the_view_addresses() {
    let h = NativeHost::new(Recording::default());
    let records = [0u32; 8];
    let start = records.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 1).unwrap();
    let mut srv = [0u32; 10];
    (srv[1], srv[4], srv[5]) = (11, 0x8e48_0100, 0x1234_000a);
    crate::descriptor::create_srv(std::ptr::null(), std::ptr::null_mut(), &srv, start);
    let mut p = Prep {
        root: RootArgs::default(), ps_root: None, bufs: vec![], vertex: vec![],
        index: None, blit: vec![], indirect: None, count: None, heap: None,
        heap_all_stages: 0, heap_all_writes: false, heap_ranges: (0, 0),
        heap_ranges_complete: true,
    };
    h.view_address_args(Some(&heap), &mut p).unwrap();
    let table = heap.addresses.borrow().as_ref().unwrap().clone();
    // SAFETY: the table owns one 32-byte entry and no backend work reads or writes it.
    let words = || unsafe { std::slice::from_raw_parts(table.ptr().cast::<u32>(), 8).to_vec() };
    // Dword 1 keeps address bits 32-47: the 0x1234 above bit 48 is dropped.
    assert_eq!(words(), [0x8e48_0100, 0x0000_000a, u32::MAX, 0x3101_6FAC, 0, 0, 0, 0]);
    srv[4] = 0;
    srv[5] = 0;
    crate::descriptor::create_srv(std::ptr::null(), std::ptr::null_mut(), &srv, start);
    assert!(h.mirror(start).unwrap());
    assert_eq!(words(), [0; 8]);
}

/// Native registrations accept opaque keys, including placed hashes, not just Resource objects.
/// Preparing the address table walks even entries outside the dispatch's bound root tables.
#[test]
fn view_addresses_never_dereference_native_resource_keys() {
    use crate::descriptor::View;
    let h = NativeHost::new(Recording::default());
    let records = [0u32; 8];
    let start = records.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 1).unwrap();
    let mut resource = [0u32; 14];
    (resource[0], resource[4], resource[6], resource[7], resource[9]) = (3, 64, 32, 1 | 1 << 16, 1);
    let mut srv = [0u32; 10];
    (srv[0], srv[1], srv[5]) = (28, 4, 1);
    let mut placed = [0u32; 16];
    placed[..10].copy_from_slice(&srv);
    // An image entry (#545): the view's address (placed at 0 here), then its texture bit in
    // dword 1 with the address's high bits, its size and array fields.
    let image = |at: u64, unordered: bool| {
        [at as u32, ((at >> 32) as u32 & 0x7FFF) << 1 | 1 | 3 << 30, 0x0007_C00F, 0x9000_0FAC, 0, u32::from(unordered) | 4 << 20, 0, 0]
    };
    let image_words = image(0, false);
    let pso = Rc::new(ComputePso {
        pso: (), threads: [1; 3],
        binding: Some(Binding { view_addresses: true, ..Binding::default() }),
    });
    let mut list = NativeList::default();
    list.set_heaps(Some(&heap), None);
    list.set_compute_pipeline(&pso);
    list.dispatch(1, 1, 1).unwrap();

    for key in [0x4EA9_0000, super::super::textures::placed_key(0x1234_0000, &resource)] {
        assert!(!crate::resource::is_resource(key as _));
        h.register_texture(key, &Rc::new(11));
        for desc in [Some(srv), None] {
            for view in [View::Shader(key, desc), View::Unordered(key, 0, desc)] {
                // Force the initial heap walk through dispatch preparation, before any mirror.
                *heap.addresses.borrow_mut() = None;
                crate::descriptor::record(start, view.clone());
                let prepared = h.prep(&list.cmds[0], &mut Vec::new(), &mut descriptor_batch::Check::default()).unwrap();
                let table = heap.addresses.borrow().as_ref().unwrap().clone();
                assert_eq!(prepared.root.0, (table.ptr() as u64).to_le_bytes());
                // SAFETY: the CPU backend owns eight initialized dwords; no GPU work is run.
                let words = || unsafe { std::slice::from_raw_parts(table.ptr().cast::<u32>(), 8).to_vec() };
                assert_eq!(words(), [0; 8], "an opaque key has no Resource description");
                crate::descriptor::record(start, View::Placed(false, resource, placed));
                let _ = h.mirror(start); // No native texture registered for this placed record.
                eprintln!("DBG placed w={} -> {:x?}", resource[4], words());
                assert_eq!(words(), image_words, "placed records supply their own description");
                crate::descriptor::record(start, view);
                let _ = h.mirror(start);
                assert_eq!(words(), [0; 8], "mirrored writes use the same guard");
            }
        }
        h.forget_resource(key);
        assert_eq!(h.address_words(Some(&View::Shader(key, None))), [0; 8], "stale record");
        h.register_buffer(key, 0x23_3450_0000, 256);
        for view in [View::Shader(key, None), View::Unordered(key, 0, None)] {
            assert_eq!(h.address_words(Some(&view)), [0x3450_0000, 0x23, 256, 0x3101_6FAC, 0, 0, 0, 0]);
        }
        h.forget_resource(key);
        crate::descriptor::forget(key);
    }
    // Real objects still supply their title size (not the possibly downscaled host texture).
    let pixels = [0u32; 64 * 32];
    let object = crate::resource::test_texture_at(pixels.as_ptr() as u64, (64, 32), 1, 28, 0, 0);
    assert!(crate::resource::is_resource(object));
    let at = pixels.as_ptr() as u64;
    assert_eq!(h.address_words(Some(&View::Shader(object as usize, Some(srv)))), image(at, false));
    assert_eq!(h.address_words(Some(&View::Unordered(object as usize, 0, None))), image(at, true));
    let release: extern "system" fn(crate::object::This) -> u32 = crate::object::slot(object, 0x10);
    assert_eq!(release(object), 0);
}

/// Exercise upstream's covered-placement and byte-budget ownership on the CPU. The heap
/// protects a sampled copy until its entry is replaced; eviction drops the last host Rc.
#[cfg(target_vendor = "apple")]
#[test]
fn covered_and_budget_eviction_drop_unshown_copies() {
    use crate::native::title::Title;
    use baremetal_formats::texture::Swizzle;
    let mut t = Title::new(Recording::default(), Default::default());
    t.covered_clear = false; // Pin upstream's wait; the default clearing path is tested below.
    let memory = vec![0x44u32; 16384];
    let base = memory.as_ptr() as usize;
    let pool = PoolInfo { id: 1, base, len: memory.len() * 4, memory_entry: None };
    t.host.memory.mapped(base, pool.len, &pool, 0);
    let mut placed = |at: usize, size: u32| {
        let address = (base + at) as u64;
        let object = crate::resource::test_texture_at(address, (size.into(), size), 1, 28, Swizzle::LINEAR.0, 0);
        let words = crate::resource::texture_desc(object).unwrap();
        let info = crate::resource::placed_info(address, &words).unwrap();
        let key = super::super::textures::placed_key(address, &words);
        t.texture_placed(address, key, 1, info.size);
        t.texture_created(key, info);
        assert!(t.realize(key));
        key
    };
    let covered = placed(0, 32);
    let idle = placed(0x4000, 16);
    let covered_weak = Rc::downgrade(&t.host.texture_at(covered).unwrap());
    let idle_weak = Rc::downgrade(&t.host.texture_at(idle).unwrap());
    let records = [0u32; 8];
    let start = records.as_ptr() as u64;
    let heap = t.host.heap(HeapKind::Resource, start, 1).unwrap();
    crate::descriptor::create_srv(std::ptr::null(), covered as _, std::ptr::null(), start);
    assert!(t.host.mirror(start).unwrap());
    // A placement at a different start covers the sampled copy.
    t.texture_placed((base + 0x800) as u64, 123, 1, 1024);
    assert!(t.covered.contains_key(&covered));
    assert!(t.unloaded.contains(&covered) && !t.texture_watched(covered));
    t.sync_dirty();
    assert!(!t.unloaded.contains(&covered) && t.texture_watched(covered));
    assert_eq!(t.uploads_of(covered), 1);
    assert!(covered_weak.upgrade().is_some() && heap.shows_texture(covered));
    crate::descriptor::create_srv(std::ptr::null(), idle as _, std::ptr::null(), start);
    assert!(t.host.mirror(start).unwrap());
    t.sync_dirty();
    assert!(covered_weak.upgrade().is_none(), "covered eviction drops the copy");
    assert!(!heap.shows_texture(covered) && t.host.is_evicted(covered));
    assert!(t.pending.contains_key(&covered));
    let bytes = t.budget.live;
    t.set_texture_budget(1);
    t.keep_to_budget();
    assert!(idle_weak.upgrade().is_some(), "a shown copy stays over budget");
    // A null buffer replaces the last texture entry.
    crate::descriptor::record(start, crate::descriptor::View::Constant(0, 0));
    assert!(t.host.mirror(start).unwrap());
    for _ in 0..=super::super::textures::RECHECK { t.keep_to_budget(); }
    assert!(idle_weak.upgrade().is_none(), "budget eviction drops the copy");
    assert!(bytes > 0 && t.budget.live == 0);
    assert!(!heap.shows_texture(idle) && t.host.is_evicted(idle));
    assert_eq!(heap.heap.borrow()[&0].1, 0);
}

/// Synthetic title memory and descriptors; Recording never asks for a Metal device.
pub(in crate::native) struct CoveredCopies {
    pub(in crate::native) title: crate::native::title::Title<Recording>,
    memory: Vec<u32>,
    /// On its own: the host reads it where it is, also after a test's helper gave this back.
    records: Box<[u32; 8]>,
}

impl CoveredCopies {
    pub(in crate::native) fn new() -> Self {
        let mut title = crate::native::title::Title::new(Recording::default(), Default::default());
        // The clearing path under test, whatever the environment says.
        title.covered_clear = true;
        let memory = vec![0x44u32; 16384];
        let base = memory.as_ptr() as usize;
        let pool = PoolInfo { id: 1, base, len: memory.len() * 4, memory_entry: None };
        title.host.memory.mapped(base, pool.len, &pool, 0);
        Self { title, memory, records: Box::new([0; 8]) }
    }

    pub(in crate::native) fn place(&mut self, at: usize, size: u32) -> usize {
        use crate::native::textures::{TextureInfo, placed_key};
        use baremetal_formats::texture::{Desc, Dimension, Layout, Swizzle};
        let address = self.memory.as_ptr() as u64 + at as u64;
        let key = placed_key(address, &[size; 14]);
        let layout = Layout::new(&Desc {
            dimension: Dimension::Tex2d, width: size, height: size, depth: 1,
            mips: 1, element_bytes: 4, block: 1, samples: 1, swizzle: Swizzle::LINEAR,
        }).unwrap();
        let info = TextureInfo {
            dimension: Dimension::Tex2d, format: 28, width: size, height: size,
            depth_or_layers: 1, flags: 0, size: layout.size as usize, layout,
            memory: address as *const u8,
        };
        self.title.placed_view(address, key, 1, info, true);
        assert!(self.title.host.knows(key));
        key
    }

    pub(in crate::native) fn show(&mut self, key: usize) -> Rc<NativeHeap<Recording>> {
        let start = self.records.as_ptr() as u64;
        let there = self.title.host.heap_at(start).map(|(heap, _)| heap);
        let heap = there.unwrap_or_else(|| self.title.host.heap(HeapKind::Resource, start, 1).unwrap());
        let mut srv = [0u32; 10];
        (srv[0], srv[1], srv[5]) = (28, 4, 1);
        crate::descriptor::create_srv(std::ptr::null(), key as _, &srv, start);
        assert!(self.title.host.mirror(start).unwrap());
        heap
    }

    pub(in crate::native) fn list(heap: &Rc<NativeHeap<Recording>>) -> NativeList<Recording> {
        let mut list = NativeList::default();
        let pso = Rc::new(ComputePso { pso: (), threads: [1; 3], binding: None });
        list.set_compute_pipeline(&pso);
        list.set_compute_root_table(0, heap, 0);
        list.dispatch(1, 1, 1).unwrap();
        list
    }
}

impl Drop for CoveredCopies {
    fn drop(&mut self) {
        let keys: Vec<_> = self.title.placed.values().map(|&(k, _)| k).collect();
        for key in keys {
            self.title.host.release_resource(key);
            self.title.texture_released(key);
            crate::descriptor::forget(key);
        }
    }
}

#[test]
fn covered_clear_keeps_stale_records_null_until_a_title_placement() {
    let mut f = CoveredCopies::new();
    let old = f.place(0, 32);
    let heap = f.show(old);
    let weak = Rc::downgrade(&f.title.host.texture_at(old).unwrap());
    let record = *f.records;
    let new = f.place(0x800, 16);
    // Both retry caches must be discarded, including a pending attempt on a shown entry.
    heap.pending_mirror.borrow_mut().insert(0, ([7; 12], 0, 0));
    heap.typed_pending.borrow_mut().set(0, true, true);
    f.title.sync_dirty();
    assert!(weak.upgrade().is_none());
    assert_eq!(heap.heap.borrow()[&0], (0, 0));
    assert!(!heap.shows_texture(old));
    assert!(heap.mirrored.borrow().is_empty() && heap.pending_mirror.borrow().is_empty());
    assert!(!heap.typed_pending.borrow().has_explicit());
    assert!(f.title.host.is_covered(old) && !f.title.host.is_evicted(old));
    assert!(f.title.pending.contains_key(&old));
    let bytes = f.title.budget.live;
    // Rebinding and internal realization are not the title's doing: nothing comes back.
    let roots = [Some(Root::Table(heap.clone(), 0))];
    let list = CoveredCopies::list(&heap);
    for _ in 0..3 {
        f.title.host.remirror_tables(&roots, None);
        assert!(f.title.host.take_wanted().is_empty());
        assert!(!f.title.realize(old));
        let named = f.title.keep_named(std::iter::once(&list));
        f.title.sync_dirty();
        f.title.let_named_go(named);
        assert_eq!(heap.heap.borrow()[&0], (0, 0));
        assert!(!heap.shows_texture(old) && f.title.host.knows(new));
        assert_eq!(f.title.budget.live, bytes);
        assert_eq!(f.title.covered_history.ping_pong, 0);
    }
    // Even a fresh slot holding the same stale record mirrors as null without a request.
    let copied = record;
    let copy_at = copied.as_ptr() as u64;
    let copy_heap = f.title.host.heap(HeapKind::Resource, copy_at, 1).unwrap();
    copy_heap.typed_pending.borrow_mut().set(0, true, true);
    copy_heap.pending_mirror.borrow_mut().insert(0, ([7; 12], 0, 0));
    assert!(f.title.host.mirror(copy_at).unwrap());
    assert_eq!(copy_heap.heap.borrow()[&0], (0, 0));
    assert!(!copy_heap.typed_pending.borrow().has_explicit());
    assert!(copy_heap.pending_mirror.borrow().is_empty());
    assert!(f.title.host.take_wanted().is_empty());
    assert_eq!(f.place(0, 32), old); // An explicit title placement can revive it.
    f.title.host.remirror_tables(&roots, None);
    f.title.sync_dirty();
    assert!(heap.shows_texture(old));
    assert_eq!(heap.heap.borrow()[&0].1, u32::MAX);
    assert_eq!(f.title.uploads_of(old), 1);
    assert_eq!(*f.records, record, "the title never rewrote its record");
    assert_eq!(f.title.covered_history.ping_pong, 1);
}

/// The title copies the record of a view whose copy was given up as covered (`CopyDescriptors`
/// into the heap its shaders index): the view is in use, so its copy is made again, its entries
/// show it again, and the placement that covered it never clears it again. (Left null, every
/// material that samples such a view drew black: the walls' and the clothes' colour.)
#[cfg(target_vendor = "apple")]
#[test]
fn covered_clear_makes_a_copy_again_when_the_title_copies_its_record() {
    let mut f = CoveredCopies::new();
    let old = f.place(0, 32);
    let heap = f.show(old);
    let new = f.place(0x800, 16);
    f.title.sync_dirty();
    assert!(f.title.host.is_covered(old) && !heap.shows_texture(old));
    let info = f.title.pending[&old].clone();
    f.title.placed_view(info.memory as u64, old, 1, info, false);
    assert!(f.title.host.knows(old) && !f.title.host.is_covered(old), "made again");
    assert!(f.title.host.knows(new), "beside the placement that covered it");
    f.title.host.remirror_tables(&[Some(Root::Table(heap.clone(), 0))], None);
    f.title.sync_dirty();
    assert!(heap.shows_texture(old), "its entry shows it again");
    assert_eq!(f.title.uploads_of(old), 1, "filled from title memory again");
    assert_eq!((f.title.covered_history.copied, f.title.covered_history.ping_pong), (1, 0));
    // The same placement over it again does not cover it: the pair is exempt.
    for _ in 0..3 {
        assert_eq!(f.place(0x800, 16), new);
        f.title.sync_dirty();
        assert!(f.title.covered.is_empty() && f.title.host.knows(old) && heap.shows_texture(old));
    }
    assert_eq!(f.title.covered_history.copied, 1);
}

/// A copy of the record seen while the covered copy is still resident (named by work in flight)
/// keeps it: it is never given up, and no entry is cleared.
#[test]
fn covered_clear_keeps_a_copy_whose_record_the_title_copies_first() {
    let mut f = CoveredCopies::new();
    let old = f.place(0, 32);
    let heap = f.show(old);
    f.place(0x800, 16);
    assert!(f.title.covered.contains_key(&old));
    assert!(f.title.copied_while_covered(old));
    assert!(!f.title.copied_while_covered(old), "once");
    f.title.sync_dirty();
    assert!(f.title.host.knows(old) && heap.shows_texture(old));
    assert_eq!(f.title.covered_history.copied, 1);
    // With the switch off the copy waits for its entries as before; a copy of the record is no news.
    let mut f = CoveredCopies::new();
    f.title.covered_clear = false;
    let old = f.place(0, 32);
    f.place(0x800, 16);
    assert!(!f.title.copied_while_covered(old) && f.title.covered.contains_key(&old));
}

/// The title places a covered view again before its copy is given up (both views are placed
/// every frame): neither is ever cleared, and neither covers the other from then on.
#[test]
fn covered_clear_exempts_views_the_title_keeps_placing_before_either_is_cleared() {
    let mut f = CoveredCopies::new();
    let old = f.place(0, 32);
    let heap = f.show(old);
    let new = f.place(0x800, 16);
    assert!(f.title.covered.contains_key(&old));
    assert_eq!(f.place(0, 32), old);
    assert!(f.title.covered.is_empty(), "the pair is exempt: the newer view is not covered in turn");
    for _ in 0..3 {
        f.title.sync_dirty();
        assert!(f.title.host.knows(old) && f.title.host.knows(new) && heap.shows_texture(old));
        f.place(0x800, 16);
        f.place(0, 32);
        assert!(f.title.covered.is_empty());
    }
    assert_eq!((f.title.covered_history.copied, f.title.covered_history.ping_pong), (1, 0));
}

#[test]
fn covered_clear_keeps_copies_named_by_submissions_in_flight() {
    let mut f = CoveredCopies::new();
    let old = f.place(0, 32);
    let heap = f.show(old);
    f.place(0x800, 16);
    assert!(f.title.names_wanted(), "covered copies require names even with the budget off");
    let list = CoveredCopies::list(&heap);
    let first = f.title.keep_named(std::iter::once(&list));
    let second = f.title.keep_named(std::iter::once(&list));
    assert!(first.contains(&old) && second.contains(&old));
    f.title.sync_dirty();
    assert!(heap.shows_texture(old) && f.title.host.knows(old));
    f.title.let_named_go(first);
    f.title.sync_dirty();
    assert!(heap.shows_texture(old) && f.title.host.knows(old));
    f.title.let_named_go(second);
    f.title.sync_dirty();
    assert!(!f.title.host.knows(old));
    assert_eq!(heap.heap.borrow()[&0], (0, 0));
}

#[test]
fn frame_names_reuse_keeps_the_first_scan_pinned_until_handoff() {
    use super::super::textures::bake::{FastMode, SCAN_FAST_HERE};
    use super::super::textures::names::Mode;

    // `BAREMETAL_BAKE_SCAN_FAST=1` hands no names out again: they are all protected instead.
    SCAN_FAST_HERE.set(Some(FastMode::Off));
    let mut f = CoveredCopies::new();
    let old = f.place(0, 32);
    let heap = f.show(old);
    let list = CoveredCopies::list(&heap);
    let t = &mut f.title;
    let first = t.names_for_frame(1, Mode::On, |t| t.host.resources_named(std::iter::once(&list)));
    assert!(first.contains(&old));
    t.finish_submission_names(first);

    t.budget.serial += 1;
    let second = t.names_for_frame(1, Mode::On, |_| panic!("same frame rescanned"));
    assert!(second.contains(&old));
    assert_eq!(t.name_pins(old), 1);
    assert_eq!(t.textures[&old].used, t.budget.serial);
    t.finish_submission_names(second);
    assert_eq!(t.name_pins(old), 0);
    let next = t.names_for_frame(2, Mode::On, |_| Default::default());
    assert!(next.is_empty(), "new frame replaced the cached set");
    t.finish_submission_names(next);
    SCAN_FAST_HERE.set(None);
}

#[test]
fn frame_names_rescan_after_a_give_up_even_if_the_texture_is_back() {
    use super::super::textures::names::Mode;

    let mut f = CoveredCopies::new();
    let key = f.place(0, 32);
    let t = &mut f.title;
    let first = t.names_for_frame(1, Mode::On, |_| Default::default());
    t.finish_submission_names(first);
    t.set_texture_budget(1);
    t.keep_to_budget();
    assert!(t.host.is_evicted(key));
    assert!(t.realize(key));
    assert!(!t.host.any_evicted());
    let second = t.names_for_frame(1, Mode::On, |_| [key].into_iter().collect());
    assert_eq!(second, [key].into_iter().collect());
    t.finish_submission_names(second);
}

#[test]
fn cached_frame_names_defer_reclamation_of_newly_named_textures() {
    use super::super::textures::names::Mode;

    let mut f = CoveredCopies::new();
    let old = f.place(0, 32);
    let heap = f.show(old);
    let idle = f.place(0x4000, 16);
    f.place(0x800, 16);
    let list = CoveredCopies::list(&heap);
    let t = &mut f.title;
    let first = t.names_for_frame(1, Mode::On, |_| Default::default());
    t.finish_submission_names(first);
    let second = t.names_for_frame(1, Mode::Verify, |t| {
        let full = t.host.resources_named(std::iter::once(&list));
        assert!(full.contains(&old));
        full
    });
    assert!(second.is_empty(), "verify still uses the cached names");
    t.set_texture_budget(1);
    t.keep_to_budget();
    t.give_up_covered();
    assert!(t.host.knows(idle) && heap.shows_texture(old));
    t.finish_submission_names(second);

    // The deferred budget check forces a full scan in the same frame.
    let third = t.names_for_frame(1, Mode::On, |t| t.host.resources_named(std::iter::once(&list)));
    assert!(third.contains(&old));
    t.keep_to_budget();
    t.give_up_covered();
    assert!(!t.host.knows(idle) && heap.shows_texture(old));
    t.finish_submission_names(third);
    t.give_up_covered();
    assert!(!f.title.host.knows(old));
}

#[test]
fn covered_clear_keeps_a_copy_held_by_a_recorded_list() {
    let mut f = CoveredCopies::new();
    let old = f.place(0, 32);
    let heap = f.show(old);
    let new = f.place(0x800, 16);
    let mut list = NativeList::<Recording>::default();
    list.copy_texture_region(
        &f.title.host.texture_at(old).unwrap(), 0, 0, [0; 3], [1; 3],
        &f.title.host.texture_at(new).unwrap(), 0, 0, [0; 3],
    );
    f.title.sync_dirty();
    assert!(f.title.host.knows(old) && heap.shows_texture(old));
    drop(list);
    f.title.sync_dirty();
    assert!(!f.title.host.knows(old));
    assert_eq!(heap.heap.borrow()[&0], (0, 0));
}

#[test]
fn covered_clear_reverse_displacement_keeps_both_copies() {
    let mut f = CoveredCopies::new();
    let old = f.place(0, 32);
    let heap = f.show(old);
    let new = f.place(0x800, 16);
    f.title.sync_dirty();
    assert!(f.title.host.is_covered(old));
    assert!(!f.title.realize(old));
    assert_eq!(f.title.covered_history.ping_pong, 0);
    assert_eq!(f.place(0, 32), old);
    assert_eq!(f.title.covered_history.ping_pong, 1);
    // Explicit placements in both directions must preserve the exemption as well.
    for _ in 0..3 {
        f.place(0x800, 16);
        f.place(0, 32);
        f.title.sync_dirty();
        assert!(f.title.host.knows(old) && f.title.host.knows(new));
        assert!(f.title.covered.is_empty());
    }
    f.title.host.remirror_tables(&[Some(Root::Table(heap.clone(), 0))], None);
    assert!(heap.shows_texture(old));
    assert_eq!(f.title.covered_history.ping_pong, 1);
}

#[test]
fn covered_clear_switch_off_preserves_the_shown_copy() {
    let mut f = CoveredCopies::new();
    f.title.covered_clear = false;
    let old = f.place(0, 32);
    let heap = f.show(old);
    f.place(0x800, 16);
    f.title.sync_dirty();
    assert!(f.title.host.knows(old) && heap.shows_texture(old));
    assert_eq!(f.title.host.cleared(), 0);
    assert!(heap.mirrored.borrow().contains_key(&0));
    crate::descriptor::record(f.records.as_ptr() as u64, crate::descriptor::View::Constant(0, 0));
    assert!(f.title.host.mirror(f.records.as_ptr() as u64).unwrap());
    f.title.sync_dirty();
    assert!(f.title.host.is_evicted(old));
}

#[test]
fn covered_clear_keeps_gpu_written_and_unordered_copies() {
    for unordered in [false, true] {
        let mut f = CoveredCopies::new();
        let old = f.place(0, 32);
        let heap = f.show(old);
        f.place(0x800, 16);
        assert!(f.title.covered.contains_key(&old));
        if unordered {
            let mut uav = [0u32; 10];
            (uav[0], uav[1]) = (28, 4);
            crate::descriptor::record(f.records.as_ptr() as u64, crate::descriptor::View::Unordered(old, 0, Some(uav)));
            assert!(f.title.host.mirror(f.records.as_ptr() as u64).unwrap());
        } else {
            f.title.gpu_written(old);
        }
        f.title.sync_dirty();
        assert!(f.title.host.knows(old) && heap.shows_texture(old));
        assert_eq!(f.title.host.cleared(), 0);
    }
}

#[test]
fn covered_clear_reads_the_environment_switch() {
    let title = crate::native::title::Title::new(Recording::default(), Default::default());
    assert_eq!(title.covered_clear, std::env::var("BAREMETAL_COVERED_CLEAR").as_deref() != Ok("0"), "on unless turned off");
}

#[cfg(target_vendor = "apple")]
fn guest_test_heap(records: &mut [[u32; 8]]) -> (NativeHost<Recording>, Rc<NativeHeap<Recording>>) {
    let mut host = NativeHost::new(Recording::default());
    host.guest_mode = PrepMode::On;
    host.memory.mapped(0x7000_0000, 65536, &PoolInfo {
        id: 1, base: 0x3000_0000, len: 65536, memory_entry: None,
    }, 0);
    host.backend.accept_guest.set(true);
    let heap = host.heap(HeapKind::Resource, records.as_mut_ptr() as u64, records.len()).unwrap();
    (host, heap)
}

#[cfg(target_vendor = "apple")]
fn guest_test_view(addr: u64) -> crate::descriptor::View {
    let mut res = [0; 14];
    res[0] = 1;
    let mut desc = [0; 16];
    (desc[0], desc[1], desc[6], desc[8]) = (39, 1, 16, 1);
    (desc[10], desc[11]) = (addr as u32, (addr >> 32) as u32);
    crate::descriptor::View::Placed(false, res, desc)
}

#[cfg(target_vendor = "apple")]
#[test]
fn guest_buffer_slot_is_not_mirrored() {
    use crate::descriptor::record_with_guest;
    let mut records = [[0; 8]; 4];
    let (mut host, heap) = guest_test_heap(&mut records);
    let roots = [Some(Root::Table(heap.clone(), 0))];
    let view = guest_test_view(0x7000_0100);
    host.guest_mode = PrepMode::Off;
    record_with_guest(heap.start, view.clone(), false);
    host.remirror_tables(&roots, None);
    assert!(heap.mirrored.borrow().contains_key(&0));
    assert!(heap.title_views.borrow().contains_key(&0));

    host.guest_mode = PrepMode::On;
    record_with_guest(heap.start, view.clone(), true);
    let before = host.backend.writes.get();
    host.remirror_tables(&roots, None);
    assert_eq!(host.backend.writes.get(), before + 1, "only the old CPU entry is cleared");
    host.remirror_tables(&roots, None);
    assert_eq!(host.backend.writes.get(), before + 1);
    assert!(!heap.mirrored.borrow().contains_key(&0));
    assert!(!heap.title_views.borrow().contains_key(&0));

    host.translate_guests();
    assert_eq!(guest_indices(&host), [(vec![0], 4, false)]);
    assert_eq!(heap.pairs.get().1, 2);
    assert!(!heap.mirrored.borrow().contains_key(&0));

    // Rejected work returns next submission. It is mirrored once, and an identical rewrite
    // stays a CPU fallback. Changing the bytes makes the GPU eligible again.
    let slot = host.guest_slot(&heap, 0, true).unwrap();
    *host.backend.guest_feedback.borrow_mut() = Some(vec![(0, slot)]);
    host.remirror_tables(&roots, None);
    host.translate_guests();
    assert!(heap.mirrored.borrow().contains_key(&0));
    record_with_guest(heap.start, view, true);
    assert!(host.mirror(heap.start).unwrap());
    assert!(heap.mirrored.borrow().contains_key(&0));
    record_with_guest(heap.start, guest_test_view(0x7000_0200), true);
    assert!(host.mirror(heap.start).unwrap());
    assert!(!heap.mirrored.borrow().contains_key(&0));

    // A duplicate completion for the old slot can arrive while the new view is in flight.
    *host.backend.guest_feedback.borrow_mut() = Some(vec![(0, slot)]);
    host.translate_guests();
    assert!(!heap.mirrored.borrow().contains_key(&0));

    host.backend.accept_guest.set(false);
    record_with_guest(heap.start, guest_test_view(0x7000_0300), true);
    assert!(host.mirror(heap.start).unwrap());
    host.translate_guests();
    assert_eq!(heap.heap.borrow()[&0], (0x3000_0300, 64));
    assert!(heap.mirrored.borrow().contains_key(&0));
}

#[cfg(target_vendor = "apple")]
#[test]
fn half_copied_slot_falls_back_to_mirror() {
    use crate::descriptor::record_with_guest;
    for quick in [false, true] {
        let mut records = [[0; 8]; 2];
        let (mut host, heap) = guest_test_heap(&mut records);
        host.fast_buffers = quick;
        record_with_guest(heap.start, guest_test_view(0x7000_0100), true);
        record_with_guest(heap.start + 32, guest_test_view(0x7000_0200), true);
        assert!(host.mirror(heap.start + 32).unwrap());
        assert!(!heap.mirrored.borrow().contains_key(&1));
        let prefix = <[u32; 4]>::try_from(&records[0][..4]).unwrap();
        records[1][..4].copy_from_slice(&prefix);
        assert_ne!(records[0][4..], records[1][4..]);

        host.remirror_tables(&[Some(Root::Table(heap.clone(), 1))], None);
        assert_eq!(heap.heap.borrow()[&1], (0x3000_0100, 64));
        assert!(heap.mirrored.borrow().contains_key(&1));
        assert_eq!(heap.mirrored.borrow().get(&1).unwrap().record, record_at(heap.start));
    }
}

#[cfg(target_vendor = "apple")]
#[test]
fn image_over_guest_slot_drops_old_stamp() {
    use crate::descriptor::{View, record_with_guest};
    let mut records = [[0; 8]; 2];
    let (host, heap) = guest_test_heap(&mut records);
    let roots = [Some(Root::Table(heap.clone(), 0))];
    let key = 0x501;
    host.register_texture(key, &Rc::new(3));
    record_with_guest(heap.start, View::Shader(key, None), true);
    host.remirror_tables(&roots, None);
    assert!(heap.mirrored.borrow().contains_key(&0));
    assert!(heap.shows_texture(key));

    record_with_guest(heap.start, guest_test_view(0x7000_0100), true);
    host.remirror_tables(&roots, None);
    assert!(!heap.mirrored.borrow().contains_key(&0));
    assert!(!heap.shows_texture(key));

    // Reusing the old image record must restore the image, even though its old stamp was current.
    record_with_guest(heap.start, View::Shader(key, None), true);
    host.remirror_tables(&roots, None);
    assert!(heap.shows_texture(key));
    assert_eq!(heap.mirrored.borrow().get(&0).unwrap().record, record_at(heap.start));
    assert_eq!(&records[0][3..], &[0; 5]);
}

#[cfg(target_vendor = "apple")]
#[test]
fn guest_to_cpu_view_skips_redundant_clear_while_zero_clears() {
    use crate::descriptor::{View, record_with_guest};
    let mut records = [[0; 8]; 2];
    let (host, heap) = guest_test_heap(&mut records);
    host.backend.capture_details.set(true);
    let roots = [Some(Root::Table(heap.clone(), 0))];
    let key = 0x502;
    host.register_texture(key, &Rc::new(3));

    // Populate slot 0 and slot 1 as active guest slots.
    record_with_guest(heap.start, guest_test_view(0x7000_0100), true);
    record_with_guest(heap.start + 32, guest_test_view(0x7000_0200), true);
    host.remirror_tables(&roots, None);
    host.translate_guests();

    // Overwrite slot 0 with a texture view: no redundant Clear before writing the texture entry.
    let before = host.backend.writes.get();
    record_with_guest(heap.start, View::Shader(key, None), true);
    host.remirror_tables(&roots, None);
    assert_eq!(host.backend.writes.get(), before + 1);
    assert!(heap.shows_texture(key));

    // Overwrite slot 1 with zeros: must issue Clear to drop the stale GPU entry.
    // SAFETY: `heap.start + 32` is slot 1 inside `records`.
    unsafe { ((heap.start + 32) as *mut [u32; 8]).write_volatile([0; 8]) };
    host.remirror_tables(&roots, None);
    assert_eq!(
        host.backend.details.borrow()[&(std::ptr::from_ref(&heap.heap) as usize, 1)],
        EntryDetail::Clear
    );
    drop(records);
}

#[cfg(target_vendor = "apple")]
#[test]
fn guest_verification_keeps_cpu_entries_and_tracks_pool_changes() {
    use crate::descriptor::record_with_guest;
    let mut records = [[0; 8]; 4];
    let (mut host, heap) = guest_test_heap(&mut records);
    host.guest_mode = PrepMode::Verify;
    // This dirty descriptor was written outside the bound table.
    record_with_guest(heap.start + 3 * 32, guest_test_view(0x7000_0100), true);
    assert!(host.mirror(heap.start + 3 * 32).unwrap());
    host.translate_guests();
    assert_eq!(heap.heap.borrow()[&3], (0x3000_0100, 64));
    assert!(heap.mirrored.borrow().contains_key(&3));

    let roots = [Some(Root::Table(heap.clone(), 3))];
    let _scope = host.clean_tables.begin(true);
    host.remirror_tables(&roots, None);
    host.translate_guests();
    host.remirror_tables(&roots, None); // The bound table is already clean.
    host.translate_guests();

    host.memory.mapped(0x7000_0000, 65536, &PoolInfo {
        id: 2, base: 0x4000_0000, len: 65536, memory_entry: None,
    }, 0);
    host.translate_guests();
    assert_eq!(guest_indices(&host), [
        (vec![3], 4, true),
        (vec![], 4, true),
        (vec![], 4, true),
        (vec![3], 4, true),
    ]);
}

#[cfg(target_vendor = "apple")]
#[test]
fn guest_feedback_reaches_a_heap_used_without_root_tables() {
    use crate::descriptor::record_with_guest;
    let mut records = [[0; 8]; 4];
    let (host, heap) = guest_test_heap(&mut records);
    let handle = heap.start + 2 * 32;
    record_with_guest(handle, guest_test_view(0x7000_0100), true);
    assert!(host.mirror(handle).unwrap());

    let mut list = NativeList::default();
    list.set_compute_pipeline(&Rc::new(ComputePso { pso: (), threads: [1; 3], binding: None }));
    list.set_heaps(Some(&heap), None);
    list.dispatch(1, 1, 1).unwrap();

    host.execute(&(), &[&list], &[], &[]).unwrap();
    assert!(!heap.mirrored.borrow().contains_key(&2));

    let slot = host.guest_slot(&heap, 2, true).unwrap();
    *host.backend.guest_feedback.borrow_mut() = Some(vec![(2, slot)]);
    host.execute(&(), &[&list], &[], &[]).unwrap();
    assert_eq!(heap.heap.borrow()[&2], (0x3000_0100, 64));
    assert_eq!(guest_indices(&host), [(vec![2], 4, false), (vec![], 4, false)]);
}

#[cfg(target_vendor = "apple")]
fn guest_indices(host: &NativeHost<Recording>) -> Vec<(Vec<u32>, u32, bool)> {
    host.backend.guest_calls.borrow().iter().map(|(entries, first, verify)| {
        (entries.iter().map(|e| e.index).collect(), *first, *verify)
    }).collect()
}

#[cfg(target_vendor = "apple")]
#[test]
fn unchanged_bound_table_sends_empty_guest_job() {
    let mut records = [[0; 8]; 16];
    let (host, heap) = guest_test_heap(&mut records);
    crate::descriptor::record_with_guest(heap.start + 32, guest_test_view(0x7000_0100), true);
    let roots = [Some(Root::Table(heap.clone(), 0))];
    host.remirror_tables(&roots, None);
    host.translate_guests();
    host.remirror_tables(&roots, None);
    host.translate_guests();
    assert_eq!(guest_indices(&host), [(vec![1], 16, false), (vec![], 16, false)]);
}

#[cfg(target_vendor = "apple")]
#[test]
fn heap_indexed_draw_does_not_translate_whole_heap() {
    let mut records = [[0; 8]; 1024];
    let (host, heap) = guest_test_heap(&mut records);
    let handle = heap.start + 1023 * 32;
    crate::descriptor::record_with_guest(handle, guest_test_view(0x7000_0100), true);
    assert!(host.mirror(handle).unwrap());
    let mut list = NativeList::default();
    list.set_graphics_pipeline(&Rc::new(()), Topology::Triangles);
    list.set_heaps(Some(&heap), None);
    list.draw_instanced(3, 1, 0, 0).unwrap();
    host.execute(&(), &[&list], &[], &[]).unwrap();
    host.execute(&(), &[&list], &[], &[]).unwrap();
    assert_eq!(guest_indices(&host), [(vec![1023], 1024, false), (vec![], 1024, false)]);
}

#[cfg(target_vendor = "apple")]
#[test]
fn mapping_change_retranslates_only_overlapping_slots() {
    let mut records = [[0; 8]; 16];
    let (host, heap) = guest_test_heap(&mut records);
    let map = |at, id| host.memory.mapped(at, 65536, &PoolInfo {
        id, base: 0x4000_0000 + id as usize * 65536, len: 65536, memory_entry: None,
    }, 0);
    map(0x7001_0000, 2);
    for (i, addr) in [0x7000_0100, 0x7000_ffc0, 0x7000_ffe0, 0x7001_0100].into_iter().enumerate() {
        let handle = heap.start + i as u64 * 32;
        crate::descriptor::record_with_guest(handle, guest_test_view(addr), true);
        assert!(host.mirror(handle).unwrap());
    }
    host.translate_guests();
    map(0x7001_0000, 3);
    host.translate_guests();
    assert_eq!(guest_indices(&host), [(vec![0, 1, 2, 3], 16, false), (vec![2, 3], 16, false)]);
}

#[cfg(target_vendor = "apple")]
#[test]
fn guest_job_bytes_scale_with_dirty_slots() {
    let mut records = vec![[0; 8]; 16_384];
    let (host, heap) = guest_test_heap(&mut records);
    for i in [7, 16_383] {
        let handle = heap.start + i * 32;
        crate::descriptor::record_with_guest(handle, guest_test_view(0x7000_0100), true);
        assert!(host.mirror(handle).unwrap());
    }
    host.translate_guests();
    let calls = host.backend.guest_calls.borrow();
    let entries = calls[0].0.as_slice();
    assert_eq!(std::mem::size_of_val(entries), 2 * 36);
    assert_eq!(entries[1].slot, host.guest_slot(&heap, 16_383, true).unwrap());
}

#[cfg(target_vendor = "apple")]
#[test]
fn verify_counts_guest_slots() {
    use super::guest_descriptors::take_guest_slots;
    let mut records = [[0; 8]; 16];
    let (mut host, heap) = guest_test_heap(&mut records);
    host.guest_mode = PrepMode::Verify;
    let handle = heap.start + 15 * 32;
    crate::descriptor::record_with_guest(handle, guest_test_view(0x7000_0100), true);
    assert!(host.mirror(handle).unwrap());
    take_guest_slots();
    host.translate_guests();
    assert_eq!(take_guest_slots(), 1);
    host.translate_guests();
    assert_eq!(take_guest_slots(), 0);
    assert_eq!(guest_indices(&host), [(vec![15], 16, true), (vec![], 16, true)]);
}

/// Compare raw and lazily promoted entries, auxiliary tables and host tracking after a miss
/// and a hit, against decoding the identical record with the cache disabled.
fn compare_replayed_view(h: &mut NativeHost<Recording>, kind: HeapKind, view: crate::descriptor::View) {
    h.backend.capture_details.set(true);
    let records = [0u32; 24];
    let start = records.as_ptr() as u64;
    let heap = h.heap(kind, start, 3).unwrap();
    if kind == HeapKind::Resource {
        // As `view_strides` makes it: a stride, then a minimum LOD clamp, for `HEAP_VIEWS` entries.
        *heap.strides.borrow_mut() = Some(Rc::new(Pages::new(&h.backend, baremetal_shader::emit::HEAP_VIEWS as usize * 8).unwrap()));
        *heap.addresses.borrow_mut() = Some(Rc::new(Pages::new(&h.backend, 48).unwrap()));
    }
    let mut expected = None;
    let before = h.backend.replays.get();
    for index in 0..3 {
        h.cache_mirrors = index != 0;
        crate::descriptor::record(start + index as u64 * NativeHost::<Recording>::step(kind), view.clone());
        assert!(h.mirror(start + index as u64 * NativeHost::<Recording>::step(kind)).unwrap(), "index={index} view={view:?}");
        let raw = h.backend.capture_descriptor(&heap.heap, index);
        let tracking = (
            heap.spanned.borrow().get(&index).copied(), heap.title_views.borrow().get(&index).copied(),
            heap.shown(index), heap.twin_uavs.borrow().get(&index).copied(),
            heap.twin_srvs.borrow().get(&index).copied(), heap.depth_srvs.borrow().get(&index).copied(),
            heap.typed_pending.borrow().contains(index), heap.typed_pending.borrow().is_explicit(index),
        );
        let mut tables = [0u32; 6];
        if let Some(strides) = &*heap.strides.borrow() {
            // SAFETY: this host-owned table has `2 * HEAP_VIEWS` dwords; no GPU is using it.
            tables[0] = unsafe { strides.ptr().cast::<u32>().add(index).read() };
            // SAFETY: as above; the entry's minimum LOD clamp.
            tables[5] = unsafe { strides.ptr().cast::<u32>().add(baremetal_shader::emit::HEAP_VIEWS as usize + index).read() };
            if kind == HeapKind::Resource {
                assert_eq!(tables[5], h.image_word(&view), "index={index} {view:?}");
            }
        }
        if let Some(addresses) = &*heap.addresses.borrow() {
            // SAFETY: same live table, eight words per entry.
            tables[1..5].copy_from_slice(unsafe { std::slice::from_raw_parts(addresses.ptr().cast::<u32>().add(index * 8), 4) });
        }
        h.materialize_typed_buffers(&[Some(Root::Table(heap.clone(), index))], None, Some(&heap));
        let result = (raw, h.backend.capture_descriptor(&heap.heap, index), tracking, tables);
        if let Some(expected) = &expected { assert_eq!(&result, expected, "{view:?}"); }
        else { expected = Some(result); }
    }
    let raw_buffer = matches!(decode(&view, &h.resources.borrow()), Some(Decoded::Buffer { addr, .. }) if addr != 0)
        // `entry,quick` writes a structured view that may be opened as typed like a raw one.
        && typed_buffer(&view, &h.resources.borrow()).is_none_or(|(_, _, explicit)| h.typed_rule.quick && !explicit);
    assert!(h.backend.replays.get() > before || (h.fast_buffers && raw_buffer), "third copy must replay: {view:?}");
    h.drop_heap(start);
}

#[test]
fn cached_views_match_uncached_buffers_images_samplers_depth_and_spans() {
    use crate::descriptor::View;
    let mut h = NativeHost::new(Recording::default());
    let keys = [Box::new(1u8), Box::new(2), Box::new(3)];
    let keys = keys.each_ref().map(|b| &**b as *const u8 as usize);
    let pool = PoolInfo { id: 1, base: 0x3000_0000, len: 65536, memory_entry: None };
    h.memory.mapped(0x7000_0000, pool.len, &pool, 0);
    h.register_buffer(keys[0], 0x7000_0000, 65536);
    h.register_texture(keys[1], &Rc::new(50));
    let depth = h.texture(&TextureDesc::d2(Format::D32FloatS8, 8, 8)).unwrap();
    h.register_texture(keys[2], &depth);
    h.register_depth(keys[2], &depth, &TextureDesc::d2(Format::D32FloatS8, 8, 8));
    for view in [
        View::Constant(0x7000_0010, 256), View::Constant(0, 512),
        View::Shader(keys[0], None),
        View::Shader(keys[0], Some([41, 1, 0, 0, 4, 0, 16, 0, 0, 0])),
        View::Shader(keys[0], Some([0, 1, 0, 0, 4, 0, 16, 4, 0, 0])),
        View::Shader(keys[0], Some([0, 1, 0, 0, 4, 0, 16, 8, 0, 0])),
        View::Unordered(keys[0], 0, Some([0, 1, 4, 0, 16, 16, 0, 0, 0, 0])),
        View::Unordered(keys[0], 0, Some([42, 1, 4, 0, 16, 0, 0, 0, 0, 0])),
        View::Shader(keys[1], None),
        View::Shader(keys[1], Some([29, 5, 0, 0, 2, 3, 1, 2, 0, 0])),
        // A 2D view of every mip with a minimum LOD clamp of 1.5: the clamp's table word too.
        View::Shader(keys[1], Some([28, 4, 0, 0, 0, u32::MAX, 0, 1.5f32.to_bits(), 0, 0])),
        View::Unordered(keys[1], 0, Some([28, 4, 1, 0, 0, 0, 0, 0, 0, 0])),
        View::Unordered(keys[2], 0, Some([41, 4, 0, 0, 0, 0, 0, 0, 0, 0])),
        View::Shader(keys[2], Some([41, 4, 0, 0, 0, 1, 0, 0, 0, 0])),
        View::Shader(keys[2], Some([40, 4, 0, 0, 0, 1, 0, 0, 0, 0])),
    ] {
        for rule in [None, Some("entry,quick")] {
            h.typed_rule = crate::native::typed_entries::Rule::of(rule);
            compare_replayed_view(&mut h, HeapKind::Resource, view.clone());
        }
    }
    let mut sampler = [0u32; 27];
    sampler[1..4].fill(3); // clamp
    sampler[4] = 1.25f32.to_bits();
    sampler[5] = 1;
    compare_replayed_view(&mut h, HeapKind::Sampler, View::ConsoleSampler(sampler));
    let mut resource = [0u32; 14]; resource[0] = 1;
    let mut view = [0u32; 16];
    (view[0], view[1], view[6], view[10]) = (41, 1, 8, 0x7000_0040);
    compare_replayed_view(&mut h, HeapKind::Resource, View::Placed(false, resource, view));
    h.memory.mapped(0x7001_0000, 65536, &PoolInfo { id: 2, base: 0x4000_0000, ..pool }, 0);
    compare_replayed_view(&mut h, HeapKind::Resource, View::Constant(0x7000_fff0, 64));
    for key in keys { crate::descriptor::forget(key); }
}

#[test]
fn strict_sampled_rejects_a_retired_ticket_even_without_a_mapping_change() {
    use crate::descriptor::View;
    for quick in [true, false] {
        for same_slot in [true, false] {
            let mut h = NativeHost::new(Recording::default());
            h.strict_sampled = true;
            h.cache_mirrors = true;
            h.dense_entries = quick;
            h.fast_buffers = quick;
            h.buffer_follow = buffer_epoch::Mode::Ranges;
            let mut words = [0u32; 128];
            let start = words.as_mut_ptr() as u64;
            let heap = h.heap(HeapKind::Resource, start, 16).unwrap();
            let old = start as usize;
            let next = old + 64;
            for (i, key) in [old, next].into_iter().enumerate() {
                h.register_texture(key, &Rc::new(301 + i));
                h.record_sampled_range(key, 0x6200_0000 + i as u64 * 65536, 65536);
                let at = start + i as u64 * 32;
                crate::descriptor::record(at, View::Shader(key, None));
                assert!(h.mirror(at).unwrap());
                assert_eq!(heap.shown(i), Some(key));
            }
            let generation = h.memory.generation();
            let hits = h.backend.replays.get();
            let retired = record_at(start + 32);
            crate::descriptor::forget(next);
            crate::descriptor::record(start + 64, View::Shader(next, None));
            assert!(crate::descriptor::view_records().get(retired).is_err());
            let index = usize::from(same_slot);
            if !same_slot { words.copy_within(8..16, 0); }
            let at = start + index as u64 * 32;
            assert_eq!(record_at(at), retired);
            assert!(!h.mirror(at).unwrap());
            assert_eq!(hits, h.backend.replays.get());
            assert_eq!(heap.heap.borrow()[&index], (0, 0));
            assert_eq!(heap.shown(index), None);
            assert!(!heap.shows_texture(if same_slot { next } else { old }));
            assert!(!heap.mirrored.borrow().contains_key(&index));
            words.copy_within(16..24, index * 8);
            assert!(h.mirror(at).unwrap());
            assert_eq!(heap.heap.borrow()[&index], (302, u32::MAX));
            assert_eq!(heap.shown(index), Some(next));
            assert!(heap.shows_texture(next));
            assert_eq!(generation, h.memory.generation());
        }
    }
}

#[test]
fn strict_sampled_retries_a_different_missing_image_without_reusing_the_old_one() {
    use crate::descriptor::View;
    for enabled in [false, true] {
        let mut h = NativeHost::new(Recording::default());
        h.strict_sampled = enabled;
        h.dense_entries = true;
        h.fast_buffers = true;
        h.buffer_follow = buffer_epoch::Mode::Ranges;
        let mut words = [0u32; 128];
        let start = words.as_mut_ptr() as u64;
        let heap = h.heap(HeapKind::Resource, start, 16).unwrap();
        let old = start as usize;
        let next = old + 64;
        h.register_texture(old, &Rc::new(400));
        h.record_sampled_range(old, 0x6200_0000, 65536);
        crate::descriptor::record(start, View::Shader(old, None));
        assert!(h.mirror(start).unwrap());
        assert_eq!(heap.shown(0), Some(old));
        crate::descriptor::record(start, View::Shader(next, None));
        let roots = [Some(Root::Table(heap.clone(), 0))];
        h.remirror_tables(&roots, None);
        assert_eq!(heap.shows_texture(old), !enabled);
        assert_eq!(heap.shown(0), (!enabled).then_some(old));
        assert_eq!(heap.heap.borrow()[&0].0, if enabled { 0 } else { 400 });
        assert!(!heap.mirrored.borrow().contains_key(&0));
        h.register_texture(next, &Rc::new(401));
        h.remirror_tables(&roots, None);
        assert_eq!(heap.shown(0), Some(next));
        assert_eq!(heap.heap.borrow()[&0], (401, u32::MAX));
        assert!(!heap.shows_texture(old));
    }
}

#[test]
fn sampled_replay_keeps_only_live_independent_image_snapshots_between_sweeps() {
    use crate::descriptor::View;
    let base = 0x7600_0000;
    for case in ["on", "off", "second", "version", "overlap", "gap", "sweep", "tables",
                 "unordered", "missing", "remap", "wrong_mode", "evict", "release", "levels"] {
        let mut h = NativeHost::new(Recording::default());
        h.cache_mirrors = true;
        h.sampled_replay = case != "off";
        h.buffer_follow = buffer_epoch::Mode::Ranges;
        let mut records = [0u32; 128];
        let start = records.as_mut_ptr() as u64;
        let heap = h.heap(HeapKind::Resource, start, 16).unwrap();
        let pool = PoolInfo { id: 201, base: 0x3400_0000, len: 65536, memory_entry: None };
        h.memory.mapped(base, pool.len, &pool, 0);
        h.refresh_spans();
        let key = start as usize;
        h.register_texture(key, &Rc::new(11));
        h.record_sampled_range(key, base as u64, pool.len as u64);
        let copy = |index| {
            let handle = start + index * 32u64;
            crate::descriptor::record(handle, View::Shader(key, None));
            handle
        };
        assert!(h.mirror(copy(0)).unwrap());
        let hits = h.backend.replays.get();
        h.memory.unmapped(base - 1, 1);
        match case {
            "version" => h.register_texture(key, &Rc::new(99)),
            "overlap" => h.memory.unmapped(base + pool.len - 1, 1),
            "gap" => for _ in 0..17000 { h.memory.unmapped(0x1000, 1); },
            "sweep" => { h.refresh_spans(); }
            "tables" => { h.view_addresses(&heap).unwrap(); }
            "unordered" => { h.unordered.borrow_mut().insert(key); }
            "missing" => { h.sampled_ranges.borrow_mut().remove(&key); }
            "remap" => h.memory.mapped(base, pool.len, &pool, 0),
            "wrong_mode" => h.buffer_follow = buffer_epoch::Mode::Off,
            "evict" => { h.evict_texture(key); }
            "release" => { h.release_resource(key); }
            "levels" => h.set_dropped_levels(key, 1, 1),
            _ => {}
        }
        let ok = h.mirror(copy(1)).unwrap();
        assert_eq!(h.backend.replays.get() - hits, u64::from(matches!(case, "on" | "second")), "{case}");
        if matches!(case, "evict" | "release") {
            assert!(!ok || heap.heap.borrow()[&1].0 == 0, "{case}");
            continue;
        }
        assert!(ok, "{case}");
        if case != "levels" {
            assert_eq!(heap.heap.borrow()[&1].0, if case == "version" { 99 } else { 11 }, "{case}");
        }
        if case == "on" {
            // Reusing an entry must never stop the next sweep from retiring it.
            h.refresh_spans();
            assert!(h.mirror(copy(2)).unwrap());
            assert_eq!(h.backend.replays.get(), hits + 1);
        }
        if case == "second" {
            h.memory.unmapped(base + pool.len, 1);
            assert!(h.mirror(copy(2)).unwrap());
            assert_eq!(h.backend.replays.get(), hits + 2);
            h.memory.unmapped(base, 1);
            assert!(h.mirror(copy(3)).unwrap());
            assert_eq!(h.backend.replays.get(), hits + 2);
        }
    }
}

#[test]
fn fresh_copies_invalidate_after_release_registration_remap_and_span_refresh() {
    use crate::descriptor::View;
    let mut h = NativeHost::new(Recording::default());
    h.cache_mirrors = true;
    let records = [0u32; 128];
    let start = records.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 16).unwrap();
    let key = start as usize;
    let copy = |index: usize, view: View| {
        let handle = start + index as u64 * 32;
        crate::descriptor::record(handle, view);
        handle
    };
    h.register_texture(key, &Rc::new(11));
    let view = View::Shader(key, None);
    for i in 0..2 { assert!(h.mirror(copy(i, view.clone())).unwrap()); }
    let hits = h.backend.replays.get();
    assert_eq!(hits, 1);
    h.register_texture(key + 1, &Rc::new(99));
    assert!(h.mirror(copy(2, view.clone())).unwrap());
    assert_eq!(h.backend.replays.get(), hits + 1, "unrelated registration preserves a decoded image");
    h.register_texture(key, &Rc::new(22));
    assert!(h.mirror(copy(3, view.clone())).unwrap());
    assert_eq!(heap.heap.borrow()[&3], (22, u32::MAX));
    assert_eq!(h.backend.replays.get(), hits + 1, "replacement must decode");
    let record = record_at(start);
    h.release_resource(key);
    assert!(!h.mirror_cache.borrow().contains_key(&record), "release drops cached retention immediately");
    assert!(!h.mirror(copy(4, view.clone())).unwrap());
    crate::descriptor::forget(key);
    h.register_texture(key, &Rc::new(33));
    assert!(h.mirror(copy(5, view)).unwrap());
    assert_ne!(record_at(start + 5 * 32), record, "descriptor generation changed too");
    assert_eq!(heap.heap.borrow()[&5], (33, u32::MAX));

    let a = PoolInfo { id: 1, base: 0x3000_0000, len: 65536, memory_entry: None };
    let b = PoolInfo { id: 2, base: 0x4000_0000, ..a };
    let c = PoolInfo { id: 3, base: 0x5000_0000, ..a };
    h.memory.mapped(0x7000_0000, 65536, &a, 0);
    let buffer = View::Constant(0x7000_0010, 64);
    for i in 6..8 { assert!(h.mirror(copy(i, buffer.clone())).unwrap()); }
    h.memory.mapped(0x7000_0000, 65536, &b, 0);
    assert!(h.mirror(copy(8, buffer)).unwrap());
    assert_eq!(heap.heap.borrow()[&8], (b.base + 16, 64));
    h.memory.mapped(0x7001_0000, 65536, &a, 0);
    let span = View::Constant(0x7000_fff0, 64);
    for i in 9..11 { assert!(h.mirror(copy(i, span.clone())).unwrap()); }
    let old = heap.spanned.borrow()[&9];
    h.memory.mapped(0x7001_0000, 65536, &c, 0);
    h.refresh_spans();
    assert_ne!(heap.spanned.borrow()[&9], old);
    assert_eq!(heap.spanned.borrow()[&9], heap.spanned.borrow()[&10]);
    assert!(h.mirror(copy(11, span)).unwrap());
    assert_eq!(heap.spanned.borrow()[&11], heap.spanned.borrow()[&9]);
    assert_eq!(heap.heap.borrow()[&11], heap.heap.borrow()[&9]);
    h.memory.pool_released(&b);
    assert!(h.mirror(copy(12, View::Constant(0x7000_0010, 64))).is_err());
    assert!(!heap.mirrored.borrow().contains_key(&12));
    crate::descriptor::forget(key);
}

#[test]
fn trimmed_view_clamps_at_the_same_title_mip_on_cache_hits_and_remirrors() {
    use crate::descriptor::View;
    let mut h = NativeHost::new(Recording::default());
    h.cache_mirrors = true;
    h.backend.capture_details.set(true);
    let records = [0u32; 24];
    let start = records.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 3).unwrap();
    let key = start as usize;
    h.register_texture(key, &Rc::new(100));
    h.set_dropped_levels(key, 2, 3);
    let step = baremetal_shader::emit::VIEW_MIN_LOD_STEPS;
    let offset = baremetal_shader::emit::HEAP_VIEWS as usize;
    let view = View::Shader(key, Some([28, 4, 0, 0, 1, 4, 0, 2.5f32.to_bits(), 0, 0]));
    for index in 0..=1 {
        crate::descriptor::record(start + index * 32, view.clone());
        assert!(h.mirror(start + index * 32).unwrap());
    }
    assert_eq!(h.backend.replays.get(), 1);
    // Rebuild the explicit-LOD side table after both entries were mirrored.
    let pages = h.view_strides(&heap).unwrap();
    *heap.strides.borrow_mut() = Some(pages.clone());
    let check = |index, expected: f32| {
        let detail = h.backend.capture_descriptor(&heap.heap, index).2.unwrap();
        assert!(matches!(*detail, EntryDetail::Image(_, lod) if lod == expected.to_bits()));
        // SAFETY: the host-owned table has 2 * HEAP_VIEWS dwords and no GPU readers.
        let word = unsafe { pages.ptr().cast::<u32>().add(offset + index).read() };
        assert_eq!(word, (expected * step as f32) as u32);
    };
    check(0, 0.5);
    check(1, 0.5);
    crate::descriptor::record(start + 64, view);
    assert!(h.mirror(start + 64).unwrap());
    check(2, 0.5);
    assert_eq!(h.backend.replays.get(), 2);

    h.set_dropped_levels(key, 0, 5);
    assert!(h.mirror(start).unwrap());
    check(0, 1.5);
    crate::descriptor::forget(key);
}

#[test]
fn cached_depth_reads_follow_first_twin_and_changed_mip_policy() {
    use crate::descriptor::View;
    let mut h = NativeHost::new(Recording::default());
    h.cache_mirrors = true;
    h.backend.capture_details.set(true);
    let records = [0u32; 64];
    let start = records.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 8).unwrap();
    let key = start as usize;
    let desc = TextureDesc::d2(Format::D32Float, 8, 8);
    let texture = h.texture(&desc).unwrap();
    h.register_texture(key, &texture);
    h.register_depth(key, &texture, &desc);
    let srv = View::Shader(key, Some([41, 4, 0, 0, 0, 1, 0, 0, 0, 0]));
    let write = |index: u64, view| {
        crate::descriptor::record(start + index * 32, view);
        assert!(h.mirror(start + index * 32).unwrap());
    };
    write(0, srv.clone()); write(1, srv.clone());
    assert_eq!(heap.heap.borrow()[&0], (*texture, u32::MAX));
    write(2, View::Unordered(key, 0, Some([41, 4, 0, 0, 0, 0, 0, 0, 0, 0])));
    write(3, srv);
    assert_ne!(heap.heap.borrow()[&3], heap.heap.borrow()[&0]);
    assert_eq!(heap.heap.borrow()[&3], heap.heap.borrow()[&2]);
    assert_eq!(heap.twin_srvs.borrow().get(&3), Some(&key));
    h.register_texture(key, &Rc::new(55));
    let image = View::Shader(key, Some([28, 4, 0, 0, 2, 4, 0, 0, 0, 0]));
    write(4, image.clone());
    h.set_dropped_levels(key, 2, 3);
    write(5, image);
    assert_eq!(h.backend.capture_descriptor(&heap.heap, 5).2.as_deref(),
        Some(&EntryDetail::Image(Some(ViewDesc { format: Format::Rgba8Unorm, dim: Some(ViewDim::D2), mips: (0, 3), slices: (0, 1), swizzle: ViewDesc::IDENTITY }), 0)));
    crate::descriptor::forget(key);
}

#[test]
fn mirror_cache_bound_evicts_and_redecodes_without_changing_entries() {
    let mut h = NativeHost::new(Recording::default());
    h.fast_buffers = false;
    h.mirror_cache_limit = super::mirror_cache::CACHE_LIMIT;
    h.cache_mirrors = true;
    let records = [0u32; 16];
    let start = records.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 2).unwrap();
    h.memory.mapped(0x7000_0000, 65536, &PoolInfo { id: 1, base: 0x3000_0000, len: 65536, memory_entry: None }, 0);
    let limit = super::mirror_cache::CACHE_LIMIT;
    for i in 0..=limit {
        crate::descriptor::record(start, crate::descriptor::View::Constant(0x7000_0000 + (i * 4) as u64, 4));
        assert!(h.mirror(start).unwrap());
        assert!(h.mirror_cache.borrow().len() <= limit);
    }
    assert_eq!(h.mirror_cache.borrow().len(), 1);
    let hits = h.backend.replays.get();
    for i in 0..2 {
        crate::descriptor::record(start + i * 32, crate::descriptor::View::Constant(0x7000_0000, 4));
        assert!(h.mirror(start + i * 32).unwrap());
    }
    assert_eq!(h.backend.replays.get(), hits + 1, "evicted view is decoded then reusable again");
    assert_eq!(heap.heap.borrow()[&1], (0x3000_0000, 4));
}

#[test]
fn a_twin_created_during_a_table_scan_invalidates_later_shared_stamps() {
    use crate::descriptor::View;
    for mode in [
        mirror_cache::PrepMode::Off,
        mirror_cache::PrepMode::On,
        mirror_cache::PrepMode::Verify,
    ] {
        let mut h = NativeHost::new(Recording::default());
        h.quick_run = quick_run::Switch::new(mode);
        h.cache_mirrors = true;
        let mut records = [0u32; 40];
        let start = records.as_mut_ptr() as u64;
        let key = start as usize;
        let heap = h.heap(HeapKind::Resource, start, 5).unwrap();
        let pool = PoolInfo {
            id: 1,
            base: 0x3000_0000,
            len: 65536,
            memory_entry: None,
        };
        h.memory.mapped(0x7000_0000, pool.len, &pool, 0);
        for i in 0..2 {
            crate::descriptor::record(start + i * 32, View::Constant(0x7000_0000 + i * 32, 32));
        }
        let desc = TextureDesc::d2(Format::D32Float, 8, 8);
        let texture = h.texture(&desc).unwrap();
        h.register_texture(key, &texture);
        h.register_depth(key, &texture, &desc);
        for i in 3..5 {
            crate::descriptor::record(
                start + i * 32,
                View::Shader(key, Some([41, 4, 0, 0, 0, 1, 0, 0, 0, 0])),
            );
            assert!(h.mirror(start + i * 32).unwrap());
        }
        assert_eq!(
            heap.mirrored.borrow().get(&3),
            heap.mirrored.borrow().get(&4)
        );
        crate::descriptor::record(
            start + 64,
            View::Unordered(key, 0, Some([41, 4, 0, 0, 0, 0, 0, 0, 0, 0])),
        );
        let _scope = h.clean_tables.begin(true);
        h.remirror_tables(&[Some(Root::Table(heap.clone(), 0))], None);
        assert_ne!(heap.heap.borrow()[&2], (*texture, u32::MAX));
        assert_eq!(heap.heap.borrow()[&1], (0x3000_0020, 32));
        for i in 3..5 {
            assert_eq!(heap.heap.borrow()[&i], heap.heap.borrow()[&2]);
            assert_eq!(heap.twin_srvs.borrow().get(&i), Some(&key));
        }
        assert!(
            !table_clean_now(&h, &heap, 0, 5),
            "a twin changed the epoch within the scan"
        );
        h.remirror_tables(&[Some(Root::Table(heap.clone(), 0))], None);
        assert!(table_clean_now(&h, &heap, 0, 5));
        crate::descriptor::forget(key);
    }
}

fn table_clean_now(h: &NativeHost<Recording>, heap: &NativeHeap<Recording>, first: usize, end: usize) -> bool {
    h.clean_tables.contains((heap.start, (heap as *const NativeHeap<Recording>).cast(), first, end), table_clean::Dependencies {
        memory: h.memory.generation(), resources: h.resources_epoch.get(), spans: h.spans_made.get(),
    })
}

#[test]
fn clean_tables_follow_writes_dependencies_heap_lifetime_and_plain_stores() {
    use crate::descriptor::{View, record};
    let h = NativeHost::new(Recording::default());
    let records = [0u32; 256];
    let start = records.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 32).unwrap();
    let key = start as usize;
    let roots = [Some(Root::Table(heap.clone(), 0))];
    h.register_texture(key, &Rc::new(11));
    record(start, View::Shader(key, None));
    {
        let _scope = h.clean_tables.begin(true);
        h.remirror_tables(&roots, None);
        assert!(table_clean_now(&h, &heap, 0, 16));
        let writes = h.backend.writes.get();
        h.remirror_tables(&roots, None);
        assert_eq!(h.backend.writes.get(), writes);
        // Reported writes in a disjoint range do not discard this table's mark.
        record(start + 16 * 32, View::Constant(0, 4));
        h.mirror(start + 16 * 32).unwrap();
        assert!(table_clean_now(&h, &heap, 0, 16));
        record(start + 15 * 32, View::Constant(0, 16));
        h.mirror(start + 15 * 32).unwrap();
        assert!(!table_clean_now(&h, &heap, 0, 16));
        h.remirror_tables(&roots, None);
        assert!(table_clean_now(&h, &heap, 0, 16));
        // Any resource mutation invalidates the table; per-entry stamps still avoid rewrites
        // for unrelated resources when the table is rechecked.
        h.register_buffer(key + 1, 0, 16);
        assert!(!table_clean_now(&h, &heap, 0, 16));
        h.remirror_tables(&roots, None);
        assert_eq!(heap.heap.borrow()[&0], (11, u32::MAX));
        h.register_texture(key, &Rc::new(22));
        assert!(!table_clean_now(&h, &heap, 0, 16));
        h.remirror_tables(&roots, None);
        assert_eq!(heap.heap.borrow()[&0], (22, u32::MAX));
        h.set_dropped_levels(key, 1, 2);
        assert!(!table_clean_now(&h, &heap, 0, 16));
        h.remirror_tables(&roots, None);
        h.release_resource(key);
        assert!(!table_clean_now(&h, &heap, 0, 16));
        h.remirror_tables(&roots, None);
        h.register_texture(key, &Rc::new(33));
        h.remirror_tables(&roots, None);
        assert_eq!(heap.heap.borrow()[&0], (33, u32::MAX));
        h.evict_texture(key);
        assert!(!table_clean_now(&h, &heap, 0, 16));
        h.remirror_tables(&roots, None);
        h.register_texture(key, &Rc::new(44));
        h.remirror_tables(&roots, None);
        assert_eq!(heap.heap.borrow()[&0], (44, u32::MAX));
        // An independent span identity change invalidates marks even without a new pool epoch.
        h.spans_made.set(h.spans_made.get() + 1);
        assert!(!table_clean_now(&h, &heap, 0, 16));
        h.remirror_tables(&roots, None);
        h.drop_heap(start);
        assert!(!table_clean_now(&h, &heap, 0, 16));
    }
    let replacement = h.heap(HeapKind::Resource, start, 32).unwrap();
    let roots = [Some(Root::Table(replacement.clone(), 0))];
    {
        let _scope = h.clean_tables.begin(true);
        h.remirror_tables(&roots, None);
        assert_eq!(replacement.heap.borrow()[&0], (44, u32::MAX));
    }
    // No host mirror notification: the next preparation must see a plain title store.
    record(start, View::Constant(0, 8));
    let _scope = h.clean_tables.begin(true);
    assert!(!table_clean_now(&h, &replacement, 0, 16));
    h.remirror_tables(&roots, None);
    assert_eq!(replacement.heap.borrow()[&0].1, 0);
    crate::descriptor::forget(key);
}

#[cfg(target_vendor = "apple")] // reads the heap's records where the kernel says its pages are readable
#[test]
fn batch_sync_handles_overlapping_tables_and_leaves_texture_mirrors_ordered() {
    use crate::descriptor::{View, record};
    let mut host = NativeHost::new(Recording::default());
    host.enable_descriptor_batch_for_test();
    let mut slots = [0u32; 8 * 32];
    let heap = constant_views(&host, &mut slots);
    let shorter = host.heap(HeapKind::Resource, heap.start, 4).unwrap();
    let image = heap.start as usize;
    host.register_texture(image, &Rc::new(42));
    record(heap.start + 20 * 32, View::Shader(image, None));

    let mut list = NativeList::default();
    let pipeline = Rc::new(ComputePso { pso: (), threads: [1; 3], binding: None });
    list.set_compute_pipeline(&pipeline);
    for start in [0, 8, 0] {
        list.set_compute_root_table(0, &heap, start);
        list.dispatch(1, 1, 1).unwrap();
    }

    list.set_compute_root_table(0, &shorter, 0);
    list.dispatch(1, 1, 1).unwrap();

    let _scope = host.clean_tables.begin(true);
    host.batch_tables(&[&list]);
    assert!(table_clean_now(&host, &heap, 0, 16));
    assert!(!table_clean_now(&host, &heap, 8, 24));
    assert!(table_clean_now(&host, &shorter, 0, 4));
    assert_eq!(shorter.heap.borrow().len(), 4, "shared title address, distinct backend heap");
    assert_eq!(host.backend.writes.get(), 27, "each plain slot in each heap union writes once");
    assert!(!heap.heap.borrow().contains_key(&20), "the changed texture stays ordered");
    for cmd in &list.cmds {
        let Cmd::Dispatch { root, .. } = cmd else { unreachable!() };
        host.remirror_tables(root, None);
    }
    assert_eq!(host.backend.writes.get(), 28);
    assert_eq!(heap.heap.borrow()[&20], (42, u32::MAX));
    assert!(!heap.heap.borrow().contains_key(&24), "outside the union");
    host.drop_heap(heap.start);
    assert!(!table_clean_now(&host, &heap, 0, 16));
    crate::descriptor::forget(image);
}

#[cfg(target_vendor = "apple")] // reads the heap's records where the kernel says its pages are readable
#[test]
fn batch_check_detects_a_plain_rewrite_between_overlapping_tables() {
    use crate::descriptor::{View, record};
    let mut host = NativeHost::new(Recording::default());
    host.descriptor_batch = descriptor_batch::Mode::Check;
    // Kept ranges would skip the overlap the rewrite is in: this test is about whole-table reads.
    host.table_ranges = false;
    let mut slots = [0u32; 8 * 32];
    let heap = constant_views(&host, &mut slots);
    let mut list = NativeList::default();
    let pipeline = Rc::new(ComputePso { pso: (), threads: [1; 3], binding: None });
    list.set_compute_pipeline(&pipeline);
    list.set_compute_root_table(0, &heap, 0);
    list.set_compute_root_table(1, &heap, 8);
    list.dispatch(1, 1, 1).unwrap();
    list.set_compute_root_table(0, &heap, 9);
    list.dispatch(1, 1, 1).unwrap();

    let _scope = host.clean_tables.begin(true);
    let mut check = host.batch_tables(&[&list]);
    assert_eq!(host.backend.writes.get(), 0, "check leaves the live argument words to legacy");
    let Cmd::Dispatch { root, .. } = &list.cmds[0] else { unreachable!() };
    check.sync_tables(&host, root, None);
    assert_eq!(check.results(), (32, 0), "overlapping roots compare the same prediction");
    record(heap.start + 12 * 32, View::Constant(0x7000_2800, 16));
    let Cmd::Dispatch { root, .. } = &list.cmds[1] else { unreachable!() };
    check.sync_tables(&host, root, None);
    assert_eq!(check.results(), (64, 2), "both tables observe the changed slot");
    assert_eq!(heap.heap.borrow()[&12].1, 16, "legacy words remain live");
}

#[cfg(target_vendor = "apple")] // reads the heap's records where the kernel says its pages are readable
#[test]
fn batch_sync_keeps_a_materialized_typed_slot_ordered() {
    use crate::descriptor::{View, record};

    for mode in [descriptor_batch::Mode::On, descriptor_batch::Mode::Check] {
        let mut host = NativeHost::new(Recording::default());
        host.descriptor_batch = mode;
        host.backend.capture_details.set(true);
        let mut slots = [0u32; 8 * 32];
        let heap = constant_views(&host, &mut slots);
        let typed = 12;
        let address = 0x7000_0C04;
        let handle = heap.start + typed as u64 * 32;
        let key = heap.start as usize;
        host.register_buffer(key, address, 64);
        let mut srv = [0; 10];
        (srv[0], srv[1], srv[6]) = (41, 1, 4);
        record(handle, View::Shader(key, Some(srv)));
        assert!(host.mirror(handle).unwrap());
        host.materialize_typed_buffers(&[Some(Root::Table(heap.clone(), 8))], None, None);
        assert_eq!(
            host.backend.argument_words(&heap.heap, typed),
            Some([0x3000_0C04, 1, (1 << 32) | 16])
        );

        let mut list = NativeList::default();
        list.set_compute_pipeline(&Rc::new(ComputePso { pso: (), threads: [1; 3], binding: None }));
        for start in [16, 8] {
            list.set_compute_root_table(0, &heap, start);
            list.dispatch(1, 1, 1).unwrap();
        }

        let _scope = host.clean_tables.begin(true);
        let before = host.backend.writes.get();
        let mut check = host.batch_tables(&[&list]);
        let Cmd::Dispatch { root, .. } = &list.cmds[0] else { unreachable!() };
        if mode == descriptor_batch::Mode::On {
            let table = (heap.start, Rc::as_ptr(&heap).cast(), 8, 24);
            let ordered = host.clean_tables.ordered_slots(table, host.batch_dependencies()).unwrap();
            assert_eq!(check.ordered_slots(table.1, ordered), &[typed]);
            assert_eq!(host.backend.writes.get() - before, 23, "the rest of the union is batched");
        }
        check.sync_tables(&host, root, None);
        // A plain store into a later table does not notify the host. The backing bytes and
        // size stay the same, but the ordered scan must remove the texture-buffer view.
        record(handle, View::Constant(address, 16));
        let Cmd::Dispatch { root, .. } = &list.cmds[1] else { unreachable!() };
        check.sync_tables(&host, root, None);
        assert_eq!(
            host.backend.argument_words(&heap.heap, typed),
            Some([0x3000_0C04, 0, 16])
        );
        if mode == descriptor_batch::Mode::Check {
            assert_eq!(check.results(), (31, 0), "both tables still check the ordinary slots");
        }
        crate::descriptor::forget(key);
    }
}

#[test]
fn clean_tables_retry_mapping_failures_pending_resources_and_span_refresh() {
    use crate::descriptor::{View, record};
    let h = NativeHost::new(Recording::default());
    let records = [0u32; 128];
    let start = records.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 16).unwrap();
    let roots = [Some(Root::Table(heap.clone(), 0))];
    let a = PoolInfo { id: 1, base: 0x3000_0000, len: 65536, memory_entry: None };
    let b = PoolInfo { id: 2, base: 0x4000_0000, ..a };
    record(start, View::Constant(0x7000_0010, 64));
    let _scope = h.clean_tables.begin(true);
    h.remirror_tables(&roots, None);
    assert!(!table_clean_now(&h, &heap, 0, 16), "failed mirror cannot certify a table");
    h.memory.mapped(0x7000_0000, 65536, &a, 0);
    h.remirror_tables(&roots, None);
    assert_eq!(heap.heap.borrow()[&0], (a.base + 16, 64));
    assert!(table_clean_now(&h, &heap, 0, 16));
    h.memory.mapped(0x7000_0000, 65536, &b, 0);
    assert!(!table_clean_now(&h, &heap, 0, 16));
    h.remirror_tables(&roots, None);
    assert_eq!(heap.heap.borrow()[&0], (b.base + 16, 64));
    h.memory.unmapped(0x7000_0000, 65536);
    assert!(!table_clean_now(&h, &heap, 0, 16));
    h.remirror_tables(&roots, None);
    assert_eq!(heap.heap.borrow()[&0].1, 0);
    h.memory.mapped(0x7000_0000, 65536, &a, 0);
    h.remirror_tables(&roots, None);
    h.memory.pool_released(&a);
    assert!(!table_clean_now(&h, &heap, 0, 16));
    h.remirror_tables(&roots, None);
    assert_eq!(heap.heap.borrow()[&0].1, 0);
    h.memory.mapped(0x7000_0000, 65536, &a, 0);
    h.memory.mapped(0x7001_0000, 65536, &b, 0);
    record(start, View::Constant(0x7000_fff0, 64));
    h.mirror(start).unwrap();
    h.remirror_tables(&roots, None);
    let before = heap.spanned.borrow()[&0];
    h.memory.mapped(0x7001_0000, 65536, &a, 0);
    h.refresh_spans();
    assert!(!table_clean_now(&h, &heap, 0, 16));
    h.remirror_tables(&roots, None);
    assert_ne!(heap.spanned.borrow()[&0], before);
    let key = start as usize;
    record(start + 32, View::Shader(key, None));
    assert!(!h.mirror(start + 32).unwrap());
    h.remirror_tables(&roots, None);
    assert!(heap.pending_mirror.borrow().contains_key(&1));
    h.register_texture(key, &Rc::new(99));
    assert!(!table_clean_now(&h, &heap, 0, 16));
    h.remirror_tables(&roots, None);
    assert_eq!(heap.heap.borrow()[&1], (99, u32::MAX));
    crate::descriptor::forget(key);
}

#[test]
fn pool_fast_lookup_matches_reference_for_boundaries_gaps_and_replacements() {
    let h = NativeHost::new(Recording::default());
    let a = PoolInfo { id: 1, base: 0x3000_0000, len: 4 * 65536, memory_entry: None };
    let b = PoolInfo { id: 2, base: 0x4000_0000, ..a };
    for (at, pool, offset) in [(0x7000_0000, &a, 0), (0x7001_0000, &a, 65536), (0x7003_0000, &b, 0)] {
        h.memory.mapped(at, 65536, pool, offset);
    }
    for _ in 0..2 {
        for (at, size) in [(0x7000_0000, 0), (0x7000_ffff, 1), (0x7000_ffff, 2),
            (0x7001_0000, 65536), (0x7002_0000, 1), (0x7003_0001, 4), (u64::MAX, 2)] {
            if let Some((_, ptr)) = h.resolve_pool_cached(at, size).unwrap() {
                assert_eq!(Some(ptr), h.memory.resolve(at, size).map(|(_, p)| p));
            }
        }
        h.memory.mapped(0x7000_0000, 65536, &b, 65536);
    }
    assert_eq!(h.resolve_view(0x7000_0010, 4).unwrap().ptr as usize, b.base + 65536 + 16);
    h.memory.pool_released(&b);
    assert!(h.resolve_pool_cached(0x7000_0010, 4).unwrap().is_none());
}

#[test]
fn prep_mirror_mapping_signature_matches_the_pool_walk_after_remaps() {
    use mirror_cache::PrepMode;
    const VA: usize = 0x7000_0000;
    const PAGE: usize = 65536;
    let pool = PoolInfo { id: 1, base: 0x3000_0000, len: 4 * PAGE, memory_entry: None };
    for mode in [PrepMode::On, PrepMode::Verify] {
        let mut h = NativeHost::new(Recording::default());
        h.pool_map_signature = mode;
        h.follow_pool_views = true;
        h.memory.mapped(VA, 2 * PAGE, &pool, 0);
        for offset in [0, 2 * PAGE] {
            for (at, size) in [(VA, 0), (VA + 5, 32), (VA + PAGE - 1, 1), (VA + PAGE, 32)] {
                let (_, ptr, signature) = h.resolve_pool_followed(at as u64, size).unwrap().unwrap();
                let expected = if at < VA + PAGE { pool.base + offset + (at - VA) } else { pool.base + (at - VA) };
                assert_eq!(ptr as usize, expected);
                assert_eq!(signature, h.alias_signature(at as u64, size));
            }
            h.memory.mapped(VA, PAGE, &pool, 2 * PAGE);
        }
        // Across two mappings, even of one pool, leave resolution to the existing fallback.
        assert!(h.resolve_pool_followed((VA + PAGE - 1) as u64, 2).unwrap().is_none());
        h.memory.unmapped(VA, PAGE);
        assert!(h.resolve_pool_followed(VA as u64, 1).unwrap().is_none());
    }
}

#[test]
fn prep_mirror_quick_buffer_cleanup_handles_changed_records_and_general_views() {
    use crate::descriptor::{View, record};
    use mirror_cache::PrepMode;
    const VA: u64 = 0x7000_0000;
    for mode in [PrepMode::On, PrepMode::Verify] {
        let mut h = NativeHost::new(Recording::default());
        h.quick_buffer_cleanup = mode;
        h.fast_buffers = true;
        h.dense_entries = true;
        let pool = PoolInfo { id: 1, base: 0x3000_0000, len: 65536, memory_entry: None };
        h.memory.mapped(VA as usize, 65536, &pool, 0);
        let mut records = [0u32; 8];
        let start = records.as_mut_ptr() as u64;
        let heap = h.heap(HeapKind::Resource, start, 1).unwrap();
        let root = [Some(Root::Table(heap.clone(), 0))];
        let resource = start as usize;
        h.register_texture(resource, &Rc::new(99));
        record(start, View::Shader(resource, None));
        h.remirror_tables(&root, None);
        assert_eq!(heap.shown(0), Some(resource));
        assert!(!h.skip_quick_buffer_cleanup(&heap, 0));

        record(start, View::Constant(VA, 64));
        h.remirror_tables(&root, None);
        assert!(NativeHost::quick_buffer_metadata_empty(&heap, 0));
        assert_eq!(h.skip_quick_buffer_cleanup(&heap, 0), mode == PrepMode::On);
        if mode == PrepMode::Verify {
            // Fault injection: verify sees a disagreement and still performs the old cleanup.
            heap.typed_pending.borrow_mut().set(0, true, true);
            assert!(!NativeHost::quick_buffer_metadata_empty(&heap, 0));
        }
        record(start, View::Constant(VA + 256, 32));
        h.remirror_tables(&root, None);
        assert_eq!(heap.heap.borrow()[&0], (pool.base + 256, 32));
        assert!(NativeHost::quick_buffer_metadata_empty(&heap, 0));
        crate::descriptor::forget(resource);
        h.drop_heap(start);
    }
}

#[test]
#[ignore = "CPU benchmark: run --release --ignored --nocapture"]
fn unique_buffer_mirror_benchmark() {
    use std::{hint::black_box, time::Instant};
    const N: usize = 50_000;
    let records = vec![0u32; N * 8];
    let start = records.as_ptr() as u64;
    for i in 0..N { crate::descriptor::record(start + (i * 32) as u64, crate::descriptor::View::Constant(0x7000_0000 + (i * 32) as u64, 32)); }
    for fast in [false, true] {
        let mut samples = Vec::new();
        let mut pool_samples = Vec::new();
        for _ in 0..7 {
            let mut h = NativeHost::new(Recording::default());
            h.fast_buffers = fast;
            h.cache_mirrors = true;
            h.memory.mapped(0x7000_0000, N * 32, &PoolInfo { id: 1, base: 0x3000_0000, len: N * 32, memory_entry: None }, 0);
            let heap = h.heap(HeapKind::Resource, start, N).unwrap();
            let memory = h.memory.generation();
            let now = Instant::now();
            for i in 0..N {
                let record = record_at(start + (i * 32) as u64);
                h.mirror_record(&heap, i, black_box(record), memory, 0).unwrap();
            }
            samples.push(now.elapsed().as_nanos() as f64 / N as f64);
            for i in 0..N { assert_eq!(heap.heap.borrow()[&i], (0x3000_0000 + i * 32, 32)); }
            let now = Instant::now();
            for i in 0..N {
                let ResolvedView { buf: buffer, ptr, .. } = h.resolve_view(black_box(0x7000_0000 + (i * 32) as u64), 32).unwrap();
                h.backend.write_buffer(&heap.heap, 0, &buffer, ptr, 32);
            }
            pool_samples.push(now.elapsed().as_nanos() as f64 / N as f64);
        }
        samples.sort_by(f64::total_cmp);
        pool_samples.sort_by(f64::total_cmp);
        println!("unique buffers fast={fast}: full mirror {:.1} ns; pool + recording write {:.1} ns; samples {samples:.1?}", samples[3], pool_samples[3]);
    }
    // The same records through the device-write entry point, as the title's view writes and
    // descriptor copies reach the host: record read, stamp check, mirror.
    let mut samples = Vec::new();
    for _ in 0..7 {
        let h = NativeHost::new(Recording::default());
        h.memory.mapped(0x7000_0000, N * 32, &PoolInfo { id: 1, base: 0x3000_0000, len: N * 32, memory_entry: None }, 0);
        let heap = h.heap(HeapKind::Resource, start, N).unwrap();
        let now = Instant::now();
        for i in 0..N {
            h.mirror(black_box(start + (i * 32) as u64)).unwrap();
        }
        samples.push(now.elapsed().as_nanos() as f64 / N as f64);
        for i in 0..N { assert_eq!(heap.heap.borrow()[&i], (0x3000_0000 + i * 32, 32)); }
    }
    samples.sort_by(f64::total_cmp);
    println!("unique buffers through mirror(handle): {:.1} ns; samples {samples:.1?}", samples[3]);
}

#[cfg(target_vendor = "apple")]
#[test]
fn plain_root_updates_detect_the_only_shared_reference_case() {
    let h = NativeHost::new(Recording::default());
    let heap = h.heap(HeapKind::Resource, 0, 1).unwrap();
    let mut list = NativeList::<Recording>::default();
    for compute in [false, true] {
        assert!(list.plain_root(compute, 0));
        list.set_root_constants_at(compute, 0, 0, &[1, 2]);
        assert!(list.plain_root(compute, 0));
        if compute { list.set_compute_root_table(0, &heap, 0); }
        else { list.set_graphics_root_table(0, &heap, 0); }
        let refs = Rc::strong_count(&heap);
        assert!(!list.plain_root(compute, 0));
        assert_eq!(Rc::strong_count(&heap), refs);
    }
}

#[cfg(target_vendor = "apple")]
#[test]
fn cache_miss_reasons_distinguish_capacity_dependency_and_disabled_paths() {
    use mirror_cache::Miss;
    let mut h = NativeHost::new(Recording::default());
    h.cache_mirrors = true;
    h.fast_buffers = false;
    h.trace_mirrors = true;
    h.mirror_cache_limit = 2;
    let records = [0u32; 24];
    let start = records.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 3).unwrap();
    let pool = PoolInfo { id: 1, base: 0x3000_0000, len: 65536, memory_entry: None };
    h.memory.mapped(0x7000_0000, 65536, &pool, 0);
    let generation = h.memory.generation();
    assert_eq!(h.cached_mirror(&heap, 0, [0x55; 12], generation, 0, false), Err(Miss::Cold));
    assert_eq!(h.miss_counter(Miss::Cold, None, None, Nothing::Foreign).reason.get(), Miss::Uncacheable);
    assert_eq!(h.miss_counter(Miss::Stale, None, None, Nothing::Foreign).reason.get(), Miss::Stale);
    assert_eq!(h.miss_counter(Miss::Disabled, None, None, Nothing::Foreign).reason.get(), Miss::Disabled);
    for i in 0..3 {
        crate::descriptor::record(start + i * 32, crate::descriptor::View::Constant(0x7000_0000 + i * 256, 256));
        h.mirror(start + i * 32).unwrap();
    }
    assert_eq!(h.cached_mirror(&heap, 0, record_at(start), generation, 0, false), Err(Miss::Evicted));
    h.memory.unmapped(0x7000_0000, 65536);
    assert_eq!(h.cached_mirror(&heap, 2, record_at(start + 64), h.memory.generation(), 0, false), Err(Miss::Stale));
    h.cache_mirrors = false;
    assert_eq!(h.cached_mirror(&heap, 0, record_at(start), generation, 0, false), Err(Miss::Disabled));
}

#[test]
fn raw_buffer_mirrors_reuse_unique_stamps_without_retaining_cache_snapshots() {
    let mut h = NativeHost::new(Recording::default());
    h.fast_buffers = true;
    h.cache_mirrors = true;
    let records = [0u32; 8];
    let start = records.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 1).unwrap();
    h.memory.mapped(0x7000_0000, 65536, &PoolInfo { id: 1, base: 0x3000_0000, len: 65536, memory_entry: None }, 0);
    crate::descriptor::record(start, crate::descriptor::View::Constant(0x7000_0000, 256));
    h.mirror(start).unwrap();
    let stamp = heap.mirrored.borrow().get(&0).cloned().unwrap();
    crate::descriptor::record(start, crate::descriptor::View::Constant(0x7000_0100, 256));
    h.mirror(start).unwrap();
    // The slot's stamp is rewritten in place: one stamp, of the new record.
    assert_eq!(heap.mirrored.borrow().len(), 1);
    assert_ne!(Some(&stamp), heap.mirrored.borrow().get(&0));
    assert_eq!(heap.mirrored.borrow().get(&0).unwrap().record, record_at(start));
    assert!(h.mirror_cache.borrow().is_empty());
    assert_eq!(heap.heap.borrow()[&0], (0x3000_0100, 256));
}

/// A description placed again at its address over other bytes (the title's allocator gave the
/// block to the next texture of the same description) has its copy read again at the next
/// submission: work that reads it once right after the placement sees the new texture, not the
/// one the block held before. A placement over the same bytes reads nothing again.
#[test]
fn a_description_placed_again_over_other_bytes_is_read_again_at_once() {
    let mut f = CoveredCopies::new();
    (f.title.covered_clear, f.title.reread_placed) = (false, true);
    // `BAREMETAL_TEXTURE_MARKS` would give it a new host texture instead of a second upload.
    f.title.marks.on = false;
    let key = f.place(0, 32);
    let _heap = f.show(key);
    f.title.sync_dirty();
    assert_eq!(f.title.uploads_of(key), 1);
    assert_eq!(f.place(0, 32), key);
    assert!(!f.title.unloaded.contains(&key), "the same bytes: nothing to read again");
    f.memory[..1024].fill(0x55);
    assert_eq!(f.place(0, 32), key);
    assert!(f.title.unloaded.contains(&key), "other bytes: read at the next submission");
    f.title.sync_dirty();
    assert_eq!(f.title.uploads_of(key), 2);
    assert!(f.title.host.knows(key) && f.title.texture_watched(key));
}

/// `BAREMETAL_TRACE_DESCRIPTORS` (#15): an entry `remirror_tables` mirrors again is counted by what
/// moved. The same bytes under a stale stamp are a mapping, resource or epoch change, not new bytes.
#[test]
fn an_entry_mirrored_again_is_counted_by_what_moved() {
    use super::super::descriptor_trace::Why;
    let h = NativeHost::new(Recording::default());
    let (texture, replacement, counter) = (Rc::new(11), Rc::new(22), Box::new(0u32));
    let (key, counter_key) = (Rc::as_ptr(&texture) as usize, &*counter as *const u32 as usize);
    let (unrelated, other) = (Box::new(0u32), Rc::new(33));
    let (unrelated_key, other_key) = (&*unrelated as *const u32 as usize, Rc::as_ptr(&other) as usize);
    h.register_texture(key, &texture);
    h.register_texture(other_key, &other);
    h.register_buffer(counter_key, 0x1000, 4);
    let mut slots = [0u32; 16];
    let handle = slots.as_mut_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, handle, 2).unwrap();
    let roots = [Some(Root::Table(heap.clone(), 0))];
    // Entry 0 names one texture; entry 1, a UAV with a counter, names no single resource.
    crate::descriptor::create_srv(std::ptr::null_mut(), key as _, std::ptr::null(), handle);
    let mut view = [0u32; 10];
    (view[0], view[1]) = (28, 4);
    crate::descriptor::create_uav(std::ptr::null_mut(), key as _, counter_key as _, &view, handle + 32);
    let cause = |index: usize| {
        let at = handle + 32 * index as u64;
        assert!(!h.mirror_current(&heap, index, record_at(at), h.memory.generation(), h.resources_epoch.get()));
        h.remirror_cause(&heap, index, Some(record_at(at)), h.memory.generation(), h.resources_epoch.get())
    };
    assert_eq!((cause(0), cause(1)), (Why::First, Why::First));
    h.remirror_tables(&roots, None);
    assert_eq!(h.backend.writes.get(), 2);

    // Another resource changes: only the view that names none goes stale.
    h.register_buffer(unrelated_key, 0x2000, 4);
    assert!(h.mirror_current(&heap, 0, record_at(handle), h.memory.generation(), h.resources_epoch.get()));
    assert_eq!(cause(1), Why::Epoch);
    h.remirror_tables(&roots, None);

    // The texture entry 0 names is replaced: its resource moved, its bytes did not.
    h.register_texture(key, &replacement);
    assert_eq!((cause(0), cause(1)), (Why::Resource, Why::Epoch));
    h.remirror_tables(&roots, None);

    // A pool appears: every stamp is stale, whatever its view.
    let mut backing = vec![0u32; 16384];
    h.memory.pool_created(&PoolInfo { id: 7, base: backing.as_mut_ptr() as usize, len: 65536, memory_entry: None });
    assert_eq!((cause(0), cause(1)), (Why::Mapping, Why::Mapping));
    h.remirror_tables(&roots, None);

    // New bytes count as bytes, even under a stale stamp.
    crate::descriptor::create_srv(std::ptr::null_mut(), other_key as _, std::ptr::null(), handle);
    let mut more = vec![0u32; 16384];
    h.memory.pool_created(&PoolInfo { id: 8, base: more.as_mut_ptr() as usize, len: 65536, memory_entry: None });
    assert_eq!((cause(0), cause(1)), (Why::Bytes, Why::Mapping));
    crate::descriptor::forget(key);
    crate::descriptor::forget(counter_key);
    crate::descriptor::forget(other_key);
}

/// `BAREMETAL_TRACE_DESCRIPTORS` (#15), through `remirror_tables` itself: each attempt is counted
/// once with its cause and once with how it ended, a failed mirror is tried again later, and a
/// table checked again in one submission is a repeat, skipped as clean or with its causes.
#[test]
fn the_trace_counts_each_attempt_once_with_its_cause_and_its_outcome() {
    use super::super::descriptor_trace::{Counts, Why, capture};
    let h = NativeHost::new(Recording::default());
    let mut old = vec![0u32; 16384];
    let mut new = vec![0u32; 16384];
    let pool = |id, base| PoolInfo { id, base, len: 65536, memory_entry: None };
    let (a, b) = (pool(1, old.as_mut_ptr() as usize), pool(2, new.as_mut_ptr() as usize));
    let address = 0x7000_0000usize;
    h.memory.pool_created(&a);
    h.memory.pool_created(&b);
    h.memory.mapped(address, 65536, &a, 0);
    let mut slots = [0u32; 8];
    let handle = slots.as_mut_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, handle, 1).unwrap();
    let mut res = [0u32; 14];
    res[0] = 1;
    let mut view = [0u32; 16];
    (view[1], view[4], view[8], view[10]) = (1, 1, 1, address as u32);
    crate::descriptor::create_placed_uav(std::ptr::null_mut(), &res, &view, handle);
    let roots = [Some(Root::Table(heap.clone(), 0))];
    let balanced = |c: &Counts| {
        let one = |w: &super::super::descriptor_trace::Causes| w.total() == w.made + w.put_off + w.failed;
        one(&c.causes) && c.repeats.iter().all(|r| one(&r.why))
    };
    let check = || {
        let c = capture(|| h.remirror_tables(&roots, None));
        assert!(balanced(&c), "{c:?}");
        c
    };
    let why = |c: &Counts, w: Why| c.causes.why[w as usize];

    let c = check();
    assert_eq!((c.causes.total(), why(&c, Why::First), c.causes.made), (1, 1, 1));
    assert_eq!(check().causes.total(), 0, "nothing moved, nothing mirrored again");
    // The address now maps another pool: the same bytes, mirrored again for the mapping.
    h.memory.mapped(address, 65536, &b, 0);
    let c = check();
    assert_eq!((c.causes.total(), why(&c, Why::Mapping), c.causes.made), (1, 1, 1));
    // Unmapped: the attempt fails, and a later check tries again once it is mapped.
    h.memory.unmapped(address, 65536);
    let c = check();
    assert_eq!((c.causes.total(), c.causes.failed), (1, 1));
    h.memory.mapped(address, 65536, &a, 0);
    let c = check();
    assert_eq!((c.causes.total(), why(&c, Why::First) + why(&c, Why::Retry), c.causes.made), (1, 1, 1));

    // One submission: a first check, a repeat skipped as clean, then a repeat after a remap.
    let c = capture(|| {
        let _scope = h.clean_tables.begin(true);
        h.remirror_tables(&roots, None);
        h.remirror_tables(&roots, None);
        h.memory.mapped(address, 65536, &b, 0);
        h.remirror_tables(&roots, None);
    });
    assert!(balanced(&c), "{c:?}");
    let r = &c.repeats[0];
    assert_eq!((r.tables, r.clean, r.changed_tables, r.records), (2, 1, 1, 1));
    assert_eq!((r.why.why[Why::Mapping as usize], r.why.made), (1, 1));
    assert_eq!(c.repeats[1].tables, 0);
}

/// A resource heap of 32 entries over `slots`, each a constant buffer view of its own in a mapped
/// pool (#15).
fn constant_views(h: &NativeHost<Recording>, slots: &mut [u32; 8 * 32]) -> Rc<NativeHeap<Recording>> {
    h.memory().mapped(0x7000_0000, 65536, &PoolInfo { id: 1, base: 0x3000_0000, len: 65536, memory_entry: None }, 0);
    views_in(h, slots)
}

/// [`constant_views`] in a pool already mapped.
fn views_in(h: &NativeHost<Recording>, slots: &mut [u32; 8 * 32]) -> Rc<NativeHeap<Recording>> {
    let start = slots.as_mut_ptr() as u64;
    for i in 0..32u64 {
        crate::descriptor::record(start + i * 32, crate::descriptor::View::Constant(0x7000_0000 + i * 256, 256));
    }
    h.heap(HeapKind::Resource, start, 32).unwrap()
}

/// A binding whose one stage takes views from table slot 0 at entries `0..reach` only (#15).
pub(super) fn reading(reach: u32) -> Binding {
    Binding {
        heap_access: StageHeapAccess {
            unbounded: false,
            unbounded_writes: false,
            bounded: (0..reach).map(|offset| StageHeapElem::Table { slot: 0, offset, writes: false }).collect(),
        },
        ..Binding::default()
    }
}

/// What a draw's preparation asks of the trace (#15): its table checks, then its heap reads.
fn draw(h: &NativeHost<Recording>, heap: &Rc<NativeHeap<Recording>>, at: usize, binding: &Binding) {
    h.remirror_tables(&[Some(Root::Table(heap.clone(), at))], Some(binding));
    super::super::descriptor_trace::heap_reads(Some(heap.start), Some(binding));
}

/// Fewer attempts than entries past the bound, and fewer of them unneeded or undetermined.
fn consistent(p: &super::super::descriptor_trace::Past) -> bool {
    p.unneeded + p.undetermined <= p.attempts && p.attempts <= p.entries
}

/// The entries a table check reads past the furthest one its shaders can read are counted, with
/// the attempts among them and those nothing else in the submission needs (#15): a table bound
/// in the same submission takes over what it needs, in either order; a draw whose shader isn't
/// known may read any entry, so the attempts on its heap are undetermined.
#[test]
fn entries_past_the_shaders_bound_are_counted_with_what_else_needs_them() {
    use super::super::descriptor_trace::{Past, Submission, capture};
    // Alone: 14 of the 16 entries checked lie past the 2 the shader reads, each mirrored a first
    // time, and nothing else needs them.
    let h = NativeHost::new(Recording::default());
    let mut slots = [0u32; 8 * 32];
    let heap = constant_views(&h, &mut slots);
    let c = capture(|| {
        let _submission = Submission;
        draw(&h, &heap, 0, &reading(2));
    });
    assert_eq!(c.past, Past { tables: 1, entries: 14, attempts: 14, unneeded: 14, undetermined: 0, as_data: 0 });
    assert_eq!(c.causes.total(), 16);

    // A table at entry 12 whose shader reads its 16 entries, after A in the same submission,
    // needs A's last four: their attempts are not saved, only moved. B checks nothing past its
    // own bound.
    let h = NativeHost::new(Recording::default());
    let mut slots = [0u32; 8 * 32];
    let heap = constant_views(&h, &mut slots);
    let c = capture(|| {
        let _submission = Submission;
        draw(&h, &heap, 0, &reading(2));
        draw(&h, &heap, 12, &reading(16));
    });
    assert_eq!(c.past, Past { tables: 2, entries: 14, attempts: 14, unneeded: 10, undetermined: 0, as_data: 0 });
    assert_eq!(c.causes.total(), 28, "A's 16 entries, then B's 12 that A did not mirror");

    // B first: it mirrors A's last four itself, A attempts the 10 others, and the same 10 are
    // unneeded.
    let h = NativeHost::new(Recording::default());
    let mut slots = [0u32; 8 * 32];
    let heap = constant_views(&h, &mut slots);
    let c = capture(|| {
        let _submission = Submission;
        draw(&h, &heap, 12, &reading(16));
        draw(&h, &heap, 0, &reading(2));
    });
    assert_eq!(c.past, Past { tables: 2, entries: 14, attempts: 10, unneeded: 10, undetermined: 0, as_data: 0 });

    // A draw at entry 8 whose shader takes views at an index it computes may read any entry, even
    // past its own table's checked range: A's attempts it doesn't cover are undetermined. Its
    // table is checked as before, and needed as far as it is: A's entries 8 to 15 are needed.
    let h = NativeHost::new(Recording::default());
    let mut slots = [0u32; 8 * 32];
    let heap = constant_views(&h, &mut slots);
    let c = capture(|| {
        let _submission = Submission;
        draw(&h, &heap, 0, &reading(2));
        draw(&h, &heap, 8, &Binding::default());
    });
    assert_eq!(c.past, Past { tables: 1, entries: 14, attempts: 14, unneeded: 0, undetermined: 6, as_data: 0 });
    assert_eq!(c.causes.total(), 24);
    assert!(consistent(&c.past));

    // A known table covers A's last four, and a draw at entry 24 reads descriptors as data, at
    // entries its metadata doesn't place: the covered attempts are needed, the 10 others are
    // undetermined, for that reason only.
    let h = NativeHost::new(Recording::default());
    let mut slots = [0u32; 8 * 32];
    let heap = constant_views(&h, &mut slots);
    let c = capture(|| {
        let _submission = Submission;
        draw(&h, &heap, 0, &reading(2));
        draw(&h, &heap, 12, &reading(16));
        draw(&h, &heap, 24, &Binding { view_addresses: true, ..reading(1) });
    });
    assert_eq!(c.past, Past { tables: 2, entries: 14, attempts: 14, unneeded: 0, undetermined: 10, as_data: 10 });
    assert!(consistent(&c.past));

    // A table whose shaders read further than it is checked needs those entries too: B reads
    // up to entry 20 but its check stops at 16 (its translator count says less), and A's check
    // from 12 mirrors 16 to 27. Only 21 to 27 are needed by nothing else.
    let h = NativeHost::new(Recording::default());
    let mut slots = [0u32; 8 * 32];
    let heap = constant_views(&h, &mut slots);
    let c = capture(|| {
        let _submission = Submission;
        draw(&h, &heap, 0, &reading(21));
        draw(&h, &heap, 12, &reading(2));
    });
    assert_eq!(c.past, Past { tables: 2, entries: 14, attempts: 12, unneeded: 7, undetermined: 0, as_data: 0 });
    assert!(consistent(&c.past));

    // Another heap's tables don't cover this one's entries.
    let h = NativeHost::new(Recording::default());
    let (mut slots, mut other_slots) = ([0u32; 8 * 32], [0u32; 8 * 32]);
    let heap = constant_views(&h, &mut slots);
    let other = views_in(&h, &mut other_slots);
    let c = capture(|| {
        let _submission = Submission;
        draw(&h, &heap, 0, &reading(2));
        draw(&h, &other, 0, &reading(32));
    });
    assert_eq!(c.past, Past { tables: 2, entries: 14, attempts: 14, unneeded: 14, undetermined: 0, as_data: 0 });
}

/// A table skipped as clean is still needed by its draw (#15): an entry it covers, attempted past
/// another table's bound in the same submission, is not counted as saved.
#[test]
fn a_table_skipped_as_clean_still_needs_its_entries() {
    use super::super::descriptor_trace::{Past, Submission, capture};
    let h = NativeHost::new(Recording::default());
    let mut slots = [0u32; 8 * 32];
    let heap = constant_views(&h, &mut slots);
    let start = slots.as_ptr() as u64;
    let c = capture(|| {
        let _preparation = h.clean_tables.begin(true);
        {
            let _submission = Submission;
            draw(&h, &heap, 12, &reading(16));
        }
        // The title rewrites entry 13 with a plain store, which no device call reports: B's
        // table stays clean in this preparation.
        crate::descriptor::record(start + 13 * 32, crate::descriptor::View::Constant(0x7000_0000 + 40 * 256, 256));
        let _submission = Submission;
        draw(&h, &heap, 12, &reading(16));
        draw(&h, &heap, 0, &reading(2));
    });
    // B skipped as clean the second time (two tables checked, not three); A's attempts past its
    // bound are its 10 entries never mirrored. Entry 13, which B needs, is clean from B's first
    // check in this preparation, so A does not read it again.
    assert_eq!(c.past, Past { tables: 2, entries: 14, attempts: 10, unneeded: 10, undetermined: 0, as_data: 0 });
    assert!(consistent(&c.past));
}

/// The trace is fed by the preparation of a real dispatch and a real draw (#15): their tables'
/// checks, then their heap reads. One reads table entries 0 and 1 of the 16 it checks from
/// entry 0; the other, bound at entry 16 of the same heap, reads descriptors as data: the 14
/// entries past the first one's bound are undetermined, whichever of the two is the draw.
#[test]
fn prepared_dispatches_and_draws_feed_the_trace_their_tables_and_heap_reads() {
    use super::super::descriptor_trace::{Past, Submission, capture};
    for draw_reads_data in [false, true] {
        let h = NativeHost::new(Recording::default());
        let mut slots = [0u32; 8 * 32];
        let heap = constant_views(&h, &mut slots);
        let data = Binding { view_addresses: true, ..reading(1) };
        let ((compute, compute_at), (graphics, graphics_at)) =
            if draw_reads_data { ((reading(2), 0), (data, 16)) } else { ((data, 16), (reading(2), 0)) };
        let mut list = NativeList::default();
        list.set_heaps(Some(&heap), None);
        let pso = Rc::new(ComputePso { pso: (), threads: [1; 3], binding: Some(compute) });
        list.set_compute_pipeline(&pso);
        list.set_compute_root_table(0, &heap, compute_at);
        list.dispatch(1, 1, 1).unwrap();
        list.set_graphics_pipeline(&Rc::new(()), baremetal_backend::resources::Topology::Triangles);
        list.set_graphics_binding(Some(Rc::new(graphics)));
        list.set_graphics_root_table(0, &heap, graphics_at);
        list.draw_instanced(3, 1, 0, 0).unwrap();
        let c = capture(|| {
            let _submission = Submission;
            for cmd in &list.cmds {
                h.prep(cmd, &mut Vec::new(), &mut descriptor_batch::Check::default()).unwrap();
            }
        });
        assert_eq!(
            c.past,
            Past { tables: 1, entries: 14, attempts: 14, unneeded: 0, undetermined: 14, as_data: 14 },
            "the draw reads data: {draw_reads_data}"
        );
    }
}

/// Off, the trace keeps no state for what a submission needs, during it or after (#15).
#[test]
fn the_trace_off_keeps_nothing_of_what_a_submission_needs() {
    use super::super::descriptor_trace::{Submission, needs_held, on};
    if on() {
        return; // BAREMETAL_TRACE_DESCRIPTORS is set for the whole test process.
    }
    let h = NativeHost::new(Recording::default());
    let mut slots = [0u32; 8 * 32];
    let heap = constant_views(&h, &mut slots);
    let submission = Submission;
    draw(&h, &heap, 0, &reading(2));
    super::super::descriptor_trace::heap_reads(Some(heap.start), None);
    // Asked before the submission ends, which would drop what it held.
    assert!(!needs_held());
    drop(submission);
    assert!(!needs_held());
    assert_eq!(h.backend.writes.get(), 16, "mirrored as usual");
}

#[test]
#[cfg(target_vendor = "apple")]
fn importing_heap_views_realizes_only_small_uav_only_textures() {
    use baremetal_formats::texture::{Desc, Dimension, Layout, Swizzle};
    use crate::descriptor::{self, View};
    use crate::native::{textures::TextureInfo, title::Title};

    const MIB: u64 = 1 << 20;
    for (width, height, mips, flags, limit, expected) in [
        (256, 256, 6, 4, MIB, true),
        (256, 256, 6, 4, 0, false),
        (512, 1024, 1, 4, MIB, true),
        (512, 1024, 2, 4, MIB, false),
        (256, 256, 6, 0, MIB, false),
        (256, 256, 6, 5, MIB, false),
        (256, 256, 6, 6, MIB, false),
    ] {
        let mut title = Title::new(Recording::default(), Arc::new(PoolTable::default()));
        let mut slots = [0u32; 16];
        let start = slots.as_mut_ptr() as u64;
        let key = start as usize;
        let layout = Layout::new(&Desc {
            dimension: Dimension::Tex2d, width, height, depth: 1, mips,
            element_bytes: 2, block: 1, samples: 1, swizzle: Swizzle::LINEAR,
        }).unwrap();
        title.texture_created(key, TextureInfo {
            dimension: Dimension::Tex2d, format: 57, width, height, depth_or_layers: 1,
            flags, memory: std::ptr::null(), size: layout.size as usize, layout,
        });
        // Records already in the title heap when the backend heap is first made.
        descriptor::record(start, View::Shader(key, None));
        descriptor::record(start + 32, View::Unordered(key, 0, Some([57, 4, 0, 0, 0, 0, 0, 0, 0, 0])));
        let heap = title.host.heap(HeapKind::Resource, start, 2).unwrap();
        title.mirror_heap_contents(&heap, limit);
        descriptor::forget(key);

        assert_eq!(title.host.knows(key), expected, "{width}x{height}, {mips} mips, flags {flags:#x}, limit {limit}");
        assert_eq!(heap.shown(0), expected.then_some(key));
        assert_eq!(heap.shown(1), expected.then_some(key));
    }
}

#[test]
fn register_texture_keeps_gone_entries_until_remirror_shown_rewrites_them() {
    let h = NativeHost::new(Recording::default());
    let records = [0u32; 64];
    let start = records.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 8).unwrap();
    let key = start as usize ^ 0x55aa;
    let first = Rc::new(11);
    let second = Rc::new(22);
    h.register_texture(key, &first);
    crate::descriptor::record(start + 7 * 32, crate::descriptor::View::Shader(key, None));
    assert!(h.mirror(start + 7 * 32).unwrap());
    assert_eq!(heap.heap.borrow()[&7], (11, u32::MAX));

    // Evicting clears slot 7 and moves it to `gone`; slot 7 is never inside a bound table.
    h.evict_texture(key);
    assert_eq!(heap.heap.borrow()[&7], (0, 0));
    assert_eq!(heap.shows_at(7), None);

    // Re-registering drops old stamps while preserving `gone` for `remirror_shown` (#230).
    h.register_texture(key, &second);
    assert_eq!(h.remirror_shown(key), 1);
    assert_eq!(heap.shows_at(7), Some(key));
    assert_eq!(heap.heap.borrow()[&7], (22, u32::MAX));
    crate::descriptor::forget(key);
}

#[test]
fn writable_twin_shader_views_keep_their_mips_and_swizzle() {
    use crate::descriptor::View;
    let h = NativeHost::new(Recording::default());
    h.backend.capture_details.set(true);
    let records = [0u32; 24];
    let start = records.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 3).unwrap();
    let key = start as usize;
    let desc = TextureDesc { mips: 4, ..TextureDesc::d2(Format::D32Float, 8, 8) };
    let depth = h.texture(&desc).unwrap();
    h.register_texture(key, &depth);
    h.register_depth(key, &depth, &desc);
    let mapping = (1 << 12) | 4 | (5 << 3) | (1 << 9);
    let views = [
        View::Unordered(key, 0, Some([41, 4, 0, 0, 0, 0, 0, 0, 0, 0])),
        View::Shader(key, Some([41, 4, mapping, 0, 0, 4, 0, 0, 0, 0])),
        View::Shader(key, Some([41, 4, mapping, 0, 1, 2, 0, 1.5f32.to_bits(), 0, 0])),
    ];
    for (index, view) in views.into_iter().enumerate() {
        let handle = start + index as u64 * 32;
        crate::descriptor::record(handle, view);
        assert!(h.mirror(handle).unwrap());
    }
    for (index, mips, lod) in [(1, (0, 4), 0f32), (2, (1, 2), 0.5f32)] {
        assert_eq!(heap.twin_srvs.borrow().get(&index), Some(&key));
        let detail = h.backend.capture_descriptor(&heap.heap, index).2.unwrap();
        let expected = ViewDesc {
            format: Format::R32Float, dim: None, mips, slices: (0, 1), swizzle: [4, 5, 0, 1],
        };
        assert_eq!(*detail, EntryDetail::Image(Some(expected), lod.to_bits()));
    }
    let twins = h.twins.borrow();
    let twin = twins[&key].as_ref().unwrap();
    for to_depth in [false, true] {
        let ops = twin.copy(to_depth);
        assert_eq!(ops.len(), 4);
        for (mip, op) in ops.iter().enumerate() {
            assert!(matches!(op, BlitOp::CopyDepthPlane {
                mip: level, to_texture, stencil: false, ..
            } if *level == mip && *to_texture == to_depth));
        }
    }
    crate::descriptor::forget(key);
}

#[test]
fn execute_remirrors_bindless_depth_srv_after_first_twin() {
    use crate::descriptor::View;
    let h = NativeHost::new(Recording::default());
    let q = h.backend.create_queue().unwrap();
    let records = [0u32; 64];
    let start = records.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 8).unwrap();
    let key = start as usize ^ 0x77cc;
    let desc = TextureDesc::d2(Format::D32Float, 8, 8);
    let depth = h.texture(&desc).unwrap();
    h.register_texture(key, &depth);
    h.register_depth(key, &depth, &desc);

    // Bindless slot 5 mirrors a colour SRV before any UAV creates a writable twin.
    crate::descriptor::record(start + 5 * 32, View::Shader(key, Some([41, 4, 0, 0, 0, 1, 0, 0, 0, 0])));
    assert!(h.mirror(start + 5 * 32).unwrap());
    assert_eq!(heap.heap.borrow()[&5], (*depth, u32::MAX));
    assert_eq!(heap.depth_srvs.borrow().get(&5), Some(&key));
    assert!(!heap.twin_srvs.borrow().contains_key(&5));

    // Slot 0 mirrors the first UAV, creating the twin.
    crate::descriptor::record(start, View::Unordered(key, 0, Some([41, 4, 0, 0, 0, 0, 0, 0, 0, 0])));
    assert!(h.mirror(start).unwrap());
    let twin_id = heap.heap.borrow()[&0].0;
    assert_ne!(twin_id, *depth);

    // Execute with no bound tables: `flush_twin_remirror` still updates bindless slot 5 (#230).
    let empty = NativeList::default();
    h.execute(&q, &[&empty], &[], &[]).unwrap();
    assert_eq!(heap.heap.borrow()[&5].0, twin_id);
    assert_eq!(heap.twin_srvs.borrow().get(&5), Some(&key));
    assert!(!heap.depth_srvs.borrow().contains_key(&5));
    crate::descriptor::forget(key);
}

/// Releasing a depth texture while its key is queued in `twin_remirror` must not drain the new
/// `gone` list at the next `execute`, so a texture recreated at `key` still re-mirrors (#268).
#[test]
fn releasing_a_queued_twin_remirror_preserves_gone_entries_for_recreated_texture() {
    use crate::descriptor::View;
    let h = NativeHost::new(Recording::default());
    let q = h.backend.create_queue().unwrap();
    let records = [0u32; 64];
    let start = records.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 8).unwrap();
    let key = start as usize ^ 0x77cd;
    let desc = TextureDesc::d2(Format::D32Float, 8, 8);
    let depth = h.texture(&desc).unwrap();
    h.register_texture(key, &depth);
    h.register_depth(key, &depth, &desc);

    crate::descriptor::record(start + 5 * 32, View::Shader(key, Some([41, 4, 0, 0, 0, 1, 0, 0, 0, 0])));
    assert!(h.mirror(start + 5 * 32).unwrap());
    crate::descriptor::record(start, View::Unordered(key, 0, Some([41, 4, 0, 0, 0, 0, 0, 0, 0, 0])));
    assert!(h.mirror(start).unwrap());

    // Release `key` before `execute` runs `flush_twin_remirror`: slot 5 is cleared into `gone`.
    h.release_resource(key);
    assert!(!heap.gone_of(key).is_empty());

    let empty = NativeList::default();
    h.execute(&q, &[&empty], &[], &[]).unwrap();
    assert_eq!(
        heap.gone_of(key),
        vec![0, 5],
        "flush_twin_remirror must not eat a released key's gone list"
    );

    // Recreate a depth texture at `key`: `remirror_shown` still sees slots 0 and 5 in `gone`,
    // creates `depth2`'s writable twin for slot 0's UAV, and mirrors slot 5's SRV to that twin.
    let depth2 = h.texture(&desc).unwrap();
    h.register_texture(key, &depth2);
    h.register_depth(key, &depth2, &desc);
    h.remirror_shown(key);
    let new_twin_id = heap.heap.borrow()[&0].0;
    assert_ne!(new_twin_id, 0);
    assert_ne!(new_twin_id, *depth2);
    assert_eq!(heap.shows_at(5), Some(key));
    assert_eq!(heap.heap.borrow()[&5], (new_twin_id, u32::MAX));
    crate::descriptor::forget(key);
}

/// `refresh_spans` tries a heap entry left with the null view (its buffer view's memory was not
/// mapped) again only when the mappings over that view's range changed, or the host registered
/// buffers of its own, and goes through the entries that show a span only when a span was made
/// again or went stale: a remap elsewhere, which the world makes before nearly every submission,
/// mirrors nothing and looks at no entry, a page mapped under some null views brings just those
/// back, and a page remapped under a span writes its entry again.
#[test]
fn null_view_entries_are_tried_again_only_where_their_memory_changed() {
    use crate::descriptor::View;
    use super::{SPANNED_LOOKS, SPAN_REFRESH_TRIED};
    let mut h = NativeHost::new(Recording::default());
    let records = [0u32; 128];
    let start = records.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 16).unwrap();
    let own = vec![0u8; 1 << 17];
    let own_at = (own.as_ptr() as u64 + 0xFFFF) & !0xFFFF;
    let write = |h: &mut NativeHost<Recording>, index: usize, view: View| {
        let handle = start + index as u64 * 32;
        crate::descriptor::record(handle, view);
        h.mirror(handle)
    };
    // Three views of one unmapped page and one of memory that is the host's own later.
    for i in 0..3 {
        assert!(write(&mut h, i, View::Constant(0x7000_0010 + 64 * i as u64, 64)).is_err());
    }
    assert!(write(&mut h, 3, View::Constant(own_at + 16, 64)).is_err());
    assert_eq!(heap.unmapped.borrow().len(), 4);
    // Entry 4: a view over two pages of two pools, shown through a span.
    let a = PoolInfo { id: 2, base: 0x4000_0000, len: 65536, memory_entry: None };
    let b = PoolInfo { id: 3, base: 0x4100_0000, ..a };
    let c = PoolInfo { id: 4, base: 0x4200_0000, ..a };
    h.memory.mapped(0x7100_0000, 65536, &a, 0);
    h.memory.mapped(0x7101_0000, 65536, &b, 0);
    assert!(write(&mut h, 4, View::Constant(0x7100_fff0, 64)).unwrap());
    let old_span = heap.spanned.borrow()[&4];
    h.refresh_spans();
    let tried = || SPAN_REFRESH_TRIED.with(std::cell::Cell::get);
    let looks = || SPANNED_LOOKS.with(std::cell::Cell::get);

    // A page mapped elsewhere: no null-view entry is over it.
    let pool = PoolInfo { id: 1, base: 0x3000_0000, len: 1 << 20, memory_entry: None };
    h.memory.mapped(0x5000_0000, 65536, &pool, 0);
    let (before, looked) = (tried(), looks());
    h.refresh_spans();
    assert_eq!(tried() - before, 0, "nothing changed under the null views");
    assert_eq!(looks() - looked, 0, "no span was made again or went stale");
    assert_eq!(heap.unmapped.borrow().len(), 4);

    // The page under the first three: those three, and they resolve.
    h.memory.mapped(0x7000_0000, 65536, &pool, 65536);
    let before = tried();
    h.refresh_spans();
    assert_eq!(tried() - before, 3, "the entries over the page mapped");
    assert_eq!(heap.heap.borrow()[&1], (pool.base + 65536 + 0x50, 64));
    assert_eq!(heap.unmapped.borrow().keys().copied().collect::<Vec<_>>(), [3]);

    // Memory the host registers as its own: the rest are tried at the next change, anywhere.
    h.register_own_buffer(0xC0DE, own_at, 65536);
    h.memory.mapped(0x5001_0000, 65536, &pool, 2 * 65536);
    let before = tried();
    h.refresh_spans();
    assert_eq!(tried() - before, 1, "every entry left, once the host's own buffers changed");
    assert!(heap.unmapped.borrow().is_empty(), "the view of the host's own memory resolves");

    // Another pool's page in place of the span's second: its entry is written again.
    h.memory.mapped(0x7101_0000, 65536, &c, 0);
    let (before, looked) = (tried(), looks());
    h.refresh_spans();
    assert_eq!((tried() - before, looks() - looked), (1, 1), "the entry of the stale span");
    assert_ne!(heap.spanned.borrow()[&4], old_span, "the entry shows the span made again");
    drop(own);
}

#[test]
fn pool_release_clears_pairs_mirror_cache_and_zeroed_title_views_before_unmap() {
    let mut h = NativeHost::new(Recording::default());
    h.cache_mirrors = true;
    h.fast_buffers = false;
    h.backend.capture_details.set(true);
    const PAGE: usize = 65536;
    const VA: usize = 0x23_5000_0000;
    let pool = PoolInfo { id: 88, base: 0x3000_0000, len: PAGE, memory_entry: None };
    h.memory.pool_created(&pool);
    h.memory.mapped(VA, PAGE, &pool, 0);

    let mut records = vec![0u32; 8 * 4];
    let start = records.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 4).unwrap();
    // Write the pool-offset contract pair for `pool` into `heap`'s reserved slots.
    let _ = h.memory_table(&heap).unwrap();
    h.write_pairs(&heap).unwrap();
    let pair_slot = super::addr::pair_index(heap.count as u32, 1) as usize;
    assert_eq!(heap.heap.borrow()[&pair_slot].0, pool.base, "pair 1 points at the pool");

    // Mirror slot 0 and slot 1 into `pool` (with `fast_buffers = false` so `mirror_cache` caches them).
    crate::descriptor::record(start, crate::descriptor::View::Constant(VA as u64, 64));
    crate::descriptor::record(start + 32, crate::descriptor::View::Constant(VA as u64 + 64, 64));
    assert!(h.mirror(start).unwrap());
    assert!(h.mirror(start + 32).unwrap());
    assert_eq!(h.mirror_cache.borrow().len(), 2, "mirror_cache retained both pool descriptors");

    crate::native::memory::LET_GO.with(|l| l.borrow_mut().clear());
    h.memory.pool_released(&pool);

    // Calling `forget_released` before `execute` (as `resolve`/`mirror` do) must immediately purge
    // `mirror_cache` and overwrite the released pool's pair slots with null, WITHOUT unmapping
    // the pool before `follow_title_pages` has run.
    h.forget_released();
    assert!(h.mirror_cache.borrow().is_empty(), "stale pool descriptors must leave mirror_cache on release");
    assert_eq!(heap.heap.borrow()[&pair_slot].1, 0, "released pair SRV must be overwritten with null");
    assert_eq!(heap.heap.borrow()[&(pair_slot + 1)].1, 0, "released pair UAV must be overwritten with null");
    assert!(
        crate::native::memory::LET_GO.with(|l| l.borrow().is_empty()),
        "pool must not unmap before follow_title_pages clears stale heap entries"
    );

    // Title zeroes slot 1's 12-byte record after releasing the pool so `mirror` returns `Ok(false)`.
    records[8..11].fill(0);
    h.execute(&(), &[], &[], &[]).unwrap();

    assert_eq!(heap.heap.borrow()[&0].1, 0, "slot 0 still-valid record became null view");
    assert_eq!(heap.heap.borrow()[&1], (0, 0), "slot 1 zeroed record must be cleared, not left showing the pool");
    assert_eq!(
        h.backend.details.borrow()[&(std::ptr::from_ref(&heap.heap) as usize, 1)],
        EntryDetail::Clear,
        "slot 1 must invoke clear_entry"
    );
    assert!(heap.title_views.borrow().get(&1).is_none());
    assert!(h.backend.flush_calls.get() >= 1, "dirty heaps must be flushed before unmapping the pool");
    assert!(h.backend.reclaims.get() >= 1, "completed backend queue must be drained before unmapping");
    assert_eq!(crate::native::memory::LET_GO.with(|l| l.borrow().clone()), [pool.id]);
}

#[test]
fn invalidated_title_aliases_stay_held_in_held_pools_until_gpu_work_completes() {
    let h = NativeHost::new(Recording::default());
    h.backend.work.set(Some((5, 0)));
    const PAGE: usize = 65536;
    const VA: usize = 0x23_5100_0000;
    let pool = PoolInfo { id: 89, base: 0x3100_0000, len: 2 * PAGE, memory_entry: None };
    h.memory.pool_created(&pool);
    // Two non-adjacent runs of `pool` so `title_alias` creates an alias wrap.
    h.memory.mapped(VA, PAGE, &pool, PAGE);
    h.memory.mapped(VA + PAGE, PAGE, &pool, 0);

    let alias_weak = {
        let (buf, _, _) = h.title_alias((VA + PAGE - 16) as u64, 64).expect("alias wrap");
        Rc::downgrade(&buf)
    };
    assert_eq!(h.aliases.borrow().len(), 1);
    crate::native::memory::LET_GO.with(|l| l.borrow_mut().clear());

    h.memory.pool_released(&pool);
    h.execute(&(), &[], &[], &[]).unwrap();
    assert!(h.aliases.borrow().is_empty(), "invalidated alias leaves self.aliases");
    assert!(
        alias_weak.upgrade().is_some(),
        "invalidated title_alias buffer must stay held in held_pools while work 5 is in flight"
    );
    assert!(crate::native::memory::LET_GO.with(|l| l.borrow().is_empty()));

    h.backend.work.set(Some((6, 5)));
    h.execute(&(), &[], &[], &[]).unwrap();
    assert!(alias_weak.upgrade().is_none(), "invalidated alias drops once work 5 completes");
    assert_eq!(crate::native::memory::LET_GO.with(|l| l.borrow().clone()), [pool.id]);
}

#[test]
fn releasing_an_own_buffer_clears_its_heap_entries_and_bypasses_mirror_cache() {
    for fast_buffers in [false, true] {
        let mut h = NativeHost::new(Recording::default());
        h.fast_buffers = fast_buffers;
        h.cache_mirrors = true;
        h.backend.capture_details.set(true);
        let records = vec![0u32; 8 * 4];
        let start = records.as_ptr() as u64;
        let heap = h.heap(HeapKind::Resource, start, 4).unwrap();
        let own = vec![0u8; 2 << 16];
        let own_at = (own.as_ptr() as u64 + 65535) & !65535;
        const KEY: usize = 0xBEEF_0001;
        h.register_own_buffer(KEY, own_at, 65536);

        // Slot 0: raw SRV of KEY; Slot 1: CBV by raw address into KEY; Slot 2: typed buffer SRV.
        let mut typed_srv = [0u32; 10];
        (typed_srv[0], typed_srv[1], typed_srv[6]) = (41, 1, 16); // R32_FLOAT typed buffer
        crate::descriptor::record(start, crate::descriptor::View::Shader(KEY, None));
        crate::descriptor::record(start + 32, crate::descriptor::View::Constant(own_at + 0x100, 64));
        crate::descriptor::record(start + 64, crate::descriptor::View::Shader(KEY, Some(typed_srv)));

        assert!(h.mirror(start).unwrap());
        assert!(h.mirror(start + 32).unwrap());
        assert!(h.mirror(start + 64).unwrap());
        assert!(h.mirror_cache.borrow().is_empty(), "own_buffer descriptors must never enter mirror_cache (fast_buffers={fast_buffers})");
        assert!(heap.typed_pending.borrow().contains(2));

        h.release_resource(KEY);
        assert_eq!(h.cleared(), 3, "every heap entry showing the released own_buffer must be cleared");
        for i in 0..3 {
            assert_eq!(heap.heap.borrow()[&i], (0, 0), "slot {i} must be cleared");
            assert_eq!(
                h.backend.details.borrow()[&(std::ptr::from_ref(&heap.heap) as usize, i)],
                EntryDetail::Clear,
                "slot {i} must record Clear",
            );
            assert!(heap.mirrored.borrow().get(&i).is_none(), "slot {i} stamp must be dropped");
        }
        assert!(!heap.typed_pending.borrow().contains(2), "pending typed bit must be cleared");
        assert!(h.mirror(start + 32).is_err(), "stale CBV into released own_buffer must not replay");
        drop(own);
    }
}

#[cfg(target_vendor = "apple")]
#[test]
fn own_buffer_backing_memory_waits_for_in_flight_work_and_idle_heap_flush() {
    let h = NativeHost::new(Recording::default());
    let records = vec![0u32; 8 * 4];
    let start = records.as_ptr() as u64;
    let _heap = h.heap(HeapKind::Resource, start, 4).unwrap();

    // Case A: mirrored into heap, released while GPU work 1 is in flight.
    let freed_a = Arc::new(AtomicBool::new(false));
    let raw_a = {
        let f = freed_a.clone();
        crate::resource::RawMemory::zeroed_with_drop(65536, 65536, move || f.store(true, Ordering::Release))
    };
    let addr_a = raw_a.address();
    const KEY_A: usize = 0xBEEF_0010;
    h.register_own_buffer(KEY_A, addr_a, 65536);
    h.backend.work.set(Some((1, 0)));
    crate::descriptor::record(start, crate::descriptor::View::Constant(addr_a, 64));
    assert!(h.mirror(start).unwrap());

    h.release_resource(KEY_A);
    assert_eq!(h.cleared(), 1);
    assert_eq!(h.backend.flushes.get(), 1, "release flushes the heap holding cleared own_buffer entries");
    assert!(h.defer_or_return_memory(raw_a).is_none(), "backing memory must stay held while work 1 is in flight");
    assert!(!freed_a.load(Ordering::Acquire));

    // Unrelated memory frees immediately even while KEY_A is still held in flight.
    let freed_other = Arc::new(AtomicBool::new(false));
    let raw_other = {
        let f = freed_other.clone();
        crate::resource::RawMemory::zeroed_with_drop(65536, 65536, move || f.store(true, Ordering::Release))
    };
    let returned = h.defer_or_return_memory(raw_other).expect("unrelated memory must not be deferred");
    drop(returned);
    assert!(freed_other.load(Ordering::Acquire));

    assert!(h.take_ready_memory().is_empty(), "work 1 has not finished yet");
    assert!(!freed_a.load(Ordering::Acquire));
    h.backend.work.set(Some((1, 1)));
    let ready = h.take_ready_memory();
    assert_eq!(ready.len(), 1);
    drop(ready);
    assert!(freed_a.load(Ordering::Acquire), "backing memory frees once work 1 completes");

    // Case B: slot overwritten by a pool buffer BEFORE release (leaving the old wrap in `retired_bufs`
    // on an idle heap so `take_own_entries` is empty at release time).
    let pool = PoolInfo { id: 1, base: 0x3000_0000, len: 65536, memory_entry: None };
    h.memory.mapped(0x7000_0000, 65536, &pool, 0);
    let freed_b = Arc::new(AtomicBool::new(false));
    let raw_b = {
        let f = freed_b.clone();
        crate::resource::RawMemory::zeroed_with_drop(65536, 65536, move || f.store(true, Ordering::Release))
    };
    let addr_b = raw_b.address();
    const KEY_B: usize = 0xBEEF_0011;
    h.register_own_buffer(KEY_B, addr_b, 65536);
    h.backend.work.set(Some((2, 1)));
    crate::descriptor::record(start + 32, crate::descriptor::View::Constant(addr_b, 64));
    assert!(h.mirror(start + 32).unwrap());
    // Overwrite slot 1 with a pool buffer before releasing KEY_B.
    crate::descriptor::record(start + 32, crate::descriptor::View::Constant(0x7000_0000, 64));
    assert!(h.mirror(start + 32).unwrap());

    h.release_resource(KEY_B);
    assert!(h.defer_or_return_memory(raw_b).is_none(), "overwritten retired wrap must still hold backing memory until work 2 finishes");
    assert!(!freed_b.load(Ordering::Acquire));
    h.backend.work.set(Some((2, 2)));
    let ready = h.take_ready_memory();
    assert_eq!(ready.len(), 1, "take_ready_memory must flush idle dirty heaps so overwritten wraps can release");
    drop(ready);
    assert!(freed_b.load(Ordering::Acquire));
    assert!(!has_live_own_wraps(), "all tracked wrap guards must be reclaimed");
}

#[cfg(target_vendor = "apple")]
#[test]
fn heap_memory_backing_multiple_placed_own_buffers_waits_for_every_wrap() {
    let h = NativeHost::new(Recording::default());
    let freed = Arc::new(AtomicBool::new(false));
    let raw_heap = {
        let f = freed.clone();
        crate::resource::RawMemory::zeroed_with_drop(128 << 10, 65536, move || f.store(true, Ordering::Release))
    };
    let base = raw_heap.address();
    const PLACED_1: usize = 0xBEEF_0020;
    const PLACED_2: usize = 0xBEEF_0021;
    h.register_own_buffer(PLACED_1, base, 65536);
    h.register_own_buffer(PLACED_2, base + 65536, 65536);

    // Wrap and release PLACED_1 at work mark 1, then PLACED_2 at work mark 2.
    h.backend.work.set(Some((1, 0)));
    let _ = h.resolve(base, 64).unwrap();
    h.release_resource(PLACED_1);

    h.backend.work.set(Some((2, 0)));
    let _ = h.resolve(base + 65536, 64).unwrap();
    h.release_resource(PLACED_2);

    assert!(h.defer_or_return_memory(raw_heap).is_none());
    h.backend.work.set(Some((2, 1)));
    assert!(h.take_ready_memory().is_empty(), "shared heap memory must wait for PLACED_2 at mark 2");
    assert!(!freed.load(Ordering::Acquire));

    h.backend.work.set(Some((2, 2)));
    let ready = h.take_ready_memory();
    assert_eq!(ready.len(), 1);
    drop(ready);
    assert!(freed.load(Ordering::Acquire));
}

/// `BAREMETAL_ENTRY_CACHE`: the same view ticket written to another slot answers from what was
/// kept and leaves the same entry; another pool-table generation resolves again; verify mode
/// finds nothing different.
#[test]
fn a_rewritten_ticket_hits_the_entry_cache_until_the_pool_table_changes() {
    const PAGE: usize = 65536;
    const VA: usize = 0x7300_0000;
    let pool = PoolInfo { id: 1, base: 0x1000_0000, len: 4 * PAGE, memory_entry: None };
    for mode in [EntryMode::On, EntryMode::Verify] {
        let h = NativeHost::new(Recording::default());
        h.entry_mode.set(mode);
        h.memory.mapped(VA, PAGE, &pool, 0);
        let step = NativeHost::<Recording>::step(HeapKind::Resource) as usize;
        let records = [0u32; 64];
        let start = records.as_ptr() as u64;
        let heap = h.heap(HeapKind::Resource, start, 4).unwrap();
        let mut resource = [0u32; 14];
        resource[0] = 1;
        let mut view = [0u32; 16];
        (view[1], view[6], view[8], view[10]) = (1, 64, 1, (VA + 256) as u32);
        crate::descriptor::create_placed_srv(std::ptr::null(), &resource, &view, start);
        assert!(h.mirror(start).unwrap());
        assert_eq!(h.quick_mirrored.get(), 1);
        assert_eq!(h.entry_hits.get(), 0, "the first resolution is made, not kept");
        let first = heap.heap.borrow()[&0];
        // The title writes the same ticket into slot 1.
        let at = |i: usize| start + (i * step) as u64;
        unsafe { (at(1) as *mut [u8; 12]).write_unaligned((start as *const [u8; 12]).read_unaligned()) };
        assert!(h.mirror(at(1)).unwrap());
        assert_eq!(h.entry_hits.get(), 1, "{mode:?}");
        assert_eq!(heap.heap.borrow()[&1], first);
        // Another page under the range: not answered from what was kept.
        h.memory.mapped(VA, PAGE, &pool, 2 * PAGE);
        unsafe { (at(2) as *mut [u8; 12]).write_unaligned((start as *const [u8; 12]).read_unaligned()) };
        assert!(h.mirror(at(2)).unwrap());
        assert_eq!(h.entry_hits.get(), 1, "a generation bump must resolve again");
        assert_eq!(heap.heap.borrow()[&2].0, first.0 + 2 * PAGE);
        // The new resolution is kept in turn.
        unsafe { (at(3) as *mut [u8; 12]).write_unaligned((start as *const [u8; 12]).read_unaligned()) };
        assert!(h.mirror(at(3)).unwrap());
        assert_eq!(h.entry_hits.get(), 2);
        assert_eq!(heap.heap.borrow()[&3], heap.heap.borrow()[&2]);
        assert_eq!(h.entry_missed.get(), 0, "{mode:?}");
        h.drop_heap(start);
    }
}

/// Astra A01: a dispatch's table scan reads at least `TABLE_CHECK` entries, so an unordered access
/// view in an entry the shader never declares is noted written as well. Under
/// `BAREMETAL_UAV_DECLARED_ONLY=1` only the entries the shader's metadata declares are.
#[cfg(target_vendor = "apple")]
#[test]
fn a_dispatch_notes_a_neighbour_view_its_shader_does_not_declare() {
    use super::super::textures::switch;
    use crate::descriptor::View;
    let mut slots = vec![0u32; 8 * 4];
    let start = slots.as_mut_ptr() as u64;
    crate::descriptor::record(start, View::Unordered(0x5e00_0110, 0, None));
    crate::descriptor::record(start + 32, View::Unordered(0x5e00_0120, 0, None));
    // The shader reads one entry of the table at root slot 0.
    let binding = Binding { table_entries: vec![(0, 1)], ..Binding::default() };
    for declared_only in [false, true] {
        let _on = switch::force(if declared_only { switch::UAV_DECLARED_ONLY } else { 0 });
        let mut h = NativeHost::new(Recording::default());
        (h.dense_entries, h.record_loads) = (true, true);
        let heap = h.heap(HeapKind::Resource, start, 8).unwrap();
        h.note_written(&[Some(Root::Table(heap.clone(), 0))], Some(&binding));
        let mut got = h.take_gpu_written();
        got.sort_unstable();
        if declared_only {
            assert_eq!(got, [0x5e00_0110], "only the declared entry");
        } else {
            assert_eq!(got, [0x5e00_0110, 0x5e00_0120], "the undeclared neighbour too");
        }
        // No metadata for the table: the floor as before.
        h.note_written(&[Some(Root::Table(heap.clone(), 0))], None);
        assert_eq!(h.take_gpu_written().len(), 2, "no metadata: at least TABLE_CHECK entries");
    }
    drop(slots);
}

#[cfg(target_vendor = "apple")] // reads the heap's records where the kernel says its pages are readable
#[test]
fn written_memo_matches_ordered_clone_keys_and_follows_clean_dependencies() {
    use crate::descriptor::{VIEW_LOCKS, View, record};
    use mirror_cache::PrepMode;

    let mut h = NativeHost::new(Recording::default());
    h.record_loads = true;
    h.dense_entries = true;
    let mut slots = vec![0u32; 8 * 16];
    let start = slots.as_mut_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 16).unwrap();
    assert!(h.records_readable(&heap));
    let table = (start, Rc::as_ptr(&heap).cast(), 0, 16);
    let (a, b) = (0x5e00_e110, 0x5e00_e120);
    let mut desc = [0; 14];
    desc[0] = 3;
    let mut view = [0; 16];
    view[10] = 0xa000;
    record(start, View::Unordered(a, 0, None));
    record(start + 32, View::Placed(true, desc, view));
    record(start + 64, View::Unordered(a, 0, None));
    record(start + 96, View::Shader(b, None));
    record(start + 128, View::Placed(false, desc, view));
    let capture = |host: &NativeHost<Recording>| {
        let mut keys = Vec::new();
        host.append_table_written(&heap, 0..16, &mut keys);
        keys
    };
    h.note_written_memo = PrepMode::Off;
    let old = capture(&h);
    let placed = super::super::textures::placed_key(0xa000, &desc);
    assert_eq!(old, [a, placed, a]);

    h.note_written_memo = PrepMode::On;
    let scan = |expected: &[usize], locks| {
        VIEW_LOCKS.set(0);
        assert_eq!(capture(&h), expected);
        assert_eq!(VIEW_LOCKS.get(), locks);
    };
    let mark = || h.clean_tables.mark(table, h.batch_dependencies());
    {
        let _scope = h.clean_tables.begin(true);
        mark();
        scan(&old, 1);
        scan(&old, 0);

        record(start + 64, View::Unordered(b, 0, None));
        let deps = h.batch_dependencies();
        let _ = h.mirror(start + 64);
        assert_eq!(h.batch_dependencies(), deps);
        mark();
        let updated = [a, placed, b];
        scan(&updated, 1);
        scan(&updated, 0);

        h.register_buffer(b, 0x8000, 16);
        mark();
        scan(&updated, 1);
        scan(&updated, 0);

        let pool = PoolInfo { id: 1, base: slots.as_ptr() as usize, len: slots.len() * 4, memory_entry: None };
        h.memory.mapped(0x10000, pool.len, &pool, 0);
        mark();
        scan(&updated, 1);
        scan(&updated, 0);

        h.spans_made.set(h.spans_made.get() + 1);
        mark();
        scan(&updated, 1);
        scan(&updated, 0);
    }
    {
        let _next = h.clean_tables.begin(true);
        mark();
        scan(&[a, placed, b], 1);
        // A plain descriptor store can bypass the host's invalidation hook.
        slots.copy_within(0..8, 16);
        scan(&old, 1);
        scan(&old, 0);
    }

    h.note_written_memo = PrepMode::Verify;
    let _scope = h.clean_tables.begin(true);
    h.clean_tables.mark(table, h.batch_dependencies());
    VIEW_LOCKS.set(0);
    assert_eq!(capture(&h), old);
    assert_eq!(capture(&h), old);
    // The reference decodes in place too (origin's note_written), one lock a capture.
    assert_eq!(VIEW_LOCKS.get(), 3, "verify decodes the candidate once and the reference both times");
}

#[test]
#[ignore = "CPU benchmark: run --release --ignored --nocapture"]
fn note_written_memo_command_benchmark() {
    use crate::descriptor::{View, record};
    use mirror_cache::PrepMode;
    use std::{hint::black_box, time::Instant};

    const CLEAN: usize = 96;
    const FRESH: usize = 16;
    const COMMANDS: usize = 256;
    const REPEATS: usize = 128;
    const COUNT: usize = CLEAN + FRESH * COMMANDS;
    let mut h = NativeHost::new(Recording::default());
    h.record_loads = true;
    h.dense_entries = true;
    let mut slots = vec![[0u32; 8]; COUNT];
    let start = slots.as_mut_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, COUNT).unwrap();
    assert!(h.records_readable(&heap));
    let mut desc = [0; 14];
    desc[0] = 3;
    record(start, View::Placed(false, desc, [0; 16]));
    record(start + 32, View::Unordered(0x5e00_e210, 0, None));
    let [srv, uav] = [slots[0], slots[1]];
    for (i, slot) in slots.iter_mut().enumerate() {
        *slot = if i % 29 == 0 { uav } else { srv };
    }
    let roots: Vec<_> = (0..COMMANDS)
        .map(|i| [Some(Root::Table(heap.clone(), 0)), Some(Root::Table(heap.clone(), CLEAN + i * FRESH))])
        .collect();
    let binding = Binding { table_entries: vec![(0, CLEAN), (1, FRESH)], ..Binding::default() };
    let mut measure = |mode| {
        h.note_written_memo = mode;
        let start_time = Instant::now();
        for _ in 0..REPEATS {
            let _scope = h.clean_tables.begin(true);
            h.clean_tables.mark((start, Rc::as_ptr(&heap).cast(), 0, COUNT), h.batch_dependencies());
            for root in black_box(&roots) {
                h.note_written(root, Some(&binding));
            }
        }
        let ns = start_time.elapsed().as_nanos() as f64 / (COMMANDS * REPEATS) as f64;
        assert_eq!(h.gpu_written.borrow().len(), 1);
        ns
    };
    let mut off = [0.0; 7];
    let mut on = [0.0; 7];
    for (a, b) in off.iter_mut().zip(&mut on) {
        *a = measure(PrepMode::Off);
        *b = measure(PrepMode::On);
    }
    off.sort_by(f64::total_cmp);
    on.sort_by(f64::total_cmp);
    println!("note-written memo median ns/command: off {:.1}, on {:.1}", off[3], on[3]);
    black_box(slots);
}

#[cfg(target_vendor = "apple")] // reads the heap's records where the kernel says its pages are readable
#[test]
fn note_written_fast_skips_duplicate_clean_inserts_and_tracks_epoch() {
    use crate::descriptor::{View, record};
    use super::super::command_verify::PrepMode;

    let mut h = NativeHost::new(Recording::default());
    h.record_loads = true;
    h.dense_entries = true;
    h.note_written_memo = PrepMode::On;
    h.note_written_fast = PrepMode::On;

    let mut slots = vec![[0u32; 8]; 16];
    let start = slots.as_mut_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 16).unwrap();
    assert!(h.records_readable(&heap));
    record(start, View::Unordered(0x1111_0000, 0, None));
    record(start + 32, View::Unordered(0x2222_0000, 0, None));

    let root = [Some(Root::Table(heap.clone(), 0))];
    {
        let _scope = h.clean_tables.begin(true);
        h.clean_tables.mark((start, Rc::as_ptr(&heap).cast(), 0, 16), h.batch_dependencies());
        h.note_written(&root, None);
        assert_eq!(h.gpu_written.borrow().len(), 2);

        // Drain gpu_written (bumping note_written_epoch) and verify next note_written re-populates it!
        let drained = h.take_gpu_written();
        assert_eq!(drained.len(), 2);
        assert!(h.gpu_written.borrow().is_empty());

        h.note_written(&root, None);
        assert_eq!(h.gpu_written.borrow().len(), 2);

        // Overwrite slot 1 with another UAV while clean: detected by record compare.
        record(start + 32, View::Unordered(0x3333_0000, 0, None));
        h.note_written(&root, None);
        assert!(h.gpu_written.borrow().contains(&0x3333_0000));
    }
    drop(slots);
}

#[test]
fn idle_span_buffers_prune_oldest_unreferenced_and_leave_mirror_cache() {
    let mut h = NativeHost::new(Recording::default());
    h.cache_mirrors = true;
    let pool_a = PoolInfo { id: 1, base: 0x1000_0000, len: 0x1_0000, memory_entry: None };
    let pool_b = PoolInfo { id: 2, base: 0x2000_0000, len: 0x1_0000, memory_entry: None };
    const STRIDE: u64 = 0x2_0000;
    const TOTAL: usize = super::IDLE_SPANS + 4;
    for i in 0..TOTAL {
        let va = 0x5_0000_0000usize + i * STRIDE as usize;
        h.memory.mapped(va, 0x1_0000, &pool_a, 0);
        h.memory.mapped(va + 0x1_0000, 0x1_0000, &pool_b, 0);
    }

    let mut records = vec![0u32; 8 * 2];
    let start = records.as_mut_ptr() as u64;
    let _heap = h.heap(HeapKind::Resource, start, 2).unwrap();

    // Slot 0 keeps span 0 referenced in the heap; slot 1 caches span 1 in mirror_cache then overwrites it.
    crate::descriptor::record(start, crate::descriptor::View::Constant(0x5_0000_0000, 0x2_0000));
    assert!(h.mirror(start).unwrap());
    crate::descriptor::record(start + 32, crate::descriptor::View::Constant(0x5_0000_0000 + STRIDE, 0x2_0000));
    assert!(h.mirror(start + 32).unwrap());
    let span1_weak = Rc::downgrade(&h.spans.borrow()[&((0x5_0000_0000 + STRIDE) as usize, 0x2_0000)].buf);
    crate::descriptor::record(start + 32, crate::descriptor::View::Constant(0x5_0000_0000, 0x1_0000));
    assert!(h.mirror(start + 32).unwrap());

    h.submissions.set(1);
    for i in 2..TOTAL - 1 {
        h.resolve(0x5_0000_0000 + i as u64 * STRIDE, 0x2_0000).unwrap();
    }
    // Exercise pruning with a tracked sampler-heap reference without passing a buffer
    // descriptor to the Metal sampler heap's writer.
    let sampler_records = [0u32; 8];
    let sampler_heap = h.heap(HeapKind::Sampler, sampler_records.as_ptr() as u64, 1).unwrap();
    let sampler_span = ((0x5_0000_0000 + 2 * STRIDE) as usize, STRIDE as usize);
    let sampler_version = h.spans.borrow()[&sampler_span].version;
    sampler_heap.spanned.borrow_mut().insert(0, (sampler_span, sampler_version));

    // Span TOTAL - 1 is touched in the current submission (now == 2), so it is not idle yet.
    h.submissions.set(2);
    h.resolve(0x5_0000_0000 + (TOTAL - 1) as u64 * STRIDE, 0x2_0000).unwrap();
    h.backend.work.set(Some((1, 0)));

    assert!(!h.span_prune, "idle span pruning is off by default");
    h.refresh_spans();
    assert_eq!(h.spans.borrow().len(), TOTAL, "default-off switch skips pruning");

    h.span_prune = true;
    h.refresh_spans();
    let spans = h.spans.borrow();
    assert_eq!(spans.len(), super::IDLE_SPANS);
    assert!(spans.contains_key(&(0x5_0000_0000, 0x2_0000)), "heap-shown span 0 is kept");
    assert!(spans.contains_key(&sampler_span), "sampler-heap reference keeps its span");
    assert!(!spans.contains_key(&((0x5_0000_0000 + STRIDE) as usize, 0x2_0000)), "oldest unreferenced span 1 is pruned");
    assert!(spans.contains_key(&((0x5_0000_0000 + (TOTAL - 1) as u64 * STRIDE) as usize, 0x2_0000)), "current-submission span is kept");
    drop(spans);
    assert!(span1_weak.upgrade().is_some(), "pruned span waits in retired_spans until GPU work completes");

    h.backend.work.set(Some((1, 1)));
    h.submissions.set(3);
    h.refresh_spans();
    assert!(span1_weak.upgrade().is_none(), "retired span and mirror_cache entry are released after work completes");
}

#[test]
fn a_recorded_root_view_resolves_again_after_its_range_loses_an_idle_span() {
    const START: usize = 0x5_0000_0000;
    const PAGE: usize = 0x1_0000;
    const STRIDE: usize = 2 * PAGE;
    let mut h = NativeHost::new(Recording::default());
    h.span_prune = true;
    let first = PoolInfo { id: 1, base: 0x1000_0000, len: PAGE, memory_entry: None };
    let second = PoolInfo { id: 2, base: 0x2000_0000, len: PAGE, memory_entry: None };
    for index in 0..=IDLE_SPANS {
        let va = START + index * STRIDE;
        h.memory.mapped(va, PAGE, &first, 0);
        h.memory.mapped(va + PAGE, PAGE, &second, 0);
        h.resolve(va as u64, STRIDE as u64).unwrap();
    }

    let mut list = NativeList::default();
    list.set_compute_pipeline(&Rc::new(ComputePso { pso: (), threads: [1; 3], binding: None }));
    list.set_compute_root_view(0, START as u64);
    list.dispatch(1, 1, 1).unwrap();
    let prepare = || h.prep(&list.cmds[0], &mut Vec::new(), &mut descriptor_batch::Check::default()).unwrap();
    let prepared = prepare();
    let span = Rc::downgrade(&h.spans.borrow()[&(START, STRIDE)].buf);
    assert_eq!(prepared.root.0, (first.base as u64).to_le_bytes());
    assert!(!Rc::ptr_eq(&prepared.bufs[0], &span.upgrade().unwrap()));

    h.backend.work.set(Some((1, 0)));
    h.submissions.set(1);
    h.refresh_spans();
    assert!(!h.spans.borrow().contains_key(&(START, STRIDE)));
    h.backend.work.set(Some((1, 1)));
    h.submissions.set(2);
    h.refresh_spans();
    assert!(span.upgrade().is_none());

    h.memory.mapped(START, PAGE, &second, 0);
    let prepared_again = prepare();
    assert_eq!(prepared_again.root.0, (second.base as u64).to_le_bytes());
    assert!(!Rc::ptr_eq(&prepared.bufs[0], &prepared_again.bufs[0]));
}

#[test]
fn cached_typed_mirror_replays_typed_entry_directly() {
    use crate::descriptor::View;
    let h = NativeHost::new(Recording::default());
    h.backend.capture_details.set(true);
    let records = [0u32; 32];
    let start = records.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 4).unwrap();
    let pool = PoolInfo { id: 1, base: 0x3000_0000, len: 65536, memory_entry: None };
    h.memory.mapped(0x7000_0000, pool.len, &pool, 0);
    let view = View::Constant(0, 0);
    let _ = view;
    let mut res = [0u32; 14];
    res[0] = 1;
    let mut desc = [0u32; 16];
    // R32G32B32A32_FLOAT (2) typed buffer, 8 elements.
    (desc[0], desc[1], desc[6]) = (2, 1, 8);
    (desc[10], desc[11]) = (0x7000_0000, 0);
    let typed_view = View::Placed(false, res, desc);

    // Populate slot 0 and promote to populate `c.typed` in mirror_cache.
    crate::descriptor::record(start, typed_view.clone());
    assert!(h.mirror(start).unwrap());
    let binding_typed = Binding {
        table_entries: vec![(0, 4)],
        typed_buffers: true,
        ..Binding::default()
    };
    let binding_raw = Binding {
        table_entries: vec![(0, 4)],
        typed_buffers: false,
        ..Binding::default()
    };
    h.materialize_typed_buffers(&[Some(Root::Table(heap.clone(), 0))], Some(&binding_typed), None);
    assert_eq!(h.typed_views(), 1);
    assert!(!heap.typed_pending.borrow().contains(0));

    // Replaying at slot 1 under a non-typed binding keeps lazy typed_pending contract.
    crate::descriptor::record(start + 32, typed_view.clone());
    let writes_before = h.backend.writes.get();
    h.remirror_tables(&[Some(Root::Table(heap.clone(), 1))], Some(&binding_raw));
    assert_eq!(h.backend.writes.get(), writes_before + 1);
    assert!(heap.typed_pending.borrow().contains(1));
    assert_eq!(h.typed_views(), 1);
    assert_eq!(
        h.backend.details.borrow()[&(std::ptr::from_ref(&heap.heap) as usize, 1)],
        EntryDetail::Buffer(None)
    );

    // Replaying at slot 2 under a typed binding writes `c.typed` in one pass and skips pending.
    crate::descriptor::record(start + 64, typed_view);
    let writes_before = h.backend.writes.get();
    h.remirror_tables(&[Some(Root::Table(heap.clone(), 2))], Some(&binding_typed));
    assert_eq!(h.backend.writes.get(), writes_before + 1);
    assert!(!heap.typed_pending.borrow().contains(2));
    assert_eq!(h.typed_views(), 2);
    assert_eq!(
        h.backend.details.borrow()[&(std::ptr::from_ref(&heap.heap) as usize, 2)],
        EntryDetail::Buffer(Some((Format::Rgba32Float, false)))
    );
    h.materialize_typed_buffers(&[Some(Root::Table(heap.clone(), 2))], Some(&binding_typed), None);
    assert_eq!(h.backend.writes.get(), writes_before + 1, "no second write needed");
}

#[test]
fn indexed_refresh_targets_the_bound_heap_even_when_title_addresses_overlap() {
    use crate::descriptor::{View, record};
    let h = NativeHost::new(Recording::default());
    let mut slots = [0u32; 8 * 4];
    let start = slots.as_mut_ptr() as u64;
    let first = h.heap(HeapKind::Resource, start, 4).unwrap();
    let second = h.heap(HeapKind::Resource, start, 2).unwrap();
    let key = start as usize;
    h.register_texture(key, &Rc::new(41));
    record(start + 32, View::Shader(key, None));
    assert!(h.mirror_index(&second, 1));
    assert_eq!(second.heap.borrow().get(&1).copied(), Some((41, u32::MAX)));
    assert!(!first.heap.borrow().contains_key(&1));
    assert!(!h.mirror_index(&second, 2), "the bound heap ends here");
    assert!(!first.heap.borrow().contains_key(&2));

    // A retained list can still refer to the old heap after a new one
    // is installed at the same address. Never refresh its replacement.
    h.drop_heap(start);
    let replacement = h.heap(HeapKind::Resource, start, 4).unwrap();
    h.register_texture(key, &Rc::new(42));
    assert!(!h.mirror_index(&second, 1));
    assert!(replacement.heap.borrow().is_empty());
    assert_eq!(second.heap.borrow()[&1], (41, u32::MAX));
    assert!(h.mirror_index(&replacement, 1));
    assert_eq!(replacement.heap.borrow()[&1], (42, u32::MAX));
    crate::descriptor::forget(key);
    std::hint::black_box(slots);
}

#[test]
fn overlapping_heaps_recover_only_the_evicted_texture_slot() {
    use crate::descriptor::{View, record};
    let h = NativeHost::new(Recording::default());
    let mut records = [0u32; 24];
    let start = records.as_mut_ptr() as u64;
    let first = h.heap(HeapKind::Resource, start, 3).unwrap();
    let second = h.heap(HeapKind::Resource, start + 32, 2).unwrap();
    let key = start as usize;
    h.register_texture(key, &Rc::new(41));
    record(start + 64, View::Shader(key, None));
    assert!(h.mirror_index(&second, 1));
    h.evict_texture(key);
    assert_eq!(second.heap.borrow()[&1], (0, 0));
    h.register_texture(key, &Rc::new(42));
    assert_eq!(h.remirror_shown(key), 1);
    assert_eq!(second.heap.borrow()[&1], (42, u32::MAX));
    assert!(first.heap.borrow().is_empty());
    crate::descriptor::forget(key);
    std::hint::black_box(records);
}

#[test]
fn overlapping_heaps_follow_the_remapped_buffer_slot() {
    use crate::descriptor::{View, record};
    let mut h = NativeHost::new(Recording::default());
    h.follow_pool_views = true;
    let mut records = [0u32; 24];
    let start = records.as_mut_ptr() as u64;
    let first = h.heap(HeapKind::Resource, start, 3).unwrap();
    let second = h.heap(HeapKind::Resource, start + 32, 2).unwrap();
    let pool = PoolInfo { id: 1, base: 0x1000_0000, len: 131072, memory_entry: None };
    let va = 0x7100_0000;
    h.memory.mapped(va, 65536, &pool, 0);
    record(start + 64, View::Constant(va as u64 + 64, 32));
    assert!(h.mirror_index(&second, 1));
    assert_eq!(second.heap.borrow()[&1], (pool.base + 64, 32));
    h.follow_title_pages();
    h.memory.mapped(va, 65536, &pool, 65536);
    h.follow_title_pages();
    assert_eq!(second.heap.borrow()[&1], (pool.base + 65536 + 64, 32));
    assert!(first.heap.borrow().is_empty());
    std::hint::black_box(records);
}

/// Views past the 4,096 that are tried again at every change show the pages there are as soon as
/// their first one is mapped, as the ones before them do, and not only once every page is.
#[test]
fn a_null_view_past_the_retry_list_shows_the_pages_there_are() {
    use crate::descriptor::{View, record};
    const PAGE: usize = 65536;
    let h = NativeHost::new(Recording::default());
    let records = vec![0u32; 8 * 4104];
    let start = records.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 4104).unwrap();
    let pool = PoolInfo { id: 1, base: 0x3000_0000, len: 1 << 20, memory_entry: None };
    let va = 0x7100_0000;
    for i in 0..4104usize {
        let handle = start + 32 * i as u64;
        // All but the last eight over a page that never comes.
        let at = if i < 4096 { va + 64 * PAGE } else { va + PAGE - 256 + 16 * (i - 4096) };
        record(handle, View::Constant(at as u64, 512));
        assert!(h.mirror(handle).is_err());
    }
    let shown = || (4096..4104).filter(|i| heap.heap.borrow().get(i).is_some_and(|e| e.1 == 512)).count();
    h.refresh_spans();
    assert_eq!(shown(), 0);
    h.memory.mapped(va, PAGE, &pool, 0);
    h.refresh_spans();
    h.follow_title_pages();
    assert_eq!(shown(), 8, "the first page is there, the second reads as zeros");
    std::hint::black_box(records);
}

/// A view that waits past the 4,096 and is written over by one that shows something waits no more,
/// on the general path and on the quick one: dead entries would fill the list in a long session.
#[test]
fn a_null_view_written_again_waits_no_more() {
    use crate::descriptor::{View, record};
    const PAGE: usize = 65536;
    for quick in [false, true] {
        let mut h = NativeHost::new(Recording::default());
        h.quick_run = quick_run::Switch::new(mirror_cache::PrepMode::On);
        let records = vec![0u32; 8 * 4100];
        let start = records.as_ptr() as u64;
        let heap = h.heap(HeapKind::Resource, start, 4100).unwrap();
        let pool = PoolInfo { id: 1, base: 0x3000_0000, len: 1 << 20, memory_entry: None };
        let va = 0x7100_0000;
        h.memory.mapped(va, PAGE, &pool, 0);
        for i in 0..4100u64 {
            record(start + 32 * i, View::Constant((va + 64 * PAGE) as u64, 512));
            assert!(h.mirror(start + 32 * i).is_err());
        }
        assert_eq!(heap.waiting.borrow().len(), 4);
        for i in 4096..4099usize {
            let handle = start + 32 * i as u64;
            record(handle, View::Constant((va + 256 * (i - 4096)) as u64, 256));
            if !quick {
                h.mirror(handle).unwrap();
            }
        }
        if quick {
            let binding = Binding { table_entries: vec![(0, 3)], ..Binding::default() };
            h.remirror_tables(&[Some(Root::Table(heap.clone(), 4096))], Some(&binding));
        }
        assert_eq!(heap.heap.borrow()[&4098], (pool.base + 512, 256));
        assert_eq!(heap.waiting.borrow().len(), 1, "quick: {quick}");
        std::hint::black_box(records);
    }
}

#[test]
fn overlapping_heaps_recover_the_unmapped_slot() {
    use crate::descriptor::{View, record};
    let h = NativeHost::new(Recording::default());
    let mut records = [0u32; 24];
    let start = records.as_mut_ptr() as u64;
    let first = h.heap(HeapKind::Resource, start, 3).unwrap();
    let second = h.heap(HeapKind::Resource, start + 32, 2).unwrap();
    let pool = PoolInfo { id: 1, base: 0x1000_0000, len: 65536, memory_entry: None };
    record(start + 64, View::Constant(0x7100_0040, 32));
    assert!(!h.mirror_index(&second, 1));
    assert!(second.unmapped.borrow().contains_key(&1));
    h.memory.mapped(0x7100_0000, 65536, &pool, 0);
    h.refresh_spans();
    assert_eq!(second.heap.borrow()[&1], (pool.base + 64, 32));
    assert!(second.unmapped.borrow().is_empty());
    assert!(first.heap.borrow().is_empty());
    std::hint::black_box(records);
}

#[test]
fn overlapping_heaps_uncached_table_uses_its_bound_slot() {
    use crate::descriptor::{View, record};
    let mut h = NativeHost::new(Recording::default());
    h.cache_mirrors = false;
    h.fast_buffers = false;
    let mut records = [0u32; 24];
    let start = records.as_mut_ptr() as u64;
    let first = h.heap(HeapKind::Resource, start, 3).unwrap();
    let second = h.heap(HeapKind::Resource, start + 32, 2).unwrap();
    let key = start as usize;
    h.register_texture(key, &Rc::new(42));
    record(start + 64, View::Shader(key, None));
    h.remirror_tables(&[Some(Root::Table(second.clone(), 1))], None);
    assert_eq!(second.heap.borrow().get(&1), Some(&(42, u32::MAX)));
    assert!(first.heap.borrow().is_empty());
    crate::descriptor::forget(key);
    std::hint::black_box(records);
}

#[test]
fn constant_classification_keeps_null_handling_and_both_tables() {
    let h = NativeHost::new(Recording::default());
    let resources = h.resources.borrow();
    for base in [0, 1, 0x0001_0020, 0x1234_5678_9abc, u64::MAX] {
        for len in [0, 1, 15, 16, 17, 255, 256, 257, u32::MAX] {
            let view = crate::descriptor::View::Constant(base, len);
            let result = NativeHost::<Recording>::classify(Ok(&view), &resources, base % 3 == 0);
            if base == 0 {
                assert!(matches!(result, Quick::General));
                continue;
            }
            let Quick::Buffer { addr, size, key, words } = result else {
                panic!("a non-null constant must keep its buffer");
            };
            assert_eq!((addr, size, key, words.is_constant()), (base, len, None, true));
            let [a, b, c, d] = super::super::descriptors::buffer_words(&view, |_| unreachable!()).unwrap();
            let stride = super::super::descriptors::stride_word(&view, &resources);
            assert_eq!(words.expand(addr), ([a, b, c, d, 0, 0, 0, 0], stride));
        }
    }
}

#[test]
fn single_lookup_agrees_with_separate_buffer_decodes() {
    use crate::descriptor::View;
    use super::super::descriptors::{buffer_words, registered_buffer, stride_word};
    let h = NativeHost::new(Recording::default());
    h.register_buffer(1, 0x1234_5000_0000, u64::from(u32::MAX) + 9);
    h.register_buffer(2, 0, 32);
    let texture = h.texture(&TextureDesc::d2(Format::Rgba8Unorm, 8, 8)).unwrap();
    h.register_texture(3, &texture);
    let resources = h.resources.borrow();
    let check = |v: View| {
        // The general path's, unless a structured view may be written on the quick one with a mark.
        let typed = typed_buffer(&v, &resources);
        let got = NativeHost::<Recording>::classify(Ok(&v), &resources, false);
        assert!(!got.may_be_typed());
        let got = match typed {
            Some((_, _, explicit)) => {
                let with_mark = NativeHost::<Recording>::classify(Ok(&v), &resources, true);
                let null = !matches!(decode(&v, &resources), Some(Decoded::Buffer { addr, .. }) if addr != 0);
                assert!(matches!(got, Quick::General) || null);
                assert_eq!(with_mark.may_be_typed(), !explicit && !null, "{v:?}: {with_mark:?}");
                if explicit || null { got } else { with_mark }
            }
            None => got,
        };
        match decode(&v, &resources) {
            Some(Decoded::Buffer { addr, size }) if addr != 0 && typed.is_none_or(|(_, _, explicit)| !explicit) => {
                let [a, b, c, d] = buffer_words(&v, |r| registered_buffer(&resources, r)).unwrap();
                let stride = stride_word(&v, &resources);
                let expected_key = match v {
                    View::Shader(r, _) | View::Unordered(r, 0, _) => Some(r),
                    _ => None,
                };
                let Quick::Buffer { addr: a2, size: s2, key, words } = got else {
                    panic!("lost buffer {v:?}: {got:?}");
                };
                assert!(!words.is_constant());
                assert_eq!((a2, s2, key), (addr, size, expected_key));
                assert_eq!(words.expand(addr), ([a, b, c, d, 0, 0, 0, 0], stride));
            }
            None => assert!(matches!(got, Quick::Nothing { kind, zero_words: false }
                if kind == Nothing::undecoded(&v, &resources))),
            Some(_) => assert!(matches!(got, Quick::General)),
        }
    };
    for key in 0..5 {
        check(View::Shader(key, None));
        check(View::Unordered(key, 0, None));
        check(View::Unordered(key, 9, None));
        for writable in [false, true] {
            let start = if writable { 2 } else { 4 };
            for format in [0, 2, 11, 28, 42, 43, 57, 59, 64, 199] {
                for stride in [0, 1, 4, 8, 12, 16, 32, 0x4000_0030] {
                    for flags in [0, 1, 2, 3] {
                        for (first, count) in [(0, 0), (1, 8), (7, u32::MAX), (1u64 << 32, 1)] {
                            let mut d = [0; 10];
                            d[0] = format;
                            d[1] = 1;
                            d[start] = first as u32;
                            d[start+1] = (first >> 32) as u32;
                            d[start+2] = count;
                            d[start+3] = stride;
                            d[8] = flags;
                            if writable {
                                check(View::Unordered(key, 0, Some(d)));
                                check(View::Unordered(key, 9, Some(d)));
                            } else {
                                check(View::Shader(key, Some(d)));
                            }
                            let mut res = [0; 14];
                            res[0] = 1;
                            let mut placed = [0; 16];
                            placed[..10].copy_from_slice(&d);
                            placed[11] = key as u32;
                            check(View::Placed(writable, res, placed));
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn foreign_and_empty_records_fast_path_in_classify_changes() {
    let h = NativeHost::new(Recording::default());
    let mut records = [[0u32; 8]; 4];
    let start = records.as_mut_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 4).unwrap();
    *heap.addresses.borrow_mut() = Some(Rc::new(Pages::new(&h.backend, 4 * 32).unwrap()));
    *heap.strides.borrow_mut() = Some(Rc::new(Pages::new(&h.backend, baremetal_shader::emit::HEAP_VIEWS as usize * 8).unwrap()));

    // Slot 1 has a foreign (non-vVIE) record; slot 2 has zeros (empty).
    records[1][..3].copy_from_slice(&[0xDEAD_BEEF, 7, 9]);
    let roots = [Some(Root::Table(heap.clone(), 0))];
    let binding = Binding { table_entries: vec![(0, 4)], ..Binding::default() };
    h.remirror_tables(&roots, Some(&binding));
    assert!(heap.pending_mirror.borrow().contains_key(&1));
    assert!(!heap.pending_mirror.borrow().contains_key(&2));

    // Overwriting a foreign record with another foreign record leaves zeroed side tables untouched.
    records[1][..3].copy_from_slice(&[0xCAFE_BABE, 1, 2]);
    h.remirror_tables(&roots, Some(&binding));
    assert_eq!(heap.pending_mirror.borrow().get(&1).map(|p| p.0), Some(record_at(start + 32)));
    let addresses = heap.addresses.borrow();
    // SAFETY: slot 1's 8 dwords were initialized by Pages::new.
    let addr_words = unsafe { std::slice::from_raw_parts(addresses.as_ref().unwrap().ptr().cast::<u32>().add(8), 8) };
    assert_eq!(addr_words, &[0; 8]);
}

/// With the heap kind guard a resource heap shows the host's null textures just below its null
/// buffer views (`emit`, "Heap kind guard"): a zeroed texture of one texel of each kind a shader
/// reads (2D, 2D array, 3D, and a cube view of six slices), each with its kind in the view-kind
/// words. They are made once: a second heap names the same textures.
#[test]
fn a_resource_heap_shows_a_null_texture_of_each_kind_below_its_null_buffers() {
    use baremetal_shader::emit::{NULL_BUFFER_VIEW, NULL_TEXTURE_VIEWS, VIEW_KINDS, null_texture_view};
    let h = NativeHost::new(Recording::default());
    h.backend.capture_details.set(true);
    let records = [[0u32; 8]; 6];
    let heap = h.heap(HeapKind::Resource, records.as_ptr() as u64, 3).unwrap();
    let pages = Pages::new(&h.backend, table_bytes(true)).unwrap();
    h.write_null_textures(&heap, &pages).unwrap();
    let detail = |heap: &NativeHeap<Recording>, index: usize| h.backend.details.borrow()[&(&heap.heap as *const Heap as usize, index)];
    for (n, kind) in null_textures::KINDS.into_iter().enumerate() {
        let index = null_texture_view(kind) as usize;
        assert_eq!(index, NULL_TEXTURE_VIEWS as usize + n, "in the kinds' order, from the first");
        assert!(matches!(detail(&heap, index), EntryDetail::Image(..)), "kind {kind}: a texture");
        // SAFETY: the table has a view-kind word for every index a shader computes; no GPU reads it.
        let word = unsafe { pages.ptr().cast::<u32>().add(VIEW_KINDS as usize + index).read() };
        assert_eq!(word, kind, "the entry's own kind word");
    }
    // The cube is a cube view of six slices; the others are whole textures.
    let cube = null_texture_view(baremetal_shader::emit::VIEW_KIND_CUBE) as usize;
    assert!(matches!(detail(&heap, cube), EntryDetail::Image(Some(v), _) if v.dim == Some(ViewDim::Cube) && v.slices == (0, 6)));
    assert!(matches!(detail(&heap, NULL_TEXTURE_VIEWS as usize), EntryDetail::Image(None, _)));
    // Every texel written, with zeros: six faces and the three others.
    let uploads = h.backend.take_texture_uploads();
    assert_eq!(uploads.len(), 9);
    assert!(uploads.iter().all(|&(_, level, _, zeros)| level == 0 && zeros));
    // Below the null buffer views (the unordered one is the entry before the shader view's).
    assert!(heap.heap.borrow().keys().all(|&index| (NULL_TEXTURE_VIEWS as usize..NULL_BUFFER_VIEW as usize - 1).contains(&index)));
    // Another heap: the same four, none made again.
    let (made, other_records) = (h.backend.textures.get(), [[0u32; 8]; 6]);
    let other = h.heap(HeapKind::Resource, other_records.as_ptr() as u64, 3).unwrap();
    h.write_null_textures(&other, &pages).unwrap();
    assert_eq!(h.backend.textures.get(), made);
    assert_eq!(*other.heap.borrow(), *heap.heap.borrow());
    assert!(h.backend.take_texture_uploads().is_empty());
}

/// Exercise the same ordered fallback as a paged heap with more than four active
/// mappings. Recording uses synthetic addresses and never reads the pool.
#[test]
#[ignore = "CPU benchmark: run --release --ignored --nocapture"]
fn paged_ring_mirror_benchmark() {
    use mirror_cache::PrepMode;
    use std::time::Instant;
    const N: usize = 65536;
    const PAGE: usize = 1 << 16;
    const MAPS: usize = 4096;
    for active in [1, 12, 512] {
        let mut samples = Vec::new();
        let mut h = NativeHost::new(Recording::default());
        h.quick_run = quick_run::Switch::new(PrepMode::On);
        h.pool_map_signature = PrepMode::On;
        h.entry_mode.set(EntryMode::Off);
        h.quick_buffer_cleanup = PrepMode::On;
        h.window = 4 << 20;
        let pool = PoolInfo { id: 1, base: 0x3000_0000, len: MAPS * PAGE, memory_entry: None };
        let mut regions = crate::native::regions::Regions::new(0, RUN_IDLE);
        regions.cover(pool.id, pool.len as u64, 4 << 20, &|_| true);
        h.regions = Some(RefCell::new(regions));
        for i in 0..MAPS {
            h.memory.mapped(0x7000_0000 + 2 * i * PAGE, PAGE, &pool, i * PAGE);
        }
        let mut state = 2147483647u64;
        let addrs: Vec<_> = (0..N).map(|i| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let m = ((state as usize % active) * 213) % MAPS;
            (0x7000_0000 + 2 * m * PAGE + 32 * (i % 1024), pool.base + m * PAGE + 32 * (i % 1024))
        }).collect();
        let mut records = vec![0u32; N * 8];
        let start = records.as_mut_ptr() as u64;
        for (i, &(at, _)) in addrs.iter().enumerate() {
            crate::descriptor::record(start + (i * 32) as u64, crate::descriptor::View::Constant(at as u64, 32));
        }
        for trial in 0..10 {
            let heap = h.heap(HeapKind::Resource, start, N).unwrap();
            let before = Instant::now();
            for at in (0..N).step_by(NativeHost::<Recording>::TABLE_CHECK) {
                if at % 2048 == 0 {
                    h.memory.mapped(0xC000_0000, PAGE, &pool, PAGE);
                }
                h.remirror_tables(std::hint::black_box(&[Some(Root::Table(heap.clone(), at))]), None);
            }
            if trial > 0 { samples.push(before.elapsed().as_nanos() as f64 / N as f64); }
            let entries = heap.heap.borrow();
            for (i, &(_, ptr)) in addrs.iter().enumerate() {
                assert_eq!(entries[&i], (ptr, 32));
            }
            drop(entries);
            h.drop_heap(start);
        }
        samples.sort_by(f64::total_cmp);
        println!("Paged ring active={active} median {:.1} ns/mirror, samples {samples:.1?}", samples[4]);
    }
}

/// Rebinding a ring slot must not accumulate a history of obsolete references
/// for a long-lived texture. Clears in the quick and guest paths go through of.
#[test]
fn reassigned_slots_name_only_the_current_resources() {
    for dense in [false, true] {
        let mut h = NativeHost::new(Recording::default());
        h.dense_entries = dense;
        let heap = h.heap(HeapKind::Resource, 0x7000_0000, 1024).unwrap();
        for _ in 0..4096 {
            heap.shows(12, Some(1));
            heap.shows(12, Some(2));
            heap.shows_own(8, Some(3));
            heap.shows_own(8, Some(4));
        }
        assert!(!heap.shows_texture(1));
        assert_eq!(heap.entries_of(2).len(), 1);
        assert_eq!(heap.entries_of(2), [12]);
        assert!(heap.take_own_entries(3).is_empty());
        assert_eq!(heap.take_own_entries(4), [8]);
        for i in [9, 13, 14, 8, 250, 300] {
            heap.shows(i, Some(2));
        }
        heap.images.borrow_mut().of.remove(&13);
        heap.shows(9, Some(1));
        heap.shows(8, None);
        assert_eq!(heap.take_entries(2), [12, 14, 250, 300]);
        assert_eq!(heap.take_gone(2), [12, 14, 250, 300]);
        assert!(heap.take_gone(2).is_empty());
        assert_eq!(heap.shown(9), Some(1));
        assert!(!heap.shows_texture(2));
    }
}

/// Skipping a second search for gone runs never skips a work check. New
/// slots, revived runs and a recycled slot each invalidate the membership.
#[test]
fn idle_pair_membership_tracks_runs_appends_and_slot_reuse() {
    use crate::native::addr::{PAGE, Pairs};
    let mut h = NativeHost::new(Recording::default());
    h.regions = Some(RefCell::new(crate::native::regions::Regions::new(0, RUN_IDLE)));
    let key = |pool| Pairs::region_key(pool, pool * 0x10_0000, PAGE, 0, PAGE);
    let keys = || h.contract.borrow().pairs.keys.clone();
    let pair = |pool| h.contract.borrow_mut().pairs.pair(key(pool));
    let tick = |frame| h.free_idle_pairs_at(|| frame);

    h.backend.work.set(Some((7, 6)));
    assert_eq!(pair(1), Some(1));
    tick(100);
    tick(102);
    assert_eq!(keys(), [Some(key(1))]);
    // Same run generation and epoch. The new slot still starts waiting.
    assert_eq!(pair(2), Some(2));
    tick(102);
    h.backend.work.set(Some((8, 7)));
    tick(103);
    assert_eq!(keys(), [None, Some(key(2))]);
    // The run returns before its mark can finish.
    let regions = h.regions.as_ref().unwrap();
    regions.borrow_mut().cover(2, PAGE, PAGE, &|_| true);
    tick(104);
    h.backend.work.set(Some((9, 9)));
    tick(110);
    assert_eq!(keys(), [None, Some(key(2))]);
    assert_eq!(pair(3), Some(1));
    tick(110);
    tick(112);
    assert_eq!(keys(), [None, Some(key(2))]);
    assert_eq!(pair(4), Some(1));
    tick(112);
    tick(113);
    assert_eq!(keys(), [Some(key(4)), Some(key(2))]);
    tick(114);
    assert_eq!(keys(), [None, Some(key(2))]);
    tick(115);
    regions.borrow_mut().forget(2);
    tick(116);
    h.backend.work.set(Some((11, 10)));
    tick(118);
    tick(125);
    assert_eq!(keys(), [None, Some(key(2))]);
    h.backend.work.set(Some((12, 11)));
    tick(126);
    assert_eq!(keys(), [None, None]);
    assert_eq!(h.contract.borrow().pairs.epoch, 6);
}

#[test]
fn wide_guest_view_takes_the_cpu_path_and_narrow_replacement_reclaims_the_slot() {
    use baremetal_backend::guest_descriptor::checked_words;
    use crate::descriptor::{View, record_with_guest};
    const PAGE: usize = 65536;
    const BASE: usize = 0x2800_0000;
    let mut host = NativeHost::new(Recording::default());
    host.guest_mode = PrepMode::On;
    host.guest_page_limit = 1;
    host.fast_buffers = true;
    host.dense_entries = true;
    let pool = PoolInfo { id: 10, base: 0x3800_0000, len: PAGE * 2, memory_entry: None };
    host.memory.mapped(BASE, 2 * PAGE, &pool, 0);
    let mut records = [0u32; 8];
    let heap = host.heap(HeapKind::Resource, records.as_mut_ptr() as u64, 1).unwrap();
    heap.records.set(super::super::list::Records::Owned);
    let roots = [Some(Root::Table(heap.clone(), 0))];
    let mut write = |offset: usize| {
        let at = (BASE + offset) as u64;
        record_with_guest(heap.start, View::Constant(at, PAGE as u32), false);
        let words = super::super::descriptors::constant_words(at, PAGE as u32);
        records[3..].copy_from_slice(&checked_words(words));
    };
    write(0);
    host.remirror_tables(&roots, None);
    assert!(!heap.mirrored.borrow().contains_key(&0));
    write(16);
    host.remirror_tables(&roots, None);
    assert_eq!(heap.heap.borrow()[&0], (pool.base + 16, PAGE as u32));
    assert!(heap.mirrored.borrow().contains_key(&0));
    write(PAGE);
    host.remirror_tables(&roots, None);
    assert!(!heap.mirrored.borrow().contains_key(&0));
    assert!(!heap.title_views.borrow().contains_key(&0));
    write(32);
    let ticket = record_at(heap.start);
    assert!(host.mirror_expected(heap.start, Some(ticket)).unwrap());
    assert_eq!(heap.heap.borrow()[&0], (pool.base + 32, PAGE as u32));
    std::hint::black_box(records);
}

/// `BAREMETAL_QUICK_REPLAY`: kept snapshots replayed inside a quick run leave the backend entries,
/// the side tables, the stamps and every per-slot note as the ordered path does, while the title
/// copies the same records about, maps other pages and makes its textures again.
#[test]
fn replays_inside_a_run_match_the_ordered_path_through_random_copies() {
    use crate::descriptor::View;
    const N: usize = 256;
    const A: u64 = 0x7000_0000;
    let keys: [Box<u64>; 3] = std::array::from_fn(|i| Box::new(i as u64));
    let keys = keys.each_ref().map(|b| &**b as *const u64 as usize);
    let raw = |first: u32, n: u32| View::Shader(keys[0], Some([0, 1, 0, 0, first, 0, n, 0, 1, 0]));
    let mut kept = vec![
        View::Shader(keys[0], Some([41, 1, 0, 0, 4, 0, 16, 0, 0, 0])),
        View::Shader(keys[0], Some([0, 1, 0, 0, 4, 0, 16, 4, 0, 0])),
        View::Unordered(keys[0], 0, Some([0, 1, 4, 0, 16, 16, 0, 0, 0, 0])),
        View::Unordered(keys[0], 0, Some([42, 1, 4, 0, 16, 0, 0, 0, 0, 0])),
        View::Shader(keys[1], None),
        View::Shader(keys[1], Some([29, 5, 0, 0, 2, 3, 1, 2, 0, 0])),
        View::Shader(keys[1], Some([28, 4, 0, 0, 0, u32::MAX, 0, 1.5f32.to_bits(), 0, 0])),
        View::Unordered(keys[1], 0, Some([28, 4, 1, 0, 0, 0, 0, 0, 0, 0])),
        View::Unordered(keys[2], 0, Some([41, 4, 0, 0, 0, 0, 0, 0, 0, 0])),
        View::Shader(keys[2], Some([41, 4, 0, 0, 0, 1, 0, 0, 0, 0])),
        View::Constant(0, 512),
        View::Constant(A + 0xfff0, 64), // two mappings: a span
        raw(8, 16),
        raw(64, 4),
    ];
    kept.extend((0..6).map(|i| View::Constant(A + 0x100 * i, 64)));
    let mut source = vec![0u32; kept.len() * 8];
    for (i, view) in kept.iter().enumerate() {
        crate::descriptor::record(source[i * 8..].as_mut_ptr() as u64, view.clone());
    }
    let mut records = vec![0u32; N * 8];
    let start = records.as_mut_ptr() as u64;
    let pools = [0x3000_0000usize, 0x3100_0000, 0x3200_0000]
        .map(|base| PoolInfo { id: base >> 20, base, len: 0x20000, memory_entry: None });
    let hosts = [false, true].map(|inside| {
        let mut h = NativeHost::new(Recording::default());
        (h.record_loads, h.fast_buffers, h.cache_mirrors, h.table_clean, h.sampled_replay, h.strict_sampled) = (true, true, true, true, true, true);
        h.quick_run = quick_run::Switch::new(mirror_cache::PrepMode::On);
        h.replay_in_run = inside;
        h.backend.capture_details.set(true);
        h.memory.mapped(A as usize, 0x10000, &pools[0], 0);
        h.memory.mapped(A as usize + 0x10000, 0x10000, &pools[1], 0);
        h.register_buffer(keys[0], A, 0x10000);
        h.register_texture(keys[1], &Rc::new(50));
        let depth = h.texture(&TextureDesc::d2(Format::D32FloatS8, 8, 8)).unwrap();
        h.register_texture(keys[2], &depth);
        h.register_depth(keys[2], &depth, &TextureDesc::d2(Format::D32FloatS8, 8, 8));
        let heap = h.heap(HeapKind::Resource, start, N).unwrap();
        heap.records.set(super::super::list::Records::Owned);
        h.view_addresses(&heap).unwrap();
        h.view_strides(&heap).unwrap();
        (h, heap)
    });
    let state = |(h, heap): &(NativeHost<Recording>, Rc<NativeHeap<Recording>>)| {
        let own = |p: usize| if (0x3000_0000..0x3300_0000).contains(&p) || p < 1 << 20 { p } else { 1 };
        let details = h.backend.details.borrow();
        let id = &heap.heap as *const Heap as usize;
        let typed = heap.typed_pending.borrow();
        let slots: Vec<_> = (0..N).map(|i| (
            heap.heap.borrow().get(&i).map(|&(p, n)| (own(p), n)),
            details.get(&(id, i)).copied(),
            heap.mirrored.borrow().get(&i).cloned(),
            heap.pending_mirror.borrow().get(&i).copied(),
            heap.title_views.borrow().get(&i).copied(),
            heap.spanned.borrow().get(&i).copied(),
            (typed.contains(i), typed.is_explicit(i), heap.shown(i)),
            (heap.twin_uavs.borrow().get(&i).copied(), heap.twin_srvs.borrow().get(&i).copied(), heap.depth_srvs.borrow().get(&i).copied()),
        )).collect();
        let words = |pages: &Option<Rc<Pages<Recording>>>, at: usize, n: usize| {
            // SAFETY: these are initialized dwords allocated by view_addresses / view_strides.
            unsafe { std::slice::from_raw_parts(pages.as_ref().unwrap().ptr().cast::<u32>().add(at), n) }.to_vec()
        };
        let views = baremetal_shader::emit::HEAP_VIEWS as usize;
        let strides = heap.strides.borrow();
        let tables = (words(&strides, 0, N), words(&strides, views, N), words(&heap.addresses.borrow(), 0, 8 * N));
        (slots, tables, h.backend.writes.get(), h.backend.replays.get(), h.typed_views.get(), h.resources_epoch.get())
    };
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 16) as usize
    };
    for step in 0..1200 {
        for _ in 0..next() % 48 {
            let slot = next() % N;
            match next() % 10 {
                0 => records[slot * 8..][..3].fill(0),
                1 => records[slot * 8..][..3].copy_from_slice(&[0x3f80_0000, next() as u32, 7]),
                _ => {
                    let from = next() % kept.len();
                    let bytes: [u32; 3] = source[from * 8..][..3].try_into().unwrap();
                    records[slot * 8..][..3].copy_from_slice(&bytes);
                }
            }
        }
        let event = next() % 24;
        let texture = Rc::new(next() % 50 + 100);
        let first = next() % (N - 64);
        let binding = Binding { table_entries: vec![(0, 64)], typed_buffers: next().is_multiple_of(2), ..Binding::default() };
        for (h, heap) in &hosts {
            match event {
                0 => h.memory.mapped(A as usize, 0x10000, &pools[step % 3], 0),
                1 => h.memory.mapped(A as usize + 0x10000, 0x10000, &pools[step % 3], 0x10000),
                2 => h.memory.mapped(A as usize + 0x200_0000, 0x10000, &pools[2], 0),
                3 => h.register_texture(keys[1], &texture),
                4 => h.refresh_spans(),
                _ => {}
            }
            let root = [Some(Root::Table(heap.clone(), first))];
            let _tables = h.clean_tables.begin(h.table_clean);
            h.remirror_tables(&root, Some(&binding));
            h.materialize_typed_buffers(&root, Some(&binding), Some(heap));
        }
        assert_eq!(state(&hosts[1]), state(&hosts[0]), "step {step}, event {event}");
    }
    assert_eq!(hosts[0].0.replayed_in_run.get(), 0);
    let (inside, all) = (hosts[1].0.replayed_in_run.get(), hosts[1].0.backend.replays.get());
    assert!(inside > 2_000 && inside * 2 > all, "{inside} of {all} replays were made inside a run");
    for key in keys { crate::descriptor::forget(key); }
}

/// `BAREMETAL_POOL_PAGES_CARRY`: views resolved through the index of title pages while the title
/// maps, unmaps and releases pages under some of them show what the ordered path shows, and what
/// the pool table says now.
#[test]
fn carried_title_pages_match_the_ordered_path_through_random_remaps() {
    use mirror_cache::PrepMode;
    const N: usize = 512;
    const PAGE: usize = 1 << 16;
    const PAGES: usize = 96;
    const VA: usize = 0x7000_0000;
    let mut records = vec![0u32; N * 8];
    let start = records.as_mut_ptr() as u64;
    let pool = |id: usize, base: usize| PoolInfo { id, base, len: 128 * PAGE, memory_entry: None };
    let hosts = [(PrepMode::Off, false), (PrepMode::On, false), (PrepMode::On, true)].map(|(mode, carry)| {
        let mut h = NativeHost::new(Recording::default());
        h.quick_run = quick_run::Switch::new(mode);
        h.pool_map_signature = PrepMode::On;
        h.entry_mode.set(EntryMode::Off);
        h.quick_buffer_cleanup = PrepMode::On;
        h.window = 4 << 20;
        h.carry_pages = carry;
        let mut regions = crate::native::regions::Regions::new(0, RUN_IDLE);
        for id in [1, 2] { regions.cover(id, (128 * PAGE) as u64, 4 << 20, &|_| true); }
        h.regions = Some(RefCell::new(regions));
        h
    });
    let mut bases = [0x3000_0000usize, 0x4000_0000];
    let mut at: [Option<(usize, usize)>; PAGES] = std::array::from_fn(|i| Some((i % 2, i)));
    for h in &hosts {
        for (i, m) in at.iter().enumerate() {
            let (id, page) = m.unwrap();
            h.memory.mapped(VA + i * PAGE, PAGE, &pool(id + 1, bases[id]), page * PAGE);
        }
    }
    let heaps = hosts.each_ref().map(|h| h.heap(HeapKind::Resource, start, N).unwrap());
    let mut seed = 0x1234_5678_9abc_def1u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 16) as usize
    };
    let mut views: Vec<Option<(usize, usize)>> = vec![None; N];
    for step in 0..1500 {
        match next() % 12 {
            0 => {
                let i = next() % PAGES;
                at[i] = None;
                for h in &hosts { h.memory.unmapped(VA + i * PAGE, PAGE); }
            }
            1 if next().is_multiple_of(8) => {
                // The pool goes, and one of its number comes back elsewhere.
                let id = next() % 2;
                for h in &hosts { h.memory.pool_released(&pool(id + 1, bases[id])); }
                at.iter_mut().filter(|m| m.is_some_and(|m| m.0 == id)).for_each(|m| *m = None);
                bases[id] = 0x3000_0000 + 0x100_0000 * (1 + next() % 64);
            }
            2..=7 => {
                let (first, n) = (next() % PAGES, 1 + next() % 4);
                for i in first..PAGES.min(first + n) {
                    let (id, page) = (next() % 2, next() % 128);
                    at[i] = Some((id, page));
                    for h in &hosts { h.memory.mapped(VA + i * PAGE, PAGE, &pool(id + 1, bases[id]), page * PAGE); }
                }
            }
            _ => {}
        }
        let first = 16 * (next() % (N / 16));
        for slot in first..first + 16 {
            let (page, off) = (next() % PAGES, 256 * (next() % 255));
            views[slot] = Some((page, off));
            crate::descriptor::record(start + (slot * 32) as u64, crate::descriptor::View::Constant((VA + page * PAGE + off) as u64, 64));
        }
        for (h, heap) in hosts.iter().zip(&heaps) {
            h.execute(&(), &[], &[], &[]).unwrap();
            for table in [first, 16 * (step % (N / 16))] {
                h.remirror_tables(&[Some(Root::Table(heap.clone(), table))], None);
            }
        }
        let shown = heaps.each_ref().map(|heap| heap.heap.borrow());
        let title = heaps.each_ref().map(|heap| heap.title_views.borrow());
        for slot in first..first + 16 {
            let (page, off) = views[slot].unwrap();
            if let Some((id, p)) = at[page] {
                assert_eq!(shown[0].get(&slot), Some(&(bases[id] + p * PAGE + off, 64)), "step {step} slot {slot}");
            }
        }
        for i in 1..hosts.len() {
            for slot in 0..N {
                assert_eq!(title[i].get(&slot), title[0].get(&slot), "step {step} slot {slot} host {i}");
                if views[slot].is_some_and(|(page, _)| at[page].is_some()) {
                    assert_eq!(shown[i].get(&slot), shown[0].get(&slot), "step {step} slot {slot} host {i}");
                }
            }
        }
    }
    let hits = hosts.each_ref().map(|h| h.page_hits.get());
    assert!(hits[2] > hits[1] + 2_000, "carried pages served {} views, {} without", hits[2], hits[1]);
}

impl NativeHost<Recording> {
    pub(in crate::native) fn mr_set(&mut self, keep: crate::native::command_verify::PrepMode) {
        (self.mirror_keep, self.strict_sampled, self.sampled_replay) = (keep, true, true);
    }

    pub(in crate::native) fn mr_different(&self) -> (u64, u64) {
        let c = self.mirror_compared.get();
        (c.same, c.different)
    }
}
