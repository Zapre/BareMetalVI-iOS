//! The names of a submission's tables, over random tables, records and pumps.
use super::*;
use crate::descriptor;
use crate::native::host::mirror_tests::Recording;
use crate::native::list::{Binding, NativeList, Records, StageHeapAccess, StageHeapElem};
use crate::native::memory::{PoolInfo, PoolObserver, PoolTable};
use crate::native::textures::TextureInfo;
use crate::native::textures::bake::{FastMode, SCAN_FAST_HERE};
use crate::native::title::{Title, Wait};
use baremetal_backend::resources::Topology;
use baremetal_formats::texture::{Desc, Dimension, Layout, Swizzle};
use std::collections::{BTreeMap, BTreeSet};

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
}

/// Reads records in place on this thread, as `BAREMETAL_BAKE_SCAN_FAST=1` does.
struct InPlace;

impl InPlace {
    fn on() -> Self {
        SCAN_FAST_HERE.set(Some(FastMode::On));
        Self
    }
}

impl Drop for InPlace {
    fn drop(&mut self) {
        SCAN_FAST_HERE.set(None);
    }
}

const TEXTURES: usize = 400;
const BUFFERS: usize = 60;

fn texture(i: usize) -> usize {
    0x5_0000_0000 + i * 64
}

fn buffer(i: usize) -> usize {
    0x5_1000_0000 + i * 64
}

/// A record of each texture's view, each buffer's, constants and placed textures.
fn records_of_views() -> Vec<[u32; 3]> {
    let mut slots = vec![0u32; (TEXTURES + BUFFERS + 40) * 8];
    for (i, slot) in slots.chunks_exact_mut(8).enumerate() {
        let view = if i < TEXTURES {
            if i % 9 == 0 { View::Unordered(texture(i), 0, None) } else { View::Shader(texture(i), None) }
        } else if i < TEXTURES + BUFFERS {
            View::Shader(buffer(i - TEXTURES), None)
        } else if i % 2 == 0 {
            View::Constant(0x9_0000_0000 + i as u64 * 256, 256)
        } else {
            let mut d = [0u32; 16];
            d[10] = i as u32 * 0x1_0000;
            View::Placed(false, std::array::from_fn(|n| if n == 0 { 3 } else { i as u32 }), d)
        };
        descriptor::record(slot.as_mut_ptr() as u64, view);
    }
    slots.chunks_exact(8).map(|s| s[..3].try_into().unwrap()).collect()
}

/// What the records at `slots` name, asked one by one.
fn names(records: &[u32], slots: impl Iterator<Item = usize>) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    for slot in slots {
        match descriptor::view(records[slot * 8..].as_ptr() as u64) {
            Some(View::Shader(r, _) | View::Unordered(r, ..)) if !(buffer(0)..buffer(BUFFERS)).contains(&r) => {
                out.insert(r);
            }
            Some(View::Placed(_, res, d)) if res[0] > 1 => {
                out.insert(crate::native::textures::placed_key(u64::from(d[10]) | u64::from(d[11]) << 32, &res));
            }
            _ => {}
        }
    }
    out
}

/// A list of draws, one for each of `tables`: the heap, the first entry and the length.
fn draws<'a>(
    h: &NativeHost<Recording>,
    tables: impl IntoIterator<Item = (&'a Rc<NativeHeap<Recording>>, usize, usize)>,
) -> NativeList<Recording> {
    let mut l = NativeList::default();
    let mut target = TextureDesc::d2(Format::Rgba8Unorm, 8, 8);
    target.render_target = true;
    l.set_render_targets(&[h.texture(&target).unwrap()], None);
    l.set_graphics_pipeline(&Rc::new(()), Topology::Triangles);
    for (heap, at, len) in tables {
        l.set_heaps(Some(heap), None);
        l.set_graphics_binding(Some(Rc::new(Binding { table_entries: vec![(0, len)], ..Binding::default() })));
        l.set_graphics_root_table(0, heap, at);
        l.draw_instanced(3, 1, 0, 0).unwrap();
    }
    l
}

