//! What heap entries show while a texture is made again (`textures/incoming.rs`): the GPU reads
//! them at any moment, so a texture shown before it is filled is seen empty. Each fault is shown
//! with the switch off and gone with it on.

use super::*;
use crate::native::host::mirror_tests::{Recording, Step};
use crate::native::list::NativeHeap;
use crate::native::memory::{PoolInfo, PoolObserver};
use baremetal_backend::resources::HeapKind;
use baremetal_formats::texture::{Desc, Swizzle};

pub(in crate::native::textures) const KEY: usize = 0x51f40;
const PAGE: usize = 1 << 16;

/// Title memory in one pool at its own address, and a 1024 x 1024 sRGB BC7 texture of 11 levels in it that entry 0 of a
/// heap shows.
pub(in crate::native::textures) struct Scene {
    pub(in crate::native::textures) t: Title<Recording>,
    pools: Arc<PoolTable>,
    pool: PoolInfo,
    pub(in crate::native::textures) memory: Vec<u8>,
    pub(in crate::native::textures) info: TextureInfo,
    heap: Rc<NativeHeap<Recording>>,
    _record: Box<[u32; 8]>,
    _retained: Box<dyn std::any::Any>,
}

impl Scene {
    /// `mapped`: bytes of the texture mapped from its start; its levels hold `0x33`.
    fn new(fill_first: bool, mapped: Option<usize>) -> Self {
        Self::with(mapped, |t| {
            t.incoming.fill_first = fill_first;
            t.marks = marks::Marks::new(false);
        })
    }

    /// `set` says what is on before the texture is made.
    pub(in crate::native::textures) fn with(mapped: Option<usize>, set: impl FnOnce(&mut Title<Recording>)) -> Self {
        // The same bytes are read whatever the environment asks of the reads.
        let retained = Box::new(retained::force(false));
        let layout = Layout::new(&Desc {
            dimension: Dimension::Tex2d,
            width: 1024,
            height: 1024,
            depth: 1,
            mips: 11,
            element_bytes: 16,
            block: 4,
            samples: 1,
            swizzle: Swizzle::SW_64KB_S,
        })
        .unwrap();
        let memory = vec![0x33u8; layout.size as usize];
        let info = TextureInfo {
            dimension: Dimension::Tex2d,
            // (a colour texture: a data map of this size has no level to spare with `3,retained`)
            format: 99,
            width: 1024,
            height: 1024,
            depth_or_layers: 1,
            flags: 0,
            memory: memory.as_ptr(),
            size: layout.size as usize,
            layout,
        };
        let pool = PoolInfo { id: 1, base: memory.as_ptr() as usize, len: memory.len(), memory_entry: None };
        let pools = Arc::new(PoolTable::default());
        pools.pool_created(&pool);
        pools.mapped(pool.base, mapped.unwrap_or(info.size), &pool, 0);
        let mut t = Title::new(Recording::default(), pools.clone());
        set(&mut t);
        t.host.backend.keep_steps.set(true);
        t.texture_created(KEY, info.clone());
        assert!(t.realize(KEY));
        // What `BAREMETAL_TEXTURE_TOPS_WHEN_NAMED` waits for.
        t.textures.get_mut(&KEY).unwrap().last_named_epoch = 1;
        let record = Box::new([0u32; 8]);
        let start = record.as_ptr() as u64;
        let heap = t.host.heap(HeapKind::Resource, start, 1).unwrap();
        crate::descriptor::create_srv(std::ptr::null_mut(), KEY as _, std::ptr::null(), start);
        assert!(t.host.mirror(start).unwrap());
        let mut scene = Self { t, pools, pool, memory, info, heap, _record: record, _retained: retained };
        scene.t.sync_dirty();
        assert_eq!(scene.t.uploads_of(KEY), 1, "filled once");
        scene
    }

    pub(in crate::native::textures) fn floor(&self) -> usize {
        self.info.dropped_levels()
    }

    pub(in crate::native::textures) fn dropped(&self) -> usize {
        self.t.textures[&KEY].dropped
    }

    pub(in crate::native::textures) fn map(&self, from: usize, to: usize) {
        self.pools.mapped(self.pool.base + from, to - from, &self.pool, from);
    }

    /// The title unmaps these bytes: a read of them gives zeros from now on.
    pub(in crate::native::textures) fn unmap(&mut self, from: usize, to: usize) {
        self.pools.unmapped(self.pool.base + from, to - from);
        self.memory[from..to].fill(0);
    }

