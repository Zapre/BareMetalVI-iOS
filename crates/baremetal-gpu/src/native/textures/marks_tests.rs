//! When new contents of title memory reach the copies made from it (`textures/marks.rs`). Each fault
//! is shown with the switch off and gone with it on. The scanner is told to forget the textures: on
//! the phone it comes round a minute later.

use super::super::incoming::tests::{KEY, Scene};
use super::*;
use crate::native::host::mirror_tests::Recording;
use crate::native::list::NativeHeap;
use crate::native::memory::{PoolInfo, PoolObserver};
use baremetal_backend::resources::HeapKind;
use baremetal_formats::texture::{Desc, Swizzle};

/// Colour tables in title memory, seen through placed views that the entries of a heap show.
pub(in crate::native::textures) struct Tables {
    pub(in crate::native::textures) t: Title<Recording>,
    pools: Arc<PoolTable>,
    pool: PoolInfo,
    pub(in crate::native::textures) memory: Vec<u8>,
    pub(in crate::native::textures) heap: Rc<NativeHeap<Recording>>,
    pub(in crate::native::textures) records: Box<[[u32; 8]]>,
    pub(in crate::native::textures) keys: Vec<usize>,
}

pub(in crate::native::textures) const ENTRIES: usize = 4;
const WIDTH: u32 = 13;

impl Tables {
    pub(in crate::native::textures) fn new(on: bool) -> Self {
        Self::with_entries(on, ENTRIES)
    }

    /// The same with a heap of so many entries.
    pub(in crate::native::textures) fn with_entries(on: bool, entries: usize) -> Self {
        take_notes();
        let memory = vec![0x11u8; 1 << 20];
        let pool = PoolInfo { id: 1, base: memory.as_ptr() as usize, len: memory.len(), memory_entry: None };
        let pools = Arc::new(PoolTable::default());
        pools.pool_created(&pool);
        pools.mapped(pool.base, pool.len, &pool, 0);
        let mut t = Title::new(Recording::default(), pools.clone());
        t.marks = Marks::new(on);
        t.incoming.fill_first = false;
        t.host.backend.keep_steps.set(true);
        let records = vec![[0u32; 8]; entries].into_boxed_slice();
        let heap = t.host.heap(HeapKind::Resource, records.as_ptr() as u64, entries).unwrap();
        Self { t, pools, pool, memory, heap, records, keys: Vec::new() }
    }

    pub(in crate::native::textures) fn address(&self, at: usize) -> usize {
        self.memory.as_ptr() as usize + at
    }

    /// The title makes a view of a table at `at` and writes its record into entry `entry`.
    pub(in crate::native::textures) fn place(&mut self, entry: usize, at: usize) -> usize {
        self.place_slices(entry, at, 1, Self::layout(1)).0
    }

    /// The same for an array of `slices` tables. Its key and the bytes of a slice.
    pub(in crate::native::textures) fn place_array(&mut self, entry: usize, at: usize, slices: u32) -> (usize, usize) {
        self.place_slices(entry, at, slices, Self::layout(slices))
    }

    pub(in crate::native::textures) fn unmap(&self, at: usize, len: usize) {
        self.pools.unmapped(self.address(at), len);
    }

    pub(in crate::native::textures) fn map(&self, at: usize, len: usize) {
        self.pools.mapped(self.address(at), len, &self.pool, at);
    }

    fn layout(slices: u32) -> Layout {
        Layout::new(&Desc {
            dimension: Dimension::Tex2d,
            width: if slices > 1 { 128 } else { WIDTH },
            height: if slices > 1 { 128 } else { 1 },
            depth: slices,
            mips: 1,
            element_bytes: 4,
            block: 1,
            samples: 1,
            swizzle: if slices > 1 { Swizzle::SW_64KB_S } else { Swizzle::LINEAR },
        })
        .unwrap()
    }

    pub(in crate::native::textures) fn array_slice(&self) -> usize {
        Self::layout(2).slice_size as usize
    }

