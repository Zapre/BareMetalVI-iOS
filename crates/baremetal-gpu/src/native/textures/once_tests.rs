//! What a tile copy reads (`textures/once.rs`): the title makes one dispatch a mip for a tile and does
//! not come back. Each fault is shown for a program the host does not know to be one of these, and
//! gone for one it does.

use super::super::super::host::mirror_tests::Recording;
use super::super::super::list::{Binding, ComputePso};
use super::super::incoming::kept_end;
use super::super::{TextureInfo, marks, retained};
use super::*;
use crate::native::memory::{PoolInfo, PoolObserver, PoolTable};
use baremetal_formats::texture::{Desc, Dimension, Layout, Swizzle};
use std::sync::Arc;

pub(in crate::native::textures) const TILE: usize = 0x61f40;
const MAP: usize = 0x61f80;
const TILE_COPY: &str = "compute 947b28df8f05e62f";

/// A tile of 512 x 512 floats with 4 mips in title memory, the map it goes into, and the table and
/// constants of its copy. Work is in flight all the time, as on the phone.
pub(in crate::native::textures) struct Scene {
    pub(in crate::native::textures) t: Title<Recording>,
    pub(in crate::native::textures) pools: Arc<PoolTable>,
    pub(in crate::native::textures) pool: PoolInfo,
    pub(in crate::native::textures) memory: Vec<u8>,
    pub(in crate::native::textures) info: TextureInfo,
    pub(in crate::native::textures) heap: Rc<NativeHeap<Recording>>,
    pub(in crate::native::textures) records: Box<[[u32; 8]; 2 * ENTRIES]>,
    pub(in crate::native::textures) pso: Rc<ComputePso<Recording>>,
    _retained: Box<dyn std::any::Any>,
}

impl Scene {
    /// `coarse`: the pages of the finest mip are not mapped yet.
    pub(in crate::native::textures) fn new(program: &str, coarse: bool, swap: bool) -> Self {
        let retained = Box::new(retained::force(false));
        let desc = Desc {
            dimension: Dimension::Tex2d,
            width: 512,
            height: 512,
            depth: 1,
            mips: 4,
            element_bytes: 4,
            block: 1,
            samples: 1,
            swizzle: Swizzle::SW_64KB_S,
        };
        let layout = Layout::new(&desc).unwrap();
        let size = layout.size as usize;
        let mut memory = vec![0x33u8; size + (1 << 17)];
        memory[size..].fill(0);
        for (at, word) in [512u32, 512, 1, 0, 1024, 0].into_iter().enumerate() {
            memory[size + 4 * at..][..4].copy_from_slice(&word.to_le_bytes());
        }
        let info = TextureInfo {
            dimension: Dimension::Tex2d,
            format: 41,
            width: 512,
            height: 512,
            depth_or_layers: 1,
            flags: 0,
            memory: memory.as_ptr(),
            size,
            layout,
        };
        let pool = PoolInfo { id: 1, base: memory.as_ptr() as usize, len: memory.len(), memory_entry: None };
        let pools = Arc::new(PoolTable::default());
        pools.pool_created(&pool);
        if coarse {
            pools.mapped(pool.base, kept_end(&info.layout, 1), &pool, 0);
            pools.mapped(pool.base + size, memory.len() - size, &pool, size);
        } else {
            pools.mapped(pool.base, memory.len(), &pool, 0);
        }
        let mut t = Title::new(Recording::default(), pools.clone());
        t.incoming.fill_first = true;
        t.incoming.swap.on = swap;
        t.marks = marks::Marks::new(true);
        // The gate for all work whose result is kept (`keeps_tests.rs` has it on).
        t.once.keeps.on = false;
        t.host.backend.ahead.set(true);
        t.host.backend.keep_steps.set(true);
        t.texture_created(TILE, info.clone());
        assert!(t.realize(TILE));
        let to = TextureInfo { flags: super::super::UNORDERED_ACCESS, memory: std::ptr::null(), ..info.clone() };
        t.texture_created(MAP, to);
        assert!(t.realize(MAP));
        let records = Box::new([[0u32; 8]; 2 * ENTRIES]);
        let start = records.as_ptr() as u64;
        let heap = t.host.heap(HeapKind::Resource, start, 2 * ENTRIES).unwrap();
        let binding = Binding { reads: Reads::of(program), table_entries: vec![(0, ENTRIES)], ..Binding::default() };
        let pso = Rc::new(ComputePso { pso: (), threads: [8, 8, 1], binding: Some(binding) });
        let mut s = Self { t, pools, pool, memory, info, heap, records, pso, _retained: retained };
        s.write_table(0);
        s.t.sync_dirty();
        assert_eq!((s.t.uploads_of(TILE), s.texel()), (1, 0x33));
        assert_eq!(s.dropped(), usize::from(coarse));
        s.t.host.backend.work.set(Some((5, 4)));
        s
    }

