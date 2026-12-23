//! The fast scan (`BAREMETAL_BAKE_SCAN_FAST`) against the record by record one it stands for, over
//! random pipelines, tables and title memory. Runs on any host (the recording backend).

use super::*;
use crate::descriptor;
use crate::native::host::mirror_tests::Recording;
use crate::native::list::{StageHeapAccess, View as Param};
use crate::native::memory::{PoolInfo, PoolObserver};

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) % n as u64) as usize
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    fn of<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())]
    }
}

struct Job {
    binding: Rc<Binding>,
    heap: Rc<NativeHeap<Recording>>,
    roots: Vec<Option<Root<Recording>>>,
    work: Work,
}

fn visit(scan: &mut HeapDrawScan<Recording>, title: &Title<Recording>, all: &[Job]) {
    for d in all {
        let roots = d.roots.iter().enumerate().filter_map(|(i, r)| Some((i, RootRef::from_root(r.as_ref()?))));
        scan.visit(title, &d.binding, &d.heap, roots, None, d.work);
    }
}

fn pipeline(r: &mut Random, name: usize) -> Rc<Binding> {
    let sources = |r: &mut Random| -> Vec<StageTextureIndex> {
        (0..r.below(3))
            .map(|_| StageTextureIndex {
                table: r.below(4) as u8,
                entry: r.below(16) as u32,
                constants: 8 + r.below(2) as u8,
                dword: r.below(4) as u32,
                mask: r.of(&[!0, 0xff, 0xffc]),
                byte_offset: 4 * r.below(8) as u32,
                base_view: r.one_in(2).then(|| (r.below(4) as u8, r.below(16) as u32)),
                stride: r.of(&[0, 0, 4, 32]),
                wide: false,
            })
            .collect()
    };
    let views = |r: &mut Random| -> Vec<(u8, Param)> {
        (4..8).filter_map(|s| (!r.one_in(3)).then(|| (s, if r.one_in(4) { Param::Srv } else { Param::Cbv }))).collect()
    };
    let entries = |r: &mut Random| -> Vec<(u8, usize)> {
        (0..4).filter_map(|s| r.one_in(2).then(|| (s, r.of(&[4, 20, 40, 90])))).collect()
    };
    let bounded = (0..r.below(12))
        .map(|_| StageHeapElem::Table { slot: r.below(4) as u8, offset: r.below(80) as u32, writes: r.one_in(5) })
        .collect();
    let ps = r.one_in(2).then(|| {
        Rc::new(Binding { texture_indices: sources(r), views: views(r), table_entries: entries(r), ..Binding::default() })
    });
    Rc::new(Binding {
        heap: r.one_in(2),
        ps_heap_access: Some(StageHeapAccess { unbounded: true, unbounded_writes: false, bounded }),
        texture_indices: sources(r),
        views: views(r),
        table_entries: entries(r),
        ps,
        name: format!("pipeline {name}").into(),
        ..Binding::default()
    })
}

/// What a scan for a held segment leaves: the entries found, the buffers with their hashes, the
/// table ranges and the words it depends on, each in order of address.
type Held = (Vec<(u64, Vec<usize>, u64, bool)>, Vec<(u64, usize, u64)>, Vec<(u64, usize, usize, u64)>, Vec<(u64, Option<[u8; 4]>)>);

fn held(scan: &mut HeapDrawScan<Recording>, title: &Title<Recording>, all: &[Job]) -> Held {
    scan.clear_reuse_keep_caches();
    scan.bufs = Some(Vec::new());
    scan.deps = Some(HeldDeps { records: Vec::new(), words: Vec::new(), hash_mode: HeldHashMode::Legacy });
    scan.since = Some(std::time::Instant::now());
    visit(scan, title, all);
    let deps = scan.deps.take().unwrap();
    let mut bufs: Vec<_> = scan.bufs.take().unwrap().iter().map(|b| (b.addr, b.len, b.hash.used)).collect();
    let mut records: Vec<_> = deps.records.iter().map(|(h, a, e, x)| (h.start, *a, *e, x.used)).collect();
    let mut words = deps.words;
    let mut found: Vec<_> = scan
        .take_found()
        .into_iter()
        .map(|(h, mut ix, _, n, w)| {
            ix.sort_unstable();
            (h.start, ix, n, w == Work::Draws)
        })
        .collect();
    found.sort_unstable();
    bufs.sort_unstable();
    records.sort_unstable();
    records.dedup();
    words.sort_unstable();
    words.dedup();
    (found, bufs, records, words)
}