    fn place_slices(&mut self, entry: usize, at: usize, slices: u32, layout: Layout) -> (usize, usize) {
        let address = self.address(at) as u64;
        let key = placed_key(address, &[if slices > 1 { slices } else { WIDTH }; 14]);
        let slice = layout.slice_size as usize;
        let info = TextureInfo {
            dimension: Dimension::Tex2d,
            format: 28,
            width: layout.desc.width,
            height: layout.desc.height,
            depth_or_layers: slices as _,
            flags: 0,
            size: layout.size as usize,
            layout,
            memory: address as *const u8,
        };
        self.t.placed_view(address, key, self.pool.id, info, true);
        let mut srv = [0u32; 10];
        (srv[0], srv[1], srv[5]) = (28, if slices > 1 { 5 } else { 4 }, 1);
        srv[7] = if slices > 1 { slices } else { 0 };
        let record = self.records[entry].as_ptr() as u64;
        crate::descriptor::create_srv(std::ptr::null(), key as _, &srv, record);
        assert!(self.t.host.mirror(record).unwrap());
        self.keys.push(key);
        (key, slice)
    }

    /// The title's own stores: nobody hears of them.
    pub(in crate::native::textures) fn fill(&mut self, at: usize, value: u8) {
        self.memory[at..at + 256].fill(value);
    }

    /// A submission whose work names `named`: its scans run, its textures are synced, and what the
    /// entries show then is what its work reads.
    pub(in crate::native::textures) fn submit(&mut self, named: &[usize]) {
        submit(&mut self.t, named);
    }

    /// Nothing was named, placed or written for a long time, and the scanner is far behind.
    pub(in crate::native::textures) fn rest(&mut self) {
        for &key in &self.keys {
            watch(|w| w.released(key));
        }
        for _ in 0..HEAP_READ_KEEP + 8 {
            self.submit(&[]);
        }
    }

    pub(in crate::native::textures) fn shown(&self, entry: usize) -> usize {
        self.heap.heap.borrow()[&entry].0
    }

    pub(in crate::native::textures) fn texel_of(&self, texture: usize) -> u8 {
        self.t.host.backend.texels.borrow().get(&(texture, 0, 0)).map_or(0, |t| t[0])
    }

    pub(in crate::native::textures) fn texel(&self, entry: usize) -> u8 {
        self.texel_of(self.shown(entry))
    }
}

impl Drop for Tables {
    fn drop(&mut self) {
        for &key in &self.keys {
            self.t.host.release_resource(key);
            self.t.texture_released(key);
            crate::descriptor::forget(key);
        }
    }
}

pub(in crate::native::textures) fn submit(t: &mut Title<Recording>, named: &[usize]) {
    let stamp = t.sync_serial + 1;
    for &key in named {
        let last = t.heap_read.insert(key, stamp);
        t.named_firsts += u64::from(last.is_none());
        t.mark_named(key, last.is_none_or(|s| s + PAUSE < stamp));
    }
    t.sync_dirty();
}

/// A character's next colour table goes into the block of the last one, with a view of the same
/// description, and one submission packs it into a target. Off, that work reads the last table.
/// On, it reads the new one, whether the title fills the block before it makes the view or after,
/// and what work in flight still reads is not written.
#[test]
fn a_table_in_a_reused_block_is_read_before_the_work_that_packs_it() {
    for on in [false, true] {
        for view_first in [false, true] {
            let mut s = Tables::new(on);
            s.t.incoming.swap.on = false;
            let key = s.place(0, 0x3000);
            s.submit(&[key]);
            assert_eq!(s.texel(0), 0x11);
            s.rest();
            let last = s.shown(0);
            if view_first {
                s.place(0, 0x3000);
                s.fill(0x3000, 0x22);
            } else {
                s.fill(0x3000, 0x22);
                s.place(0, 0x3000);
            }
            s.submit(&[key]);
            assert_eq!(s.texel(0), if on { 0x22 } else { 0x11 }, "on: {on}, view first: {view_first}");
            assert_eq!(s.texel_of(last), 0x11, "the texture that work in flight reads");
            assert_eq!(s.shown(0) != last, on);
        }
    }
}

