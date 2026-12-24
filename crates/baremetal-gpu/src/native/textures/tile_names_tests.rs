//! Tile copies (`once.rs`) in a submission that is not the first of its picture, with the marks and the
//! once-a-picture names the phone runs with. The first submission of every picture of the title is one
//! list without work and the tile copies are in the second (measured in recordings of it), so
//! `BAREMETAL_NAMES_ONCE_A_FRAME=1` never learns that they read their source: a source the budget gave
//! up, one another placement covers, or one a suspect of which there are 1,300 reaches the copy empty or
//! old. Each fault is shown for a program that is not known, and gone for the two the title uses.

use super::super::bake::FastMode;
use super::super::kept;
use super::super::marks::{Marks, Suspect, note, take_notes};
use super::super::names::Mode;
use super::super::{RECHECK, TextureInfo, placed_key, retained};
use super::*;
use crate::native::host::mirror_tests::Recording;
use crate::native::list::{Binding, ComputePso, Records};
use crate::native::memory::{PoolInfo, PoolObserver, PoolTable};
use baremetal_formats::texture::{Desc, Dimension, Layout, Swizzle};
use std::sync::Arc;

/// The table entry a picture's tile copy takes its source from.
const SLOTS: usize = 64;
const BLOCK: usize = 64 << 10;

/// How a source is described: texels a side, their bytes, and the title's format.
#[derive(Clone, Copy, Debug)]
struct Source {
    side: u32,
    bytes: u32,
    format: u32,
}

/// The sea's calming window, the ground's height, and a small one.
const SOURCES: [Source; 3] = [
    Source { side: 256, bytes: 4, format: 28 },
    Source { side: 512, bytes: 2, format: 56 },
    Source { side: 64, bytes: 4, format: 28 },
];

/// How a cell's bytes come into its block.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fill {
    /// A storage read, which says what it wrote.
    Read,
    /// The title's own stores, which nobody hears.
    Stores,
}

struct Cells {
    t: Title<Recording>,
    _pools: Arc<PoolTable>,
    pool: PoolInfo,
    _memory: Vec<u8>,
    base: usize,
    table: Rc<NativeHeap<Recording>>,
    records: Box<[[u32; 8]; SLOTS]>,
    /// Where the title keeps its views before it writes them into a table: no heap the GPU reads.
    views: Box<[[u32; 8]; 4]>,
    copy: Rc<ComputePso<Recording>>,
    key: usize,
    info: TextureInfo,
    picture: u64,
    mode: Mode,
}

impl Cells {
    fn new(source: Source, reads: Reads, mode: Mode) -> Self {
        take_notes();
        let memory = vec![0u8; 8 << 20];
        let low = (memory.as_ptr() as usize).next_multiple_of(BLOCK);
        let base = low + BLOCK;
        let pool = PoolInfo { id: 1, base: low, len: 7 << 20, memory_entry: None };
        let pools = Arc::new(PoolTable::default());
        pools.pool_created(&pool);
        pools.mapped(pool.base, pool.len, &pool, 0);
        let mut t = Title::new(Recording::default(), pools.clone());
        // As the phone's settings have it.
        t.marks = Marks::new(true);
        t.incoming.fill_first = true;
        t.incoming.swap.on = true;
        t.kept = kept::Kept::new(16 << 10);
        t.kept.hold = 128 << 20;
        t.host.backend.keep_steps.set(true);
        t.set_texture_budget(1 << 30);
        let records = Box::new([[0u32; 8]; SLOTS]);
        let table = t.host.heap(HeapKind::Resource, records.as_ptr() as u64, SLOTS).unwrap();
        table.records.set(Records::Owned);
        let layout = Layout::new(&Desc {
            dimension: Dimension::Tex2d,
            width: source.side,
            height: source.side,
            depth: 1,
            mips: 1,
            element_bytes: source.bytes,
            block: 1,
            samples: 1,
            swizzle: Swizzle::SW_64KB_S,
        })
        .unwrap();
        let info = TextureInfo {
            dimension: Dimension::Tex2d,
            format: source.format,
            width: source.side,
            height: source.side,
            depth_or_layers: 1,
            flags: 0,
            size: layout.size as usize,
            layout,
            memory: base as *const u8,
        };
        let key = placed_key(base as u64, &[source.side + source.bytes; 14]);
        // `CS_CopyTile2D`: its source from entry 0 of the table at root parameter 0, no heap index.
        let binding = Binding { table_entries: vec![(0, 1)], compute: true, reads, ..Binding::default() };
        let copy = Rc::new(ComputePso { pso: (), threads: [8, 8, 1], binding: Some(binding) });
        Self {
            t, _pools: pools, pool, _memory: memory, base, table, records,
            views: Box::new([[0; 8]; 4]), copy, key, info, picture: 0, mode,
        }
    }

