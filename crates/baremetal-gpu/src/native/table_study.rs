//! A frame's descriptor tables as the phone's counters show them (build 2141, prison yard):
//! 8,300 commands in 18 submissions, nearly each with a fresh table of about 8 entries out of a
//! ring, beside large tables many commands share. Of 65,000 entries read a frame about 11,000 are
//! constant buffers, 19,000 plain buffer views, 14,000 bytes that are no view, 17,000 views with a
//! kept snapshot. The frame study of the notes binds 136 tables over and over and shows none of it.
//!
//! `BAREMETAL_STUDY_TYPED=1`: every second command is of a program with typed buffers that opens one
//! of its entries so, and a sixth of the placed views are structured ones of 4, 8 and 16 bytes, some
//! 1,900 a frame (that build: 1,970 a frame through the general path, 1,540 asked for a texture).
//! `BAREMETAL_STUDY_PROFILE=<file>`: the addresses this thread was at, a thousand times a second.
use super::mirror_tests::{Flat, Recording};
use super::*;
use crate::descriptor::View;
use crate::native::memory::{PoolInfo, PoolObserver};
use baremetal_backend::resources::Topology;
use std::time::Instant;

const SUBMITS: usize = 18;
const COMMANDS: usize = 8_300;
const RING: usize = 1 << 19;
const SHARED: usize = 40;
const SHARED_WIDTH: usize = 96;
const PAGE: usize = 65536;
const POOL: usize = 32 << 20;
const PAGES: usize = 4096;
const VA: usize = 0x2000_0000;
const FAR: usize = 0x8000_0000;
const BUFFERS: usize = 600;
const TEXTURES: usize = 1_500;

pub(super) struct Random(pub u64);
impl Random {
    pub fn next(&mut self) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize
    }
}

#[cfg(windows)]
pub(super) mod sampler {
    use std::ffi::c_void;
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
        fn OpenThread(access: u32, inherit: i32, id: u32) -> *mut c_void;
        fn SuspendThread(t: *mut c_void) -> u32;
        fn ResumeThread(t: *mut c_void) -> u32;
        fn GetThreadContext(t: *mut c_void, c: *mut c_void) -> i32;
        fn GetModuleHandleW(name: *const u16) -> *mut c_void;
        fn RtlLookupFunctionEntry(pc: u64, base: *mut u64, history: *mut c_void) -> *mut c_void;
        fn RtlVirtualUnwind(kind: u32, base: u64, pc: u64, entry: *mut c_void, c: *mut c_void, data: *mut *mut c_void, frame: *mut u64, pointers: *mut c_void) -> *mut c_void;
    }
    #[repr(align(16))]
    struct Context([u8; 1232]);
    const FRAMES: usize = 24;
    pub struct Sampler { on: Arc<AtomicBool>, stop: Arc<AtomicBool>, thread: Option<std::thread::JoinHandle<Vec<[u64; FRAMES]>>>, path: String }
    impl Sampler {
        pub fn start(path: String) -> Self {
            let (on, stop) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
            // SAFETY: plain queries of this process.
            let (id, base) = unsafe { (GetCurrentThreadId(), GetModuleHandleW(std::ptr::null()) as u64) };
            let (on2, stop2) = (on.clone(), stop.clone());
            let thread = std::thread::spawn(move || {
                let mut seen = Vec::with_capacity(1 << 16);
                // SAFETY: the thread outlives this one (`drop` joins it); only its context is read,
                // and nothing is allocated while it is stopped.
                let t = unsafe { OpenThread(0x2 | 0x8 | 0x40, 0, id) };
                while !stop2.load(Ordering::Relaxed) && seen.len() < 1 << 16 {
                    std::thread::sleep(std::time::Duration::from_micros(500));
                    if !on2.load(Ordering::Relaxed) { continue; }
                    let mut c = Context([0; 1232]);
                    c.0[0x30..0x34].copy_from_slice(&0x0010_000Bu32.to_le_bytes()); // CONTEXT_FULL
                    let mut stack = [0u64; FRAMES];
                    let at = |c: &Context, o: usize| u64::from_le_bytes(c.0[o..o + 8].try_into().unwrap());
                    // SAFETY: as above; the walk reads the stopped thread's stack by its unwind tables.
                    unsafe {
                        SuspendThread(t);
                        if GetThreadContext(t, (&raw mut c).cast()) != 0 {
                            for frame in &mut stack {
                                let pc = at(&c, 0xF8);
                                if pc == 0 { break; }
                                *frame = pc.wrapping_sub(base);
                                let (mut image, mut data, mut sp) = (0, std::ptr::null_mut(), 0);
                                let entry = RtlLookupFunctionEntry(pc, &mut image, std::ptr::null_mut());
                                if entry.is_null() { break; }
                                RtlVirtualUnwind(0, image, pc, entry, (&raw mut c).cast(), &mut data, &mut sp, std::ptr::null_mut());
                            }
                        }
                        ResumeThread(t);
                    }
                    seen.push(stack);
                }
                seen
            });
            Self { on, stop, thread: Some(thread), path }
        }
        pub fn on(&self, on: bool) { self.on.store(on, Ordering::Relaxed); }
    }
    impl Drop for Sampler {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            let seen = self.thread.take().unwrap().join().unwrap();
            std::fs::write(&self.path, seen.iter().map(|s| s.iter().take_while(|a| **a != 0).map(|a| format!("{a:#x} ")).collect::<String>() + "\n").collect::<String>()).unwrap();
        }
    }
}