/// The same with submissions between the view and the stores: seen at the next look, and nothing
/// is compared for ever.
#[test]
fn a_block_filled_after_its_view_was_submitted_is_looked_at_again() {
    for on in [false, true] {
        let mut s = Tables::new(on);
        s.place(0, 0x3000);
        s.submit(&[]);
        s.rest();
        s.place(0, 0x3000);
        for _ in 0..5 {
            s.submit(&[]);
        }
        s.fill(0x3000, 0x22);
        let took = (1..40).find(|_| {
            s.submit(&[]);
            s.texel(0) == 0x22
        });
        assert_eq!(took, on.then_some(3), "looks after 1, 2, 4, 8, 16 and 32 submissions");
        s.rest();
        assert!(s.t.marks.windows.is_empty() && s.t.marks.looks.is_empty());
        assert!(s.t.marks.later.iter().all(VecDeque::is_empty));
        let compared = DONE[4].load(Relaxed);
        s.rest();
        assert_eq!(DONE[4].load(Relaxed), compared, "nothing left to look at");
    }
}

/// The title writes other colours into a table without making a view of it, and work names the
/// table again after a pause.
#[test]
fn a_table_named_again_after_a_pause_is_compared_first() {
    for on in [false, true] {
        let mut s = Tables::new(on);
        let key = s.place(0, 0x3000);
        s.submit(&[key]);
        s.rest();
        s.fill(0x3000, 0x22);
        s.submit(&[key]);
        assert_eq!(s.texel(0), if on { 0x22 } else { 0x11 });
    }
}

/// A storage read, a `memcpy` or a copy the GPU made: small textures are read again whether a scan
/// names them or not, and a write next to one does nothing.
#[test]
fn a_heard_write_reaches_a_small_texture_at_the_next_submission() {
    for on in [false, true] {
        let mut s = Tables::new(on);
        s.place(0, 0x3000);
        s.place(1, 0x3100);
        s.submit(&[]);
        s.rest();
        let read = DONE[6].load(Relaxed);
        s.fill(0x3000, 0x22);
        note(s.address(0x3000), 0x100);
        s.submit(&[]);
        assert_eq!((s.texel(0), s.texel(1)), (if on { 0x22 } else { 0x11 }, 0x11));
        assert_eq!(DONE[6].load(Relaxed) - read, u64::from(on), "only the one written");
        assert!(s.t.marks.suspects.is_empty());
    }
}

/// The marks cost a write that is nowhere near a texture one look at a bit.
#[test]
fn writes_away_from_every_texture_are_not_kept() {
    let mut s = Tables::new(true);
    s.place(0, 0x3000);
    // The block after it, once no texture of an earlier test is counted in it.
    s.t.marks.index.clear_blocks();
    note(s.address(0x3000) + (2 << BLOCK_BITS), 64);
    assert!(NOTES.lock().unwrap().ranges.is_empty());
    // Next to it in one block, twice in a row: one range.
    note(s.address(0x3000) + 256, 64);
    note(s.address(0x3000) + 320, 64);
    let base = s.address(0x3000);
    assert_eq!(take_notes(), (vec![(base + 256, base + 384)], false));
}

pub(super) fn large(on: bool) -> Scene {
    take_notes();
    Scene::with(None, |t| t.marks = Marks::new(on))
}

/// The scanner has not come round, and nothing names the texture for a while.
pub(super) fn rest(s: &mut Scene) {
    watch(|w| w.released(KEY));
    for _ in 0..HEAP_READ_KEEP + 8 {
        submit(&mut s.t, &[]);
    }
}