    /// Entry 0 shows the texture no more.
    pub(in crate::native::textures) fn hide(&self) {
        assert_eq!(self.heap.take_entries(KEY), [0]);
    }

    /// The host texture entry 0 shows.
    pub(in crate::native::textures) fn shown(&self) -> usize {
        let (texture, kind) = self.heap.heap.borrow()[&0];
        assert_eq!(kind, u32::MAX, "entry 0 shows no texture");
        texture
    }

    /// The first texel byte of title level `mip` in what entry 0 shows; 0 where nothing was uploaded.
    pub(in crate::native::textures) fn texel(&self, mip: usize) -> u8 {
        let texels = self.t.host.backend.texels.borrow();
        let mip = mip.checked_sub(self.dropped()).expect("a level the host texture has");
        texels.get(&(self.shown(), mip, 0)).map_or(0, |t| t[0])
    }

    /// The host textures an entry was written to show before any level of them was filled, and
    /// those a level was uploaded into while an entry showed them, from step `since` on.
    pub(in crate::native::textures) fn seen_empty(&self, since: usize) -> (Vec<usize>, Vec<usize>) {
        let steps = self.t.host.backend.steps.borrow();
        let (mut empty, mut rewritten) = (Vec::new(), Vec::new());
        for (i, &step) in steps.iter().enumerate().skip(since) {
            match step {
                Step::Entry(t) if !steps[..i].contains(&Step::Filled(t)) => empty.push(t),
                Step::Filled(t) if steps[..i].contains(&Step::Entry(t)) => rewritten.push(t),
                _ => {}
            }
        }
        rewritten.dedup();
        (empty, rewritten)
    }

    pub(in crate::native::textures) fn step(&self) -> usize {
        self.t.host.backend.steps.borrow().len()
    }

    /// Syncs until a refused wish may be asked again.
    fn wait(&mut self) {
        for _ in 0..FIRST_WAIT {
            self.t.sync_dirty();
        }
    }
}

impl Drop for Scene {
    fn drop(&mut self) {
        self.t.texture_released(KEY);
        crate::descriptor::forget(KEY);
    }
}

/// The budget shrinks a texture, and it is named again: twice a new host texture. Off, both were
/// shown before they were filled, so the work the GPU was running sampled an empty texture.
#[test]
fn a_texture_made_again_is_shown_once_it_is_filled() {
    for on in [false, true] {
        let mut s = Scene::new(on, None);
        let (first, since) = (s.shown(), s.step());
        assert!(s.t.shrink(KEY) > 0);
        assert!(s.t.shrunk.contains(&KEY), "small on purpose from now on");
        if on {
            assert_eq!((s.shown(), s.dropped()), (first, s.floor()), "the old copy until the small one is filled");
        }
        s.t.sync_dirty();
        assert_eq!((s.dropped(), s.texel(2)), (2, 0x33));
        let (empty, rewritten) = s.seen_empty(since);
        assert_eq!(empty.len(), usize::from(!on), "shown empty when shrunk");
        assert_eq!(rewritten.len(), usize::from(!on));

        let (small, since) = (s.shown(), s.step());
        s.t.restore_shrunk(KEY);
        if on {
            assert_eq!(s.shown(), small, "the small copy until the whole one is filled");
        }
        s.t.sync_dirty();
        assert_eq!((s.dropped(), s.texel(s.floor())), (s.floor(), 0x33));
        assert!(!s.t.shrunk.contains(&KEY) && !s.t.trimmed.contains(&KEY));
        assert_eq!(s.seen_empty(since).0.len(), usize::from(!on), "shown empty when made whole");
        assert!(s.t.incoming.wishes.is_empty() && s.t.unloaded.is_empty());
        assert_eq!(s.t.budget.live, s.t.textures[&KEY].host_bytes, "the budget counts what is shown");
        // Nothing is read again: hashes, samples and the scanner's baseline are of what it holds.
        let uploads = s.t.host.backend.take_texture_uploads().len();
        s.t.sync_textures();
        assert_eq!(s.t.host.backend.take_texture_uploads().len(), 0, "{uploads} before");
    }
}

