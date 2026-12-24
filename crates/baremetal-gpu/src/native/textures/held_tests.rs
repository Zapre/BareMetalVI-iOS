//! Covered copies of every size that are held (`textures/kept.rs`, `BAREMETAL_COVERED_HOLD_MIB`): the
//! GPU reads heap entries through indices the host does not see, so an entry it empties is a black
//! surface.

use super::super::marks::{Marks, tests::submit};
use super::super::patience::tests::wire;
use super::*;
use crate::native::host::mirror_tests::{Recording, Step};
use crate::native::list::NativeHeap;
use crate::native::memory::{PoolInfo, PoolObserver};
use baremetal_backend::resources::HeapKind;
use baremetal_formats::texture::{Desc, Swizzle};

#[path = "held_meet_tests.rs"]
mod meet;

/// Bytes of a block of the title's memory: a large texture, or a small one in the middle of it.
const BLOCK: usize = 1 << 19;
/// A placement over a large texture begins here.
const OVER: usize = BLOCK / 8 * 3;

/// A world of placed textures: each block has a large one (512 texels a side, BC7, ten levels, entry
/// `2 * block`) and one that is placed over it (64 texels a side, entry `2 * block + 1`).
struct World {
    t: Title<Recording>,
    pool: PoolInfo,
    memory: Vec<u8>,
    heap: Rc<NativeHeap<Recording>>,
    records: Vec<[u32; 8]>,
    keys: Vec<usize>,
    _retained: Box<dyn std::any::Any>,
}

/// Host bytes of a large texture, and what a small one counts as.
const LARGE: u64 = 349_552;
const SMALL: u64 = SMALL_HELD;

fn layout(side: u32, mips: u32) -> Layout {
    Layout::new(&Desc {
        dimension: Dimension::Tex2d,
        width: side,
        height: side,
        depth: 1,
        mips,
        element_bytes: 16,
        block: 4,
        samples: 1,
        swizzle: Swizzle::SW_4KB_S,
    })
    .unwrap()
}

impl World {
    fn new(blocks: usize, hold: u64) -> Self {
        Self::of(2 * blocks, blocks * BLOCK, Kept { hold, ..Kept::default() })
    }

    /// `entries` heap entries and `bytes` of memory.
    fn of(entries: usize, bytes: usize, kept: Kept) -> Self {
        let _retained = Box::new(retained::force(false));
        let memory = vec![0x11u8; bytes];
        let pool = PoolInfo { id: 1, base: memory.as_ptr() as usize, len: memory.len(), memory_entry: None };
        let pools = Arc::new(PoolTable::default());
        pools.pool_created(&pool);
        pools.mapped(pool.base, pool.len, &pool, 0);
        let mut t = Title::new(Recording::default(), pools);
        t.covered_clear = true;
        t.marks = Marks::new(true);
        t.incoming.fill_first = true;
        t.kept = kept;
        t.host.backend.keep_steps.set(true);
        let records = vec![[0u32; 8]; entries];
        let heap = t.host.heap(HeapKind::Resource, records.as_ptr() as u64, records.len()).unwrap();
        Self { t, pool, memory, heap, records, keys: vec![0; entries], _retained }
    }

    /// The title fills the memory of the texture of `entry` with `value` and makes a view of it.
    fn place(&mut self, entry: usize, value: u8) -> usize {
        self.place_mips(entry, value, if entry.is_multiple_of(2) { 10 } else { 7 })
    }

    fn place_mips(&mut self, entry: usize, value: u8, mips: u32) -> usize {
        let (at, side) = if entry.is_multiple_of(2) { (entry / 2 * BLOCK, 512) } else { (entry / 2 * BLOCK + OVER, 64) };
        let size = layout(side, mips).size as usize;
        assert!(size <= if side == 512 { BLOCK } else { BLOCK - OVER } && (side != 512 || size > OVER), "{size}");
        self.place_at(entry, at, side, mips, value)
    }

    fn place_at(&mut self, entry: usize, at: usize, side: u32, mips: u32, value: u8) -> usize {
        let layout = layout(side, mips);
        let size = layout.size as usize;
        self.memory[at..at + size].fill(value);
        let address = (self.pool.base + at) as u64;
        marks::note(address as usize, size);
        let key = placed_key(address, &[side; 14]);
        let info = TextureInfo {
            dimension: Dimension::Tex2d,
            format: 98,
            width: side,
            height: side,
            depth_or_layers: 1,
            flags: 0,
            size,
            layout,
            memory: address as *const u8,
        };
        self.t.placed_view(address, key, self.pool.id, info, true);
        self.keys[entry] = key;
        let record = self.records[entry].as_ptr() as u64;
        crate::descriptor::create_srv(std::ptr::null(), key as _, std::ptr::null(), record);
        assert!(self.t.host.mirror(record).unwrap());
        key
    }