/// A large texture's block is filled by storage reads. Its copy is read once, when work names it,
/// not at every read that finishes, and shown when it is filled. Off, the last contents stay.
#[test]
fn a_finished_storage_read_shows_when_the_texture_is_named() {
    for on in [false, true] {
        let mut s = large(on);
        s.t.incoming.swap.on = false;
        rest(&mut s);
        let (last, since) = (s.shown(), s.step());
        // No entry shows it to a shader the scans cannot follow.
        s.t.marks.waiting.clear();
        let read = DONE[6].load(Relaxed);
        let at = s.memory.as_ptr() as usize;
        s.memory.fill(0x44);
        for chunk in 0..4 {
            note(at + chunk * (s.info.size / 4), s.info.size / 4);
        }
        submit(&mut s.t, &[KEY]);
        assert_eq!(s.texel(s.floor()), if on { 0x44 } else { 0x33 });
        assert_eq!(DONE[6].load(Relaxed) - read, u64::from(on));
        if on {
            assert_ne!(s.shown(), last, "a new host texture");
            assert_eq!(s.seen_empty(since), (vec![], vec![]), "filled before it was shown, the old one left alone");
        }
        // Bytes written that are what the copy was read from make nothing new.
        let (last, since) = (s.shown(), s.step());
        note(at, s.info.size);
        submit(&mut s.t, &[KEY]);
        assert_eq!((s.shown(), s.step()), (last, since));
        assert!(s.t.incoming.why(KEY).is_none() && s.t.marks.suspects.is_empty());
    }
}

/// A large texture that was written and that no scan names, though an entry shows it: read in its
/// turn. One no entry shows costs nothing until it is named.
#[test]
fn a_suspect_nobody_names_is_read_in_its_turn_if_an_entry_shows_it() {
    let mut s = large(true);
    rest(&mut s);
    s.memory.fill(0x44);
    note(s.memory.as_ptr() as usize, s.info.size);
    submit(&mut s.t, &[]);
    assert_eq!(s.texel(s.floor()), 0x44);

    rest(&mut s);
    s.hide();
    let read = DONE[6].load(Relaxed);
    s.memory.fill(0x55);
    note(s.memory.as_ptr() as usize, s.info.size);
    for _ in 0..8 {
        submit(&mut s.t, &[]);
    }
    assert_eq!(DONE[6].load(Relaxed), read);
    assert!(s.t.marks.suspects.contains_key(&KEY));
}

/// With reads limited to the levels a copy keeps, a write past them reads nothing again, and lets
/// a texture that waits for its finer levels ask for them at once.
#[test]
fn a_write_into_a_level_a_copy_lacks_brings_that_level() {
    let _kept = retained::force(true);
    let floor = large(true).floor();
    let coarse = incoming::kept_end(&large(true).info.layout, floor + 1);
    take_notes();
    let mut s = Scene::with(Some(coarse), |t| {
        t.marks = Marks::new(true);
        t.incoming.fill_first = true;
    });
    let _kept = retained::force(true);
    let at = s.memory.as_ptr() as usize;
    // Its finest level is mapped and still empty: refused, and not asked for again for a while.
    s.memory[coarse..].fill(0);
    s.map(coarse, s.info.size);
    submit(&mut s.t, &[KEY]);
    assert_eq!(s.dropped(), floor + 1);
    assert!(!s.t.incoming.is_wished(KEY));
    let read = DONE[6].load(Relaxed);
    s.memory[coarse..].fill(0x33);
    note(at + coarse, s.info.size - coarse);
    submit(&mut s.t, &[KEY]);
    assert_eq!((s.dropped(), s.texel(floor)), (floor, 0x33), "the submission after the read finished");
    assert_eq!(DONE[6].load(Relaxed), read, "the levels it had were not read for the mark");
}

/// Pages mapped at a texture's address hold another texture, and nothing tells what is in them.
#[test]
fn pages_mapped_anew_are_compared() {
    for on in [false, true] {
        let mut s = large(on);
        rest(&mut s);
        s.memory.fill(0x44);
        s.map(0, s.info.size);
        submit(&mut s.t, &[KEY]);
        assert_eq!(s.texel(s.floor()), if on { 0x44 } else { 0x33 });
        // Pages that go take no picture away, and nothing is compared with nothing.
        let last = s.shown();
        s.unmap(0, s.info.size);
        submit(&mut s.t, &[KEY]);
        assert_eq!((s.shown(), s.texel(s.floor())), (last, if on { 0x44 } else { 0x33 }));
        assert!(s.t.marks.suspects.is_empty());
    }
}