/// A shrunk texture is named again after the title unmapped its pages. Off, it was made whole
/// from zeros: black until the scanner found its next contents. On, it stays small and right, and
/// becomes whole once memory holds it.
#[test]
fn a_shrunk_texture_whose_pages_are_gone_keeps_its_picture() {
    for on in [false, true] {
        let mut s = Scene::new(on, None);
        s.t.shrink(KEY);
        s.t.sync_dirty();
        let small = s.shown();
        s.unmap(0, s.info.size);
        s.t.restore_shrunk(KEY);
        s.t.sync_dirty();
        if !on {
            assert_eq!((0..11).skip(s.dropped()).map(|m| s.texel(m)).max(), Some(0), "all levels black");
            continue;
        }
        assert_eq!((s.shown(), s.texel(2)), (small, 0x33), "the picture it had");
        assert!(s.t.shrunk.contains(&KEY), "asked for again later");
        // Its coarse levels are mapped again, and then all, with other contents.
        s.memory.fill(0x44);
        let coarse = kept_end(&s.info.layout, 1);
        s.map(0, coarse);
        s.wait();
        s.t.restore_shrunk(KEY);
        s.t.sync_dirty();
        assert_eq!((s.dropped(), s.texel(1)), (1, 0x44), "the levels that are there");
        s.map(coarse, s.info.size);
        s.wait();
        assert_eq!((s.dropped(), s.texel(s.floor())), (s.floor(), 0x44), "whole again");
        assert!(!s.t.shrunk.contains(&KEY) && !s.t.trimmed.contains(&KEY));
    }
}

/// The budget shrinks a texture whose pages are gone, or hold zeros by now. Off, the small copy
/// was filled with them. On, it is made from the levels the copy has: the memory is freed and
/// the picture stays.
#[test]
fn a_texture_is_shrunk_from_its_copy_when_its_memory_holds_it_no_more() {
    for on in [false, true] {
        for gone in [true, false] {
            let mut s = Scene::new(on, None);
            let whole = s.t.textures[&KEY].host_bytes;
            if gone {
                s.unmap(0, s.info.size);
            } else {
                s.memory.fill(0);
            }
            s.t.shrink(KEY);
            s.t.sync_dirty();
            assert_eq!(s.dropped(), 2);
            assert!(s.t.budget.live * 2 < whole, "freed");
            assert_eq!(s.texel(2), if on { 0x33 } else { 0 }, "its largest level left");
            assert_eq!(s.texel(10), if on { 0x33 } else { 0 }, "its smallest");
        }
    }
}

/// Part of a texture is unmapped after it was filled, and something asks for it to be read again
/// (the scanner saw the hole). Off, the hole was uploaded over its texels as zeros. On, it keeps
/// its picture until its pages are back, and takes what they hold then.
#[test]
fn a_hole_in_memory_is_not_uploaded_over_a_texture() {
    for on in [false, true] {
        let mut s = Scene::new(on, None);
        let floor = s.floor();
        // The coarse half of its finest level kept, and nothing of the coarser ones.
        let from = kept_end(&s.info.layout, floor + 1);
        s.unmap(0, from + PAGE);
        watch(|w| w.dirty.insert(KEY));
        s.t.sync_dirty();
        let coarser = s.texel(floor + 1);
        assert_eq!(coarser, if on { 0x33 } else { 0 }, "a level that was unmapped");
        if !on {
            continue;
        }
        // Read once, not at every sync.
        assert!(watch(|w| w.seen.get(&KEY).copied()).is_some());
        assert!(s.t.sync_jobs().is_empty());
        s.memory.fill(0x44);
        s.map(0, from + PAGE);
        watch(|w| w.dirty.insert(KEY));
        s.t.sync_dirty();
        assert_eq!((s.texel(floor), s.texel(10)), (0x44, 0x44));
    }
}