/// The entries the last look went over, from the start of `heap`.
fn looked_at(h: &NativeHost<Recording>, heap: u64) -> BTreeSet<usize> {
    let walked = h.walked.borrow();
    let entries = |m: &Marked| (0..m.bits.len() * 64).filter(|i| m.bits[i / 64] >> (i % 64) & 1 != 0).collect::<Vec<_>>();
    walked.heaps.iter().flat_map(|m| entries(m).into_iter().map(|i| ((m.heap - heap) / 32) as usize + i)).collect()
}

/// Tables read in place and through the kernel name the same. As each piece of work runs, what is
/// remembered gives what its records name by then: no more, but for textures that are gone, and
/// no entry of other work is read for it.
#[test]
fn a_piece_names_what_its_own_records_name_by_then() {
    const N: usize = 2000;
    let mut r = Random(0x2545_f491_4f6c_dd1d);
    let mut views = records_of_views();
    let h = NativeHost::new(Recording::default());
    for i in 0..BUFFERS {
        h.register_buffer(buffer(i), 0x9_4000_0000 + i as u64 * 4096, 256);
    }
    let mut records = vec![0u32; N * 8];
    let start = records.as_mut_ptr() as u64;
    let heaps = [h.heap(HeapKind::Resource, start, 1400).unwrap(), h.heap(HeapKind::Resource, start + 1400 * 32, 600).unwrap()];
    heaps.iter().for_each(|heap| heap.records.set(Records::Owned));
    let write = |r: &mut Random, views: &[[u32; 3]], records: &mut [u32]| {
        let slot = r.below(N);
        let record = match r.below(8) {
            0 => [0; 3],
            1 => [0x3f80_0000, slot as u32, 9],
            _ => views[r.below(views.len())],
        };
        records[slot * 8..][..3].copy_from_slice(&record);
    };
    let (mut later, mut stale) = (0, 0);
    for _ in 0..300 {
        for _ in 0..300 {
            write(&mut r, &views, &mut records);
        }
        let pieces: Vec<_> = (0..1 + r.below(4))
            .map(|_| {
                let mut slots = BTreeSet::new();
                let tables: Vec<_> = (0..r.below(20))
                    .map(|_| {
                        let (which, len) = (usize::from(r.one_in(3)), 16 + r.below(150));
                        let at = r.below(heaps[which].count);
                        slots.extend((at..(at + len).min(heaps[which].count)).map(|i| i + which * 1400));
                        (&heaps[which], at, len)
                    })
                    .collect();
                (draws(&h, tables), slots)
            })
            .collect();
        let all: BTreeSet<usize> = pieces.iter().flat_map(|(_, slots)| slots).copied().collect();
        SCAN_FAST_HERE.set(Some(FastMode::Off));
        let through_the_kernel: BTreeSet<usize> = h.resources_named(pieces.iter().map(|(l, _)| l)).into_iter().collect();
        let _in_place = InPlace::on();
        let first: BTreeSet<usize> = h.resources_named(pieces.iter().map(|(l, _)| l)).into_iter().collect();
        assert_eq!(first, names(&records, all.iter().copied()));
        assert_eq!(first, through_the_kernel);
        assert_eq!(looked_at(&h, start), all);
        let mut gone = BTreeSet::new();
        for (list, slots) in pieces.iter().chain(&pieces) {
            for _ in 0..r.below(200) {
                write(&mut r, &views, &mut records);
            }
            if r.one_in(4) {
                let key = texture(r.below(TEXTURES));
                descriptor::forget(key);
                gone.insert(key);
            }
            let now: BTreeSet<usize> = h.named_by_work([list].into_iter()).into_iter().collect();
            let want = names(&records, slots.iter().copied());
            assert!(want.is_subset(&now), "every name is found");
            assert!(now.iter().all(|k| want.contains(k) || gone.contains(k)), "and no other");
            assert_eq!(looked_at(&h, start), *slots, "only its own entries are read");
            later += want.difference(&first).count();
            stale += now.difference(&want).count();
        }
        if !gone.is_empty() {
            views = records_of_views();
        }
    }
    assert!(later > 5000 && stale > 100, "{later} {stale}");
}