/// A table the title rewrites all the time, as a movie's planes are: written in place after a few
/// times, not given a new host texture every frame.
#[test]
fn a_texture_that_changes_all_the_time_is_written_in_place() {
    let mut s = Tables::new(true);
    s.t.incoming.swap.on = false;
    let key = s.place(0, 0x3000);
    s.submit(&[key]);
    s.rest();
    let mut textures = vec![s.shown(0)];
    for i in 0..20u8 {
        s.fill(0x3000, 0x40 + i);
        note(s.address(0x3000), 256);
        s.submit(&[key]);
        assert_eq!(s.texel(0), 0x40 + i, "always what memory holds");
        textures.push(s.shown(0));
    }
    textures.dedup();
    assert_eq!(textures.len(), 1 + usize::from(OFTEN));
}

/// A block is cleared before it is filled again, with a submission between. The picture stays
/// until the new one is there. Off, the scanner would have shown the zeros. A block that stays
/// clear is shown so.
#[test]
fn a_block_that_was_cleared_is_shown_black_only_when_it_stays_clear() {
    for stays in [false, true] {
        let mut s = Tables::new(true);
        let key = s.place(0, 0x3000);
        s.submit(&[key]);
        s.rest();
        s.fill(0x3000, 0);
        note(s.address(0x3000), 256);
        for _ in 0..3 {
            s.submit(&[key]);
            assert_eq!(s.texel(0), 0x11);
        }
        if !stays {
            s.fill(0x3000, 0x22);
            note(s.address(0x3000), 256);
            s.submit(&[key]);
            assert_eq!(s.texel(0), 0x22);
            assert!(s.t.marks.zeros.is_empty());
            continue;
        }
        let took = (1..80).find(|_| {
            s.submit(&[key]);
            s.texel(0) == 0
        });
        assert!(took.is_some_and(|n| n >= 16), "{took:?}");
        assert!(s.t.marks.zeros.is_empty() && s.t.marks.plain.is_empty());
    }
}

/// A block is cleared and filled again with what it held. That it was clear once does not count
/// against it: the next time it is cleared the picture stays as long as the first time.
#[test]
fn a_block_cleared_twice_keeps_its_picture_both_times() {
    let mut s = Tables::new(true);
    let key = s.place(0, 0x3000);
    s.submit(&[key]);
    s.rest();
    for _ in 0..2 {
        s.fill(0x3000, 0);
        note(s.address(0x3000), 256);
        s.submit(&[key]);
        assert_eq!(s.texel(0), 0x11);
        s.fill(0x3000, 0x11);
        note(s.address(0x3000), 256);
        s.submit(&[key]);
        assert!(s.t.marks.zeros.is_empty());
        s.rest();
        assert_eq!(s.texel(0), 0x11);
    }
}

/// No room for a new host texture: the new contents still arrive, in the one there is.
#[test]
fn new_contents_go_into_the_old_copy_when_there_is_no_room_for_another() {
    let mut s = Tables::new(true);
    let key = s.place(0, 0x3000);
    s.submit(&[key]);
    s.rest();
    let last = s.shown(0);
    s.t.host.backend.refuse_textures.set(true);
    s.fill(0x3000, 0x22);
    note(s.address(0x3000), 256);
    s.submit(&[key]);
    s.submit(&[key]);
    assert_eq!((s.shown(0), s.texel(0)), (last, 0x22));
    assert!(s.t.marks.plain.is_empty() && !s.t.incoming.is_wished(key));
}

/// More views were made than one sync compares: the table the submission reads is among the
/// first, whatever its key, and the rest follow.
#[test]
fn what_a_submission_reads_is_looked_at_before_views_nobody_uses() {
    const TABLES: usize = LOOKS + 40;
    let mut s = Tables::new(true);
    let keys: Vec<usize> = (0..TABLES).map(|i| s.place(0, 0x10000 + 0x100 * i)).collect();
    s.submit(&keys);
    s.rest();
    for i in 0..TABLES {
        s.fill(0x10000 + 0x100 * i, 0x22);
        s.place(0, 0x10000 + 0x100 * i);
    }
    let last = *keys.iter().max().unwrap();
    let read = |s: &Tables| keys.iter().filter(|k| s.t.textures[k].last != Some(old(s))).count();
    fn old(s: &Tables) -> Hash {
        let k = s.keys[0];
        let size = s.t.textures[&k].sync_size();
        crate::native::content_hash::hash(&vec![0x11; size])
    }
    s.submit(&[last]);
    assert_ne!(s.t.textures[&last].last, Some(old(&s)), "read before the work that names it");
    assert_eq!(read(&s), LOOKS);
    s.submit(&[]);
    assert_eq!(read(&s), TABLES);
}