    /// The first texel of the last level of what `entry` shows: 0 for an empty entry or texture.
    fn seen(&self, entry: usize) -> u8 {
        let Some(&(texture, u32::MAX)) = self.heap.heap.borrow().get(&entry) else { return 0 };
        let texels = self.t.host.backend.texels.borrow();
        let last = texels.keys().filter(|k| k.0 == texture).map(|k| k.1).max();
        last.map_or(0, |mip| texels[&(texture, mip, 0)][0])
    }

    fn dropped(&self, entry: usize) -> usize {
        self.t.textures[&self.keys[entry]].dropped
    }

    /// The title maps its memory from `from` to `to`.
    fn map(&self, from: usize, to: usize) {
        self.t.host.memory().mapped(self.pool.base + from, to - from, &self.pool, from);
    }

    /// The title unmaps it: a read gives zeros from now on.
    fn unmap(&mut self, from: usize, to: usize) {
        self.t.host.memory().unmapped(self.pool.base + from, to - from);
        self.memory[from..to].fill(0);
    }

    /// What the host counts is what the held copies are.
    fn check(&self) {
        let kept = &self.t.kept;
        // One that waits to be shown small counts as that already (`swap.rs`).
        let own = |(k, c): (&usize, &KeptCopy)| if c.cut && self.t.incoming.is_coming(*k) { c.bytes } else { self.t.textures[k].host_bytes.max(SMALL) };
        let bytes = |last: bool| -> u64 { kept.copies.iter().filter(|(_, c)| c.last == last).map(own).sum() };
        assert_eq!((kept.bytes(), kept.last_bytes), (bytes(false) + bytes(true), bytes(true)));
        let tables = kept.copies.iter().filter(|(_, c)| c.table).map(|(k, _)| self.t.textures[k].host_bytes.max(SMALL)).sum::<u64>();
        assert_eq!(kept.table_bytes, tables);
        assert!(kept.copies.values().all(|c| !c.table || !c.last && !c.cut));
        assert_eq!(kept.cuts(), kept.copies.values().filter(|c| c.cut).count());
        assert!(kept.copies.iter().all(|(k, c)| !c.cut || self.t.shrunk.contains(k)));
    }
}

impl Drop for World {
    fn drop(&mut self) {
        for &key in &self.keys {
            self.t.host.release_resource(key);
            self.t.texture_released(key);
            crate::descriptor::forget(key);
        }
    }
}

/// The fault the phone showed: a large texture goes out of view, the title places another one over a
/// part of its memory, and work goes on reading the first through an index the host does not see.
/// Off, its entry is emptied at the next sync. On, it goes on showing its picture, not the other's.
#[test]
fn a_large_covered_texture_is_not_emptied() {
    for hold in [0, 64 << 20] {
        let mut w = World::new(1, hold);
        w.place(0, 0x22);
        submit(&mut w.t, &[]);
        assert_eq!((w.seen(0), w.t.textures[&w.keys[0]].host_bytes), (0x22, LARGE));
        w.place(1, 0x77);
        for _ in 0..3 * HEAP_READ_KEEP {
            submit(&mut w.t, &[]);
            assert_eq!(w.seen(0), if hold > 0 { 0x22 } else { 0 }, "hold {hold}");
            assert_eq!(w.seen(1), 0x77);
        }
        assert_eq!((w.dropped(1), w.t.kept.len()), (0, usize::from(hold > 0)));
        if hold > 0 {
            assert_eq!(w.dropped(0), 0, "whole while there is room");
            assert!(!w.t.covered_needs_names(), "no submission is walked for its names");
            // Once no entry shows it, it goes.
            assert_eq!(w.heap.take_entries(w.keys[0]), [0]);
            submit(&mut w.t, &[]);
            assert!(w.t.kept.is_empty() && w.t.host.is_evicted(w.keys[0]));
        }
    }
}