/// A heap the title released, or whose records may not be read in place, is not: the names are found
/// the old way, through the kernel.
#[test]
fn a_piece_on_a_heap_that_went_is_not_read_in_place() {
    let _in_place = InPlace::on();
    let views = records_of_views();
    let h = NativeHost::new(Recording::default());
    let mut records = vec![0u32; 200 * 8];
    for (slot, view) in records.chunks_exact_mut(8).zip(&views) {
        slot[..3].copy_from_slice(view);
    }
    let start = records.as_mut_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, 100).unwrap();
    heap.records.set(Records::Owned);
    let other = h.heap(HeapKind::Resource, start + 100 * 32, 100).unwrap();
    other.records.set(Records::Owned);
    let list = draws(&h, [(&other, 0, 40), (&heap, 10, 30)]);
    let named = |slots: std::ops::Range<usize>| names(&records, slots.chain(100..140));
    let now = || h.named_by_work([&list].into_iter()).into_iter().collect::<BTreeSet<_>>();
    assert_eq!(now(), named(10..40));
    assert_eq!(looked_at(&h, start).len(), 70);
    // Another heap in its place, shorter and with records of its own, is not this list's.
    h.drop_heap(start);
    let _again = h.heap(HeapKind::Resource, start, 20).unwrap();
    assert_eq!(heap.records.get(), Records::Released);
    assert_eq!(now(), named(10..40));
    assert!(looked_at(&h, start).iter().all(|slot| *slot >= 100), "no entry of the released heap was read in place");
}

/// Every texture that the tables of a piece of work name when it runs gets that piece's epoch, and
/// no other does, whatever the title wrote into them, queued or ran since the submission's names
/// were looked for. Only the entries of the piece are read for it, however much work is held.
#[test]
fn a_piece_gives_its_epoch_to_the_textures_its_tables_name() {
    pieces_give_their_epochs(true, false);
}

/// `BAREMETAL_NAMES_LEND=0`: the same, with nothing remembered.
#[test]
fn without_names_lent_a_piece_gives_its_epoch_to_the_same_textures() {
    pieces_give_their_epochs(false, false);
}

/// The phone's way (`BAREMETAL_NAMES_ONCE_A_FRAME=1`): names are looked for once a frame.
#[test]
fn once_a_frame_a_piece_gives_its_epoch_to_the_textures_its_tables_name() {
    pieces_give_their_epochs(true, true);
}

#[test]
fn once_a_frame_without_names_lent_a_piece_gives_its_epoch_to_the_same_textures() {
    pieces_give_their_epochs(false, true);
}