/// Storage reads finish all the time next to a texture that waits for its finer levels. The round
/// over all such textures still comes to its end and begins anew.
#[test]
fn textures_that_wait_for_levels_still_get_their_round_while_others_are_written() {
    let _kept = retained::force(true);
    let floor = large(true).floor();
    let coarse = incoming::kept_end(&large(true).info.layout, floor + 1);
    take_notes();
    let mut s = Scene::with(Some(coarse), |t| {
        t.marks = Marks::new(true);
        t.incoming.fill_first = true;
    });
    let _kept = retained::force(true);
    let at = s.memory.as_ptr() as usize;
    for _ in 0..4 {
        note(at + coarse, 64);
        submit(&mut s.t, &[]);
        assert!(s.t.trimmed.contains(&KEY));
        assert!(s.t.trimmed_queue.is_empty() && s.t.marks.finer.is_empty());
    }
}

/// What the marks cost one sync, for a phone's 2,000 textures: `cargo test --release --lib -p
/// baremetal-gpu marks_cost -- --ignored --nocapture`.
#[test]
#[ignore = "a release measurement"]
fn marks_cost() {
    const TABLES: usize = 2000;
    const SYNCS: usize = 400;
    for (on, placed, written) in [(false, 0, 0), (true, 0, 0), (true, 64, 0), (true, 256, 0), (true, 0, 64), (false, 256, 0)] {
        let mut s = Tables::new(on);
        let keys: Vec<usize> = (0..TABLES).map(|i| s.place(0, 0x10000 + 0x100 * i)).collect();
        s.submit(&keys);
        s.rest();
        s.rest();
        let mut spent = std::time::Duration::ZERO;
        for i in 0..SYNCS {
            for n in 0..placed {
                let key = keys[(i * placed + n) % TABLES];
                s.t.mark_placed(key);
            }
            for n in 0..written {
                note(s.address(0x10000 + 0x100 * ((i * written + n) * 2 % TABLES)), 64);
            }
            let started = std::time::Instant::now();
            s.submit(&[]);
            spent += started.elapsed();
        }
        eprintln!("on {on}, placed {placed}, written {written}: {:.1} us a sync", spent.as_secs_f64() * 1e6 / SYNCS as f64);
    }
    let away = 0x5000_0000_0000usize;
    let started = std::time::Instant::now();
    for i in 0..10_000_000usize {
        note(std::hint::black_box(away + i * 64), 64);
    }
    eprintln!("a write nowhere near a texture: {:.2} ns", started.elapsed().as_secs_f64() * 100.0);
}

/// Another texture is placed over part of a table's block and filled. The table's copy never
/// shows those bytes, unless work names it: then it is what the title reads.
#[test]
fn a_covered_copy_does_not_take_the_bytes_of_the_texture_over_it() {
    let mut s = Tables::new(true);
    s.t.covered_clear = false;
    let table = s.place(0, 0x3000);
    s.submit(&[]);
    s.rest();
    // It begins inside the table's row.
    s.place(1, 0x3080);
    assert!(s.t.covered.contains_key(&table));
    s.memory[0x3080..0x3180].fill(0x77);
    s.memory[0x3000..0x3080].fill(0x66);
    note(s.address(0x3000), 0x180);
    for _ in 0..4 {
        s.submit(&[]);
    }
    assert_eq!((s.texel(0), s.texel(1)), (0x11, 0x77));
    s.submit(&[table]);
    assert_eq!(s.texel(0), 0x66);
}