/// Work names a held copy that was made small, and its block has its picture again. Without the
/// switch the entry shows the whole copy at once. With it the small one stays until the work in flight
/// is done: it is held for work that reads it at an index the host does not see.
#[test]
fn a_small_held_one_is_whole_again_after_the_work_in_flight() {
    for on in [false, true] {
        let mut w = World::new(1, 2 * SMALL);
        w.t.incoming.swap.on = on;
        w.t.gpu_epoch = 1;
        w.t.host.backend.ahead.set(true);
        w.place(0, 0x22);
        submit(&mut w.t, &[]);
        w.place(1, 0x77);
        submit(&mut w.t, &[]);
        assert_eq!((w.dropped(0), w.seen(0), w.t.kept.cuts()), (4, 0x22, 1));
        let (key, size) = (w.keys[0], w.t.textures[&w.keys[0]].info.size);
        w.memory[..size].fill(0x22);
        w.t.host.backend.work.set(Some((5, 4)));
        w.t.restore_for_work(key, None);
        submit(&mut w.t, &[key]);
        assert_eq!((w.dropped(0), w.seen(0)), (if on { 4 } else { 0 }, 0x22));
        w.t.host.backend.work.set(Some((7, 5)));
        // The first of them finds other bytes in the block than the last whole copy was read from.
        (0..2).for_each(|_| submit(&mut w.t, &[key]));
        assert_eq!((w.dropped(0), w.seen(0)), (0, 0x22));
    }
}

/// Past the bound the texture unused longest is made small, filled before its entry shows it, from
/// the picture it has. Named again it is whole before that work runs, and is not covered again.
#[test]
fn past_the_bound_the_texture_unused_longest_is_small_not_empty() {
    let mut w = World::new(4, 3 * LARGE + SMALL);
    for i in 0..4 {
        w.place(2 * i, 0x21 + i as u8);
    }
    submit(&mut w.t, &[]);
    for i in 0..3 {
        w.place(2 * i + 1, 0x77);
        submit(&mut w.t, &[]);
    }
    assert_eq!((w.t.kept.len(), w.t.kept.cuts()), (3, 0));
    // Work reads the first one, and stops.
    submit(&mut w.t, &[w.keys[0]]);
    w.t.textures.get_mut(&w.keys[0]).unwrap().used += 1;
    for _ in 0..HEAP_READ_KEEP + 2 {
        submit(&mut w.t, &[]);
    }
    let first = w.seen(0);
    let since = w.t.host.backend.steps.borrow().len();
    w.place(7, 0x77);
    submit(&mut w.t, &[]);
    w.check();
    assert_eq!([0, 2, 4, 6].map(|e| w.dropped(e)), [0, 4, 0, 0], "the second is the one unused longest");
    assert_eq!([0, 2, 4, 6].map(|e| w.seen(e)), [first, 0x22, 0x23, 0x24]);
    assert_eq!(w.t.kept.bytes(), 3 * LARGE + SMALL);
    assert_eq!((w.t.kept.take_made_small(), w.t.kept.take_small_used()), (1, 0));
    let steps = w.t.host.backend.steps.borrow()[since..].to_vec();
    let shown = w.heap.heap.borrow()[&2].0;
    let filled = steps.iter().rposition(|s| *s == Step::Filled(shown)).unwrap();
    assert!(filled < steps.iter().position(|s| *s == Step::Entry(shown)).unwrap(), "filled first: {steps:?}");

    // The title's allocator has given the block back to it by now, and work names it.
    let size = w.t.textures[&w.keys[2]].info.size;
    w.memory[BLOCK..BLOCK + size].fill(0x55);
    let key = w.keys[2];
    let stamp = w.t.sync_serial + 1;
    w.t.heap_read.insert(key, stamp);
    w.t.restore_shrunk(key);
    w.t.sync_dirty();
    assert_eq!((w.dropped(2), w.seen(2)), (0, 0x55), "whole, with what its memory holds");
    assert!(!w.t.is_covered(key) && !w.t.shrunk.contains(&key));
    assert_eq!(w.t.kept.take_small_used(), 1);
    w.place(3, 0x77);
    submit(&mut w.t, &[]);
    assert!(!w.t.is_covered(key), "both of the pair are in use");
    w.check();
}

/// The title places a texture again that was made small: it is made whole, whatever names it.
#[test]
fn a_small_one_placed_again_is_whole() {
    let mut w = World::new(1, 2 * SMALL);
    w.place(0, 0x22);
    submit(&mut w.t, &[]);
    w.place(1, 0x77);
    submit(&mut w.t, &[]);
    assert_eq!((w.dropped(0), w.seen(0), w.t.kept.cuts()), (4, 0x22, 1));
    w.place(0, 0x33);
    for _ in 0..2 {
        submit(&mut w.t, &[]);
    }
    assert_eq!((w.dropped(0), w.seen(0), w.t.kept.cuts()), (0, 0x33, 0));
    assert!(!w.t.shrunk.contains(&w.keys[0]));
}