    /// The title makes a view of the cell's block, in memory of its own.
    fn view(&mut self) {
        self.t.placed_view(self.base as u64, self.key, self.pool.id, self.info.clone(), true);
        let mut srv = [0u32; 10];
        (srv[0], srv[1], srv[5]) = (self.info.format, 4, 1);
        crate::descriptor::create_srv(std::ptr::null(), self.key as _, &srv, self.views[0].as_ptr() as u64);
    }

    fn fill(&mut self, value: u8, how: Fill) {
        // SAFETY: the texture's block lies in `_memory`, which nothing else uses meanwhile.
        unsafe { std::ptr::write_bytes(self.base as *mut u8, value, self.info.size) };
        if how == Fill::Read {
            note(self.base, self.info.size);
        }
    }

    /// The list that copies the cell into the window: its view goes into table entry `slot`.
    fn tile_copy(&mut self, slot: usize) -> NativeList<Recording> {
        self.records[slot] = self.views[0];
        // As `glue::apply_realize` has it for a copied record.
        self.t.copied_while_covered(self.key);
        if !self.t.host.knows(self.key) {
            self.t.placed_view(self.base as u64, self.key, self.pool.id, self.info.clone(), false);
        }
        assert!(self.t.host.mirror(self.records[slot].as_ptr() as u64).unwrap());
        let mut l = NativeList::default();
        l.set_heaps(Some(&self.table), None);
        l.set_compute_pipeline(&self.copy);
        l.set_compute_root_table(0, &self.table, slot);
        l.dispatch(16, 16, 1).unwrap();
        l
    }

    /// One submission as `glue::submit_now` makes it, up to where its work is encoded.
    fn submit(&mut self, lists: &[NativeList<Recording>]) {
        // Frame 0 takes the names of every submission, as `BAREMETAL_NAMES_ONCE_A_FRAME=0` does.
        let frame = if self.mode == Mode::On { self.picture } else { 0 };
        let named = self.t.names_for_frame(frame, self.mode, |t| t.scan_names(lists.iter()));
        self.t.keep_heap_draw_sources_in(lists.iter(), FastMode::On);
        let mut tables = Vec::new();
        lists.iter().for_each(|l| tables_in(l, &mut tables));
        self.t.keep_once_sources(tables);
        self.t.sync_dirty();
        self.t.finish_submission_names(named);
        self.t.watch_once(lists.iter());
        self.t.once_again();
    }

    /// The first texel of what table entry `slot` shows the GPU.
    fn read(&self, slot: usize) -> Option<u8> {
        let shown = self.table.heap.borrow().get(&slot)?.0;
        self.t.host.backend.texels.borrow().get(&(shown, 0, 0)).map(|t| t[0])
    }
}

impl Drop for Cells {
    fn drop(&mut self) {
        self.t.host.release_resource(self.key);
        self.t.texture_released(self.key);
        crate::descriptor::forget(self.key);
    }
}

/// Other suspects wait, as on the phone (1,289 to 1,827 of them, logged for hours).
const CROWD: usize = 1300;

impl Cells {
    /// `CROWD` textures nobody shows, whose memory was written.
    fn crowd(&mut self) {
        for i in 0..CROWD {
            let key = 0x9_0000_0000 + i;
            self.t.marks.suspects.insert(key, Suspect::Written);
            self.t.marks.waiting.push(key);
        }
    }

    /// What a tile copy reads in table entry `slot` once the host encodes it.
    fn encode(&self, slot: usize) -> Option<u8> {
        self.t.host.remirror_tables(&[Some(Root::Table(self.table.clone(), slot))], self.copy.binding.as_ref());
        self.read(slot)
    }

