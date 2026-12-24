use super::*;
use crate::native::host::mirror_tests::Recording;
use baremetal_formats::texture::{Desc, Swizzle};

const KEY: usize = 0x51f00;

struct Force(Option<bool>);
impl Force {
    fn enabled() -> Self {
        Self(TEST_RETAINED.replace(Some(true)))
    }
}
impl Drop for Force {
    fn drop(&mut self) {
        TEST_RETAINED.set(self.0);
    }
}

fn image(swizzle: Swizzle, bytes: u32, side: u32, height: u32, mips: u32) -> TextureInfo {
    let layout = Layout::new(&Desc {
        dimension: Dimension::Tex2d,
        width: side,
        height,
        depth: 1,
        mips,
        element_bytes: bytes,
        block: 4,
        samples: 1,
        swizzle,
    })
    .unwrap();
    TextureInfo {
        dimension: Dimension::Tex2d,
        format: if bytes == 8 { 71 } else { 78 },
        width: side,
        height,
        depth_or_layers: 1,
        flags: 0,
        memory: std::ptr::null(),
        size: layout.size as usize,
        layout,
    }
}

fn job(info: &TextureInfo, skip: usize, bytes: usize) -> Job {
    Job {
        #[cfg(target_vendor = "apple")]
        snapshot: None,
        #[cfg(target_vendor = "apple")]
        rows: false,
        key: KEY,
        serial: 1,
        pools: Arc::new(PoolTable::default()),
        memory: info.memory as usize,
        size: info.size,
        read_size: bytes,
        format: info.format,
        dimension: info.dimension,
        layout: info.layout.clone(),
        last: None,
        parts: None,
        uploaded_mips: 0,
        partial: false,
        skip,
        own: None,
    }
}

fn compare(a: &Ready, b: &Ready) {
    assert_eq!(a.blank, b.blank);
    assert_eq!(a.unreadable, b.unreadable);
    let (aa, ma, ra) = a.levels.as_ref().unwrap();
    let (bb, mb, rb) = b.levels.as_ref().unwrap();
    assert!(ra.is_ok() && rb.is_ok());
    assert_eq!((aa.len(), ma), (bb.len(), mb));
    for (x, y) in aa.iter().zip(bb) {
        assert_eq!(
            (x.mip, x.slice, x.row, x.slice_pitch),
            (y.mip, y.slice, y.row, y.slice_pitch)
        );
        assert!(x.texels == y.texels, "different mip {}", x.mip);
    }
}

#[test]
fn parsing_and_unsupported_inputs_keep_the_full_read() {
    for (value, expected) in [
        ("0", (0, false)),
        ("1", (1, false)),
        ("2", (2, false)),
        ("1,retained", (1, true)),
        ("2,retained", (2, true)),
        ("3,retained", (3, true)),
        ("3", (0, false)),
        ("2,other", (0, false)),
        ("retained", (0, false)),
    ] {
        assert_eq!(parse(Some(value)), expected);
    }
    let i = image(Swizzle::SW_4KB_S, 16, 1024, 1024, 11);
    assert_eq!(prefix(&i, 1), Some(344 * 1024));
    assert_eq!(prefix(&i, 0), None);
    assert_eq!(prefix(&i, 11), None);
    for flags in [RENDER_TARGET, UNORDERED_ACCESS, DEPTH_STENCIL] {
        let mut bad = i.clone();
        bad.flags = flags;
        assert_eq!(prefix(&bad, 1), None);
    }
    for bad in [
        TextureInfo {
            size: i.size - 1,
            ..i.clone()
        },
        TextureInfo {
            format: 28,
            ..i.clone()
        },
        TextureInfo {
            height: 4,
            ..i.clone()
        },
        TextureInfo {
            depth_or_layers: 2,
            ..i.clone()
        },
        TextureInfo {
            dimension: Dimension::Tex3d,
            ..i.clone()
        },
        image(Swizzle::LINEAR, 16, 1024, 1024, 11),
    ] {
        assert_eq!(prefix(&bad, 1), None);
    }
    let mut bad = i.clone();
    bad.layout.mips[1].offset += 1;
    assert_eq!(prefix(&bad, 1), None);
    bad = i.clone();
    bad.layout.mips.last_mut().unwrap().tail = None;
    assert_eq!(prefix(&bad, 1), None);
}