/// The title maps a texture's finer level before it has read the level in. Off, the texture was
/// made again with that level black. On, it gets the level when it holds texels.
#[test]
fn a_level_that_is_mapped_but_still_zero_is_not_shown() {
    for on in [false, true] {
        let floor = Scene::new(on, None).floor();
        let coarse = kept_end(&Scene::new(on, None).info.layout, floor + 1);
        let mut s = Scene::new(on, Some(coarse));
        assert_eq!(s.dropped(), floor + 1, "without the level that is not mapped");
        let had = s.shown();
        s.memory[coarse..].fill(0);
        s.map(coarse, s.info.size);
        s.t.sync_dirty();
        if !on {
            assert_eq!((s.dropped(), s.texel(floor)), (floor, 0), "its finest level is black");
            continue;
        }
        assert_eq!((s.shown(), s.dropped()), (had, floor + 1));
        assert!(s.t.trimmed.contains(&KEY));
        // Not read again at every sync, but looked at again without a new mapping.
        s.t.upgrade_trimmed_textures();
        assert!(s.t.sync_jobs().is_empty());
        s.memory[coarse..].fill(0x33);
        s.wait();
        assert_eq!((s.dropped(), s.texel(floor)), (floor, 0x33));
        assert!(!s.t.trimmed.contains(&KEY));
    }
}

/// The coarse levels a texture shows change while its finer ones are mapped and still empty. The
/// read that looked for the finer ones brings the coarse ones up to date.
#[test]
fn a_refused_wish_does_not_lose_a_change() {
    let floor = Scene::new(true, None).floor();
    let coarse = kept_end(&Scene::new(true, None).info.layout, floor + 1);
    let mut s = Scene::new(true, Some(coarse));
    let had = s.shown();
    s.memory[..coarse].fill(0x44);
    s.memory[coarse..].fill(0);
    s.map(coarse, s.info.size);
    watch(|w| w.dirty.insert(KEY));
    s.t.sync_dirty();
    assert_eq!((s.shown(), s.dropped(), s.texel(floor + 1)), (had, floor + 1, 0x44));
}

/// A texture the GPU wrote, released or given all its levels while its new copy was read is left
/// alone, and a restore while the small copy is not there yet calls the shrink off.
#[test]
fn a_wish_ends_with_the_copy_it_was_made_for() {
    let mut s = Scene::new(true, None);
    let first = s.shown();
    s.t.shrink(KEY);
    assert_eq!(s.t.incoming.why(KEY), Some(Why::Shrunk));
    let jobs = s.t.dirty_jobs();
    assert_eq!(jobs.len(), 1);
    s.t.restore_shrunk(KEY);
    assert!(s.t.incoming.wishes.is_empty() && !s.t.shrunk.contains(&KEY));
    s.t.sync(jobs);
    assert_eq!((s.shown(), s.dropped()), (first, s.floor()), "called off");

    s.t.shrink(KEY);
    let jobs = s.t.dirty_jobs();
    s.t.textures.get_mut(&KEY).unwrap().gpu_written = true;
    s.t.sync(jobs);
    assert_eq!(s.shown(), first, "the GPU's from now on");
    assert!(s.t.incoming.wishes.is_empty() && !s.t.shrunk.contains(&KEY));
    s.t.textures.get_mut(&KEY).unwrap().gpu_written = false;

    s.t.shrink(KEY);
    let jobs = s.t.dirty_jobs();
    s.t.texture_released(KEY);
    s.t.sync(jobs);
    assert!(s.t.incoming.wishes.is_empty() && s.t.textures.is_empty());
}

/// A GPU copy names the top level of a texture made without it. Off, its entry showed the new
/// texture before it was filled. On, the new one is filled first: from memory, or where that does not
/// hold the top level (`mapped` in part) with the picture the last copy had. The copy lands in it.
#[test]
fn a_texture_given_all_its_levels_for_a_copy_is_filled_before_it_is_shown() {
    use crate::native::copies::{Copied, Rows, Start, TextureCopy};
    use crate::native::list::{Cmd, NativeList};
    let coarse = kept_end(&Scene::new(true, None).info.layout, 1);
    for (on, whole) in [(false, true), (true, true), (false, false), (true, false)] {
        let mut s = Scene::new(true, (!whole).then_some(coarse));
        s.t.incoming.fill_copied = on;
        if whole {
            assert!(s.t.shrink(KEY) > 0);
            s.t.sync_dirty();
        } else {
            s.memory[coarse..].fill(0);
        }
        assert_eq!(s.dropped(), if whole { 2 } else { 1 });
        let (last, since) = (s.shown(), s.step());
        let rows = [0x99u8; 4096];
        let copy = TextureCopy::FromRows {
            src: Rows { address: rows.as_ptr() as u64, len: rows.len(), row_pitch: 256, slice_pitch: 4096 },
            dst: (KEY, Start { mip: 0, slice: 0, origin: [0; 3] }),
            size: [64, 64, 1],
        };
        let mut list = NativeList::default();
        assert_eq!(copy.record(&mut s.t, &mut list, |_, _| {}), Copied::Recorded);
        let shown = s.shown();
        assert_ne!(shown, last);
        let first: Vec<u8> = [0, 1, 2, 10].map(|mip| s.texel(mip)).to_vec();
        assert_eq!(first, [if on { 0x33 } else { 0 }; 4], "on: {on}, whole: {whole}: as soon as it is shown");
        assert_eq!(s.seen_empty(since).0.len(), usize::from(!on));
        assert!(list.cmds.iter().any(|c| matches!(c, Cmd::CopyBufferToTexture { dst, .. } if **dst == shown)), "the copy writes the one that is shown");
        s.t.sync_dirty();
        assert_eq!(s.shown(), shown);
        let finest = if on || whole { 0x33 } else { 0 };
        assert_eq!((s.texel(0), s.texel(1), s.texel(10)), (finest, 0x33, 0x33), "on: {on}, whole: {whole}");
        // The GPU's from now on: nothing is read over what the copy wrote.
        s.memory.fill(0x44);
        watch(|w| w.dirty.insert(KEY));
        let step = s.step();
        s.t.sync_dirty();
        assert_eq!((s.step(), s.shown()), (step, shown));
        let t = &s.t.textures[&KEY];
        assert_eq!((s.t.budget.live, t.dropped, s.t.unloaded.len()), (t.host_bytes, 0, 0));
    }
}

