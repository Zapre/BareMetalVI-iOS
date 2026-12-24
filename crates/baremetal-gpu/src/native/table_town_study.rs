//! The table step of one recorded town frame: its commands in order, each with the tables it bound
//! (where they lie in the heap, how long the shaders declare them, which entries they name), cut
//! into the phone's 27 submissions. What the entries hold is made up, by the phone's counters: the
//! recording has only places.
//!
//! `BAREMETAL_STUDY_TOWN=<file>`: lines `p <declared> <named> <typed> <computed>` (a program: `slot.n`
//! lists, `-` for not known, `.` for none) and then `g|d <program> <slot.place,...>` for each command.
//! `BAREMETAL_STUDY_PROFILE` as in `table_study`.
use super::mirror_tests::{Flat, Recording};
use super::table_study::Random;
use super::*;
use crate::descriptor::View;
use crate::native::memory::{PoolInfo, PoolObserver};
use crate::native::typed_entries::TypedEntries;
use baremetal_backend::resources::Topology;
use std::time::Instant;

const SUBMITS: usize = 27;
const PAGE: usize = 65536;
const POOL: usize = 32 << 20;
const PAGES: usize = 4096;
const VA: usize = 0x2000_0000;
const FAR: usize = 0x8000_0000;
const BUFFERS: usize = 600;
const TEXTURES: usize = 1_500;

/// Of what kind an entry is written.
#[derive(Clone, Copy, PartialEq)]
enum Kind { Named, Typed, Unnamed, Past }

type Pairs = Option<Vec<(usize, usize)>>;
fn pairs(text: &str) -> Pairs {
    match text {
        "-" => None,
        "." => Some(vec![]),
        _ => Some(text.split(',').map(|p| p.split_once('.').map(|(a, b)| (a.parse().unwrap(), b.parse().unwrap())).unwrap()).collect()),
    }
}