/// A GPU copy into one that was made small: its memory is another texture's by then, so what the copy
/// does not write is its own picture and not the other's. The GPU's from then on, it is not held.
#[test]
fn a_small_one_copied_into_keeps_its_own_picture() {
    let mut w = World::new(1, 2 * SMALL);
    w.t.incoming.fill_copied = true;
    let key = w.place(0, 0x22);
    submit(&mut w.t, &[]);
    w.place(1, 0x77);
    submit(&mut w.t, &[]);
    assert_eq!((w.dropped(0), w.seen(0), w.t.kept.cuts()), (4, 0x22, 1));
    assert!(w.t.full_levels(key));
    let shown = w.heap.heap.borrow()[&0].0;
    let texels: Vec<u8> = (0..10).map(|mip| w.t.host.backend.texels.borrow()[&(shown, mip, 0)][0]).collect();
    assert_eq!((w.dropped(0), texels), (0, vec![0x22; 10]));
    w.check();
    w.t.gpu_written(key);
    submit(&mut w.t, &[]);
    assert!(!w.t.is_covered(key));
    assert_eq!((w.dropped(0), w.seen(0)), (0, 0x22));
    w.check();
}

/// A texture of one level cannot be made small: it goes after all that can, and its entry is empty
/// then. Under pressure of wired memory a quarter of the bound is left.
#[test]
fn what_cannot_be_made_small_goes_last() {
    let mut w = World::new(3, 2 * LARGE);
    let flat = w.place_mips(0, 0x21, 1);
    w.place(2, 0x22);
    w.place(4, 0x23);
    submit(&mut w.t, &[]);
    let own = w.t.textures[&flat].host_bytes;
    for i in 0..3 {
        w.place(2 * i + 1, 0x77);
        submit(&mut w.t, &[]);
        w.check();
    }
    // The first was covered first, and is whole.
    assert_eq!(([0, 2, 4].map(|e| w.dropped(e)), w.t.kept.bytes()), ([0, 4, 0], own + SMALL + LARGE));
    wire(&mut w.t, 7202);
    submit(&mut w.t, &[]);
    assert_eq!([0, 2, 4].map(|e| w.seen(e)), [0, 0x22, 0x23], "nothing left to make small");
    assert_eq!((w.dropped(4), w.t.kept.bytes()), (4, 2 * SMALL));
    w.check();
}

/// Wired memory goes past its ceiling, for a notification or for good, with the bound full: the bound is
/// a quarter from one sync to the next. The textures become small some at a time; none is emptied.
#[test]
fn pressure_makes_held_textures_small_and_empties_none() {
    const BLOCKS: usize = 60;
    let mut w = World::new(BLOCKS, BLOCKS as u64 * LARGE);
    for i in 0..BLOCKS {
        w.place(2 * i, 0x21 + i as u8);
    }
    submit(&mut w.t, &[]);
    for i in 0..BLOCKS {
        w.place(2 * i + 1, 0x77);
        submit(&mut w.t, &[]);
    }
    for _ in 0..HEAP_READ_KEEP + 2 {
        submit(&mut w.t, &[]);
    }
    assert_eq!((w.t.kept.len(), w.t.kept.cuts()), (BLOCKS, 0));
    wire(&mut w.t, 7202);
    for sync in 1..5 {
        submit(&mut w.t, &[]);
        w.check();
        assert!(w.t.kept.cuts() <= sync * CUTS);
        for i in 0..BLOCKS {
            assert_eq!(w.seen(2 * i), 0x21 + i as u8, "sync {sync}, texture {i}");
        }
    }
    assert!(w.t.kept.bytes() <= BLOCKS as u64 * LARGE / 4);
}

/// A colour table (entry 0) that no work names, and `later` textures after it, one covering the ones
/// before it, the first of them the table. Half way wired memory passes its ceiling. What entry 0
/// shows is the table all the time.
fn a_table_and_10_000_later(kept: Kept, side: impl Fn(usize) -> u32) -> World {
    const LATER: usize = 10_000;
    let mut w = World::of(LATER + 1, (LATER << 8) + (2 << 20), kept);
    let table = w.place_at(0, 0, 64, 7, 0x22);
    submit(&mut w.t, &[]);
    assert!(w.t.textures[&table].host_bytes <= SMALL && w.seen(0) == 0x22);
    for i in 0..LATER {
        let side = side(i);
        w.place_at(1 + i, 0x800 + (i << 8), side, side.ilog2() + 1, 0x40 + (i % 64) as u8);
        if i % 8 == 7 {
            submit(&mut w.t, &[]);
            assert_eq!(w.seen(0), 0x22, "after {i} more");
        }
        if i == LATER / 2 {
            wire(&mut w.t, 7202);
        }
    }
    for _ in 0..200 {
        submit(&mut w.t, &[]);
    }
    assert_eq!((w.seen(0), w.dropped(0)), (0x22, 0));
    assert!(w.t.kept.contains(table));
    w
}

