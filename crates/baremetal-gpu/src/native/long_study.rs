//! What stays allocated of a game that goes on: the live bytes and blocks after 100, 1,000 and
//! 4,000 frames, and who asked for what grew in between.
//!
//! A replay of one and the same frame hides growth: each map holds its keys after the first. Here
//! no frame is like the one before, as in the title: new views (a record is a ticket that never
//! comes back), textures, placed textures and buffers that come and go, title memory mapped elsewhere,
//! streaming memory at addresses never used before, pools that are made and released, signals that
//! count up, tables that move on through the heap. What the frame needs at one time stays the same, so
//! what is live must settle.
//!
//! `cargo test --release -p baremetal-gpu --lib long_study -- --ignored --nocapture --test-threads=1`
//! with the settings of the phone; `LONG_STUDY_FRAMES=100,1000,4000`, and `LONG_STUDY_WITHOUT`
//! leaves kinds of change out: any of `views textures placed buffers maps pools signals heaps writes`.
use super::*;
use crate::descriptor::View;
use crate::native::textures::{TextureInfo, placed_key};
use crate::native::title::{Title, Wait};
use baremetal_backend::resources::Topology;
use baremetal_formats::texture::{Desc, Dimension, Layout, Swizzle};

/// The system's allocator; while [`live::on`], every block that is live is known with its call stack.
pub(super) mod live {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::backtrace::Backtrace;
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

    pub struct Counting;
    static ON: AtomicBool = AtomicBool::new(false);
    thread_local!(static INSIDE: Cell<bool> = const { Cell::new(false) });
    static STATE: Mutex<Option<State>> = Mutex::new(None);

    #[derive(Default)]
    struct State {
        blocks: HashMap<usize, (u32, usize)>,
        sites: Vec<Site>,
        by_stack: HashMap<u64, u32>,
    }
    pub struct Site {
        pub blocks: i64,
        pub bytes: i64,
        pub stack: Backtrace,
    }

    #[cfg(windows)]
    fn stack() -> u64 {
        #[link(name = "ntdll")]
        unsafe extern "system" {
            fn RtlCaptureStackBackTrace(skip: u32, count: u32, frames: *mut usize, hash: *mut u32) -> u16;
        }
        let mut frames = [0usize; 24];
        // SAFETY: twenty-four frames fit.
        let n = unsafe { RtlCaptureStackBackTrace(3, 24, frames.as_mut_ptr(), std::ptr::null_mut()) } as usize;
        frames[..n].iter().fold(0, |h: u64, &f| (h.rotate_left(7) ^ f as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
    }
    #[cfg(not(windows))]
    fn stack() -> u64 {
        0
    }

    fn with(f: impl FnOnce(&mut State)) {
        if INSIDE.try_with(|i| i.replace(true)).unwrap_or(true) {
            return;
        }
        if let Some(state) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            f(state);
        }
        INSIDE.with(|i| i.set(false));
    }
    #[inline(never)]
    fn came(p: *mut u8, bytes: usize) {
        if p.is_null() || INSIDE.try_with(Cell::get).unwrap_or(true) {
            return;
        }
        let stack = stack();
        with(|s| {
            let site = *s.by_stack.entry(stack).or_insert_with(|| {
                s.sites.push(Site { blocks: 0, bytes: 0, stack: Backtrace::force_capture() });
                s.sites.len() as u32 - 1
            });
            s.sites[site as usize].blocks += 1;
            s.sites[site as usize].bytes += bytes as i64;
            s.blocks.insert(p as usize, (site, bytes));
        });
    }
    fn went(p: *mut u8) {
        with(|s| {
            if let Some((site, bytes)) = s.blocks.remove(&(p as usize)) {
                s.sites[site as usize].blocks -= 1;
                s.sites[site as usize].bytes -= bytes as i64;
            }
        });
    }
    // SAFETY: the system's allocator, asked as it is.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, l: Layout) -> *mut u8 {
            let p = unsafe { System.alloc(l) };
            if ON.load(Relaxed) { came(p, l.size()); }
            p
        }
        unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
            let p = unsafe { System.alloc_zeroed(l) };
            if ON.load(Relaxed) { came(p, l.size()); }
            p
        }
        unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
            if ON.load(Relaxed) { went(p); }
            unsafe { System.dealloc(p, l) }
        }
        unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
            if ON.load(Relaxed) { went(p); }
            let q = unsafe { System.realloc(p, l, n) };
            if ON.load(Relaxed) { came(q, n); }
            q
        }
    }

    pub fn start() {
        *STATE.lock().unwrap() = Some(State::default());
        ON.store(true, Relaxed);
    }
    /// Live bytes and blocks by site, as they are now.
    pub fn now() -> Vec<(i64, i64)> {
        let mut out = Vec::new();
        with(|s| out = s.sites.iter().map(|s| (s.bytes, s.blocks)).collect());
        out
    }
    pub fn stop() -> Vec<Site> {
        ON.store(false, Relaxed);
        STATE.lock().unwrap().take().unwrap().sites
    }
    /// The functions of ours a block was asked through, the innermost first.
    pub fn ours(stack: &Backtrace, most: usize) -> String {
        let text = stack.to_string();
        let lines: Vec<&str> = text.lines().map(str::trim).collect();
        let mut out = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            let Some((n, name)) = l.split_once(": ") else { continue };
            if !n.bytes().all(|b| b.is_ascii_digit()) || name.contains("long_study::live") || !name.contains("baremetal_") {
                continue;
            }
            let place = lines.get(i + 1).and_then(|p| p.rsplit(['\\', '/']).next()).unwrap_or("");
            let place = place.rsplit_once(':').map_or(place, |p| p.0);
            out.push(format!("{} [{place}]", name.replace("baremetal_gpu::native::", "")));
            if out.len() == most { break; }
        }
        out.join(" < ")
    }
}
#[global_allocator]
static ALLOCATOR: live::Counting = live::Counting;