#[test]
fn every_kept_level_matches_with_unrelated_bytes_left_in_scratch() {
    let mut checked = 0;
    for sw in [
        Swizzle::SW_4KB_S,
        Swizzle::SW_4KB_D,
        Swizzle::SW_64KB_S,
        Swizzle::SW_64KB_D,
        Swizzle::SW_4KB_S_X,
        Swizzle::SW_64KB_S_X,
    ] {
        for (w, h, n) in [(1024, 1024, 11), (981, 467, 9), (2048, 1024, 3)] {
            for bytes in [8, 16] {
                let mut info = image(sw, bytes, w, h, n);
                if !info.layout.addressable() {
                    continue;
                }
                let data: Vec<u8> = (0..info.size)
                    .map(|i| (i ^ (i >> 9) ^ (i >> 17)) as u8)
                    .collect();
                info.memory = data.as_ptr();
                let mut scratch = vec![0xa7; info.size];
                for skip in 1..n as usize {
                    let len = prefix(&info, skip).expect("nonempty reverse layout");
                    let old = job(&info, skip, info.size).read(&mut Vec::new()).unwrap();
                    scratch.fill(0xa7);
                    let new = job(&info, skip, len).read(&mut scratch).unwrap();
                    assert_eq!(new.bytes, len);
                    assert!(scratch[len..].iter().all(|&x| x == 0xa7));
                    assert_eq!(new.hash, crate::native::content_hash::hash(&data[..len]));
                    compare(&old, &new);
                    checked += 1;
                }
            }
        }
    }
    assert!(checked >= 160, "checked {checked}");
}

fn apply(t: &mut Title<Recording>, job: &Job) {
    let ready = job.read(&mut Vec::new()).unwrap();
    t.sync_apply(Prepared {
        ready: vec![ready],
        took: Default::default(),
    });
}

#[test]
fn async_blank_probe_cannot_swallow_the_first_upload_after_an_upgrade() {
    use crate::native::memory::{PoolInfo, PoolObserver};
    let _force = Force::enabled();
    let mut info = image(Swizzle::SW_64KB_S, 16, 512, 512, 10);
    let mut data = vec![0u8; info.size];
    let pool = PoolInfo {
        id: 1,
        base: data.as_ptr() as usize,
        len: data.len(),
        memory_entry: None,
    };
    let va = pool.base;
    info.memory = va as *const u8;
    let tail = prefix(&info, 1).unwrap();
    let pools = Arc::new(PoolTable::default());
    pools.pool_created(&pool);
    pools.mapped(va, tail, &pool, 0);
    let mut t = Title::new(Recording::default(), pools.clone());
    // What is replaced at once here is replaced at the upload with it (`incoming_tests.rs`).
    t.incoming.fill_first = false;
    t.texture_created(KEY, info.clone());
    assert!(t.realize(KEY));
    t.textures.get_mut(&KEY).unwrap().last_named_epoch = 1;
    let initial = t.dirty_jobs();
    t.sync(initial);
    assert!(t.textures[&KEY].blank && t.trimmed.contains(&KEY));

    // A worker has found the coarse levels are no longer blank. As in
    // apply_probes, consume this result before beginning the new submission.
    data[..tail].fill(0x33);
    let mut dirty = FastSet::default();
    assert!(apply_probe(
        t.textures.get_mut(&KEY).unwrap(), KEY, None, ProbeSample::Blank(true),
        &mut dirty, &mut 0, &mut 0,
    ));
    t.blank_keys.retain(|k| *k != KEY);
    let earlier = t.jobs(dirty.into_iter().collect());
    assert_eq!((earlier.len(), earlier[0].skip), (1, 1));

    // The next submission sees all the pages. begin_sync replaces the
    // image and dirty_jobs takes its only pending initial upload.
    data[tail..].fill(0x7b);
    pools.mapped(va + tail, data.len() - tail, &pool, tail);
    let current = t.dirty_jobs();
    assert_eq!((current.len(), current[0].skip), (1, 0));
    assert_ne!(earlier[0].serial, current[0].serial);
    let merged = merge_probe_jobs(current, earlier);
    assert_eq!(merged.len(), 1);
    t.sync(merged);
    assert!(t.dirty_jobs().is_empty());
    assert_eq!(t.uploads_of(KEY), 1, "replacement left blank with no retry");
    assert_eq!(t.textures[&KEY].last, Some(crate::native::content_hash::hash(&data)));
    watch(|w| assert_eq!(w.entries[&KEY].1, info.size));
    t.texture_released(KEY);
}

