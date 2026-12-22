use super::*;
use crate::descriptor::View;
use crate::native::{
    textures::{TextureInfo, force_drop_top_mip},
    title::Title,
};
use baremetal_formats::texture::{Desc, Dimension, Layout, Swizzle};

const KEY: usize = 0x138400;
const AT: u64 = 0x7000_0000;
fn srv(key: usize) -> View {
    View::Shader(key, Some([71, 4, 0, 0, 0, 3, 0, 1.5f32.to_bits(), 0, 0]))
}

fn native() -> NativeHost<Recording> {
    let mut h = NativeHost::new(Recording::default());
    h.disjoint_slots = true;
    h.buffer_follow = buffer_epoch::Mode::Ranges;
    h.cache_mirrors = true;
    h.sampled_replay = true;
    h.strict_sampled = true;
    h.dense_entries = true;
    h.backend.capture_details.set(true);
    h
}

fn words(
    h: &NativeHost<Recording>,
    heap: &NativeHeap<Recording>,
    i: usize,
) -> (RecordedEntry, [u32; 11], Option<usize>) {
    let mut out = [0; 11];
    if let Some(p) = &*heap.addresses.borrow() {
        // SAFETY: the owned test table has eight u32 words per slot.
        out[..8].copy_from_slice(unsafe {
            std::slice::from_raw_parts(p.ptr().cast::<u32>().add(i * 8), 8)
        });
    }
    if let Some(p) = &*heap.strides.borrow() {
        for (k, base) in [
            0,
            baremetal_shader::emit::HEAP_VIEWS,
            baremetal_shader::emit::VIEW_KINDS,
        ]
        .into_iter()
        .enumerate()
        {
            assert!(p.len() >= 4 * (base as usize + i + 1));
            // SAFETY: the word lies inside the checked test allocation.
            out[8 + k] = unsafe { p.ptr().cast::<u32>().add(base as usize + i).read() };
        }
    }
    (
        h.backend.capture_descriptor(&heap.heap, i),
        out,
        heap.shown(i),
    )
}

fn tables(h: &NativeHost<Recording>, heap: &NativeHeap<Recording>) {
    *heap.addresses.borrow_mut() = Some(Rc::new(Pages::new(&h.backend, heap.count * 32).unwrap()));
    *heap.strides.borrow_mut() = Some(Rc::new(Pages::new(&h.backend, table_bytes(true)).unwrap()));
}

fn scan(h: &NativeHost<Recording>, heap: &Rc<NativeHeap<Recording>>) -> u64 {
    let before = h.backend.writes.get();
    for i in (0..heap.count).step_by(16) {
        h.remirror_tables(&[Some(Root::Table(heap.clone(), i))], None);
    }
    h.backend.writes.get() - before
}