/// Held textures made small never push out a table, nor do other tables up to 10,000 of them, and a
/// quarter of the bound under pressure is not the tables'.
#[test]
fn a_table_nobody_names_outlives_10_000_later_ones_that_are_held() {
    for (all_tables, mib) in [(false, 128), (true, 16)] {
        let side = |i: usize| if all_tables || i % 4 == 0 { 64 } else { 128 };
        let mut w = a_table_and_10_000_later(Kept { hold: mib << 20, ..Kept::default() }, side);
        w.check();
        // Under pressure the others keep to a quarter of the bound, or are small ones all, within theirs.
        let (others, small, quarter) = (w.t.kept.other_bytes(), w.t.kept.last_bytes, (mib << 20) / 4);
        assert!(small <= quarter * 3 && (others <= quarter || others == small), "{others} bytes, {small} of small ones");
        assert_eq!(w.t.kept.take_tables_cleared(), 0);
        assert!(all_tables || w.t.kept.take_made_small() > 1000);
    }
}

/// `BAREMETAL_COVERED_KEEP_KIB` past 16: the larger copies kept have what the tables leave (test F1 on
/// the phone: 1,024 made clothes black, 16 did not).
#[test]
fn a_table_nobody_names_outlives_10_000_later_ones_whatever_size_is_kept() {
    for kib in [16, 1024] {
        let mut w = a_table_and_10_000_later(Kept::new(kib << 10), |i| if i % 4 == 0 { 64 } else { 256 });
        assert!(w.t.kept.bytes() <= MOST);
        assert_eq!(w.t.kept.other_bytes() > MOST / 2, kib == 1024);
        assert_eq!(w.t.kept.take_tables_cleared(), 0);
    }
}

/// Tables past their own bytes take the room of the others first, and only then the one kept longest
/// goes.
#[test]
fn a_table_is_cleared_after_all_others() {
    let mut w = World::of(6, 6 * BLOCK, Kept { hold: 2 * LARGE, ..Kept::default() });
    let large = [0, 1].map(|i| w.place_at(i, i * BLOCK, 512, 10, 0x21 + i as u8));
    let tables = [2, 3].map(|i| w.place_at(i, i * BLOCK, 64, 7, 0x21 + i as u8));
    submit(&mut w.t, &[]);
    w.t.kept.bytes = MOST - SMALL;
    w.t.kept.table_bytes = MOST - SMALL;
    let cover = |w: &mut World, entry: usize| {
        w.place_at(4, entry * BLOCK + 0x800, 64, 7, 0x77);
        submit(&mut w.t, &[]);
        [0, 1, 2, 3].map(|e| w.seen(e))
    };
    for entry in 0..3 {
        assert_eq!(cover(&mut w, entry), [0x21, 0x22, 0x23, 0x24]);
    }
    assert_eq!(large.map(|k| w.t.textures[&k].dropped), [0, 0], "room for both, and for one more table");
    assert_eq!(cover(&mut w, 3), [0x21, 0x22, 0x23, 0x24]);
    assert_eq!(large.map(|k| w.t.textures[&k].dropped), [4, 0], "a large one makes the room");
    // As many tables as have all the room there is.
    w.t.kept.bytes += 2 * LARGE;
    w.t.kept.table_bytes += 2 * LARGE;
    submit(&mut w.t, &[]);
    assert_eq!([0, 1, 2, 3].map(|e| w.seen(e)), [0, 0, 0, 0x24], "the others first, then the first table");
    assert!(!w.t.kept.contains(tables[0]) && w.t.kept.contains(tables[1]));
    assert_eq!(w.t.kept.take_tables_cleared(), 1);
}

/// Wired memory past its ceiling takes nothing from the tables, not even from those that have the room of
/// the others already: a quarter of the bound is what the others keep.
#[test]
fn pressure_clears_no_table_that_has_the_room_of_the_others() {
    let mut w = World::of(5, 5 * BLOCK, Kept { hold: 4 * LARGE, ..Kept::default() });
    let large = w.place_at(0, 0, 512, 10, 0x21);
    (1..4).for_each(|i| _ = w.place_at(i, i * BLOCK, 64, 7, 0x21 + i as u8));
    submit(&mut w.t, &[]);
    for entry in 0..4 {
        w.place_at(4, entry * BLOCK + 0x800, 64, 7, 0x77);
        submit(&mut w.t, &[]);
    }
    // Two large textures' worth of tables past their own bytes: half the bound.
    w.t.kept.bytes += MOST + 2 * LARGE;
    w.t.kept.table_bytes += MOST + 2 * LARGE;
    for pressed in [false, true] {
        wire(&mut w.t, if pressed { 7202 } else { 5000 });
        for _ in 0..4 {
            submit(&mut w.t, &[]);
            assert_eq!([0, 1, 2, 3].map(|e| w.seen(e)), [0x21, 0x22, 0x23, 0x24], "pressed {pressed}");
        }
        assert_eq!((w.t.textures[&large].dropped, w.t.kept.take_tables_cleared()), (if pressed { 4 } else { 0 }, 0));
    }
}