#[test]
fn scan_blank_write_transfer_and_restore_share_one_range() {
    let _force = Force::enabled();
    let mut info = image(Swizzle::SW_4KB_S, 16, 1024, 1024, 11);
    let mut mem = vec![0u8; info.size];
    info.memory = mem.as_ptr();
    let len = prefix(&info, 1).unwrap();
    let mut t = Title::new(Recording::default(), Arc::new(PoolTable::default()));
    t.texture_created(KEY, info.clone());
    assert!(t.realize(KEY));
    t.replace_levels(KEY, 1, &info.host_desc_without(1).unwrap(), 1)
        .unwrap();
    let one = |t: &Title<Recording>, k| t.jobs(vec![k]).pop().unwrap();
    let fresh = one(&t, KEY);
    assert_eq!((fresh.size, fresh.read_size), (info.size, len));
    let mut empty = Vec::new();
    fresh.read(&mut empty).unwrap();
    assert_eq!(empty.len(), len);
    apply(&mut t, &fresh);
    assert!(t.textures[&KEY].blank);
    let mut local = Watch::default();
    watch(|w| {
        assert_eq!(w.entries[&KEY].1, len);
        local.entries.insert(KEY, w.entries[&KEY]);
        local.seen.insert(KEY, w.seen[&KEY]);
    });
    let isolated = std::sync::Mutex::new(Some(local));
    let round = || scan_round(&isolated, &mut vec![0; 65536], false).textures;
    assert_eq!(round(), [1, len as u64, 0]);
    mem[len..].fill(0xb5);
    assert_eq!(round(), [1, len as u64, 0]);
    let again = one(&t, KEY);
    assert!(again.read(&mut Vec::new()).unwrap().levels.is_none());
    assert!(!probe_nonzero(
        info.memory as usize,
        len,
        &info.layout,
        &mut Vec::new()
    ));
    mem[..len].fill(0x2a);
    assert!(probe_nonzero(
        info.memory as usize,
        len,
        &info.layout,
        &mut Vec::new()
    ));
    assert_eq!(round(), [1, len as u64, 1]);
    apply(&mut t, &again);
    assert!(!t.textures[&KEY].blank);
    assert_eq!(
        t.textures[&KEY].last,
        Some(crate::native::content_hash::hash(&mem[..len]))
    );
    t.texture_created(KEY + 1, info.clone());
    assert!(t.realize(KEY + 1));
    assert_eq!(t.owner_of(KEY + 1), KEY);
    t.texture_released(KEY);
    watch(|w| assert_eq!(w.entries[&(KEY + 1)].1, len));
    let old = one(&t, KEY + 1);
    t.replace_levels(KEY + 1, 0, &info.desc().unwrap(), 0)
        .unwrap();
    apply(&mut t, &old);
    assert_eq!(t.textures[&(KEY + 1)].last, None);
    let restored = one(&t, KEY + 1);
    assert_eq!((restored.skip, restored.read_size), (0, info.size));
    let check = restored.read(&mut Vec::new()).unwrap();
    assert!(check.levels.unwrap().0[0].texels.iter().all(|&v| v == 0xb5));
    apply(&mut t, &restored);
    watch(|w| assert_eq!(w.entries[&(KEY + 1)].1, info.size));
    assert_eq!(
        t.textures[&(KEY + 1)].last,
        Some(crate::native::content_hash::hash(&mem))
    );
    t.texture_released(KEY + 1);
}