#[test]
fn ownership_and_static_policy() {
    let _policy = force_drop_top_mip();
    for case in [
        "yes",
        "partial",
        "alias",
        "write",
        "barrier",
        "writable",
        "override",
        "shrink",
        "placed",
        "placed_partial",
        "placed_orphan",
        "placed_wrong_pool",
        "placed_repeated",
        "placed_overlap",
        "placed_alias",
        "placed_write",
        "placed_barrier",
    ] {
        let layout = Layout::new(&Desc {
            dimension: Dimension::Tex2d,
            width: 1024,
            height: 1024,
            depth: 1,
            mips: 3,
            element_bytes: 8,
            block: 4,
            samples: 1,
            swizzle: Swizzle::SW_64KB_S,
        })
        .unwrap();
        let bytes = vec![0u8; layout.size as usize];
        let ptr = bytes.as_ptr();
        let pool = PoolInfo {
            id: 12,
            base: ptr as usize,
            len: bytes.len(),
            memory_entry: None,
        };
        let mut data = [0u32; 8];
        let mut t = Title::new(Recording::default(), Default::default());
        t.host.disjoint_slots = true;
        t.host.buffer_follow = buffer_epoch::Mode::Ranges;
        t.host.memory.mapped(
            ptr as usize,
            bytes.len() - usize::from(case.ends_with("partial")),
            &pool,
            0,
        );
        let info = TextureInfo {
            dimension: Dimension::Tex2d,
            width: 1024,
            height: 1024,
            depth_or_layers: 1,
            memory: ptr,
            format: 71,
            size: bytes.len(),
            layout,
            flags: if case == "writable" { 4 } else { 0 },
        };
        let at = ptr as u64;
        let (placed_key, view) = placed(at);
        let key = if case.starts_with("placed") {
            placed_key
        } else {
            KEY
        };
        if key == placed_key && case != "placed_orphan" {
            let id = if case == "placed_wrong_pool" {
                pool.id + 1
            } else {
                pool.id
            };
            t.texture_placed(at, key, id, info.size);
        }
        t.texture_created(key, info.clone());
        assert!(t.realize(key), "{case}");
        let expected = !matches!(
            case,
            "partial" | "writable" | "placed_partial" | "placed_orphan" | "placed_wrong_pool"
        );
        assert_eq!(
            t.host.policy_ranges.borrow().contains_key(&key),
            expected,
            "{case}"
        );
        if expected {
            assert_eq!(t.host.dropped_count(key), 1);
            assert!(!t.host.sampled_ranges.borrow().contains_key(&key));
        }
        match case {
            "placed" => {
                t.host.cache_mirrors = true;
                t.host.backend.capture_details.set(true);
                let h = &t.host;
                let heap = h
                    .heap(HeapKind::Resource, data.as_mut_ptr() as u64, 1)
                    .unwrap();
                tables(h, &heap);
                crate::descriptor::record(heap.start, view);
                assert_eq!(scan(h, &heap), 1);
                let initial = words(h, &heap, 0);
                assert_eq!(initial.2, Some(key));
                assert_eq!(initial.1[0], at as u32);
                assert_ne!(initial.1[9], 0);
                h.memory.unmapped(1, 1);
                assert_eq!(scan(h, &heap), 0);
                assert_eq!(words(h, &heap, 0), initial);
                h.mirror_cache.borrow_mut().clear();
                assert!(h.mirror_index(&heap, 0));
                assert_eq!(
                    words(h, &heap, 0),
                    initial,
                    "all words match a fresh decode"
                );
            }
            "placed_repeated" => t.texture_placed(at, key, pool.id, info.size),
            "placed_overlap" => t.texture_placed(at + 8, placed(at + 8).0, pool.id, info.size),
            "alias" | "placed_alias" => {
                t.texture_created(KEY + 1, info.clone());
                assert!(t.realize(KEY + 1));
                assert_eq!(t.owner_of(KEY + 1), key);
                assert!(!t.host.policy_ranges.borrow().contains_key(&(KEY + 1)));
                t.texture_released(KEY + 1);
            }
            "write" | "placed_write" => t.gpu_written(key),
            "barrier" | "placed_barrier" => t.gpu_owned_by_barrier(key),
            "override" => t.host.set_dropped_levels(key, 0, 3),
            "shrink" => {
                t.replace_levels(key, 2, &info.host_desc_without(2).unwrap(), 1)
                    .unwrap();
            }
            _ => {}
        }
        assert_eq!(
            t.host.policy_ranges.borrow().contains_key(&key),
            matches!(case, "yes" | "placed"),
            "{case}"
        );
        t.host.release_resource(key);
        assert!(t.host.policy_ranges.borrow().is_empty());
        t.texture_released(key);
    }
}

fn placed(at: u64) -> (usize, View) {
    let mut res = [0; 14];
    (res[0], res[4], res[6], res[7], res[8], res[9]) = (3, 1024, 1024, (3 << 16) | 1, 71, 1);
    let mut d = [0; 16];
    (d[0], d[1], d[5], d[7]) = (71, 4, 3, 1.5f32.to_bits());
    (d[10], d[11]) = (at as u32, (at >> 32) as u32);
    (
        crate::native::textures::placed_key(at, &res),
        View::Placed(false, res, d),
    )
}

fn slot_fixture(
    h: &NativeHost<Recording>,
    records: &mut [u32],
    key: usize,
    view: View,
) -> Rc<NativeHeap<Recording>> {
    let pool = PoolInfo {
        id: 12,
        base: 0x9000_0000,
        len: 65536,
        memory_entry: None,
    };
    h.memory.mapped(AT as usize, pool.len, &pool, 0);
    h.refresh_spans();
    let heap = h
        .heap(
            HeapKind::Resource,
            records.as_mut_ptr() as u64,
            records.len() / 8,
        )
        .unwrap();
    h.register_texture(key, &Rc::new(42));
    h.set_dropped_levels(key, 1, 2);
    h.record_policy_range(key, AT, 65536, h.memory.generation());
    crate::descriptor::record(heap.start, view);
    heap
}