/// The marks say when a held copy's memory is another's: without them none is held.
#[test]
fn nothing_is_held_without_the_marks_or_a_bound() {
    for (mib, marks, most) in [(None, true, 0), (Some("0"), true, 0), (Some("x"), true, 0), (Some(" 128 "), true, 128 << 20), (Some("128"), false, 0)] {
        assert_eq!(most_held(mib, marks), most);
    }
}

/// A long walk: the title places, covers, names and reads through hidden indices, at random. No entry
/// is ever empty, no texture made again is shown before it is filled, the bytes stay under the bound, and the
/// counts are right. Without the switch the same walk empties entries.
#[test]
fn a_walk_never_shows_an_empty_entry() {
    const BLOCKS: usize = 24;
    const BOUND: u64 = 5 * LARGE;
    let mut empties = [0, 0];
    for (run, hold) in [0, BOUND].into_iter().enumerate() {
        let mut w = World::new(BLOCKS, hold);
        let mut seed = 0x2026_1224u64;
        let mut below = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        let (mut placed, mut made_small, mut used, mut most) = (vec![false; 2 * BLOCKS], 0, 0, 0);
        for step in 0..3000 {
            let entry = below(2 * BLOCKS);
            // The one of the block that was placed last has the memory both share.
            w.place(entry, 1 + (step % 250) as u8);
            placed[entry] = true;
            for _ in 0..below(4) {
                let names: Vec<usize> = (0..below(3)).map(|_| below(2 * BLOCKS)).filter(|&e| placed[e]).map(|e| w.keys[e]).collect();
                for &key in &names {
                    if w.t.textures.contains_key(&key) {
                        w.t.restore_shrunk(key);
                    }
                }
                submit(&mut w.t, &names);
                w.check();
                most = most.max(w.t.kept.bytes());
                // Past the bound are only those that work has named in the last few pictures.
                let idle = w.t.kept.copies.iter().any(|(&k, c)| !c.last && !c.table && !w.t.is_named(k) && !w.t.heap_read_lately(k));
                assert!(w.t.kept.other_bytes() <= hold || !idle, "{} bytes and one is idle", w.t.kept.other_bytes());
                empties[run] += (0..2 * BLOCKS).filter(|&e| placed[e] && w.seen(e) == 0).count();
            }
            // The walk over the pairs goes on: what the title showed to be in use is forgotten now
            // and then, as when a pool is released.
            if step % 20 == 0 {
                w.t.covered_history = Default::default();
            }
            made_small += w.t.kept.take_made_small();
            used += w.t.kept.take_small_used();
        }
        if hold > 0 {
            assert!(made_small > 100 && used > 20, "made small {made_small}, used while small {used}");
            let steps = w.t.host.backend.steps.borrow();
            let mut filled = std::collections::HashSet::new();
            let mut early = 0;
            for step in steps.iter() {
                match *step {
                    Step::Filled(t) => _ = filled.insert(t),
                    Step::Entry(t) => early += usize::from(!filled.contains(&t)),
                    _ => {}
                }
            }
            assert_eq!(early, 2 * BLOCKS, "only as the title first makes each view, before the work that reads it");
            eprintln!("made small {made_small}, used while small {used}, at most {most} bytes");
        }
    }
    eprintln!("empty entries seen: {empties:?}");
    assert!(empties[0] > 1000 && empties[1] == 0, "{empties:?}");
}

/// Two placements of 512 texels a side, the second over all of the first but its last bytes, with a
/// hold: the first lacks its finest level (`coarse`), whose pages come with the second, or the budget
/// has just asked for a smaller copy of it (`shrunk`).
fn covered_whole(swap: bool, coarse: bool, shrunk: bool) -> World {
    const AT: usize = BLOCK / 2;
    let mut w = World::of(2, 3 * BLOCK, Kept { hold: 64 << 20, ..Kept::default() });
    w.t.incoming.swap.on = swap;
    w.t.host.backend.ahead.set(true);
    let from = AT + incoming::kept_end(&layout(512, 10), 1);
    if coarse {
        w.unmap(from, 3 * BLOCK);
    }
    let key = w.place_at(0, AT, 512, 10, 0x22);
    submit(&mut w.t, &[key]);
    assert_eq!((w.dropped(0), w.seen(0)), (usize::from(coarse), 0x22));
    // No submission may name it any more, but work read it a few pictures ago.
    (0..20).for_each(|_| submit(&mut w.t, &[]));
    w.map(from, 3 * BLOCK);
    if shrunk {
        assert!(w.t.shrink(key) > 0);
    }
    w.place_at(1, AT - 0x8000, 512, 10, 0x77);
    w
}