struct Random(u64);
impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) % n as u64) as usize
    }
}

const PAGE: usize = 65536;
const POOL: usize = 64 << 20;
/// Pages of title memory views name, mapped somewhere in the pool, and mapped elsewhere now and then.
const MAPS: usize = 2048;
const VA: usize = 0x2000_0000;
/// Streaming memory: each address is mapped once and never again.
const STREAM: usize = 0x20_0000_0000;
/// Where textures are placed: the allocator of the title goes round it.
const PLACES: usize = 0x30_0000_0000;
const SLOTS: usize = 1 << 17;
const SUBMITS: usize = 6;
const COMMANDS: usize = 600;
const WIDTH: usize = 8;
const QUEUE: usize = 0x51_0000;

fn info(memory: usize, side: u32) -> TextureInfo {
    let layout = Layout::new(&Desc {
        dimension: Dimension::Tex2d, width: side, height: side, depth: 1, mips: 4, element_bytes: 4, block: 1, samples: 1, swizzle: Swizzle::LINEAR,
    })
    .unwrap();
    TextureInfo {
        dimension: Dimension::Tex2d, format: 28, width: side, height: side, depth_or_layers: 1, flags: 0,
        memory: memory as *const u8, size: layout.size as usize, layout,
    }
}

#[test]
#[ignore = "counts for minutes and prints what grew"]
fn what_stays_of_a_game_that_goes_on() {
    let marks: Vec<usize> = std::env::var("LONG_STUDY_FRAMES").unwrap_or_else(|_| "100,1000,4000".into()).split(',').map(|n| n.parse().unwrap()).collect();
    let without = std::env::var("LONG_STUDY_WITHOUT").unwrap_or_default();
    let on = |what: &str| !without.split([' ', ',']).any(|w| w == what);
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let mut backing = vec![0u8; POOL + PAGE];
    let base = (backing.as_mut_ptr() as usize).next_multiple_of(PAGE);
    let mut records = vec![0u32; SLOTS * 8];
    let start = records.as_mut_ptr() as u64;
    live::start();
    let mut t = Title::new(Recording::default(), Arc::new(PoolTable::default()));
    t.set_texture_budget(64 << 20);
    let pool = PoolInfo { id: 1, base, len: POOL, memory_entry: None };
    t.host.memory.pool_created(&pool);
    for i in 0..MAPS { t.host.memory.mapped(VA + i * PAGE, PAGE, &pool, i % (POOL / PAGE) * PAGE); }
    // The places textures are put at lie in pages mapped once and for all.
    const PLACED_PAGES: usize = 512;
    t.host.memory.mapped(PLACES, PLACED_PAGES * PAGE, &pool, 0);
    if let Some(live) = t.host.live.as_ref() { live.mark(pool.id, base, POOL as u64, 0, POOL as u64); }
    t.host.backend.complete_on_submit.set(true);
    t.host.backend.work.set(Some((1, 0)));
    // Past the heap's own entries are the host's: the view pairs, the null views, the image words.
    *t.host.backend.flat.borrow_mut() = Some(vec![Flat::default(); baremetal_shader::emit::HEAP_VIEWS as usize + 4 * SLOTS]);

    let heap = t.host.heap(HeapKind::Resource, start, SLOTS).unwrap();
    heap.records.set(crate::native::list::Records::Owned);
    let mut scratch = [0u32; 8];
    let mut words = |view: View| {
        crate::descriptor::record(scratch.as_mut_ptr() as u64, view);
        // SAFETY: just written there.
        unsafe { std::ptr::read_volatile(&raw const scratch) }
    };
    // The addresses of the title's objects: freed ones are given out again, mostly.
    let mut next_object = 0x7_0000_0000usize;
    let mut freed: Vec<usize> = Vec::new();
    let mut object = |freed: &mut Vec<usize>, r: usize| match freed.len() {
        n if n > 64 => freed.swap_remove(r % n),
        _ => { next_object += 0x240; next_object }
    };
    let place = |r: usize| (VA + r % MAPS * PAGE + (r >> 20) % 240 * 256) as u64;
    let shader = |key: usize, first: usize| {
        let mut d = [0u32; 10];
        (d[1], d[4], d[6], d[7]) = (1, first as u32, 16, 48);
        View::Shader(key, Some(d))
    };
    let buffer_at = |address: u64| {
        let (mut res, mut d) = ([0; 14], [0; 16]);
        res[0] = 1;
        (d[1], d[6], d[7], d[10], d[11]) = (1, 64, 48, address as u32, (address >> 32) as u32);
        View::Placed(false, res, d)
    };

    let mut textures: Vec<(usize, [u32; 8])> = Vec::new();
    let mut placed: std::collections::VecDeque<(usize, [u32; 8])> = Default::default();
    let mut buffers: Vec<usize> = Vec::new();
    let mut views: Vec<[u32; 8]> = Vec::new();
    for i in 0..1_200 {
        let key = object(&mut freed, i);
        t.texture_created(key, info(VA + i % MAPS * PAGE + 0x8000, 32));
        assert!(t.realize(key));
        textures.push((key, words(View::Shader(key, None))));
    }
    for i in 0..400 {
        let key = object(&mut freed, i);
        t.host.register_buffer(key, place(random.below(usize::MAX >> 12)), PAGE as u64 / 4);
        buffers.push(key);
    }
    for _ in 0..2_000 { let v = View::Constant(place(random.below(usize::MAX >> 12)), 256); views.push(words(v)); }

    let mut desc = TextureDesc::d2(Format::Rgba8Unorm, 8, 8);
    desc.render_target = true;
    let color = t.host.texture(&desc).unwrap();
    let mut binding = reading(WIDTH as u32);
    binding.table_entries = vec![(0, WIDTH), (1, WIDTH)];
    binding.memory = true;
    let compute = Rc::new(ComputePso { pso: (), threads: [1; 3], binding: Some(binding.clone()) });
    let (graphics, binding) = (Rc::new(()), Rc::new(binding));

    let (mut at, mut value, mut stream, mut spot, mut pools) = (0usize, 0u64, STREAM, 0usize, 1usize);
    let mut own_pools: std::collections::VecDeque<PoolInfo> = Default::default();
    let mut small_heaps: std::collections::VecDeque<Vec<u32>> = Default::default();
    let mut seen: Vec<Vec<(i64, i64)>> = Vec::new();
    let began = std::time::Instant::now();
    for frame in 1..=*marks.last().unwrap() {
        if on("views") {
            for _ in 0..400 {
                let r = random.below(usize::MAX >> 12);
                let v = match r % 5 { 0..=1 => View::Constant(place(r / 5), 256), 2..=3 => buffer_at(place(r / 5)), _ => shader(buffers[r / 5 % buffers.len()], r / 7 % 300) };
                let i = random.below(views.len());
                views[i] = words(v);
            }
        }
        if on("textures") {
            for _ in 0..3 {
                let i = random.below(textures.len());
                let key = textures[i].0;
                t.host.release_resource(key);
                t.texture_released(key);
                crate::descriptor::forget(key);
                freed.push(key);
                let key = object(&mut freed, random.below(1 << 20));
                t.texture_created(key, info(VA + random.below(MAPS) * PAGE + 0x8000, [16, 32, 64][frame % 3]));
                assert!(t.realize(key));
                textures[i] = (key, words(View::Shader(key, None)));
            }
        }
        if on("placed") {
            // The title's allocator goes on through its memory: what lay there is done with.
            for _ in 0..4 {
                let side = [16u32, 32, 64, 48][random.below(4)];
                let info = info(PLACES + spot, side);
                spot += info.size.next_multiple_of(4096) + 4096 * random.below(3);
                if spot + 4 * PAGE > PLACED_PAGES * PAGE { spot = 4096 * random.below(16); }
                let mut words_of = [0u32; 14];
                (words_of[0], words_of[2], words_of[4], words_of[6], words_of[8]) = (3, side, side, 4, 28);
                let key = placed_key(info.memory as u64, &words_of);
                t.placed_view(info.memory as u64, key, pool.id, info, true);
                placed.push_back((key, words(View::Shader(key, None))));
                // A few hundred are in use at one time.
                if placed.len() > 300 { placed.pop_front(); }
            }
        }
        if on("buffers") {
            for _ in 0..4 {
                let i = random.below(buffers.len());
                let key = buffers[i];
                t.host.release_resource(key);
                t.texture_released(key);
                crate::descriptor::forget(key);
                freed.push(key);
                let key = object(&mut freed, random.below(1 << 20));
                t.host.register_buffer(key, place(random.below(usize::MAX >> 12)), PAGE as u64 / 4);
                buffers[i] = key;
            }
        }
        if on("maps") {
            for _ in 0..2 {
                t.host.memory.mapped(VA + random.below(MAPS) * PAGE, PAGE, &pool, random.below(POOL / PAGE) * PAGE);
            }
            t.host.memory.mapped(stream, 4 * PAGE, &pool, random.below(POOL / PAGE - 4) * PAGE);
            views[frame % 2000] = words(View::Constant(stream as u64 + 512, 256));
            stream += 4 * PAGE;
            if frame > 64 { t.host.memory.unmapped(stream - 65 * 4 * PAGE, 4 * PAGE); }
        }
        if on("pools") && frame % 16 == 0 {
            pools += 1;
            let info = PoolInfo { id: pools, base: base + pools % 64 * PAGE, len: PAGE, memory_entry: None };
            t.host.memory.pool_created(&info);
            t.host.memory.mapped(0x40_0000_0000 + pools % 64 * PAGE, PAGE, &info, 0);
            views[pools % 2000] = words(View::Constant((0x40_0000_0000 + pools % 64 * PAGE) as u64, 256));
            own_pools.push_back(info);
            if own_pools.len() > 8 { t.host.memory.pool_released(&own_pools.pop_front().unwrap()); }
        }
        if on("heaps") && frame % 8 == 0 {
            let mut slots = vec![0u32; 64 * 8];
            let h = t.host.heap(HeapKind::Resource, slots.as_mut_ptr() as u64, 64).unwrap();
            for i in 0..16 {
                let slot = slots.as_mut_ptr() as u64 + i * 32;
                crate::descriptor::record(slot, View::Constant(place(random.below(usize::MAX >> 12)), 256));
                t.host.mirror(slot).unwrap();
            }
            drop(h);
            small_heaps.push_back(slots);
            if small_heaps.len() > 8 { let old = small_heaps.pop_front().unwrap(); t.host.drop_heap(old.as_ptr() as u64); }
        }
        if on("writes") {
            // The title writes texels: their copies are read again.
            // SAFETY: inside the pool.
            for _ in 0..4 { unsafe { ((base + random.below(POOL / 4) * 4) as *mut u32).write_volatile(frame as u32) }; }
        }
        for part in 0..SUBMITS {
            let mut list = NativeList::default();
            list.set_heaps(Some(&heap), None);
            list.set_render_targets(std::slice::from_ref(&color), None);
            list.set_graphics_pipeline(&graphics, Topology::Triangles);
            list.set_graphics_binding(Some(binding.clone()));
            list.set_compute_pipeline(&compute);
            for c in 0..COMMANDS / SUBMITS {
                if at + 2 * WIDTH > SLOTS { at = random.below(64); }
                for i in 0..2 * WIDTH {
                    let r = random.below(1 << 30);
                    let w = match r % 16 {
                        0..=8 => views[r / 16 % views.len()],
                        9..=12 => textures[r / 16 % textures.len()].1,
                        13 if !placed.is_empty() => placed[r / 16 % placed.len()].1,
                        14 => [0; 8],
                        _ => [0x0bad_0000 + (r / 65 % 3) as u32, 7, (at + i) as u32 / 3, 0, 0, 0, 0, 0],
                    };
                    for (n, w) in w.into_iter().enumerate() {
                        // SAFETY: in bounds of `records`.
                        unsafe { std::ptr::write_volatile(&raw mut records[(at + i) * 8 + n], w) };
                    }
                }
                if c % 3 == 0 {
                    list.set_compute_root_table(0, &heap, at);
                    list.set_compute_root_table(1, &heap, at + WIDTH);
                    list.dispatch((c + 1) as u32, 1, 1).unwrap();
                } else {
                    list.set_graphics_root_table(0, &heap, at);
                    list.set_graphics_root_table(1, &heap, at + WIDTH);
                    list.draw_instanced(3, 1, c as u32, 0).unwrap();
                }
                at += 2 * WIDTH;
            }
            value += 1;
            t.host.backend.work.set(Some((value + 1, value)));
            let gate = base + 1000 * PAGE;
            let wait = (on("signals") && part == 3).then_some(Wait { address: gate as u64, bytes: 8, comparison: 7, reference: value, mask: u64::MAX });
            t.keep_heap_draw_sources(std::iter::once(&list));
            t.submit(QUEUE, vec![(list, Vec::from_iter(wait))]);
            // SAFETY: inside the pool, on a page of its own.
            unsafe { (gate as *mut u64).write_volatile(value) };
            if on("signals") {
                t.signal_queue(QUEUE, 0x9000, 0, value);
                if part == 5 { t.signal_queue(QUEUE + 0x1000, 0x9100 + (frame % 3) * 0x100, 0, frame as u64); }
                t.pump();
                t.completed();
            }
        }
        // The recording keeps what it was shown, and so does the host's list for tests, which the
        // game's build does not have: 16 MiB after 17,280 frames.
        FOLLOW_MIRRORED.with(|m| m.borrow_mut().clear());
        t.host.backend.take_shown();
        t.host.backend.signalled.borrow_mut().clear();
        t.host.backend.buffers.borrow_mut().clear();
        t.host.backend.uploads.borrow_mut().clear();
        t.host.backend.wraps.borrow_mut().clear();
        t.host.backend.spans.borrow_mut().clear();
        t.host.backend.shown.borrow_mut().clear();
        t.host.backend.steps.borrow_mut().clear();
        if marks.contains(&frame) {
            seen.push(live::now());
            let (bytes, blocks) = seen.last().unwrap().iter().fold((0, 0), |a, s| (a.0 + s.0, a.1 + s.1));
            println!("LIVE after {frame} frames: {:.2} MiB in {blocks} blocks ({:.0} s)", bytes as f64 / 1048576.0, began.elapsed().as_secs_f64());
        }
    }
    let sites = live::stop();
    // By the innermost functions of ours: what each has live at each mark.
    let mut by_name: std::collections::HashMap<String, Vec<(i64, i64)>> = Default::default();
    let mut order: Vec<usize> = (0..sites.len()).collect();
    let of = |m: usize, i: usize| seen[m].get(i).copied().unwrap_or_default();
    let grown = |i: usize| of(seen.len() - 1, i).0 - of(seen.len().saturating_sub(2), i).0;
    order.sort_by_key(|&i| std::cmp::Reverse(grown(i).abs().max(of(seen.len() - 1, i).0 / 64)));
    for &i in order.iter().take(400) {
        let sums = by_name.entry(live::ours(&sites[i].stack, 3)).or_insert_with(|| vec![(0, 0); seen.len()]);
        for (m, s) in sums.iter_mut().enumerate() { let n = of(m, i); s.0 += n.0; s.1 += n.1; }
    }
    let mut rows: Vec<_> = by_name.into_iter().collect();
    rows.sort_by_key(|(_, s)| std::cmp::Reverse(s[s.len() - 1].0 - s[s.len().saturating_sub(2)].0));
    println!("GREW from the last mark but one to the last (KiB, blocks at each mark):");
    for (name, s) in rows.iter().filter(|(_, s)| s[s.len() - 1].0 - s[s.len().saturating_sub(2)].0 > 2048).take(40) {
        println!("{}\t{name}", s.iter().map(|n| format!("{} KiB/{}", n.0 >> 10, n.1)).collect::<Vec<_>>().join("  "));
    }
    rows.sort_by_key(|(_, s)| std::cmp::Reverse(s[s.len() - 1].0));
    println!("LARGEST at the last mark:");
    for (name, s) in rows.iter().take(25) {
        println!("{}\t{name}", s.iter().map(|n| format!("{} KiB/{}", n.0 >> 10, n.1)).collect::<Vec<_>>().join("  "));
    }
    let counts = [
        ("textures", t.textures.len()), ("pending", t.pending.len()), ("placed", t.placed.len()), ("covered", t.covered.len()),
        ("views", heap.title_views.borrow().len()),
    ];
    println!("COUNTS {counts:?}");
    let sizes = [
        ("a slot mirrored", size_of::<Option<MirrorStamp>>()), ("title view", size_of::<Option<crate::native::list::TitleView>>()),
        ("span", size_of::<Option<SpanRef>>()), ("texture info", size_of::<TextureInfo>()),
    ];
    println!("SIZES {sizes:?}");
    t.host.drop_heap(start);
    std::hint::black_box((&backing, &records));
}