    pub(in crate::native::textures) fn write_table(&mut self, table: usize) {
        let at = |i: usize| self.records[table * ENTRIES + i].as_ptr() as u64;
        crate::descriptor::create_srv(std::ptr::null(), TILE as _, std::ptr::null(), at(0));
        crate::descriptor::create_uav(std::ptr::null(), MAP as _, std::ptr::null(), std::ptr::null(), at(1));
        let constants = (self.memory.as_ptr() as usize + self.info.size) as u64;
        crate::descriptor::create_cbv(std::ptr::null(), &[constants as u32, (constants >> 32) as u32, 32, 0], at(2));
        for i in 0..ENTRIES {
            self.t.host.mirror(at(i)).unwrap();
        }
    }

    /// The list of a submission that copies the tile through table `table`.
    pub(in crate::native::textures) fn copy(&self, table: usize) -> NativeList<Recording> {
        let mut list = NativeList::default();
        list.set_heaps(Some(&self.heap), None);
        list.set_compute_pipeline(&self.pso);
        list.set_compute_root_table(0, &self.heap, table * ENTRIES);
        list.dispatch(64, 64, 1).unwrap();
        list
    }

    /// A submission of `lists`; the copies the host makes again with it.
    pub(in crate::native::textures) fn submit(&mut self, lists: &[NativeList<Recording>]) -> usize {
        let mut tables = Vec::new();
        lists.iter().for_each(|l| tables_in(l, &mut tables));
        self.t.keep_once_sources(tables);
        if let Some(mut work) = self.t.kept_work() {
            lists.iter().for_each(|l| work.visit_list(&self.t, l));
            self.t.keep_work(work);
        }
        self.t.sync_dirty();
        self.t.watch_once(lists.iter());
        let again = self.t.once_again();
        again.map_or(0, |l| l.cmds.iter().filter(|c| matches!(c, Cmd::Dispatch { .. })).count())
    }

    pub(in crate::native::textures) fn dropped(&self) -> usize {
        self.t.textures[&TILE].dropped
    }

    /// The first byte of the finest level a texel load finds; 0 where the title's level 0 is not there.
    pub(in crate::native::textures) fn texel(&self) -> u8 {
        let (shown, _) = self.heap.heap.borrow()[&0];
        self.t.host.backend.texels.borrow().get(&(shown, 0, 0)).map_or(0, |t| t[0])
    }

    pub(in crate::native::textures) fn map_all(&self) {
        let from = kept_end(&self.info.layout, 1);
        self.pools.mapped(self.pool.base + from, self.info.size - from, &self.pool, from);
    }

    pub(in crate::native::textures) fn rest(&mut self) {
        for _ in 0..80 {
            self.submit(&[]);
        }
    }
}

impl Drop for Scene {
    fn drop(&mut self) {
        for key in [TILE, MAP] {
            self.t.texture_released(key);
            crate::descriptor::forget(key);
        }
    }
}