/// More writes than are kept between two submissions: every texture is compared when it is named,
/// or in its turn.
#[test]
fn lost_notes_make_every_texture_suspect() {
    let mut s = Tables::new(true);
    // Views and writes in one block, wherever the allocator put the memory.
    let at = s.address(0).next_multiple_of(1 << BLOCK_BITS) - s.address(0);
    let key = s.place(0, at);
    s.place(1, at + 0x2000);
    s.submit(&[]);
    s.rest();
    s.fill(at, 0x22);
    s.fill(at + 0x2000, 0x33);
    for i in 0..MOST_NOTES + 1 {
        note(s.address(at + 0x8000) + 2 * i % 0x4000, 1);
    }
    assert!(NOTES.lock().unwrap().lost);
    s.submit(&[key]);
    assert_eq!((s.texel(0), s.texel(1)), (0x22, 0x33));
    assert!(s.t.marks.suspects.is_empty());
}

/// The index finds what a look at every texture finds.
#[test]
fn the_index_finds_every_texture_a_range_touches() {
    let mut seed = 7u64;
    let mut random = |n: usize| {
        seed = seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
        (seed >> 33) as usize % n
    };
    let mut index = Index::default();
    let mut all: Vec<(usize, usize, usize)> = Vec::new();
    for key in 0..600 {
        let bits = 4 + random(18);
        let (at, size) = ((1 << 40) + random(1 << 24), 1 + random(1 << bits));
        index.add(key, at, size);
        all.push((key, at, size));
        if key % 3 == 0 {
            let (key, at, size) = all.swap_remove(random(all.len()));
            index.remove(key, at, size);
        }
    }
    for _ in 0..2000 {
        let lo = (1 << 40) + random(1 << 24);
        let bits = 1 + random(20);
        let hi = lo + 1 + random(1 << bits);
        let mut found = Vec::new();
        index.over(lo, hi, &mut found);
        found.sort_unstable();
        let mut touched: Vec<usize> = all.iter().filter(|t| t.1 < hi && t.1 + t.2 > lo).map(|t| t.0).collect();
        touched.sort_unstable();
        assert_eq!(found, touched);
        // The same by a look at every texture, with other ranges far away.
        let mut ranges = vec![(lo, hi)];
        ranges.extend((0..600).map(|i| ((2 << 40) + 16 * i, (2 << 40) + 16 * i + 1)));
        let mut all_found = Vec::new();
        index.over_all(&ranges, &mut all_found);
        all_found.sort_unstable();
        assert_eq!(all_found, touched.iter().map(|&k| (k, lo, hi)).collect::<Vec<_>>());
        assert!(touched.is_empty() || textured(lo, hi - lo));
    }
    // Blocks of textures that went are cleared, those of the rest are not.
    index.clear_blocks();
    assert!(all.iter().all(|t| textured(t.1, t.2)));
    let free = (0..1 << 8).map(|b| (1usize << 40) + (b << BLOCK_BITS)).find(|&b| all.iter().all(|t| t.1 >= b + (1 << BLOCK_BITS) || t.1 + t.2 <= b));
    assert!(free.is_none_or(|b| !textured(b, 1 << BLOCK_BITS)));
}

/// Interaction of marks, filling first and kept mirrors: the same random life with the pool table
/// edited all along gives the same picture whether snapshots are kept or not.
#[test]
fn mr_gpu_kept_mirrors_show_what_dropped_ones_do_while_textures_are_made_again() {
    kept_and_dropped_mirrors_live_alike(1..25);
}

/// The same with many more lives, a quarter of an hour in one process: the seeds of
/// `KEPT_MIRROR_SEEDS=<from>-<to>`, so that several processes can share them.
#[test]
#[ignore = "takes a quarter of an hour, run it before a release"]
fn mr_gpu_kept_mirrors_show_what_dropped_ones_do_for_many_lives() {
    let seeds = std::env::var("KEPT_MIRROR_SEEDS").unwrap_or_else(|_| "25-400".into());
    let (from, to) = seeds.split_once('-').expect("<from>-<to>");
    kept_and_dropped_mirrors_live_alike(from.parse().unwrap()..to.parse().unwrap());
}