fn pieces_give_their_epochs(lend: bool, frames: bool) {
    const N: usize = 3000;
    const GATE: usize = 0x3_0000_0000;
    let _in_place = InPlace::on();
    let mut r = Random(0x9e37_79b9_7f4a_7c15);
    let mut gate = vec![0u32; 0x1_0000 / 4 + 0x1_0000 / 4];
    let base = (gate.as_mut_ptr() as usize).next_multiple_of(0x1_0000);
    let pools = Arc::new(PoolTable::default());
    let pool = PoolInfo { id: 1, base, len: 0x1_0000, memory_entry: None };
    pools.pool_created(&pool);
    pools.mapped(GATE, 0x1_0000, &pool, 0);
    // SAFETY: inside `gate`, which outlives the title.
    let open = |on: bool| unsafe { (base as *mut u32).write_volatile(u32::from(on)) };
    let mut t = Title::new(Recording::default(), pools);
    t.cold_heap_evict = true;
    t.names_lend = lend;
    // With room for all, nothing is given up and the names of a frame are looked for once.
    t.set_texture_budget(if frames { 1 << 40 } else { 1 });
    t.host.backend.complete_on_submit.set(true);
    let layout = Layout::new(&Desc {
        dimension: Dimension::Tex2d, width: 8, height: 8, depth: 1, mips: 1,
        element_bytes: 4, block: 1, samples: 1, swizzle: Swizzle::LINEAR,
    })
    .unwrap();
    let texels = vec![0u8; layout.size as usize * TEXTURES];
    for i in 0..TEXTURES {
        t.texture_created(texture(i), TextureInfo {
            dimension: Dimension::Tex2d, format: 28, width: 8, height: 8, depth_or_layers: 1, flags: 1,
            memory: texels[i * layout.size as usize..].as_ptr(), size: layout.size as usize, layout: layout.clone(),
        });
        assert!(t.realize(texture(i)));
    }
    for i in 0..BUFFERS {
        t.host.register_buffer(buffer(i), 0x9_4000_0000 + i as u64 * 4096, 256);
    }
    let views = records_of_views();
    let mut records = vec![0u32; N * 8];
    let start = records.as_mut_ptr() as u64;
    let heap = t.host.heap(HeapKind::Resource, start, N).unwrap();
    heap.records.set(Records::Owned);
    let mut desc = TextureDesc::d2(Format::Rgba8Unorm, 8, 8);
    desc.render_target = true;
    let color = t.host.texture(&desc).unwrap();
    let binding = Rc::new(Binding {
        heap_access: StageHeapAccess {
            unbounded: false,
            unbounded_writes: false,
            bounded: (0..16).map(|offset| StageHeapElem::Table { slot: 0, offset, writes: false }).collect(),
        },
        ..Binding::default()
    });
    // Few textures at a time, so that a changed record as a rule brings in a new one.
    let write = |r: &mut Random, records: &mut [u32], slot: usize, step: usize| {
        let near = (step * 7 + r.below(60)) % TEXTURES;
        records[slot * 8..][..3].copy_from_slice(&views[if r.one_in(3) { TEXTURES + r.below(BUFFERS) } else { near }]);
    };
    let list = |r: &mut Random, queued: &mut Queued, queue: usize, wait: bool| {
        let number = queued.next;
        queued.next += 1;
        let mut l = NativeList::default();
        l.set_heaps(Some(&heap), None);
        l.set_render_targets(std::slice::from_ref(&color), None);
        l.set_graphics_pipeline(&Rc::new(()), Topology::Triangles);
        l.set_graphics_binding(Some(binding.clone()));
        let slots = &mut queued.lists.entry(number).or_insert((queue, Vec::new())).1;
        for _ in 0..1 + r.below(4) {
            let at = r.below(N - 16);
            slots.extend(at..at + 16);
            l.set_graphics_root_table(0, &heap, at);
            l.draw_instanced(3, 1, number, 0).unwrap();
        }
        let wait = wait.then_some(Wait { address: GATE as u64, bytes: 4, comparison: 3, reference: 1, mask: u64::MAX });
        (l, Vec::from_iter(wait))
    };
    let mut queued = Queued::default();
    let (mut pumps, mut late, mut beside, mut alone) = (0, 0, 0, 0);
    for step in 0..600 {
        for _ in 0..200 {
            let slot = r.below(N);
            write(&mut r, &mut records, slot, step);
        }
        open(false);
        let (queue, wait) = (1 + r.below(2), r.one_in(3));
        let held = queued.next;
        let lists: Vec<_> = (0..1 + r.below(2)).map(|_| list(&mut r, &mut queued, queue, wait)).collect();
        let named = if frames {
            use crate::native::textures::names::Mode;
            t.names_for_frame(1 + step as u64 / 6, Mode::On, |t| t.scan_names(lists.iter().map(|(l, _)| l)))
        } else {
            t.keep_named(lists.iter().map(|(l, _)| l))
        };
        // The title's lock is let go here, and other threads take it.
        match r.below(6) {
            0 => {
                open(true);
                let before = t.gpu_epoch;
                t.pump();
                queued.ran(&t, held, &records, start, before);
            }
            1 => {
                let other = list(&mut r, &mut queued, 3, true);
                t.submit_synced(3, vec![other]);
            }
            _ => {}
        }
        t.sync_dirty();
        let read: Vec<usize> = queued.lists.values().flat_map(|(_, slots)| slots).copied().collect();
        for _ in 0..r.below(12) {
            let slot = read[r.below(read.len())];
            write(&mut r, &mut records, slot, step);
        }
        open(r.one_in(2));
        let before = t.gpu_epoch;
        t.submit_synced(queue, lists);
        let all = queued.next;
        let ran = queued.ran(&t, all, &records, start, before);
        if t.gpu_epoch != before {
            pumps += 1;
            alone += usize::from(t.gpu_epoch == before + 1);
            late += ran.iter().filter(|k| !named.contains(k)).count();
            let held = names(&records, queued.lists.values().flat_map(|(_, slots)| slots).copied());
            beside += held.difference(&ran).count();
        }
        if frames { t.finish_submission_names(named); } else { t.let_named_go(named); }
    }
    assert!(pumps > 300 && alone > 200 && late > 1000 && beside > 1000, "{pumps} {alone} {late} {beside}");
}