#[test]
#[ignore = "standalone comparison: run --release --ignored --nocapture"]
fn fresh_tables_study() {
    #[cfg(windows)]
    let sampler = std::env::var("BAREMETAL_STUDY_PROFILE").ok().map(sampler::Sampler::start);
    let number = |name: &str, or: usize| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(or);
    let (warm, frames) = (number("BAREMETAL_STUDY_WARM", 9), number("BAREMETAL_STUDY_FRAMES", 5));
    let n = SHARED * SHARED_WIDTH + RING;
    let mut backing = vec![0u8; POOL + PAGE];
    let base = (backing.as_mut_ptr() as usize).next_multiple_of(PAGE);
    let info = PoolInfo { id: 1, base, len: POOL, memory_entry: None };
    let mut records = vec![0u32; n * 8];
    let start = records.as_mut_ptr() as u64;
    let h = NativeHost::new(Recording::default());
    // The host keeps entries of its own past the title's.
    h.backend.flat.replace(Some(vec![Flat::default(); (n + 4096).max(baremetal_shader::emit::HEAP_VIEWS as usize + 4096)]));
    h.backend.complete_on_submit.set(true);
    h.backend.work.set(Some((0, 0)));
    for i in 0..PAGES {
        h.memory.mapped(VA + i * PAGE, PAGE, &info, i * PAGE % POOL);
        h.memory.mapped(FAR + i * PAGE, PAGE, &info, i * PAGE % POOL);
    }
    h.live.as_ref().unwrap().mark(info.id, base, POOL as u64, 0, POOL as u64);
    let resource = |i: usize| 0x5000_0000 + i * 16;
    for i in 0..BUFFERS {
        h.register_buffer(resource(i), (VA + (i * 7 % PAGES) * PAGE) as u64, PAGE as u64);
    }
    for i in 0..TEXTURES {
        let texture = h.texture(&TextureDesc::d2(Format::Rgba8Unorm, 8, 8)).unwrap();
        h.register_texture(resource(BUFFERS + i), &texture);
    }
    let heap = h.heap(HeapKind::Resource, start, n).unwrap();
    heap.records.set(super::super::list::Records::Owned);
    assert!(h.quick_mirrors(&heap));
    h.view_strides(&heap).unwrap();
    h.view_addresses(&heap).unwrap();

    // The words of a record, by its view; the title copies them into the ring.
    let mut scratch = [0u32; 8];
    let mut words = |view: View| {
        crate::descriptor::record(scratch.as_mut_ptr() as u64, view);
        // SAFETY: just written there.
        unsafe { std::ptr::read_volatile(&raw const scratch) }
    };
    // Few pages hold most views: with the index of 128 pages the recorded build had, this spread
    // looks for as many mappings a frame as the phone did (about a quarter of the buffer views).
    let mut total = 0f64;
    let weights: Vec<f64> = (0..PAGES).map(|i| { total += (i as f64 + 1.0).powf(-1.3); total }).collect();
    let page = |r: usize| weights.partition_point(|w| *w < (r & 0xFFFF_FFFF) as f64 / 4294967296.0 * total).min(PAGES - 1) * 2741 % PAGES;
    let place = |r: usize| VA + page(r) * PAGE + (r >> 32) % (PAGE - 8192) / 256 * 256;
    let constant = |at: usize| View::Constant(place(at) as u64, 256);
    let shader = |r: usize, first: usize, count: u32, stride: u32, format: u32| {
        let mut d = [0u32; 10];
        (d[0], d[1], d[4], d[6], d[7]) = (format, 1, first as u32, count, stride);
        View::Shader(resource(r), Some(d))
    };
    let placed = |at: usize| {
        let (mut res, mut d) = ([0; 14], [0; 16]);
        let address = place(at) as u64;
        res[0] = 1;
        (d[1], d[6], d[7], d[10], d[11]) = (1, 64, 48, address as u32, (address >> 32) as u32);
        View::Placed(false, res, d)
    };
    let structured = |r: usize, at: usize| {
        let (mut res, mut d) = ([0; 14], [0; 16]);
        let address = place(at) as u64;
        res[0] = 1;
        (d[1], d[6], d[7], d[10], d[11]) = (1, 64, 4 << (r % 3), address as u32, (address >> 32) as u32);
        View::Placed(false, res, d)
    };
    let mut random = Random(0x243f_6a88_85a3_08d3);
    let textures: Vec<_> = (0..TEXTURES).map(|i| words(View::Shader(resource(BUFFERS + i), None))).collect();
    let typed: Vec<_> = (0..800).map(|i| words(shader(i % BUFFERS, i * 64, 64, 0, 41))).collect();
    let mut constants: Vec<_> = (0..1_600).map(|_| words(constant(random.next()))).collect();
    let mut placeds: Vec<_> = (0..4_000).map(|_| words(placed(random.next()))).collect();
    let mut shaders: Vec<_> = (0..3_000).map(|_| words(shader(page(random.next()) % BUFFERS, random.next() % 1000, 16, 48, 0))).collect();

    let small = number("BAREMETAL_STUDY_TYPED", 0) != 0;
    let mut smalls: Vec<_> = (0..if small { 2_400 } else { 0 }).map(|_| words(structured(random.next(), random.next()))).collect();

    let color = {
        let mut desc = TextureDesc::d2(Format::Rgba8Unorm, 8, 8);
        desc.render_target = true;
        h.texture(&desc).unwrap()
    };
    // Of each fresh table the shader names four entries; what follows may be anything.
    let mut binding = super::mirror_tests::reading(4);
    binding.table_entries = vec![(0, 4), (1, SHARED_WIDTH)];
    let mut opens = super::super::typed_entries::TypedEntries::default();
    assert!(opens.add(0, 1));
    let typed_binding = Binding { typed_buffers: true, typed_entries: Some(opens), ..binding.clone() };
    let [compute, typed_compute] =
        [&binding, &typed_binding].map(|b| Rc::new(ComputePso { pso: (), threads: [1; 3], binding: Some(b.clone()) }));
    let (graphics, binding, typed_binding) = (Rc::new(()), Rc::new(binding), Rc::new(typed_binding));
    let fence = Cell::new(0u64);
    let mut signal = 0;
    let mut at = 0;
    let mut times = Vec::new();
    let mut digest = 0u64;
    let put = |records: &mut Vec<u32>, slot: usize, w: [u32; 8]| {
        // As the title writes them: plain stores.
        for (i, w) in w.into_iter().enumerate() {
            // SAFETY: in bounds of `records`.
            unsafe { std::ptr::write_volatile(&raw mut records[slot * 8 + i], w) };
        }
    };
    for frame in 0..warm + frames {
        // Half the views of a frame are new ones.
        for (list, k) in [(&mut constants, 0), (&mut placeds, 1), (&mut shaders, 2), (&mut smalls, 3)] {
            let half = list.len() / 2;
            for i in 0..half {
                let view = match k {
                    0 => constant(random.next()),
                    1 => placed(random.next()),
                    2 => shader(page(random.next()) % BUFFERS, random.next() % 1000, 16, 48, 0),
                    _ => structured(random.next(), random.next()),
                };
                list[(frame % 2) * half + i] = words(view);
            }
        }
        let mut ns = 0u128;
        for part in 0..SUBMITS {
            let mut list = NativeList::default();
            list.set_heaps(Some(&heap), None);
            list.set_render_targets(std::slice::from_ref(&color), None);
            list.set_graphics_pipeline(&graphics, Topology::Triangles);
            list.set_graphics_binding(Some(binding.clone()));
            list.set_compute_pipeline(&compute);
            for s in 0..SHARED {
                if (s + part) % 7 == 0 {
                    for i in 0..4 {
                        put(&mut records, s * SHARED_WIDTH + i * 11, textures[random.next() % TEXTURES]);
                    }
                }
            }
            for c in COMMANDS * part / SUBMITS..COMMANDS * (part + 1) / SUBMITS {
                let width = 5 + random.next() % 6;
                if at + width + SHARED_WIDTH > RING { at = 0; }
                let table = SHARED * SHARED_WIDTH + at;
                at += width;
                for i in 0..width {
                    let r = random.next();
                    let k = match r % 65 { 31..47 if i < 4 => 11 + r / 65 % 20, k => k };
                    // A submission's textures are few and come again; the next one's are others.
                    let w = match k {
                        0..11 => constants[r / 65 % constants.len()],
                        11..23 if small && r / 65 % 6 == 0 => smalls[r / 390 % smalls.len()],
                        11..23 => placeds[r / 65 % placeds.len()],
                        23..31 => shaders[r / 65 % shaders.len()],
                        31..45 => [0x0bad_0000 + (r / 65 % 3) as u32, 7, (table + i) as u32 / 3, 0, 0, 0, 0, 0],
                        45..47 => [0; 8],
                        47..60 => textures[(part * 83 + r / 65 % 130) % TEXTURES],
                        _ => typed[(part * 44 + r / 65 % 50) % typed.len()],
                    };
                    put(&mut records, table + i, w);
                }
                let shared = random.next() % SHARED * SHARED_WIDTH;
                if small {
                    let typed = c % 2 != 0;
                    list.set_graphics_binding(Some(if typed { &typed_binding } else { &binding }.clone()));
                    list.set_compute_pipeline(if typed { &typed_compute } else { &compute });
                }
                if c % 8 < 3 {
                    list.set_compute_root_table(0, &heap, table);
                    list.set_compute_root_table(1, &heap, shared);
                    list.dispatch((c + 1) as u32, 1, 1).unwrap();
                } else {
                    list.set_graphics_root_table(0, &heap, table);
                    list.set_graphics_root_table(1, &heap, shared);
                    list.draw_instanced(3, 1, c as u32, 0).unwrap();
                }
            }
            // The title streams: pages far from the views before a third of the submissions, a
            // page under some of them once a frame.
            if part % 3 == 1 {
                for _ in 0..3 {
                    let to = random.next() % (POOL / PAGE) * PAGE;
                    h.memory.mapped(FAR + random.next() % PAGES * PAGE, PAGE, &info, to);
                }
            }
            if part == 7 {
                let to = random.next() % (POOL / PAGE) * PAGE;
                h.memory.mapped(VA + random.next() % PAGES * PAGE, PAGE, &info, to);
            }
            signal += 1;
            h.backend.work.set(Some((signal, signal - 1)));
            #[cfg(windows)]
            if let Some(s) = &sampler { s.on(frame >= warm); }
            let before = Instant::now();
            h.execute(&(), &[&list], &[], &[(&fence, signal)]).unwrap();
            ns += before.elapsed().as_nanos();
            #[cfg(windows)]
            if let Some(s) = &sampler { s.on(false); }
            assert_eq!(fence.get(), signal);
        }
        if frame >= warm { times.push(ns); }
        // What the frame's tables show, by content.
        for (i, e) in h.backend.flat.borrow().as_ref().unwrap()[..n].iter().enumerate() {
            let first = e.0[0];
            let place = if (base as u64..(base + POOL) as u64).contains(&first) {
                first - base as u64
            } else {
                // A buffer of the host's own lies elsewhere in each run.
                1 << 40 | if first < 1 << 20 { first } else { 1 << 20 }
            };
            digest = digest.rotate_left(11).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ place ^ (i as u64) << 32 ^ e.0[2];
        }
    }
    // SAFETY: both tables hold these words an entry of the heap, made whole.
    unsafe {
        let addresses = heap.addresses.borrow();
        let strides = heap.strides.borrow();
        for w in std::slice::from_raw_parts(addresses.as_ref().unwrap().ptr().cast::<u32>(), 8 * n)
            .iter()
            .chain(std::slice::from_raw_parts(strides.as_ref().unwrap().ptr().cast::<u32>(), n))
        {
            digest = digest.rotate_left(11).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ u64::from(*w);
        }
    }
    let quick = h.quick_mirrored.get();
    let writes = h.backend.writes.get();
    let followed = heap.title_views.borrow().len();
    let list = times.iter().map(u128::to_string).collect::<Vec<_>>().join(",");
    let typed = h.typed_views();
    println!("RESULT {{\"found\":{},\"ns\":[{list}],\"digest\":\"{digest:016x}\",\"writes\":{writes},\"quick\":{quick},\"followed\":{followed},\"typed\":{typed}}}", h.page_hits.get());
    h.drop_heap(start);
    std::hint::black_box(&backing);
}