    /// The record gets into the table by the title's own stores, which no call reports.
    fn stored_copy(&mut self, slot: usize) -> NativeList<Recording> {
        self.records[slot] = self.views[0];
        let mut l = NativeList::default();
        l.set_heaps(Some(&self.table), None);
        l.set_compute_pipeline(&self.copy);
        l.set_compute_root_table(0, &self.table, slot);
        l.dispatch(16, 16, 1).unwrap();
        l
    }

    /// As [`Self::picture`]: what the copy of the second submission reads as it is encoded.
    fn copied(&mut self, slot: usize, stored: bool) -> Option<u8> {
        let l = if stored { self.stored_copy(slot) } else { self.tile_copy(slot) };
        self.picture += 1;
        self.submit(&[]);
        self.submit(&[l]);
        self.encode(slot)
    }
}

/// What happened to the source between its bytes and its copy.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fate {
    /// Its view was made and read by the host before its bytes came.
    ViewedFirst(Fill),
    /// The texture budget gave it up: nothing showed it.
    GivenUp,
    /// A streamed texture is described with all its levels in the block before it, of which it has the
    /// coarse ones, so that its placement reaches over the source.
    Covered,
}

fn run(source: Source, reads: Reads, mode: Mode, fate: Fate, stored: bool, between: usize) -> Option<u8> {
    let mut c = Cells::new(source, reads, mode);
    if let Fate::ViewedFirst(how) = fate {
        c.fill(0x11, Fill::Read);
        c.view();
        c.rest(1);
        c.crowd();
        c.rest(200);
        c.fill(0x22, how);
    } else {
        c.fill(0x22, Fill::Read);
        c.view();
        c.rest(1);
    }
    match fate {
        Fate::GivenUp => {
            c.t.set_texture_budget(1);
            c.rest(RECHECK as usize + 1);
            assert!(c.t.host.is_evicted(c.key));
            c.t.set_texture_budget(1 << 30);
            c.crowd();
        }
        Fate::Covered => c.neighbour(),
        Fate::ViewedFirst(_) => {}
    }
    c.rest(between);
    if fate == Fate::Covered {
        assert!(c.t.host.is_covered(c.key));
    }
    c.copied(2, stored)
}

const FATES: [Fate; 4] = [Fate::ViewedFirst(Fill::Read), Fate::ViewedFirst(Fill::Stores), Fate::GivenUp, Fate::Covered];