#[test]
fn the_programs_are_known_by_their_hashes() {
    assert_eq!(Reads::of(TILE_COPY), Reads::Tile);
    assert_eq!(Reads::of("compute cf05480789767d27 by thread counts"), Reads::Tile);
    assert_eq!(Reads::of("compute 8a4336adc37735ab"), Reads::Fallback);
    assert_eq!(Reads::of("compute 8e9fa5ede09d77c5"), Reads::Often);
}

/// The finest mip of a tile is mapped, and the one submission that reads it is made while other work
/// runs. Its texel loads found a coarser copy, and zeros past its end.
#[test]
fn a_tile_has_its_finest_level_for_its_copy() {
    for (program, there) in [("compute other", false), (TILE_COPY, true)] {
        let mut s = Scene::new(program, true, true);
        s.rest();
        s.map_all();
        let list = s.copy(0);
        assert_eq!(s.submit(&[list]), 0, "{program}");
        assert_eq!((s.dropped() == 0, s.t.textures[&TILE].uploads > 0), (there, true), "{program}");
        assert_eq!(s.texel(), 0x33);
    }
}

/// The same when the finer copy waits for its turn already.
#[test]
fn a_tile_that_waits_for_its_turn_is_shown_for_its_copy() {
    let mut s = Scene::new(TILE_COPY, true, true);
    s.map_all();
    s.t.textures.get_mut(&TILE).unwrap().last_named_epoch = 1;
    s.submit(&[]);
    assert_eq!((s.dropped(), s.t.incoming.swap.held().0), (1, 1), "under work in flight");
    let list = s.copy(0);
    s.submit(&[list]);
    assert_eq!((s.dropped(), s.t.incoming.swap.held().0), (0, 0));
}

/// The title's own stores filled the tile's block with another tile, and nobody heard of it.
#[test]
fn a_tile_is_read_again_for_its_copy() {
    for swap in [false, true] {
        for (program, now) in [("compute other", 0x33), (TILE_COPY, 0x44)] {
            let mut s = Scene::new(program, false, swap);
            s.rest();
            let size = s.info.size;
            s.memory[..size].fill(0x44);
            let list = s.copy(0);
            assert_eq!(s.submit(&[list]), 0);
            assert_eq!(s.texel(), now, "{program}, swap {swap}");
        }
    }
}

/// The budget had made the tile small.
#[test]
fn a_shrunk_tile_is_whole_for_its_copy() {
    for (program, there) in [("compute other", false), (TILE_COPY, true)] {
        let mut s = Scene::new(program, false, true);
        s.t.host.backend.work.set(None);
        assert!(s.t.shrink(TILE) > 0);
        s.t.sync_dirty();
        assert!(s.dropped() > 0);
        // Work in flight named it, which makes others wait.
        (s.t.gpu_epoch, s.t.retired_epoch) = (8, 6);
        s.t.textures.get_mut(&TILE).unwrap().last_named_epoch = 7;
        s.t.host.backend.work.set(Some((5, 4)));
        let list = s.copy(0);
        s.submit(&[list]);
        assert_eq!(s.dropped() == 0, there, "{program}");
    }
}

/// The pages of the finest mip come after the copy: it is made again once, with the title's dispatch.
#[test]
fn a_copy_that_lacked_a_level_is_made_again_when_it_is_there() {
    let mut s = Scene::new(TILE_COPY, true, true);
    let list = s.copy(0);
    assert_eq!(s.submit(&[list]), 0);
    assert_eq!(s.dropped(), 1, "not mapped");
    for _ in 0..10 {
        assert_eq!(s.submit(&[]), 0);
    }
    s.map_all();
    let mut again = 0;
    for mark in 6..40 {
        s.t.host.backend.work.set(Some((mark, mark - 1)));
        again += s.submit(&[]);
    }
    assert_eq!((s.dropped(), again), (0, 1));
}