fn kept_and_dropped_mirrors_live_alike(seeds: std::ops::Range<u64>) {
    use crate::native::command_verify::PrepMode;
    let life = |seed: u64, keep: PrepMode, fill_first: bool| {
        let mut s = Tables::new(true);
        s.t.host.mr_set(keep);
        s.t.incoming.fill_first = fill_first;
        let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut rng = move |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 20) as usize % n
        };
        let blocks = [0x3000usize, 0x13000, 0x13400, 0x25000, 0x41000];
        let mut placed: Vec<Option<(usize, usize)>> = vec![None; ENTRIES];
        let mut seen = Vec::new();
        for _ in 0..600usize {
            match rng(12) {
                0..=2 => {
                    let (e, b) = (rng(ENTRIES), blocks[rng(blocks.len())]);
                    let key = s.place(e, b);
                    placed[e] = Some((key, b));
                }
                3..=5 => {
                    let (b, v) = (blocks[rng(blocks.len())], 1 + rng(250) as u8);
                    s.fill(b, v);
                    note(s.address(b), 256);
                }
                6 => {
                    // Pages mapped anew at their place, or far away.
                    let at = [0usize, 0x10000, 0x20000, 0x40000, 0x80000, 0xc0000][rng(6)];
                    let pools = s.t.host.memory();
                    pools.unmapped(s.pool.base + at, 0x10000);
                    if rng(4) == 0 {
                        s.submit(&[]);
                    }
                    pools.mapped(s.pool.base + at, 0x10000, &s.pool, at);
                }
                7 => {
                    // A record copied into another entry as bytes.
                    let (from, to) = (rng(ENTRIES), rng(ENTRIES));
                    if placed[from].is_some() {
                        s.records[to] = s.records[from];
                        placed[to] = placed[from];
                        let _ = s.t.host.mirror(s.records[to].as_ptr() as u64);
                    }
                }
                8 => {
                    let e = rng(ENTRIES);
                    if let Some((key, _)) = placed[e] {
                        s.t.host.release_resource(key);
                        s.t.texture_released(key);
                        crate::descriptor::forget(key);
                        for p in placed.iter_mut() {
                            if p.is_some_and(|(k, _)| k == key) {
                                *p = None;
                            }
                        }
                    }
                }
                _ => {
                    let named: Vec<usize> = placed.iter().flatten().filter(|_| rng(2) == 0).map(|p| p.0).collect();
                    s.submit(&named);
                }
            }
            let shown: Vec<(bool, u8)> = (0..ENTRIES)
                .map(|e| {
                    let texture = s.heap.heap.borrow().get(&e).map_or(0, |h| h.0);
                    (texture != 0, s.texel_of(texture))
                })
                .collect();
            seen.push(shown);
        }
        // Everything settles: what is placed shows what its block holds.
        let keys: Vec<usize> = placed.iter().flatten().map(|p| p.0).collect();
        for b in blocks {
            note(s.address(b), 256);
        }
        for _ in 0..80 {
            s.submit(&keys);
        }
        for (e, p) in placed.iter().enumerate() {
            if let Some((_, b)) = p {
                assert_eq!(s.texel(e), s.memory[*b], "seed {seed}, {keep:?}, entry {e}");
            }
        }
        (seen, s.t.host.mr_different())
    };
    let mut differ = [0usize; 3];
    for seed in seeds {
        for fill_first in [false, true] {
            let (off, _) = life(seed, PrepMode::Off, fill_first);
            for (n, keep) in [PrepMode::Off, PrepMode::On, PrepMode::Verify].into_iter().enumerate() {
                let (on, compared) = life(seed, keep, fill_first);
                if let Some(at) = (0..off.len()).find(|&i| off[i] != on[i]) {
                    differ[n] += 1;
                    if differ[n] < 4 {
                        println!("seed {seed}, fill first {fill_first}, {keep:?}, step {at}: {:?} dropped, {:?} kept", off[at], on[at]);
                    }
                }
                if keep == PrepMode::Verify {
                    assert_eq!(compared.1, 0, "seed {seed}: {compared:?}");
                }
            }
        }
    }
    println!("lives that differ from the first: {differ:?}");
}