/// A scan kept from submission to submission finds what one that reads every record anew finds:
/// the same heap entries, from the same buffers, for draws and for dispatches, whichever records,
/// buffers, words and objects changed between two submissions. The scan of a held segment, which
/// starts again for each one, also leaves the same list of what it read.
#[test]
fn the_kept_scan_finds_what_a_full_one_finds() {
    const ENTRIES: usize = 3000;
    const VA: usize = 0x3_0000_0000;
    const BYTES: usize = 1 << 20;
    let mut r = Random(0x9e37_79b9_7f4a_7c15);
    let mut backing = vec![0u32; BYTES / 4];
    let mut records = vec![0u32; (ENTRIES + 600) * 8];
    let mut made = vec![0u32; 160 * 8];
    let title = Title::new(Recording::default(), std::sync::Arc::new(PoolTable::default()));
    let memory = title.host.memory();
    let info = PoolInfo { id: 1, base: backing.as_mut_ptr() as usize, len: BYTES, memory_entry: None };
    // The two halves of the pool are apart in the title's addresses.
    memory.mapped(VA, BYTES / 2, &info, 0);
    memory.mapped(VA + BYTES, BYTES / 2, &info, BYTES / 2);
    let start = records.as_mut_ptr() as u64;
    let big = title.host.heap(HeapKind::Resource, start, ENTRIES).unwrap();
    let small = title.host.heap(HeapKind::Resource, start + ENTRIES as u64 * 32, 600).unwrap();
    let object = |i: usize| 0x4_0000_0000 + VA + i * 64;
    let place = |r: &mut Random| {
        let at = r.below(BYTES / 16) * 16;
        // Some buffers go on past the end of their mapping, and some are not mapped at all.
        (VA + at + if at >= BYTES / 2 && !r.one_in(12) { BYTES / 2 } else { 0 }) as u64
    };
    let mut next = 0;
    let mut make = |r: &mut Random, slot: &mut [u32], keys: &mut Option<usize>| {
        if let Some(old) = keys.take() {
            crate::resource::object_changed();
            descriptor::forget(old);
        }
        let view = match r.below(8) {
            0..=3 => View::Constant(place(r), r.of(&[0, 16, 64, 256, 1024, 4096, 8192])),
            4..=6 => {
                next += 1;
                let key = object(next);
                title.host.register_buffer(key, place(r), r.of(&[16, 68, 288, 512, 516, 2048]));
                *keys = Some(key);
                if r.one_in(4) { View::Unordered(key, 0, None) } else { View::Shader(key, None) }
            }
            _ => {
                next += 1;
                let key = object(next);
                title.host.register_texture(key, &Rc::new(next));
                *keys = Some(key);
                View::Shader(key, None)
            }
        };
        descriptor::record(slot.as_mut_ptr() as u64, view);
    };
    let mut keys = vec![None; made.len() / 8];
    for (slot, key) in made.chunks_exact_mut(8).zip(&mut keys) {
        make(&mut r, slot, key);
    }
    let word = |r: &mut Random| match r.below(8) {
        0 => r.below(ENTRIES + 40) as u32,
        1 => 4 * r.below(64) as u32,
        2 => 0,
        _ => 0x3f80_0000 ^ r.below(1 << 20) as u32,
    };
    for w in backing.iter_mut() {
        *w = word(&mut r);
    }
    let pipelines: Vec<_> = (0..24).map(|n| pipeline(&mut r, n)).collect();
    let mut kept = HeapDrawScan::new_fast_with_maps(memory.clone(), true, title.host.mapping_list().1);
    let mut kept_held = HeapDrawScan::new_fast_with_maps(memory.clone(), true, title.host.mapping_list().1);
    let (mut entries, mut buffers, mut repeats) = (0, 0, 0);
    for step in 0..400 {
        for _ in 0..(if step == 0 { 4000 } else { 200 }) {
            let slot = r.below(records.len() / 8);
            let record: [u32; 3] = match r.below(12) {
                0 => [0; 3],
                1 => [0x3f80_0000 ^ slot as u32, 7, 3],
                // Neighbouring tables take most of their records from few views.
                _ => {
                    let from = if r.one_in(4) { r.below(keys.len()) } else { (slot % 40 + step / 9) % keys.len() };
                    made[from * 8..][..3].try_into().unwrap()
                }
            };
            records[slot * 8..][..3].copy_from_slice(&record);
        }
        for _ in 0..200 {
            let at = r.below(backing.len());
            backing[at] = word(&mut r);
        }
        if step % 3 == 0 {
            // A view goes with its object, and records of it stay behind.
            let i = r.below(keys.len());
            make(&mut r, &mut made[i * 8..][..8], &mut keys[i]);
        }
        let work: Vec<Job> = (0..r.below(80))
            .map(|_| {
                let heap = if r.one_in(3) { &small } else { &big };
                let roots = (0..10)
                    .map(|slot| match slot {
                        _ if r.one_in(9) => None,
                        0..=3 => {
                            let of = if r.one_in(6) { &small } else { heap };
                            Some(Root::Table(of.clone(), r.below(of.count / 20) * 20 + r.below(3)))
                        }
                        4..=7 => Some(Root::View(if r.one_in(8) { 0 } else { place(&mut Random(1 + r.below(40) as u64 * 77)) })),
                        _ => Some(Root::Constants((0..r.below(12)).map(|_| word(&mut r)).collect())),
                    })
                    .collect();
                let work = if r.one_in(3) { Work::Dispatches } else { Work::Draws };
                Job { binding: pipelines[r.below(pipelines.len())].clone(), heap: heap.clone(), roots, work }
            })
            .collect();
        kept.clear_reuse_with_maps(memory.clone(), true, title.host.mapping_list().1);
        kept_held.clear_reuse_with_maps(memory.clone(), true, title.host.mapping_list().1);
        visit(&mut kept, &title, &work);
        let mut full = HeapDrawScan::new(memory.clone());
        visit(&mut full, &title, &work);
        assert_eq!(kept.found_sorted_by_work(), full.found_sorted_by_work(), "step {step}");
        let found = kept.found();
        assert_eq!(found, full.found(), "step {step}");
        entries += found.0.len();
        buffers += found.1.len();
        repeats += work.len();
        let mut full = HeapDrawScan::new(memory.clone());
        for part in work.chunks(20) {
            let ((found, bufs, records, words), full) = (held(&mut kept_held, &title, part), held(&mut full, &title, part));
            assert_eq!((found, bufs), (full.0, full.1), "held, step {step}");
            // The kept scan reads both ends of a texture index before it knows whether either is
            // a buffer: it may depend on more, never on less.
            assert!(full.2.iter().all(|r| records.contains(r)) && full.3.iter().all(|w| words.contains(w)), "held, step {step}");
        }
    }
    assert!(entries > 50_000 && buffers > 20_000 && repeats > 10_000, "{entries} {buffers} {repeats}");
    for key in keys.into_iter().flatten() {
        descriptor::forget(key);
    }
}