/// Not when the title wrote its table again, or copied something else to the same place meanwhile, and
/// not from a copy the budget made small since.
#[test]
fn a_copy_is_not_made_again_with_what_is_not_its_own() {
    for case in ["table", "constants", "another", "small"] {
        let mut s = Scene::new(TILE_COPY, case != "small", true);
        let list = s.copy(0);
        s.submit(&[list]);
        let size = s.info.size;
        match case {
            "table" => crate::descriptor::create_srv(std::ptr::null(), MAP as _, std::ptr::null(), s.records[0].as_ptr() as u64),
            "constants" => s.memory[size + 16] = 7,
            "small" => {
                s.t.host.backend.work.set(None);
                assert!(s.t.shrink(TILE) > 0);
            }
            _ => {
                s.write_table(1);
                let list = s.copy(1);
                assert_eq!(s.submit(&[list]), 0);
                assert_eq!(s.t.once.copied.len(), 1, "the later one alone");
                continue;
            }
        }
        s.map_all();
        for mark in 6..40 {
            s.t.host.backend.work.set((case != "small").then_some((mark, mark - 1)));
            assert_eq!(s.submit(&[]), 0, "{case}");
        }
    }
}

/// What is watched ends by itself.
#[test]
fn a_whole_copy_is_watched_for_a_few_pictures() {
    let mut s = Scene::new(TILE_COPY, false, true);
    let list = s.copy(0);
    s.submit(&[list]);
    assert_eq!(s.t.once.copied.len(), 1);
    s.rest();
    assert!(s.t.once.copied.is_empty());
}

/// The whole way of a submission.
#[test]
fn a_submission_makes_the_tile_whole() {
    let mut s = Scene::new(TILE_COPY, true, true);
    s.rest();
    s.map_all();
    let list = s.copy(0);
    s.t.submit(0x10, vec![(list, Vec::new())]);
    assert_eq!(s.dropped(), 0);
    assert_eq!(s.t.once.copied.len(), 1);
}

/// The trace of what the chip has (`trace_inputs.rs`) for such a copy: the tile, the place in the map
/// before and after, the constants. The tile is held against the texels title memory has.
#[test]
fn the_trace_shows_a_tile_copy() {
    use super::super::trace_inputs::{Against, Inputs};
    let mut s = Scene::new(TILE_COPY, false, true);
    s.t.inputs = Inputs::new("947b28df8f05e62f");
    let mut list = s.copy(0);
    let mut named = NativeList::default();
    let Some(Cmd::Dispatch { pso, root, heaps, groups, threads, indirect, count, records }) = list.cmds.pop() else { panic!() };
    let binding = Binding { name: TILE_COPY.into(), ..pso.binding.clone().unwrap() };
    let pso = Rc::new(ComputePso { pso: (), threads: pso.threads, binding: Some(binding) });
    named.cmds.push(Cmd::Dispatch { pso, root, heaps, groups, threads, indirect, count, records });
    s.t.trace_inputs(std::iter::once(&mut named));
    let kind = |c: &Cmd<Recording>| match c {
        Cmd::Dispatch { .. } => 'd',
        Cmd::CopyTexture { .. } => 't',
        Cmd::CopyBufferToTexture { .. } => 'b',
        _ => '?',
    };
    assert_eq!(named.cmds.iter().map(kind).collect::<String>(), "ttbdt");
    let parts = &s.t.inputs.looks[0].parts;
    assert!(matches!(&parts[0].against, Against::Memory(Some(b)) if b.len() == 256 * 256 * 4 && b.iter().all(|&b| b == 0x33)));
    assert!(matches!(parts[1].against, Against::After), "{}", parts[1].name);
    assert!(parts[0].name.contains("512x512 R32Float of 512 uploads=1 left_off=0"), "{}", parts[0].name);
}

impl Scene {
    /// What entry 0 shows, by the host's own record of it, and the first byte of that texture's
    /// finest level (`None`: the entry is empty and every texel load reads zero).
    pub(in crate::native::textures) fn seen(&self) -> (Option<usize>, Option<u8>) {
        let shown = self.heap.shows_at(0);
        (shown, shown.and(self.heap.heap.borrow().get(&0).map(|_| self.texel())))
    }