#[test]
#[ignore = "standalone comparison on a recorded frame's places: run --release --ignored --nocapture"]
fn town_tables_study() {
    let Ok(file) = std::env::var("BAREMETAL_STUDY_TOWN") else { return };
    let text = std::fs::read_to_string(file).unwrap();
    #[cfg(windows)]
    let sampler = std::env::var("BAREMETAL_STUDY_PROFILE").ok().map(super::table_study::sampler::Sampler::start);
    let number = |name: &str, or: usize| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(or);
    let (warm, frames) = (number("BAREMETAL_STUDY_WARM", 4), number("BAREMETAL_STUDY_FRAMES", 8));
    let set = |list: &Pairs| {
        let mut set = TypedEntries::default();
        list.as_ref().is_some_and(|l| l.iter().all(|&(s, n)| set.add(s as u8, n as u32))).then_some(set)
    };
    let mut programs = Vec::new();
    let mut commands = Vec::new();
    for line in text.lines() {
        let w: Vec<_> = line.split(' ').collect();
        if w[0] == "p" {
            let (declared, named, typed) = (pairs(w[1]).unwrap(), pairs(w[2]), pairs(w[3]));
            let mut binding = super::mirror_tests::reading(4);
            binding.table_entries = declared.iter().map(|&(s, n)| (s as u8, n)).collect();
            binding.table_reads = set(&named);
            binding.typed_buffers = typed.as_ref().is_none_or(|t| !t.is_empty()) || w[4] == "1";
            binding.typed_entries = set(&typed).map(|mut t| { t.elsewhere = w[4] == "1"; t });
            let compute = Rc::new(ComputePso { pso: (), threads: [1; 3], binding: Some(binding.clone()) });
            programs.push((declared, named, typed, Rc::new(binding), compute));
        } else {
            commands.push((w[0] == "d", w[1].parse::<usize>().unwrap(), pairs(w[2]).unwrap()));
        }
    }
    let n = commands.iter().flat_map(|c| &c.2).map(|t| t.1).max().unwrap() + 1024;
    // The entries of the tables that come once are the frame's own.
    let mut kinds = std::collections::BTreeMap::new();
    let mut uses = std::collections::HashMap::<usize, usize>::new();
    commands.iter().flat_map(|c| &c.2).for_each(|t| *uses.entry(t.1).or_default() += 1);
    let mut lasting = std::collections::BTreeSet::new();
    for (_, p, tables) in &commands {
        let (declared, named, typed, ..) = &programs[*p];
        for &(slot, at) in tables {
            let len = declared.iter().find(|d| d.0 == slot).map_or(0, |d| d.1);
            for k in 0..len.max(16) {
                let is = |l: &Pairs| l.as_ref().is_some_and(|l| l.contains(&(slot, k)));
                let kind = if is(typed) { Kind::Typed } else if is(named) || named.is_none() && k < len { Kind::Named }
                    else if k < len { Kind::Unnamed } else { Kind::Past };
                let old = kinds.entry(at + k).or_insert(kind);
                if (kind as u8) < *old as u8 { *old = kind; }
                if uses[&at] > 4 && k < len { lasting.insert(at + k); }
            }
        }
    }
    let kinds: Vec<_> = kinds.into_iter().map(|(at, kind)| (at, kind, lasting.contains(&at))).collect();
    drop(lasting);

    let mut backing = vec![0u8; POOL + PAGE];
    let base = (backing.as_mut_ptr() as usize).next_multiple_of(PAGE);
    let info = PoolInfo { id: 1, base, len: POOL, memory_entry: None };
    let mut records = vec![0u32; n * 8];
    let start = records.as_mut_ptr() as u64;
    let h = NativeHost::new(Recording::default());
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
    h.view_strides(&heap).unwrap();
    h.view_addresses(&heap).unwrap();

    let mut scratch = [0u32; 8];
    let mut words = |view: View| {
        crate::descriptor::record(scratch.as_mut_ptr() as u64, view);
        // SAFETY: just written there.
        unsafe { std::ptr::read_volatile(&raw const scratch) }
    };
    let place = |r: usize| VA + r % PAGES * PAGE + (r >> 32) % (PAGE - 8192) / 256 * 256;
    let constant = |at: usize| View::Constant(place(at) as u64, 256);
    let placed = |at: usize, stride: u32| {
        let (mut res, mut d) = ([0; 14], [0; 16]);
        let address = place(at) as u64;
        res[0] = 1;
        (d[1], d[6], d[7], d[10], d[11]) = (1, 64, stride, address as u32, (address >> 32) as u32);
        View::Placed(false, res, d)
    };
    let shader = |r: usize| {
        let mut d = [0u32; 10];
        (d[1], d[4], d[6], d[7]) = (1, (r >> 20) as u32 % 1000, 16, 48);
        View::Shader(resource(r % BUFFERS), Some(d))
    };
    let mut random = Random(0x243f_6a88_85a3_08d3);
    let textures: Vec<_> = (0..TEXTURES).map(|i| words(View::Shader(resource(BUFFERS + i), None))).collect();
    let mut lists: [Vec<[u32; 8]>; 4] = [1_600, 4_000, 3_000, 2_400].map(|n| vec![[0; 8]; n]);
    let shown: Vec<_> = (0..200).map(|i| words(placed(random.next(), 4 << (i % 3)))).collect();
    let color = {
        let mut desc = TextureDesc::d2(Format::Rgba8Unorm, 8, 8);
        desc.render_target = true;
        h.texture(&desc).unwrap()
    };
    let graphics = Rc::new(());
    let fence = Cell::new(0u64);
    let (mut signal, mut digest) = (0, 0u64);
    let mut times = Vec::new();
    let mut writes = 0;
    for frame in 0..warm + frames {
        // Half the views of a frame are new ones.
        for (k, list) in lists.iter_mut().enumerate() {
            for w in list.iter_mut().skip(frame % 2).step_by(if frame == 0 { 1 } else { 2 }) {
                let r = random.next();
                *w = words(match k { 0 => constant(r), 1 => placed(r, 48), 2 => shader(r), _ => placed(r, 4 << (r % 3)) });
            }
        }
        for &(at, kind, lasting) in &kinds {
            let r = random.next();
            if lasting && frame != 0 && r % 25 != 0 { continue; }
            let pick = |k: usize| lists[k][r / 97 % lists[k].len()];
            let w = match (kind, r % 97) {
                // Few buffers are opened as typed, again and again.
                (Kind::Typed, _) => shown[r / 97 % shown.len()],
                (Kind::Named, 0..22) => pick(0),
                (Kind::Named, 22..42) => pick(1),
                (Kind::Named, 42..46) => pick(3),
                (Kind::Named, 46..62) => pick(2),
                (Kind::Named, 62..) => textures[(at / 640 * 83 + r / 97 % 130) % TEXTURES],
                // A view the title set for another program of the same root signature.
                (Kind::Unnamed, 0..50) => pick(1),
                (Kind::Unnamed, _) => pick(2),
                (_, 0..60) => [0x0bad_0000 + (r / 97 % 3) as u32, 7, at as u32 / 3, 0, 0, 0, 0, 0],
                (_, 60..80) => [0; 8],
                _ => continue,
            };
            for (i, w) in w.into_iter().enumerate() {
                // SAFETY: in bounds of `records`; as the title writes them, plain stores.
                unsafe { std::ptr::write_volatile(&raw mut records[at * 8 + i], w) };
            }
        }
        let mut ns = 0u128;
        if frame == warm { writes = h.backend.writes.get(); }
        for part in 0..SUBMITS {
            let mut list = NativeList::default();
            list.set_heaps(Some(&heap), None);
            list.set_render_targets(std::slice::from_ref(&color), None);
            list.set_graphics_pipeline(&graphics, Topology::Triangles);
            for (compute, p, tables) in &commands[commands.len() * part / SUBMITS..commands.len() * (part + 1) / SUBMITS] {
                let program = &programs[*p];
                if *compute {
                    list.set_compute_pipeline(&program.4);
                    tables.iter().for_each(|&(slot, at)| list.set_compute_root_table(slot, &heap, at));
                    list.dispatch(1, 1, 1).unwrap();
                } else {
                    list.set_graphics_binding(Some(program.3.clone()));
                    tables.iter().for_each(|&(slot, at)| list.set_graphics_root_table(slot, &heap, at));
                    list.draw_instanced(3, 1, 0, 0).unwrap();
                }
            }
            // The title streams: pages far from the views before a third of the submissions.
            if part % 3 == 1 {
                for _ in 0..3 {
                    h.memory.mapped(FAR + random.next() % PAGES * PAGE, PAGE, &info, random.next() % (POOL / PAGE) * PAGE);
                }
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
        }
        if frame >= warm { times.push(ns); }
        // What the entries the programs name show, by content.
        let flat = h.backend.flat.borrow();
        for &(at, kind, _) in &kinds {
            if !matches!(kind, Kind::Named | Kind::Typed) { continue; }
            let e = &flat.as_ref().unwrap()[at].0;
            let place = if (base as u64..(base + POOL) as u64).contains(&e[0]) { e[0] - base as u64 } else { 1 << 40 | e[0].min(1 << 20) };
            digest = digest.rotate_left(11).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ place ^ (at as u64) << 32;
        }
    }
    let writes = (h.backend.writes.get() - writes) / frames as u64;
    let list = times.iter().map(u128::to_string).collect::<Vec<_>>().join(",");
    println!("RESULT {{\"ns\":[{list}],\"digest\":\"{digest:016x}\",\"writes\":{writes},\"typed\":{},\"commands\":{}}}", h.typed_views(), commands.len());
    h.drop_heap(start);
    std::hint::black_box(&backing);
}