/// Whatever became of the source, its copy reads its bytes: the title's two programs, records copied
/// by the API and stored by the title, soon and long after.
#[test]
fn a_tile_copy_reads_its_source_whatever_became_of_it() {
    let _retained = retained::force(false);
    // By their names, so that `BAREMETAL_TILE_COPIES=0` shows the fault here.
    let tile = Reads::of("compute 947b28df8f05e62f");
    let fallback = Reads::of("compute 8a4336adc37735ab");
    let mut wrong = Vec::new();
    for source in SOURCES {
        for fate in FATES {
            for (reads, stored, between) in [(tile, false, 1), (tile, true, 1), (tile, true, 100), (fallback, true, 1), (fallback, true, 100)] {
                // The map of the whole world is filled by storage reads, which are heard; it is not read again unasked.
                if reads == fallback && fate == Fate::ViewedFirst(Fill::Stores) {
                    continue;
                }
                let read = run(source, reads, Mode::On, fate, stored, between);
                if read != Some(0x22) {
                    wrong.push(format!("{} {fate:?} {reads:?} stored {stored} after {between}: {read:x?}", source.side));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Without that the once-a-picture names leave the copy nothing or the old bytes: the entry of a source
/// that was given up shows no texture, and a texel load of it is zero, which is -800.38 m in a height
/// map. With the names of every submission a source the budget gave up is there.
#[test]
fn a_program_nobody_knows_reads_nothing_or_old_bytes() {
    let _retained = retained::force(false);
    let source = SOURCES[0];
    let read = |mode, fate| run(source, Reads::Often, mode, fate, true, 1);
    assert_eq!(read(Mode::On, Fate::GivenUp), None);
    assert_eq!(read(Mode::Off, Fate::GivenUp), Some(0x22));
    assert_eq!(read(Mode::On, Fate::Covered), None);
    assert_eq!(read(Mode::On, Fate::ViewedFirst(Fill::Read)), Some(0x11));
    assert_eq!(read(Mode::Off, Fate::ViewedFirst(Fill::Read)), Some(0x22));
    assert_eq!(read(Mode::On, Fate::ViewedFirst(Fill::Stores)), Some(0x11));
}

impl Cells {
    /// The title places a texture of 1 MiB with all its levels in the block before the cell's.
    fn neighbour(&mut self) {
        let layout = Layout::new(&Desc {
            dimension: Dimension::Tex2d,
            width: 512,
            height: 512,
            depth: 1,
            mips: 10,
            element_bytes: 4,
            block: 1,
            samples: 1,
            swizzle: Swizzle::SW_64KB_S,
        })
        .unwrap();
        let at = self.base - BLOCK;
        let info = TextureInfo { format: 28, width: 512, height: 512, size: layout.size as usize, layout, memory: at as *const u8, ..self.info.clone() };
        self.t.placed_view(at as u64, placed_key(at as u64, &[9; 14]), self.pool.id, info, true);
    }

    fn rest(&mut self, submissions: usize) {
        for i in 0..submissions {
            self.picture += u64::from(i % 8 == 0);
            self.submit(&[]);
        }
    }
}

/// The window over the ground moved: the title copies all its tiles again in one submission, most of them
/// from textures it viewed minutes and up to 130,000 submissions before (measured at the borders
/// y = -4608 and x = -2048).
struct Window {
    c: Cells,
    tiles: Vec<(usize, usize)>,
}

const TILES_IN_WINDOW: usize = 9;

impl Window {
    fn new(source: Source, name: &str) -> Self {
        let c = Cells::new(source, Reads::of(name), Mode::On);
        let step = c.info.size.next_multiple_of(BLOCK);
        let tiles = (0..TILES_IN_WINDOW).map(|i| (placed_key((c.base + i * step) as u64, &[7 + i as u32; 14]), c.base + i * step)).collect();
        let mut w = Self { c, tiles };
        for i in 0..TILES_IN_WINDOW {
            let (key, base) = w.tiles[i];
            // SAFETY: the tiles lie in `_memory`, apart, which nothing else uses meanwhile.
            unsafe { std::ptr::write_bytes(base as *mut u8, 0x20 + i as u8, w.c.info.size) };
            note(base, w.c.info.size);
            let info = TextureInfo { memory: base as *const u8, ..w.c.info.clone() };
            w.c.t.placed_view(base as u64, key, w.c.pool.id, info, true);
        }
        w.c.rest(2);
        w
    }

    /// What the copies of one submission read as it is encoded, one in 32 entries as the title has them.
    fn copied(&mut self) -> Vec<Option<u8>> {
        let mut l = NativeList::default();
        l.set_heaps(Some(&self.c.table), None);
        l.set_compute_pipeline(&self.c.copy);
        for (i, &(key, _)) in self.tiles.iter().enumerate() {
            let mut srv = [0u32; 10];
            (srv[0], srv[1], srv[5]) = (self.c.info.format, 4, 1);
            crate::descriptor::create_srv(std::ptr::null(), key as _, &srv, self.c.views[0].as_ptr() as u64);
            // The title's own store.
            self.c.records[2 + 4 * i] = self.c.views[0];
            l.set_compute_root_table(0, &self.c.table, 2 + 4 * i);
            l.dispatch(16, 16, 1).unwrap();
        }
        self.c.picture += 1;
        self.c.submit(&[]);
        self.c.submit(&[l]);
        (0..TILES_IN_WINDOW).map(|i| self.c.encode(2 + 4 * i)).collect()
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        for &(key, _) in &self.tiles {
            self.c.t.host.release_resource(key);
            self.c.t.texture_released(key);
            crate::descriptor::forget(key);
        }
    }
}

/// All nine have their bytes in that one submission, with work in flight, others waiting for their turn
/// and the crowd of suspects; also those that share it with whole ones.
#[test]
fn a_window_that_moves_copies_all_its_tiles_whole() {
    let _retained = retained::force(false);
    let whole: Vec<_> = (0..TILES_IN_WINDOW as u8).map(|i| Some(0x20 + i)).collect();
    for source in [SOURCES[0], SOURCES[1]] {
        for (given_up, covered, stale) in [(false, false, true), (true, false, false), (false, true, false), (false, true, true)] {
            let mut w = Window::new(source, "compute 947b28df8f05e62f");
            if given_up {
                w.c.t.set_texture_budget(1);
                w.c.rest(RECHECK as usize + 1);
                assert!(w.tiles.iter().all(|t| w.c.t.host.is_evicted(t.0)));
                w.c.t.set_texture_budget(1 << 30);
            }
            if covered {
                w.c.neighbour();
                w.c.rest(200);
                assert!(w.c.t.host.is_covered(w.tiles[0].0));
            }
            let mut whole = whole.clone();
            if stale {
                for (i, &(_, base)) in w.tiles.iter().enumerate() {
                    // SAFETY: as in `new`. Nobody hears of it.
                    unsafe { std::ptr::write_bytes(base as *mut u8, 0x40 + i as u8, w.c.info.size) };
                    whole[i] = Some(0x40 + i as u8);
                }
            }
            w.c.crowd();
            w.c.t.host.backend.ahead.set(true);
            w.c.t.host.backend.work.set(Some((5, 4)));
            let what = format!("{} given up {given_up} covered {covered} stale {stale}", source.side);
            assert_eq!(w.copied(), whole, "{what}");
            // And once more, after a while, as at the next border.
            w.c.rest(300);
            assert_eq!(w.copied(), whole, "{what}, again");
        }
    }
}

/// The hole itself: without the copies being known, the tiles a later placement covers are empty in the
/// window, those beside them whole, and that at every border again.
#[test]
fn without_that_the_covered_tiles_of_a_window_stay_empty() {
    let _retained = retained::force(false);
    let mut w = Window::new(SOURCES[0], "compute other");
    w.c.neighbour();
    w.c.rest(200);
    let first = w.copied();
    let covered: Vec<bool> = w.tiles.iter().map(|t| w.c.t.host.is_covered(t.0)).collect();
    for (i, read) in first.iter().enumerate() {
        assert_eq!(*read, (!covered[i]).then_some(0x20 + i as u8), "tile {i}");
    }
    assert!(covered.contains(&true) && covered.contains(&false), "{covered:?}");
    w.c.rest(300);
    assert_eq!(w.copied(), first);
}

// --- what the repair does beside its copy ---

impl Cells {
    fn neighbour_key(&self) -> usize {
        placed_key((self.base - BLOCK) as u64, &[9; 14])
    }

    fn uploads(&self) -> u64 {
        self.t.textures.get(&self.key).map_or(0, |t| t.uploads)
    }
}

/// A tile made again for its copy does not take the place of the streamed texture that covers it.
#[test]
fn the_texture_over_a_tile_stays_when_the_tile_is_copied() {
    let _retained = retained::force(false);
    let mut c = Cells::new(SOURCES[0], Reads::of("compute 947b28df8f05e62f"), Mode::On);
    c.fill(0x22, Fill::Read);
    c.view();
    c.rest(1);
    c.neighbour();
    let by = c.neighbour_key();
    c.rest(100);
    let of = |c: &Cells| c.t.textures.get(&by).map(|t| (t.serial, t.uploads));
    let before = of(&c);
    assert!(before.is_some() && c.t.host.is_covered(c.key));
    for i in 0..10 {
        assert_eq!(c.copied(2 + i, true), Some(0x22), "copy {i}");
        assert!(c.t.host.texture_at(by).is_some() && !c.t.host.is_covered(by), "copy {i}");
        assert_eq!(of(&c), before, "copy {i}");
        c.rest(100);
    }
}

/// The title copies 18 tiles of 128 x 128 in every picture of a loading (measured): one that is whole
/// costs no upload and no texture for that.
#[test]
fn a_tile_copied_in_every_picture() {
    let _retained = retained::force(false);
    let small = Source { side: 64, bytes: 4, format: 28 };
    for name in ["compute other", "compute 947b28df8f05e62f"] {
        let mut c = Cells::new(small, Reads::of(name), Mode::On);
        c.fill(0x22, Fill::Read);
        c.view();
        c.rest(4);
        let (first, serial) = (c.uploads(), c.t.textures[&c.key].serial);
        for i in 0..100 {
            assert_eq!(c.copied(2 + i % 8, true), Some(0x22));
        }
        assert_eq!((c.uploads(), c.t.textures[&c.key].serial), (first, serial), "{name}");
    }
}

/// The list waits for a fence while other submissions go, and its tile is covered meanwhile.
#[test]
fn a_tile_whose_copy_is_held_back() {
    let _retained = retained::force(false);
    let tile = Reads::of("compute 947b28df8f05e62f");
    for between in [1usize, 4, 16, 40] {
        for cover in [false, true] {
            let mut c = Cells::new(SOURCES[0], tile, Mode::On);
            c.fill(0x22, Fill::Read);
            c.view();
            c.rest(20);
            let l = c.stored_copy(2);
            c.picture += 1;
            c.submit(&[]);
            c.submit(&[l]);
            if cover {
                c.neighbour();
            }
            c.rest(between);
            assert_eq!(c.encode(2), Some(0x22), "held for {between} submissions, covered meanwhile {cover}");
        }
    }
}

// --- beside the layers the ground's pages are composed of (`bake/words.rs`) ---

/// A tile is placed over a layer that a table of records still names: the scan brings the layer back at every
/// submission, the copies take the tile. Neither takes the place of the other in turns.
#[test]
fn a_tile_over_a_layer_that_is_still_named() {
    let _retained = retained::force(false);
    let mut c = Cells::new(SOURCES[0], Reads::of("compute 947b28df8f05e62f"), Mode::On);
    c.neighbour();
    let layer = c.neighbour_key();
    c.rest(2);
    c.fill(0x22, Fill::Read);
    c.view();
    c.rest(200);
    assert!(c.t.host.is_covered(layer), "nobody named it for a while");
    let name = |c: &mut Cells| {
        c.t.make_for_heap_read(layer, None);
        c.t.heap_read.insert(layer, c.t.sync_serial + 1);
        c.t.marks.composed(layer, c.t.sync_serial);
    };
    let of = |c: &Cells| [layer, c.key].map(|k| c.t.textures.get(&k).map(|t| (t.serial, t.uploads)));
    let mut was = None;
    for i in 0..200 {
        name(&mut c);
        if i % 5 == 0 {
            assert_eq!(c.copied(2 + i / 5 % 8, true), Some(0x22), "submission {i}");
        } else {
            c.rest(1);
        }
        assert!(!c.t.host.is_covered(layer) && !c.t.host.is_covered(c.key), "submission {i}");
        if i >= 5 {
            assert_eq!(*was.get_or_insert(of(&c)), of(&c), "made or read again at submission {i}");
        }
    }
    c.t.host.release_resource(layer);
    c.t.texture_released(layer);
}

/// What a submission with a picture's eight tile copies takes, and one of the pictures after it, with and without them
/// being known: `cargo test --release -p baremetal-gpu the_time_of_the_tiles -- --ignored --nocapture`.
#[test]
#[ignore = "a time, not a check"]
fn the_time_of_the_tiles() {
    let _retained = retained::force(false);
    for (what, reads) in [("off", Reads::Often), ("on", Reads::of("compute 947b28df8f05e62f"))] {
        let mut c = Cells::new(SOURCES[0], reads, Mode::On);
        c.fill(0x22, Fill::Read);
        c.view();
        c.rest(20);
        let (mut with, mut without) = (Vec::new(), Vec::new());
        for i in 0..400 {
            c.picture += 1;
            let lists: Vec<_> = if i % 8 == 0 { (0..8).map(|n| c.stored_copy(2 + n)).collect() } else { Vec::new() };
            let start = std::time::Instant::now();
            c.submit(&lists);
            if lists.is_empty() { &mut without } else { &mut with }.push(start.elapsed());
        }
        with.sort_unstable();
        without.sort_unstable();
        println!("TIME tiles {what}: with eight copies {:?}, the submissions after {:?}", with[25], without[175]);
    }
}