#[test]
#[ignore = "paired release measurements with generated BC images"]
fn paired_retained_reads() {
    use std::hint::black_box;
    use std::time::Instant;
    for (w, skip, sw) in [
        (1024, 1, Swizzle::SW_4KB_S),
        (2048, 2, Swizzle::SW_64KB_S),
        (4096, 2, Swizzle::SW_4KB_S),
    ] {
        let mut info = image(sw, 16, w, w, w.ilog2() + 1);
        let data: Vec<u8> = (0..info.size)
            .map(|i| (i ^ (i >> 9) ^ (i >> 17)) as u8)
            .collect();
        info.memory = data.as_ptr();
        let len = prefix(&info, skip).unwrap();
        let mut old = job(&info, skip, info.size);
        let mut new = job(&info, skip, len);
        let a = old.read(&mut Vec::new()).unwrap();
        let b = new.read(&mut Vec::new()).unwrap();
        compare(&a, &b);
        let mut scratch = vec![0xa7; info.size];
        for mode in ["fresh", "reuse", "unchanged"] {
            if mode == "unchanged" {
                old.last = Some(a.hash);
                new.last = Some(b.hash);
            }
            let n = (32_usize << 20).div_ceil(info.size);
            let mut run = |job: &Job| {
                let start = Instant::now();
                for _ in 0..n {
                    if mode == "fresh" {
                        scratch = Vec::new();
                    }
                    let r = job.read(&mut scratch).unwrap();
                    assert_eq!(r.levels.is_none(), mode == "unchanged");
                    black_box(r);
                }
                start.elapsed().as_nanos()
            };
            for pair in 0..=16 {
                let mut ns = [0; 2];
                for index in [pair % 2, 1 - pair % 2] {
                    ns[index] = run([&old, &new][index]);
                }
                if pair != 0 {
                    println!(
                        "retained {w} {skip} {mode} {n} {} {len} {pair} {} {}",
                        info.size, ns[0], ns[1]
                    );
                }
            }
        }
    }
}

#[test]
fn reads_only_a_mapped_tail_then_follows_the_next_mapping() {
    let _force = Force::enabled();
    use crate::native::memory::{PoolInfo, PoolObserver};
    let mut info = image(Swizzle::SW_64KB_S, 16, 1024, 1024, 11);
    let mut mem = vec![0x39u8; info.size];
    info.memory = mem.as_ptr();
    let base = mem.as_ptr() as usize;
    let page = 65536;
    let len = prefix(&info, 1).unwrap();
    let pool = PoolInfo {
        id: 7,
        base,
        len: info.size,
        memory_entry: None,
    };
    let old = job(&info, 1, info.size);
    let mut new = job(&info, 1, len);
    new.pools = old.pools.clone();
    old.pools.pool_created(&pool);
    old.pools.mapped(base + len, info.size - len, &pool, len);
    // Although the backing array remains readable, no retained page is mapped.
    let mut scratch = vec![0x55; info.size];
    let absent = new.read(&mut scratch).unwrap();
    assert!(absent.unreadable && absent.blank && scratch[..len].iter().all(|&v| v == 0));
    assert!(scratch[len..].iter().all(|&v| v == 0x55));
    let mut w = Watch::default();
    assert!(w.register_sampled(KEY, (base, len, false, 1), info.size));
    w.pools.insert(KEY, old.pools.clone());
    w.seen.insert(KEY, absent.hash);
    let watched = std::sync::Mutex::new(Some(w));
    let scan = || scan_round(&watched, &mut vec![0; page], false).textures;
    let nonzero = || probe_nonzero_in(Some(&old.pools), base, len, &info.layout, &mut Vec::new());
    assert!(!nonzero());
    assert_eq!(scan(), [1, len as u64, 0]);
    assert_eq!(scan(), [1, len as u64, 0]);
    old.pools.mapped(base, page, &pool, 0);
    assert!(nonzero());
    assert_eq!(scan(), [1, len as u64, 1]);
    assert_eq!(scan(), [1, len as u64, 0]);
    let first = new.read(&mut scratch).unwrap();
    assert!(first.unreadable && !first.blank);
    watch_in(&watched, |w| assert_eq!(w.seen[&KEY], first.hash));
    compare(&old.read(&mut Vec::new()).unwrap(), &first);
    new.last = Some(first.hash);
    old.pools.mapped(base + page, len - page, &pool, page);
    let all = new.read(&mut scratch).unwrap();
    assert!(!all.unreadable);
    compare(&old.read(&mut Vec::new()).unwrap(), &all);
    old.pools.unmapped(base, page);
    mem[..page].fill(0x67);
    let gap = new.read(&mut scratch).unwrap();
    assert!(gap.unreadable);
    assert_eq!(scan(), [1, len as u64, 1]);
    watch_in(&watched, |w| assert_eq!(w.seen[&KEY], gap.hash));
    compare(&old.read(&mut Vec::new()).unwrap(), &gap);
    assert!(scratch[..page].iter().all(|&v| v == 0));
    old.pools.mapped(base, page, &pool, 0);
    let remap = new.read(&mut scratch).unwrap();
    assert!(!remap.unreadable);
    assert_ne!(remap.hash, all.hash);
    compare(&old.read(&mut Vec::new()).unwrap(), &remap);
}