/// The title gives the memory of a texture without its finest level to another one and maps the rest
/// of the block for it. That is no finer level of the first: its entry goes on showing its picture.
#[test]
fn a_covered_texture_gets_no_finer_level_out_of_anothers_memory() {
    for swap in [false, true] {
        let mut w = covered_whole(swap, true, false);
        for i in 0..100 {
            submit(&mut w.t, &[]);
            assert_eq!((w.seen(0), w.seen(1)), (0x22, 0x77), "swap {swap}, submission {i}");
        }
        w.check();
    }
}

/// The budget shrinks a texture just before another one is placed over it, or just after: what the
/// smaller copy would be read from is the other's.
#[test]
fn a_covered_texture_is_not_shrunk_out_of_anothers_memory() {
    for (swap, before) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut w = covered_whole(swap, false, before);
        assert!(before || w.t.shrink(w.keys[0]) == 0);
        for i in 0..100 {
            submit(&mut w.t, &[]);
            assert_eq!((w.seen(0), w.seen(1)), (0x22, 0x77), "swap {swap}, before {before}, submission {i}");
        }
        w.check();
    }
}

/// Everything at once, as the phone has it: textures that lack their finest level and get it, are
/// shrunk and made whole again, covered, held, made small, placed again and named, with tables among
/// them, wired memory past its ceiling now and then, and work in flight all the time that entries wait
/// for. No entry is ever empty or shows another texture's bytes, what work names is what its memory
/// holds a few submissions later at the most, and in the end nothing waits and the counts are right.
#[test]
fn a_walk_with_every_part_on_shows_nothing_empty_foreign_or_old() {
    const BLOCKS: usize = 10;
    const ROOM: usize = 2 * BLOCK;
    // By entry modulo 3: where in its block, and its side. Each covers a part of the others.
    const PLACES: [(usize, u32); 3] = [(BLOCK / 2, 512), (BLOCK / 4, 512), (BLOCK / 2 + OVER, 64)];
    let (mut late_most, mut small, mut whole, mut waited) = (0, 0, 0, 0);
    for seed in 1..=10u64 {
        let swap = seed % 4 != 0;
        let mut w = World::of(3 * BLOCKS, BLOCKS * ROOM, Kept { hold: 5 * LARGE, ..Kept::default() });
        w.t.incoming.swap.on = swap;
        let ahead = seed % 5 != 0;
        w.t.host.backend.ahead.set(ahead);
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut random = |n: usize| {
            state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            (state >> 33) as usize % n
        };
        let at = |e: usize| e / 3 * ROOM + PLACES[e % 3].0;
        let bytes = |e: usize| layout(PLACES[e % 3].1, PLACES[e % 3].1.ilog2() + 1);
        let finest = |e: usize| at(e) + incoming::kept_end(&bytes(e), 1);
        let end = |e: usize| at(e) + bytes(e).size as usize;
        // The last values the title gave each texture, whether its memory is its own, whether its finest
        // level is mapped, and for how many submissions that named it it was not what its memory holds.
        let mut values = vec![Vec::<u8>::new(); 3 * BLOCKS];
        let (mut own, mut full, mut late) = (vec![false; 3 * BLOCKS], vec![true; 3 * BLOCKS], vec![0; 3 * BLOCKS]);
        let mut strange = vec![false; 3 * BLOCKS];
        let mut value = 0u8;
        for step in 0..1000u64 {
            let e = random(3 * BLOCKS);
            match random(12) {
                0..4 => {
                    value = value % 250 + 1;
                    let coarse = e % 3 != 2 && random(3) == 0;
                    w.map(at(e), end(e));
                    w.place_at(e, at(e), PLACES[e % 3].1, PLACES[e % 3].1.ilog2() + 1, value);
                    if coarse {
                        w.unmap(finest(e), end(e));
                    }
                    values[e].push(value);
                    for other in e / 3 * 3..e / 3 * 3 + 3 {
                        own[other] &= at(other) >= end(e) || at(e) >= end(other);
                    }
                    (own[e], full[e], late[e]) = (true, !coarse, 0);
                }
                4 if own[e] && !full[e] => {
                    w.map(finest(e), end(e));
                    let v = *values[e].last().unwrap();
                    w.memory[finest(e)..end(e)].fill(v);
                    marks::note(w.pool.base + finest(e), end(e) - finest(e));
                    full[e] = true;
                }
                5 if !values[e].is_empty() && w.t.textures.contains_key(&w.keys[e]) && !w.t.named_now(w.keys[e]) => {
                    whole += usize::from(w.t.shrink(w.keys[e]) > 0);
                }
                6 if !values[e].is_empty() && !w.t.kept.contains(w.keys[e]) => w.t.restore_shrunk(w.keys[e]),
                7 if random(8) == 0 => wire(&mut w.t, if random(2) == 0 { 7202 } else { 5000 }),
                _ => {}
            }
            let done = w.t.host.backend.work.get().map_or(0, |m| m.1);
            w.t.host.backend.work.set(Some((step + 10, done.max(step + 9 - random(6) as u64))));
            // Work names what the title has in memory.
            let names: Vec<usize> = (0..random(4)).map(|_| random(3 * BLOCKS)).filter(|&e| own[e]).collect();
            let keys: Vec<usize> = names.iter().map(|&e| w.keys[e]).collect();
            for &key in &keys {
                w.t.restore_shrunk(key);
            }
            submit(&mut w.t, &keys);
            w.check();
            waited += w.t.incoming.swap.held().0;
            small += w.t.kept.take_made_small();
            for e in (0..3 * BLOCKS).filter(|&e| !values[e].is_empty()) {
                let (seen, had) = (w.seen(e), &values[e]);
                // Placed in turns with the one over it, both are in use: it shows what is in the memory.
                strange[e] |= !own[e] && !w.t.is_covered(w.keys[e]);
                let its_own = had[had.len().saturating_sub(4)..].contains(&seen);
                let empty = !w.heap.heap.borrow().contains_key(&e);
                assert!(its_own || strange[e] && !empty, "seed {seed}, step {step}, entry {e}: {seen}, given {had:?}, empty {empty}, strange {}", strange[e]);
                strange[e] &= !(own[e] && its_own);
                if names.contains(&e) {
                    late[e] = if seen == *had.last().unwrap() { 0 } else { late[e] + 1 };
                    late_most = late_most.max(late[e]);
                }
            }
        }
        // The GPU comes to rest.
        w.t.host.backend.work.set(Some((9999, 9999)));
        for e in (0..3 * BLOCKS).filter(|&e| own[e]).collect::<Vec<_>>() {
            for _ in 0..20 {
                w.t.restore_shrunk(w.keys[e]);
                submit(&mut w.t, &[w.keys[e]]);
            }
            assert_eq!((w.seen(e), w.dropped(e)), (*values[e].last().unwrap(), usize::from(!full[e])), "seed {seed}, entry {e} at the end");
        }
        (0..50).for_each(|_| submit(&mut w.t, &[]));
        assert_eq!(w.t.incoming.swap.held(), (0, 0));
        w.check();
        assert_eq!(w.t.kept.take_tables_cleared(), 0);
        if swap && ahead {
            // Only the first view of a memory shows a texture the GPU did not have in its set yet.
            let mut resident = std::collections::HashSet::new();
            let steps = w.t.host.backend.steps.borrow();
            let early = steps.iter().filter(|step| match **step {
                Step::Resident(t) => {
                    resident.insert(t);
                    false
                }
                Step::Entry(t) => !resident.contains(&t),
                _ => false,
            });
            assert!(early.count() <= 3 * BLOCKS + BLOCKS, "seed {seed}");
        }
    }
    assert!(late_most <= 3, "work saw what was there before for {late_most} submissions");
    assert!(small > 20 && whole > 100 && waited > 500, "{small} made small, {whole} shrunk, {waited} waits");
}