/// Lists made and not run yet, by number (the first vertex of their draws): the queue of each, and
/// the entries it reads.
#[derive(Default)]
struct Queued {
    next: u32,
    lists: BTreeMap<u32, (usize, Vec<usize>)>,
}

impl Queued {
    /// Checks the work that ran since epoch `before` (none from number `made` on was submitted yet),
    /// takes it out, and gives what it named.
    fn ran(&mut self, t: &Title<Recording>, made: u32, records: &[u32], heap: u64, before: u64) -> BTreeSet<usize> {
        let held: BTreeSet<u32> = (t.held.segments().flat_map(|l| &l.cmds))
            .filter_map(|c| match c {
                crate::native::list::Cmd::Draw { call: DrawCall::Arrays { first_vertex, .. }, .. } => Some(*first_vertex),
                _ => None,
            })
            .collect();
        // One piece of each queue whose work ran, in an order not known here.
        let mut pieces = BTreeMap::<usize, BTreeSet<usize>>::new();
        let mut entries = BTreeSet::new();
        for n in (0..made).filter(|n| !held.contains(n)) {
            if let Some((queue, slots)) = self.lists.remove(&n) {
                entries.extend(slots.iter().copied());
                pieces.entry(queue).or_default().extend(names(records, slots.into_iter()));
            }
        }
        let pieces: Vec<_> = pieces.into_values().collect();
        assert_eq!(t.gpu_epoch - before, pieces.len() as u64);
        let at_least = |named: &BTreeSet<usize>, epoch: u64| {
            named.iter().filter_map(|k| t.textures.get(k)).all(|x| x.last_named_epoch >= epoch)
        };
        fn in_some_order(left: &[&BTreeSet<usize>], epoch: u64, at_least: &dyn Fn(&BTreeSet<usize>, u64) -> bool) -> bool {
            left.is_empty()
                || (0..left.len()).any(|i| {
                    let rest: Vec<_> = left.iter().enumerate().filter(|&(j, _)| j != i).map(|(_, p)| *p).collect();
                    at_least(left[i], epoch) && in_some_order(&rest, epoch + 1, at_least)
                })
        }
        assert!(in_some_order(&pieces.iter().collect::<Vec<_>>(), before + 1, &at_least), "each piece gave its epoch to all it named");
        if pieces.len() == 1 {
            assert_eq!(looked_at(&t.host, heap), entries, "only the entries of the piece are read for it");
        }
        let ran: BTreeSet<usize> = pieces.into_iter().flatten().collect();
        let mut stamped = t.textures.iter().filter(|(_, x)| x.last_named_epoch > before);
        assert!(stamped.all(|(k, _)| ran.contains(k)), "only what the work that ran names is stamped");
        ran
    }
}