#[test]
fn same_slot_history_ticket_metadata_and_sweep() {
    let mut records = [0; 24];
    let h = native();
    let heap = slot_fixture(&h, &mut records, KEY, srv(KEY));
    tables(&h, &heap);
    assert_eq!(scan(&h, &heap), 1);
    let initial = words(&h, &heap, 0);
    assert_eq!(initial.0.0, 42);
    assert_ne!(initial.1[9], 0);
    let original = h.memory.generation();
    h.memory.unmapped(1, 1);
    assert_eq!(scan(&h, &heap), 0);
    assert_eq!(words(&h, &heap, 0), initial);
    assert_eq!(heap.mirrored.borrow().get(&0).unwrap().memory, original);
    assert_eq!(h.mirror_cache.borrow().len(), 1);
    h.refresh_spans();
    assert!(h.mirror_cache.borrow().is_empty());
    assert_eq!(scan(&h, &heap), 0);

    crate::descriptor::record(heap.start + 32, srv(KEY));
    assert_eq!(scan(&h, &heap), 1);
    assert_eq!(h.backend.replays.get(), 0);
    h.memory.unmapped(1, 1);
    crate::descriptor::record(heap.start + 64, srv(KEY));
    assert_eq!(scan(&h, &heap), 1);
    assert_eq!(h.backend.replays.get(), 0, "no cross-generation replay");
    for i in 0..3 {
        assert_eq!(words(&h, &heap, i), initial);
    }
    let generation = h.memory.generation();
    let current = |ticket| {
        let stamps = heap.mirrored.borrow();
        h.slot_current(
            &heap,
            0,
            stamps.get(&0).unwrap(),
            generation,
            h.resources_epoch.get(),
            || ticket,
        )
    };
    assert!(current(true));
    assert!(!current(false));
    heap.typed_pending.borrow_mut().set(0, true, true);
    assert!(!current(true));
    heap.typed_pending.borrow_mut().set(0, false, false);
    heap.pending_mirror.borrow_mut().insert(0, ([0; 12], 1, 1));
    assert!(!current(true));
    heap.pending_mirror.borrow_mut().remove(&0);
    h.unordered.borrow_mut().insert(KEY);
    assert!(!current(true));
    h.unordered.borrow_mut().remove(&KEY);
    heap.shows(0, None);
    assert!(!current(true));
    heap.shows(0, Some(KEY));
    h.memory.unmapped(2, 1);
    assert!(!current(true), "stale target generation");
    let record = heap.mirrored.borrow().get(&0).unwrap().record;
    crate::descriptor::forget(KEY);
    let stamps = heap.mirrored.borrow();
    assert!(!h.slot_current(
        &heap,
        0,
        stamps.get(&0).unwrap(),
        h.memory.generation(),
        h.resources_epoch.get(),
        || { crate::descriptor::view_records().get(record).is_ok() }
    ));
}

#[test]
fn placement_requires_the_registered_address_and_a_consistent_generation() {
    let (key, view) = placed(AT);
    let mut records = [0; 8];
    let h = native();
    let heap = slot_fixture(&h, &mut records, key, view);
    let first = h.memory.generation();
    h.forget_policy_range(key);
    h.memory.unmapped(1, 1);
    h.record_policy_range(key, AT, 65536, first);
    assert!(!h.policy_ranges.borrow().contains_key(&key));
    h.record_policy_range(key, AT + 1, 65535, h.memory.generation());
    assert_eq!(scan(&h, &heap), 1);
    assert!(matches!(
        heap.mirrored.borrow().get(&0).unwrap().follows,
        buffer_epoch::Follows::Resources
    ));
    h.memory.unmapped(1, 1);
    assert_eq!(scan(&h, &heap), 1);
}

#[test]
fn safety_fallbacks_and_no_cross_slot_transfer() {
    check_fallbacks(KEY, srv(KEY));
    let (key, view) = placed(AT);
    check_fallbacks(key, view);
}