    /// The texture under entry 0 given up as the covered sweep (`cover`) or the budget does it.
    pub(in crate::native::textures) fn give_up(&mut self, key: usize, cover: bool) {
        let info = self.t.textures[&key].info.clone();
        if cover {
            self.t.host.cover_texture(key);
        } else {
            self.t.host.evict_texture(key);
        }
        self.t.texture_released(key);
        self.t.pending.insert(key, info);
        assert_eq!(self.heap.shows_at(0), None);
        // The title's record is mirrored again meanwhile, and the empty entry gets a valid stamp.
        let _ = self.t.host.mirror(self.records[0].as_ptr() as u64);
        assert_eq!(self.heap.shows_at(0), None);
    }

    /// Entry 0 as a view the title placed itself at the tile's memory.
    fn place(&mut self) -> usize {
        let (address, at) = (self.memory.as_ptr() as u64, self.records[0].as_ptr() as u64);
        let res = crate::resource::test_texture_at(address, (512, 512), 4, 41, Swizzle::SW_64KB_S.0, 0);
        let words = crate::resource::texture_desc(res).unwrap();
        let mut view = [0u32; 16];
        (view[0], view[1], view[5]) = (41, 4, u32::MAX);
        (view[10], view[11]) = (address as u32, (address >> 32) as u32);
        crate::descriptor::create_placed_srv(std::ptr::null(), &words, &view, at);
        crate::native::textures::placed_key(address, &words)
    }
}

/// A tile whose copy is not on the host at all when its submission is made: given up as covered (its
/// entry empty, and stamped as if that were right), given up by the budget, never made. The heap entry
/// the dispatch reads must show it, with its texels, after the whole way of a submission.
#[test]
fn a_tile_that_is_not_on_the_host_is_there_for_its_copy() {
    for form in ["covered", "budget", "never made"] {
        let mut s = Scene::new(TILE_COPY, false, true);
        match form {
            "never made" => {
                let info = s.info.clone();
                s.t.host.forget_resource(TILE);
                s.t.texture_released(TILE);
                s.t.texture_created(TILE, info);
                assert!(!s.t.textures.contains_key(&TILE));
            }
            _ => s.give_up(TILE, form == "covered"),
        }
        let list = s.copy(0);
        s.t.submit(0x10, vec![(list, Vec::new())]);
        assert_eq!(s.seen(), (Some(TILE), Some(0x33)), "{form}");
        assert_eq!(s.t.textures[&TILE].uploads, 1, "{form}");
    }
}

/// The same for a tile the title shows with a view it placed itself, which has no object.
#[test]
fn a_placed_tile_that_is_not_on_the_host_is_there_for_its_copy() {
    for form in ["covered", "budget", "never seen"] {
        let mut s = Scene::new(TILE_COPY, false, true);
        s.t.host.forget_resource(TILE);
        s.t.texture_released(TILE);
        let key = s.place();
        if form != "never seen" {
            let list = s.copy(0);
            s.t.submit(0x10, vec![(list, Vec::new())]);
            assert_eq!(s.seen(), (Some(key), Some(0x33)), "made");
            s.rest();
            s.give_up(key, form == "covered");
        }
        let list = s.copy(0);
        s.t.submit(0x10, vec![(list, Vec::new())]);
        assert_eq!(s.seen(), (Some(key), Some(0x33)), "{form}");
        s.t.texture_released(key);
    }
}

/// The tile shares the host copy of an older texture over the same memory, which holds what was there
/// before.
#[test]
fn a_tile_that_shares_an_old_copy_is_read_again_for_its_copy() {
    const LATER: usize = 0x61fc0;
    let mut s = Scene::new(TILE_COPY, false, true);
    s.rest();
    let (size, info) = (s.info.size, s.info.clone());
    s.memory[..size].fill(0x44);
    s.t.texture_created(LATER, info);
    crate::descriptor::create_srv(std::ptr::null(), LATER as _, std::ptr::null(), s.records[0].as_ptr() as u64);
    let list = s.copy(0);
    s.t.submit(0x10, vec![(list, Vec::new())]);
    assert_eq!(s.t.owner_of(LATER), TILE);
    assert_eq!(s.seen(), (Some(LATER), Some(0x44)));
    s.t.texture_released(LATER);
    crate::descriptor::forget(LATER);
}