/// The same after a long walk, when most held textures are small already: the quarter of the bound that
/// pressure leaves is less than their count has. Before, as many as were past it, up to 4,600 with
/// 128 MiB, were emptied in one sync.
#[test]
fn pressure_empties_no_small_ones_after_a_long_walk() {
    const BLOCKS: usize = 240;
    let mut w = World::new(BLOCKS, 24 * LARGE);
    for i in 0..BLOCKS {
        w.place(2 * i, 0x21);
    }
    submit(&mut w.t, &[]);
    for i in 0..BLOCKS {
        w.place(2 * i + 1, 0x77);
        submit(&mut w.t, &[]);
    }
    for _ in 0..HEAP_READ_KEEP + 2 {
        submit(&mut w.t, &[]);
    }
    let small = w.t.kept.cuts() as u64;
    assert!(small * SMALL > 24 * LARGE / 4 / 4 * 3, "more than pressure leaves: {small}");
    wire(&mut w.t, 7202);
    for sync in 1..8 {
        submit(&mut w.t, &[]);
        let empty = (0..BLOCKS).filter(|&i| w.seen(2 * i) == 0).count();
        assert_eq!((empty, w.t.kept.len()), (0, BLOCKS), "sync {sync}");
    }
    assert_eq!(w.t.kept.last_bytes, w.t.kept.bytes(), "all of them are small");
}