#[test]
fn stale_short_jobs_cannot_move_a_whole_image_baseline() {
    let _force = Force::enabled();
    let mut info = image(Swizzle::SW_64KB_S, 16, 1024, 1024, 11);
    let mem = vec![0xf3; info.size];
    info.memory = mem.as_ptr();
    let k = KEY + 2;
    let mut t = Title::new(Recording::default(), Arc::new(PoolTable::default()));
    t.texture_created(k, info.clone());
    assert!(t.realize(k));
    t.replace_levels(k, 1, &info.host_desc_without(1).unwrap(), 1)
        .unwrap();
    let fresh = t.jobs(vec![k]).pop().unwrap();
    assert!(fresh.read_size < info.size);
    for flags in [(true, false, 0), (false, true, 0), (false, false, u32::MAX)] {
        let x = t.textures.get_mut(&k).unwrap();
        (x.gpu_written, x.barrier_owned, x.uploaded_mips) = flags;
        assert_eq!(x.sync_size(), info.size);
    }
    apply(&mut t, &fresh);
    assert!(t.textures[&k].last.is_none());
    watch(|w| assert!(w.dirty.contains(&k)));
    let whole = t.jobs(vec![k]).pop().unwrap();
    apply(&mut t, &whole);
    assert_eq!(
        t.textures[&k].last,
        Some(crate::native::content_hash::hash(&mem))
    );
    t.texture_released(k);
}

#[test]
fn current_upload_wins_even_when_the_two_read_extents_are_identical() {
    let info = image(Swizzle::SW_64KB_S, 16, 512, 512, 10);
    let make = |key, serial| Job { key, serial, ..job(&info, 0, info.size) };
    let jobs = merge_probe_jobs(
        vec![make(2, 8), make(3, 9)],
        vec![make(1, 1), make(2, 2), make(3, 9)],
    );
    let mut kept: Vec<_> = jobs.iter().map(|j| (j.key, j.serial)).collect();
    kept.sort_unstable();
    assert_eq!(kept, [(1, 1), (2, 8), (3, 9)]);
    assert_eq!(merge_probe_jobs(vec![], vec![make(1, 1)]).len(), 1);
    assert_eq!(merge_probe_jobs(vec![make(1, 1)], vec![]).len(), 1);
}