fn check_fallbacks(key: usize, original: View) {
    for case in [
        "ordered",
        "first",
        "last",
        "expired",
        "replacement",
        "gap",
        "eviction",
        "release",
        "levels",
        "tables",
        "missing",
        "wrong_mode",
        "fallback",
        "unordered",
        "copy",
        "superseded",
    ] {
        let mut records = [0; 16];
        let mut h = native();
        let mut view = original.clone();
        match (&mut view, case) {
            (View::Placed(_, _, d), "fallback") => d[0] = 0,
            (View::Placed(uav, _, d), "unordered") => {
                *uav = true;
                d[2] = 1;
            }
            (_, "fallback") => view = View::Shader(key, None),
            (_, "unordered") => {
                view = View::Unordered(key, 0, Some([71, 4, 0, 0, 0, 0, 0, 0, 0, 0]))
            }
            _ => {}
        }
        let heap = slot_fixture(&h, &mut records, key, view);
        assert_eq!(scan(&h, &heap), 1);
        let initial = words(&h, &heap, 0);
        assert_eq!(
            matches!(
                heap.mirrored.borrow().get(&0).unwrap().follows,
                buffer_epoch::Follows::PolicySlot { .. }
            ),
            !matches!(case, "fallback" | "unordered"),
            "{case}"
        );
        let stamp = heap.mirrored.borrow().get(&0).unwrap().record;
        match case {
            "copy" => {
                records.copy_within(0..8, 8);
                assert_eq!(scan(&h, &heap), 1);
                assert_eq!(h.backend.replays.get(), 1);
                let stamps = heap.mirrored.borrow();
                assert!(matches!(
                    stamps.get(&1).unwrap().follows,
                    buffer_epoch::Follows::Resources
                ));
            }
            "first" => h.memory.unmapped(AT as usize, 1),
            "last" => h.memory.unmapped(AT as usize + 65535, 1),
            "expired" => {
                for _ in 0..17000 {
                    h.memory.unmapped(2, 1);
                }
            }
            "replacement" => h.register_texture(key, &Rc::new(321)),
            "gap" => h.memory.pool_created(&PoolInfo {
                id: 12,
                base: 0xabcd_0000,
                len: 65536,
                memory_entry: None,
            }),
            "eviction" => {
                h.evict_texture(key);
            }
            "release" => h.release_resource(key),
            "levels" => h.set_dropped_levels(key, 0, 3),
            "tables" => tables(&h, &heap),
            "missing" => h.forget_policy_range(key),
            "wrong_mode" => h.buffer_follow = buffer_epoch::Mode::Off,
            "superseded" => {
                let mut next = original.clone();
                if let View::Placed(_, _, d) = &mut next {
                    d[7] = 2.0f32.to_bits();
                } else {
                    next = View::Shader(key, None);
                }
                crate::descriptor::record(heap.start, next);
            }
            _ => {}
        }
        h.memory.unmapped(1, 1);
        match case {
            "eviction" | "release" => {
                scan(&h, &heap);
                assert_eq!(heap.shown(0), None);
                assert_eq!(heap.heap.borrow()[&0], (0, 0));
            }
            "ordered" => {
                let before = h.backend.writes.get();
                assert!(h.mirror_expected(heap.start, Some(stamp)).unwrap());
                assert_eq!(h.backend.writes.get(), before);
                assert_eq!(words(&h, &heap, 0), initial);
            }
            _ => {
                assert_eq!(scan(&h, &heap), 1, "{case}");
                if case == "replacement" {
                    assert_eq!(heap.heap.borrow()[&0].0, 321);
                }
                if matches!(case, "first" | "last" | "expired" | "gap") {
                    assert!(
                        !h.policy_ranges.borrow().contains_key(&key),
                        "retire failed proof"
                    );
                    h.memory.unmapped(1, 1);
                    assert_eq!(
                        scan(&h, &heap),
                        1,
                        "failed proof cannot be revived by a fresh write"
                    );
                }
            }
        }
    }
}

#[test]
fn image_reuse_is_optional_and_has_a_bounded_history() {
    for (enabled, changes, kept) in [(false, 1, false), (true, 128, true), (true, 129, false)] {
        let mut records = [0; 8];
        let mut h = native();
        h.disjoint_slots = enabled;
        let heap = slot_fixture(&h, &mut records, KEY, srv(KEY));
        assert_eq!(h.policy_ranges.borrow().contains_key(&KEY), enabled);
        assert_eq!(scan(&h, &heap), 1);
        let initial = words(&h, &heap, 0);
        for _ in 0..changes {
            h.memory.unmapped(1, 1);
        }
        assert_eq!(scan(&h, &heap), u64::from(!kept));
        assert_eq!(words(&h, &heap, 0), initial);
        assert_eq!(h.policy_ranges.borrow().contains_key(&KEY), kept);
    }
}