/// Another placement covers the tile's memory as far as the host sees, and its copy is held with what
/// that memory had before (`kept.rs`), whole or made small. The title reads what is there now.
#[test]
fn a_held_covered_tile_is_read_again_for_its_copy() {
    for (program, now) in [("compute other", 0x33), (TILE_COPY, 0x44)] {
        for small in [false, true] {
            let mut s = Scene::new(program, false, true);
            s.t.covered_clear = true;
            s.t.kept.hold = 128 << 20;
            s.t.host.backend.work.set(None);
            if small {
                assert!(s.t.shrink(TILE) > 0);
                s.t.sync_dirty();
            }
            s.t.cover(TILE, MAP);
            for _ in 0..200 {
                s.submit(&[]);
            }
            assert!(s.t.kept.contains(TILE), "{program}, small {small}");
            let size = s.info.size;
            s.memory[..size].fill(0x44);
            s.t.host.backend.work.set(Some((5, 4)));
            let list = s.copy(0);
            s.t.submit(0x10, vec![(list, Vec::new())]);
            assert_eq!((s.texel(), now == 0x44 && s.dropped() > 0), (now, false), "{program}, small {small}");
        }
    }
}

/// No page of the tile is there yet when it is copied: a view the title placed there has no texture on
/// the host then, and an object has an empty one. Both copies are made again once the pages are.
#[test]
fn a_tile_whose_pages_all_come_late_is_copied_again() {
    for placed in [false, true] {
        let mut s = Scene::new(TILE_COPY, false, true);
        let (base, size, info) = (s.pool.base, s.info.size, s.info.clone());
        s.t.host.forget_resource(TILE);
        s.t.texture_released(TILE);
        s.pools.unmapped(base, size);
        s.memory[..size].fill(0);
        let key = if placed {
            s.place()
        } else {
            s.t.texture_created(TILE, info);
            TILE
        };
        let list = s.copy(0);
        s.t.submit(0x10, vec![(list, Vec::new())]);
        s.submit(&[]);
        s.memory[..size].fill(0x33);
        s.pools.mapped(base, size, &s.pool, 0);
        let mut again = 0;
        for mark in 6..40 {
            s.t.host.backend.work.set(Some((mark, mark - 1)));
            again += s.submit(&[]);
        }
        // As the work made again does when it is encoded.
        s.t.host.mirror(s.records[0].as_ptr() as u64).unwrap();
        assert_eq!((s.seen(), again), ((Some(key), Some(0x33)), 1), "placed {placed}");
        s.t.texture_released(key);
    }
}

/// The layers of the ground's materials while a region streams in: every submission the title writes them all and
/// composes pages of them, and the scan names them (`bake/words.rs`).
struct Ground {
    memory: Vec<u8>,
    layers: Vec<(usize, usize)>,
}

/// As many as the table of the title's ground has, together more bytes than a sync reads again; and those of each.
const LAYERS: usize = 321;
const LAYER: usize = 72 << 10;

impl Ground {
    fn new(s: &mut Scene) -> Self {
        let memory = vec![0x11u8; (LAYERS + 1) * LAYER];
        let at = (memory.as_ptr() as usize).next_multiple_of(256);
        let pool = PoolInfo { id: 2, base: at, len: LAYERS * LAYER, memory_entry: None };
        s.pools.pool_created(&pool);
        s.pools.mapped(pool.base, pool.len, &pool, 0);
        let desc = Desc {
            dimension: Dimension::Tex2d, width: 128, height: 140, depth: 1, mips: 1, element_bytes: 4, block: 1, samples: 1, swizzle: Swizzle::LINEAR,
        };
        let layout = Layout::new(&desc).unwrap();
        assert!(layout.size as usize > 64 << 10 && layout.size as usize <= LAYER);
        let layers = (0..LAYERS).map(|i| {
            let memory = (at + i * LAYER) as *const u8;
            let info = TextureInfo { format: 28, width: 128, height: 140, size: layout.size as usize, layout: layout.clone(), memory, ..s.info.clone() };
            let key = 0x7000_0000 + i;
            s.t.texture_created(key, info);
            assert!(s.t.realize(key));
            (key, memory as usize)
        });
        Self { layers: layers.collect(), memory }
    }