fn streaming_hole(drop_all: bool) {
    use crate::native::memory::{PoolInfo, PoolObserver};
    let _drop = force_drop_top_mip();
    let _retain = Force::enabled();
    let mut info = image(Swizzle::SW_64KB_S, 16, 1024, 1024, 11);
    let data = vec![0x43u8; info.size];
    let va = data.as_ptr() as usize;
    info.memory = va as *const u8;
    let pool = PoolInfo { id: 7, base: va, len: data.len(), memory_entry: None };
    let pools = Arc::new(PoolTable::default());
    pools.pool_created(&pool);
    let small = prefix(&info, 2).unwrap();
    let visible = prefix(&info, 1).unwrap();
    assert!(small < visible && visible < info.size);
    pools.mapped(va, small, &pool, 0);
    let mut t = Title::new(Recording::default(), pools.clone());
    // What is replaced at once here is replaced at the upload with it (`incoming_tests.rs`).
    t.incoming.fill_first = false;
    t.texture_created(KEY, info.clone());
    assert!(t.realize(KEY));
    t.textures.get_mut(&KEY).unwrap().last_named_epoch = 1;
    let current = t.dirty_jobs();
    t.sync(current);
    let serial = t.textures[&KEY].serial;
    assert_eq!(t.host.dropped_count(KEY), 2);
    if drop_all {
        pools.unmapped(va, small);
    } else {
        // The uppermost level is intentionally left out on the phone. The next
        // level is still a hole. Only the lower levels have visible texels.
        pools.mapped(va + visible, info.size - visible, &pool, visible);
    }
    t.upgrade_trimmed_textures();
    assert_eq!(t.host.dropped_count(KEY), 2, "no visible fine level arrived");
    assert_eq!(t.textures[&KEY].serial, serial);
    assert!(t.trimmed.contains(&KEY));
    if drop_all {
        pools.mapped(va, small, &pool, 0);
    }
    pools.mapped(va + small, visible - small, &pool, small);
    let current = t.dirty_jobs();
    assert_eq!((current.len(), current[0].skip), (1, 1));
    assert_ne!(current[0].serial, serial);
    t.sync(current);
    assert_eq!(t.host.dropped_count(KEY), 1);
    assert!(!t.trimmed.contains(&KEY));
    assert_eq!(t.textures[&KEY].last, Some(crate::native::content_hash::hash(&data[..visible])));
    t.texture_released(KEY);
}

#[test]
fn streaming_hole_ignores_a_newly_mapped_omitted_level() {
    streaming_hole(false);
}

#[test]
fn streaming_hole_does_not_promote_on_unmap() {
    streaming_hole(true);
}

#[test]
fn streaming_hole_checks_only_levels_the_phone_can_show() {
    use crate::native::memory::{PoolInfo, PoolObserver};
    let mut info = image(Swizzle::SW_64KB_S, 16, 4096, 4096, 13);
    let data = vec![0u8; info.size];
    let va = data.as_ptr() as usize;
    info.memory = va as *const u8;
    let pool = PoolInfo { id: 8, base: va, len: data.len(), memory_entry: None };
    let pools = PoolTable::default();
    pools.pool_created(&pool);
    assert!(info.layout.first_tail_mip >= 3);
    let small = prefix(&info, 3).unwrap();
    let visible = prefix(&info, 2).unwrap();
    let fine = prefix(&info, 1).unwrap();
    assert_eq!(mapped_mip_drop(&info, &pools, 2), None);
    pools.mapped(va, small, &pool, 0);
    for mask in 0u8..8 {
        pools.unmapped(va + small, info.size - small);
        for (i, (lo, hi)) in [(fine, info.size), (visible, fine), (small, visible)].into_iter().enumerate() {
            if mask & (1 << i) != 0 {
                pools.mapped(va + lo, hi - lo, &pool, lo);
            }
        }
        for floor in 0..=2 {
            let first = (floor..3).find(|m| mask & (1 << m) != 0).unwrap_or(3);
            assert_eq!(mapped_mip_drop(&info, &pools, floor), Some(first), "mask {mask}, floor {floor}");
        }
    }
}

#[test]
fn archives_without_the_levels_decide_over_the_setting() {
    for asked in [None, Some("0"), Some("1"), Some("1,retained"), Some("2"), Some("2,retained")] {
        assert_eq!(super::possible(super::parse(asked), 2), (2, true), "{asked:?}");
        assert_eq!(super::possible(super::parse(asked), 3), (3, true), "{asked:?}");
        assert_eq!(super::possible(super::parse(asked), 0), super::parse(asked), "{asked:?}");
    }
    assert_eq!(super::possible(super::parse(Some("3,retained")), 2), (3, true), "asked for less than they hold");
}