#[test]
fn object_slot_rechecks_tables_mapping_version_and_pending_state() {
    check_object_slot(false);
    check_object_slot(true);
}

fn check_object_slot(moved: bool) {
    use crate::descriptor::{View, record};
    const VA: usize = 0x7100_0000;
    const PAGE: usize = 65536;
    let mut records = [0u32; 8];
    let handle = records.as_mut_ptr() as u64;
    let key = handle as usize;
    let mut h = NativeHost::new(Recording::default());
    h.disjoint_slots = true;
    h.buffer_follow = buffer_epoch::Mode::Ranges;
    h.fast_buffers = true;
    h.dense_entries = true;
    h.follow_pool_views = true;
    let pool = PoolInfo {
        id: 12,
        base: 0x3000_0000,
        len: 2 * PAGE,
        memory_entry: None,
    };
    h.memory.mapped(VA, PAGE, &pool, 0);
    h.register_buffer(key, VA as u64, 512);
    let heap = h.heap(HeapKind::Resource, handle, 1).unwrap();
    heap.records.set(crate::native::list::Records::Owned);
    let roots = [Some(Root::Table(heap.clone(), 0))];
    let scan = || h.remirror_tables(&roots, None);
    let a = View::Shader(key, None);
    record(handle, a.clone());
    scan();
    assert_eq!(heap.heap.borrow()[&0], (pool.base, 512));
    assert!(heap.mirrored.borrow().get(&0).unwrap().quick_buffer);

    // A is still published. Both lazy tables instead observe a different raw
    // record B, then A returns before the next submission reads this slot.
    let b = View::Shader(key, Some([0, 1, 0, 0, 8, 0, 4, 16, 0, 0]));
    record(handle, b.clone());
    let addresses = h.view_addresses(&heap).unwrap();
    let strides = h.view_strides(&heap).unwrap();
    // SAFETY: the host tables have at least one full slot and no GPU readers.
    let words = || unsafe {
        (
            addresses.ptr().cast::<[u32; 8]>().read_unaligned(),
            strides.ptr().cast::<u32>().read(),
        )
    };
    assert_eq!(words(), (h.address_words(Some(&b)), 16));
    record(handle, a.clone());
    if moved {
        h.memory.unmapped(1, 1);
    }
    assert!(!h.mirror_current(
        &heap,
        0,
        record_at(handle),
        h.memory.generation(),
        h.resources_epoch.get()
    ));
    scan();
    assert_eq!(
        words(),
        (h.address_words(Some(&a)), 4),
        "lazy tables must be repaired for A"
    );

    // A disjoint edit after both tables exist must keep this exact entry.
    let before = h.backend.writes.get();
    h.memory.unmapped(2, 1);
    scan();
    assert_eq!(h.backend.writes.get(), before);
    let current = |live| {
        let stamps = heap.mirrored.borrow();
        h.slot_current(
            &heap,
            0,
            stamps.get(&0).unwrap(),
            h.memory.generation(),
            h.resources_epoch.get(),
            || live,
        )
    };
    assert!(current(true));
    assert!(!current(false));
    heap.typed_pending.borrow_mut().set(0, true, true);
    assert!(!current(true));
    heap.typed_pending.borrow_mut().set(0, false, false);
    heap.pending_mirror.borrow_mut().insert(0, ([0; 12], 1, 1));
    assert!(!current(true));
    heap.pending_mirror.borrow_mut().remove(&0);
    let held = heap.title_views.borrow_mut().remove(&0).unwrap();
    assert!(!current(true));
    heap.title_views.borrow_mut().insert(0, held);

    h.memory.mapped(VA, PAGE, &pool, PAGE);
    assert!(!current(true));
    scan();
    assert_eq!(heap.heap.borrow()[&0], (pool.base + PAGE, 512));
    h.register_buffer(key, VA as u64 + 256, 64);
    h.memory.unmapped(3, 1);
    assert!(!current(true));
    scan();
    assert_eq!(heap.heap.borrow()[&0], (pool.base + PAGE + 256, 64));
    assert_eq!(words(), (h.address_words(Some(&a)), 4));
    for _ in 0..129 {
        h.memory.unmapped(4, 1);
    }
    assert!(!current(true), "bound on mapping history work");
    crate::descriptor::forget(key);
    h.drop_heap(handle);
    std::hint::black_box(records);
}