    /// Before a submission; `first`: as `bake/words.rs` has it, they are read before what is drawn.
    fn compose(&mut self, s: &mut Scene, value: u8, first: bool) {
        self.memory.fill(value);
        for &(key, at) in &self.layers {
            marks::note(at, LAYER);
            s.t.heap_read.insert(key, s.t.sync_serial + 1);
            if first {
                s.t.marks.composed(key, s.t.sync_serial);
            }
        }
    }
}

/// The bytes of a tile come a moment after its copy, while the ground's layers stream in: these are read first, and
/// are more than a sync reads. The tile does not stand behind them until nobody watches it any more: its hole
/// in the map would stay.
#[test]
fn a_tile_whose_bytes_come_late_does_not_wait_behind_the_grounds_layers() {
    // Also with the gate for all kept work, which has a share of its own to read (`keeps.rs`).
    for (first, gate) in [(false, false), (true, false), (true, true)] {
        let mut s = Scene::new(TILE_COPY, false, true);
        s.t.once.keeps.on = gate;
        for _ in 0..4 {
            s.rest();
        }
        let mut ground = Ground::new(&mut s);
        for value in 0..4 {
            ground.compose(&mut s, value, first);
            s.submit(&[]);
        }
        let list = s.copy(0);
        ground.compose(&mut s, 0x71, first);
        assert_eq!(s.submit(&[list]), 0);
        let size = s.info.size;
        s.memory[..size].fill(0x44);
        marks::note(s.memory.as_ptr() as usize, size);
        // As on the phone some 1,300 wait that nobody names, of which a sync looks at a few.
        s.t.hear_marks();
        for other in 0x9_0000_0000..0x9_0000_0000 + 1300 {
            s.t.marks.suspects.insert(other, marks::Suspect::Written);
            s.t.marks.waiting.push(other);
        }
        let again = (0..2 * WATCHED as u8).position(|i| {
            ground.compose(&mut s, 0x72 + i, first);
            // The scanner takes half a minute for its round on the phone, and is not waited for here.
            super::super::watch(|w| w.released(TILE));
            s.submit(&[]) > 0
        });
        for (key, _) in ground.layers {
            s.t.texture_released(key);
        }
        assert!(again.is_some_and(|n| n < 8), "layers first {first}, gate {gate}: copied again after {again:?} submissions");
        assert_eq!(s.texel(), 0x44);
    }
}

/// The layers of the ground's pages have used up what the gate for kept work reads for a picture. A tile the host
/// knows is read all the same before its copy, and has its finest level; that of a program nobody listed waits.
#[test]
fn a_tile_does_not_go_without_when_the_gate_has_read_its_share() {
    for (program, there) in [("compute other", false), (TILE_COPY, true)] {
        for coarse in [false, true] {
            crate::frame::FOR_TEST.set(Some(1));
            let mut s = Scene::new(program, coarse, true);
            s.t.once.keeps.on = true;
            s.rest();
            s.t.once.keeps.left = 0;
            let size = s.info.size;
            if coarse {
                s.map_all();
            } else {
                super::super::watch(|w| w.released(TILE));
                s.memory[..size].fill(0x44);
            }
            let list = s.copy(0);
            s.submit(&[list]);
            crate::frame::FOR_TEST.set(None);
            let now = if coarse { s.dropped() == 0 } else { s.texel() == 0x44 };
            assert_eq!(now, there, "{program}, coarse {coarse}");
            assert_eq!(s.t.once.keeps.left, 0);
        }
    }
}