/// `3,retained`: a bump or mask map keeps what is at most 256 texels a side, by the format the title gives; everything
/// else is as with `2,retained`.
#[test]
fn data_maps_are_shown_at_256_by_their_format() {
    let floor = |value: &str, format: u32, side: u32, height: u32, mips: u32| {
        let _setting = super::force_value(value);
        TextureInfo { format, ..image(Swizzle::SW_64KB_S, 16, side, height, mips) }.dropped_levels()
    };
    // Linear BC1, BC3, BC5, BC7.
    for format in [71, 77, 82, 83, 84, 98] {
        for (side, height, mips, two, three) in [
            (4096, 4096, 13, 2, 4), (2048, 1024, 12, 1, 3), (1024, 1024, 11, 1, 2), (512, 512, 10, 0, 1), (512, 16, 10, 0, 1),
            (64, 512, 10, 0, 1), (300, 300, 9, 0, 1), (256, 256, 9, 0, 0), (1024, 1024, 1, 0, 0), (1024, 1024, 2, 1, 1),
            // Interface pictures: two levels. Writing and pictures, which stay as they are.
            (512, 256, 2, 0, 0), (512, 64, 2, 0, 0), (1024, 64, 4, 1, 1), (4096, 4096, 7, 2, 2), (512, 512, 5, 0, 1),
        ] {
            assert_eq!(floor("2,retained", format, side, height, mips), two, "{format} {side} {mips}");
            assert_eq!(floor("3,retained", format, side, height, mips), three, "{format} {side} {mips}");
        }
    }
    // Colour, typeless, HDR, uncompressed and whole-number textures, and BC4: writing and material numbers.
    for format in [79, 80, 81, 72, 75, 78, 99, 70, 73, 76, 97, 95, 96, 28, 29, 30, 12, 57, 62] {
        for (side, mips, levels) in [(4096, 13, 2), (1024, 11, 1), (512, 10, 0)] {
            assert_eq!(floor("3,retained", format, side, side, mips), levels, "{format} {side}");
        }
    }
    let _setting = super::force_value("3,retained");
    let map = image(Swizzle::SW_64KB_S, 16, 1024, 1024, 11);
    for flags in [RENDER_TARGET, UNORDERED_ACCESS, DEPTH_STENCIL] {
        assert_eq!(TextureInfo { format: 98, flags, ..map.clone() }.dropped_levels(), 0, "{flags}");
    }
    assert_eq!(TextureInfo { format: 98, dimension: Dimension::Tex3d, ..map }.dropped_levels(), 0);
}

/// The levels left out are never looked at: what memory holds there does not reach the host texture.
#[test]
fn the_left_out_levels_of_a_data_map_are_never_read() {
    use crate::native::memory::{PoolInfo, PoolObserver};
    for (value, format, side) in [("2,retained", 98, 512), ("3,retained", 98, 256), ("3,retained", 99, 512)] {
        let _setting = super::force_value(value);
        let mut info = TextureInfo { format, ..image(Swizzle::SW_64KB_S, 16, 1024, 1024, 11) };
        let kept = prefix(&info, (1024u32 / side).ilog2() as usize).unwrap();
        let mut data = vec![0x33u8; info.size];
        data[kept..].fill(0xEE);
        let pool = PoolInfo { id: 1, base: data.as_ptr() as usize, len: data.len(), memory_entry: None };
        info.memory = data.as_ptr();
        let pools = Arc::new(PoolTable::default());
        pools.pool_created(&pool);
        pools.mapped(pool.base, data.len(), &pool, 0);
        let mut t = Title::new(Recording::default(), pools);
        t.host.backend.keep_steps.set(true);
        t.texture_created(KEY, info.clone());
        assert!(t.realize(KEY));
        t.textures.get_mut(&KEY).unwrap().last_named_epoch = 1;
        let jobs = t.dirty_jobs();
        assert_eq!((jobs.len(), jobs[0].read_size, jobs[0].skip), (1, kept, 11 - side.ilog2() as usize - 1), "{value} {format}");
        t.sync(jobs);
        assert_eq!(t.uploads_of(KEY), 1);
        let texels = t.host.backend.texels.borrow();
        assert!(!texels.is_empty() && texels.values().all(|l| l.iter().all(|&b| b == 0x33)), "{value} {format}");
        drop(texels);
        t.texture_released(KEY);
    }
}