/// A level that is missing is the next smaller one with each block four times, also where a side is
/// odd in blocks or down to one.
#[test]
fn a_missing_level_is_made_from_the_next_smaller_one() {
    let mut s = Scene::new(true, None);
    assert!(s.t.shrink(KEY) > 0);
    s.t.sync_dirty();
    let texture = s.shown();
    // 256 texels a side: 64 blocks of 16 bytes. Each says where it is.
    let blocks: Vec<u8> = (0..64 * 64).flat_map(|i| [(i % 64) as u8, (i / 64) as u8].repeat(8)).collect();
    s.t.host.backend.texels.borrow_mut().insert((texture, 0, 0), blocks);
    let levels = s.t.levels_for_whole(KEY, &texture, 2).unwrap();
    assert_eq!(levels.len(), 11);
    for (mip, side) in [(1, 128), (0, 256)] {
        let level = levels.iter().find(|l| l.mip == mip).unwrap();
        assert_eq!((level.row, level.slice_pitch, level.texels.len()), (side * 16, side * side * 16, side * side * 16));
        let up = side / 64;
        for (x, y) in [(0, 0), (1, 0), (side - 1, 3), (5, side - 1), (side - 1, side - 1)] {
            let at = (y * side + x) * 16;
            assert_eq!(level.texels[at..at + 2], [(x / up) as u8, (y / up) as u8], "level {mip}, block {x} {y}");
        }
    }
}

/// A texture never filled has nothing to keep showing: made again at once, as without the switch.
#[test]
fn an_empty_copy_is_replaced_at_once() {
    let mut s = Scene::new(true, None);
    s.t.textures.get_mut(&KEY).unwrap().uploads = 0;
    let first = s.shown();
    s.t.shrink(KEY);
    assert!(s.t.incoming.wishes.is_empty() && s.t.unloaded.contains(&KEY));
    assert_ne!(s.shown(), first);
}

impl Title<Recording> {
    pub(in crate::native) fn mr_fill_first(&mut self) {
        self.incoming.fill_first = true;
        self.marks = marks::Marks::new(true);
        // A texture given all its levels takes the picture of its last copy where memory has none.
        self.host.backend.keep_steps.set(true);
    }

    /// 0: a sync; 1: smaller; 2: whole again; 3: a copy names every level.
    pub(in crate::native) fn mr_do(&mut self, what: usize, key: usize) -> u64 {
        match what {
            0 => {
                self.sync_dirty();
                0
            }
            1 if self.fills_first(key) && !self.full.contains(&key) && self.may_wish(key) => self.wish_smaller(key, 1),
            2 if self.shrunk.contains(&key) => {
                self.restore_shrunk(key);
                1
            }
            3 => u64::from(self.full_levels(key)),
            _ => 0,
        }
    }

    pub(in crate::native) fn mr_done() -> [u64; 3] {
        [0, 2, 3].map(|i| DONE[i].load(Relaxed))
    }
}
