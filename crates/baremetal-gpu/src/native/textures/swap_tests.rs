//! When heap entries take another host texture (`textures/swap.rs`). `Recording::work` is the mark the
//! next work takes and the highest one whose work before it is done: `(5, 4)` has work in flight.
//! Each fault is shown with the switch off and gone with it on.

use super::super::tests::{KEY, Scene};
use super::*;
use crate::native::host::mirror_tests::{CoveredCopies, Recording, Step};
use crate::native::list::NativeHeap;
use crate::native::memory::{PoolInfo, PoolObserver};
use crate::native::textures::marks::tests::Tables;
use baremetal_backend::resources::HeapKind;
use baremetal_formats::texture::{Desc, Swizzle};

const RUNS: Option<(u64, u64)> = Some((5, 4));

/// As on the phone, with work in flight from after the first fill on. `coarse`: the finest level is
/// not mapped yet.
fn scene(on: bool, coarse: bool) -> Scene {
    let whole = |t: &mut Title<Recording>| {
        t.incoming.fill_first = true;
        t.incoming.swap.on = on;
        t.marks = marks::Marks::new(true);
        t.host.backend.ahead.set(true);
    };
    let mapped = coarse.then(|| finest(&Scene::with(None, whole)));
    let s = Scene::with(mapped, whole);
    s.t.host.backend.work.set(RUNS);
    s
}

/// Where the finest level the host texture may have begins.
fn finest(s: &Scene) -> usize {
    kept_end(&s.info.layout, s.floor() + 1)
}

/// The first of host texture `t`'s steps of each kind: filled, resident, shown.
fn firsts(t: &Title<Recording>, texture: usize) -> [Option<usize>; 3] {
    let steps = t.host.backend.steps.borrow();
    [Step::Filled(texture), Step::Resident(texture), Step::Entry(texture)].map(|s| steps.iter().position(|&x| x == s))
}

/// Whether `texture` was filled and resident before an entry showed it.
fn in_order(t: &Title<Recording>, texture: usize) -> bool {
    let [filled, resident, entry] = firsts(t, texture);
    filled.is_some() && filled < resident && resident < entry
}

fn look_again(s: &mut Scene) {
    watch(|w| w.dirty.insert(KEY));
    s.t.sync_dirty();
}

/// The black case: a finer level is mapped while work that samples the texture is in flight. Off, the
/// entry shows the new texture at once, which that work never named. On, it shows the old one until
/// that work is done; work committed meanwhile does not matter, since it has the new one resident.
#[test]
fn work_in_flight_goes_on_with_the_copy_it_named() {
    for on in [false, true] {
        let mut s = scene(on, true);
        let (had, floor) = (s.shown(), s.floor());
        assert_eq!(s.dropped(), floor + 1);
        s.map(finest(&s), s.info.size);
        s.t.sync_dirty();
        if !on {
            assert_ne!(s.shown(), had, "under the work in flight");
            assert_eq!(firsts(&s.t, s.shown())[1], None, "and not resident for it");
            continue;
        }
        assert_eq!((s.shown(), s.dropped(), s.texel(floor + 1)), (had, floor + 1, 0x33));
        assert_eq!(s.t.incoming.swap.held().0, 1);
        // Newer work is committed, the work of that moment still runs.
        for mark in 6..9 {
            s.t.host.backend.work.set(Some((mark, 4)));
            s.t.sync_dirty();
            assert_eq!(s.shown(), had);
        }
        // It is done; the newer work is not.
        s.t.host.backend.work.set(Some((9, 5)));
        s.t.sync_dirty();
        assert_eq!((s.dropped(), s.texel(floor), s.texel(10)), (floor, 0x33, 0x33));
        assert!(in_order(&s.t, s.shown()));
        assert!(!s.t.trimmed.contains(&KEY));
        assert_eq!(s.t.incoming.swap.held(), (0, 0));
        assert_eq!(s.t.budget.live, s.t.textures[&KEY].host_bytes);
        // What its memory held is on the books: it is not read again.
        let step = s.step();
        s.t.sync_textures();
        assert_eq!(s.t.textures[&KEY].uploads, 1);
        assert!(!s.t.host.backend.steps.borrow()[step..].iter().any(|s| matches!(s, Step::Filled(_))));
    }
}

/// Where the backend cannot make a texture resident ahead, the turn comes when no work is running.
#[test]
fn without_a_set_of_its_own_the_turn_comes_when_nothing_runs() {
    let mut s = scene(true, true);
    s.t.host.backend.ahead.set(false);
    let had = s.shown();
    s.map(finest(&s), s.info.size);
    s.t.sync_dirty();
    s.t.host.backend.work.set(Some((9, 8)));
    s.t.sync_dirty();
    assert_eq!(s.shown(), had, "newer work does not have it");
    s.t.host.backend.work.set(Some((9, 9)));
    s.t.sync_dirty();
    assert_eq!(s.dropped(), s.floor());
}

/// The GPU never rests, and the memory is written over and over. The first turn is kept.
#[test]
fn a_turn_comes_however_busy_the_gpu_is() {
    let mut s = scene(true, true);
    let had = s.shown();
    s.map(finest(&s), s.info.size);
    s.t.sync_dirty();
    for mark in 6..8 {
        // Its finest level is mapped anew, and read again, into the texture that waits.
        let from = finest(&s);
        s.memory[from..].fill(mark as u8);
        s.map(from, s.info.size);
        s.t.host.backend.work.set(Some((mark, 4)));
        s.t.sync_dirty();
        assert_eq!((s.shown(), s.t.incoming.swap.held().0), (had, 1));
    }
    s.t.host.backend.work.set(Some((99, 5)));
    s.t.sync_dirty();
    s.t.sync_dirty();
    assert_ne!(s.shown(), had, "the work of the first read is done");
    assert_eq!((s.dropped(), s.texel(s.floor())), (s.floor(), 7), "the last contents");
}

/// No wait lasts longer than the limit, whatever the GPU does. One with a mark has four times as long:
/// it ends by itself, and at three pictures a second only after a second or more.
#[test]
fn the_limit_ends_a_wait() {
    for marked in [false, true] {
        let mut s = scene(true, true);
        s.t.host.backend.ahead.set(marked);
        let later = |s: &mut Scene, seconds| {
            s.t.incoming.swap.waiting.get_mut(&KEY).expect("waits").turn.since -= Duration::from_secs(seconds);
            s.t.sync_dirty();
        };
        let had = s.shown();
        s.map(finest(&s), s.info.size);
        s.t.sync_dirty();
        assert_eq!(s.shown(), had);
        s.t.incoming.swap.limit = Duration::from_secs(10);
        later(&mut s, 11);
        assert_eq!(s.shown() == had, marked);
        if marked {
            later(&mut s, 30);
        }
        assert_eq!((s.dropped(), s.t.incoming.swap.tally.at_limit), (s.floor(), 1));
    }
}

/// The foreign case: the block is given to another texture of the same description while the last one
/// waits for its finer level. No work must see the last one: the levels of the new one that the copy
/// shown has go into it at once, and its finest level comes with the turn.
#[test]
fn another_texture_in_the_same_block_is_shown_at_once() {
    for on in [false, true] {
        let mut s = scene(on, true);
        s.map(finest(&s), s.info.size);
        s.t.sync_dirty();
        let since = s.step();
        s.memory.fill(0x44);
        look_again(&mut s);
        let dropped = s.floor() + usize::from(on);
        assert_eq!((s.dropped(), s.texel(dropped), s.texel(10)), (dropped, 0x44, 0x44), "on: {on}");
        s.t.host.backend.work.set(Some((99, 98)));
        s.t.sync_dirty();
        s.t.sync_dirty();
        assert_eq!((s.dropped(), s.texel(s.floor()), s.texel(10)), (s.floor(), 0x44, 0x44));
        assert_eq!(in_order(&s.t, s.shown()), on, "resident for the work that reads it");
        // Each entry written since shows the texture of 0x44.
        let steps = s.t.host.backend.steps.borrow();
        let texels = s.t.host.backend.texels.borrow();
        for step in &steps[since..] {
            assert!(!matches!(step, Step::Entry(t) if texels[&(*t, 9, 0)][0] != 0x44));
        }
    }
}

/// The title writes a finer level of a texture it goes on using. On the console work in flight does
/// not notice; off, it got another texture. On, the level goes into the one that is shown.
#[test]
fn a_finer_level_is_written_into_the_texture_that_is_shown() {
    for on in [false, true] {
        let mut s = scene(on, false);
        let had = s.shown();
        let from = finest(&s);
        s.memory[from..].fill(0x44);
        look_again(&mut s);
        assert_eq!((s.texel(s.floor()), s.texel(10)), (0x44, 0x33));
        assert_eq!(s.shown() == had, on);
        assert_eq!(s.t.incoming.swap.tally.in_place, u64::from(on));
        assert!(s.t.incoming.wishes.is_empty());
    }
}

/// The table case: a small texture of one level that work reads once. It never waits: the first work
/// after the title wrote it reads the new contents, and so does work in flight, as on the console,
/// where it had named them before the host read them.
#[test]
fn a_small_table_is_new_for_the_next_work() {
    for on in [false, true] {
        let mut s = Tables::new(true);
        s.t.incoming.fill_first = true;
        s.t.incoming.swap.on = on;
        s.t.host.backend.ahead.set(true);
        let key = s.place(0, 0x3000);
        s.submit(&[key]);
        let had = s.shown(0);
        s.t.host.backend.work.set(RUNS);
        s.fill(0x3000, 0x22);
        marks::note(s.address(0x3000), 256);
        s.submit(&[key]);
        assert_eq!((s.texel(0), s.shown(0) == had), (0x22, on));
        assert_eq!(s.texel_of(had), if on { 0x22 } else { 0x11 }, "for work in flight");
        assert_eq!(s.t.incoming.swap.held(), (0, 0));
    }
}

/// A table seen through a view the title just wrote is resident for the submission that reads it.
#[test]
fn a_new_texture_is_resident_for_its_first_work() {
    for on in [false, true] {
        let mut s = Tables::new(true);
        s.t.incoming.swap.on = on;
        s.t.host.backend.ahead.set(true);
        s.t.host.backend.work.set(RUNS);
        let key = s.place(0, 0x3000);
        s.submit(&[key]);
        let [filled, resident, _] = firsts(&s.t, s.shown(0));
        assert_eq!((filled.is_some(), resident.is_some()), (true, on));
    }
}

/// A shrink called off, a release and a write by the GPU end a wait, and a shrunk one that is shown
/// is made whole again.
#[test]
fn a_wait_ends_with_the_copy_it_is_for() {
    let mut s = scene(true, false);
    let first = s.shown();
    assert!(s.t.shrink(KEY) > 0);
    s.t.sync_dirty();
    assert!(s.t.waits_small(KEY) && !s.t.may_wish(KEY));
    let frees = s.t.incoming.swap.frees();
    assert!(frees > 0 && s.t.budget_counted() == s.t.budget.live - frees, "the budget has it already");
    // Smaller still, and then named before that was read.
    assert!(s.t.shrink_deep(KEY) > 0);
    s.t.restore_shrunk(KEY);
    s.t.sync_dirty();
    assert_eq!((s.t.incoming.swap.frees(), s.dropped()), (0, s.floor()));
    assert_eq!((s.shown(), s.t.incoming.swap.held(), s.t.shrunk.len()), (first, (0, 0), 0), "called off");

    assert!(s.t.shrink(KEY) > 0);
    s.t.sync_dirty();
    s.t.textures.get_mut(&KEY).unwrap().gpu_written = true;
    s.t.host.backend.work.set(None);
    s.t.sync_dirty();
    assert_eq!((s.shown(), s.t.incoming.swap.held(), s.t.shrunk.len()), (first, (0, 0), 0), "the GPU's from now on");
    s.t.textures.get_mut(&KEY).unwrap().gpu_written = false;

    s.t.host.backend.work.set(RUNS);
    assert!(s.t.shrink(KEY) > 0);
    s.t.sync_dirty();
    s.t.host.backend.work.set(None);
    s.t.sync_dirty();
    assert_eq!((s.dropped(), s.texel(2)), (2, 0x33));
    s.t.host.backend.work.set(RUNS);
    s.t.restore_shrunk(KEY);
    s.t.sync_dirty();
    assert_eq!(s.dropped(), 2);
    s.t.texture_released(KEY);
    assert_eq!(s.t.incoming.swap.held(), (0, 0));
}

/// Textures of nine levels, one after the other in title memory, each shown by an entry.
struct Many {
    t: Title<Recording>,
    heap: Rc<NativeHeap<Recording>>,
    keys: Vec<usize>,
    _memory: Vec<u8>,
    _records: Vec<[u32; 8]>,
    _retained: Box<dyn std::any::Any>,
}

impl Many {
    fn new(count: usize, on: bool) -> Self {
        let _retained = Box::new(retained::force(false));
        let layout = Layout::new(&Desc {
            dimension: Dimension::Tex2d,
            width: 512,
            height: 512,
            depth: 1,
            mips: 10,
            element_bytes: 16,
            block: 4,
            samples: 1,
            swizzle: Swizzle::SW_4KB_S,
        })
        .unwrap();
        let size = layout.size as usize;
        let memory = vec![0x11u8; count * size];
        let pool = PoolInfo { id: 1, base: memory.as_ptr() as usize, len: memory.len(), memory_entry: None };
        let pools = Arc::new(PoolTable::default());
        pools.pool_created(&pool);
        pools.mapped(pool.base, pool.len, &pool, 0);
        let mut t = Title::new(Recording::default(), pools);
        t.marks = marks::Marks::new(true);
        t.incoming.fill_first = true;
        t.incoming.swap.on = on;
        t.host.backend.keep_steps.set(true);
        t.host.backend.ahead.set(true);
        let records = vec![[0u32; 8]; count];
        let heap = t.host.heap(HeapKind::Resource, records.as_ptr() as u64, count).unwrap();
        let keys: Vec<usize> = (0..count).map(|i| 0x61000 + i * 0x100).collect();
        for (i, &key) in keys.iter().enumerate() {
            let info = TextureInfo {
                dimension: Dimension::Tex2d,
                format: 98,
                width: 512,
                height: 512,
                depth_or_layers: 1,
                flags: 0,
                size,
                layout: layout.clone(),
                memory: memory[i * size..].as_ptr(),
            };
            t.texture_created(key, info);
            assert!(t.realize(key));
            let record = records[i].as_ptr() as u64;
            crate::descriptor::create_srv(std::ptr::null_mut(), key as _, std::ptr::null(), record);
            assert!(t.host.mirror(record).unwrap());
        }
        t.sync_dirty();
        t.host.backend.work.set(RUNS);
        Self { t, heap, keys, _memory: memory, _records: records, _retained }
    }

    fn shown(&self, entry: usize) -> usize {
        self.heap.heap.borrow()[&entry].0
    }
}

impl Drop for Many {
    fn drop(&mut self) {
        for &key in &self.keys {
            self.t.host.release_resource(key);
            self.t.texture_released(key);
            crate::descriptor::forget(key);
        }
    }
}

/// Twelve textures are made whole again under work in flight: no more than the bound is held twice,
/// the others are not read until there is room, and all get their turn.
#[test]
fn what_is_held_twice_is_bounded() {
    let mut s = Many::new(12, true);
    s.t.host.backend.work.set(None);
    let keys = s.keys.clone();
    let whole = s.t.textures[&keys[0]].host_bytes;
    for &key in &keys {
        assert!(s.t.shrink(key) > 0);
    }
    s.t.sync_dirty();
    s.t.incoming.swap.most = 3 * whole + whole / 2;
    s.t.host.backend.work.set(RUNS);
    let small: Vec<usize> = (0..12).map(|i| s.shown(i)).collect();
    for &key in &keys {
        s.t.restore_shrunk(key);
    }
    let mut done = Vec::new();
    for round in 0..8u64 {
        s.t.host.backend.work.set(Some((5 + round, 4 + round)));
        s.t.sync_dirty();
        let (textures, bytes) = s.t.incoming.swap.held();
        assert!(textures <= 3 && bytes <= s.t.incoming.swap.most, "round {round}: {textures}, {bytes}");
        done.push((0..12).filter(|&i| s.shown(i) != small[i]).count());
    }
    assert_eq!(done, [0, 3, 6, 9, 12, 12, 12, 12]);
    let tally = s.t.incoming.swap.tally;
    assert_eq!((tally.waited, tally.at_limit), (12, 0));
    assert!((0..12).all(|i| in_order(&s.t, s.shown(i))));
    assert!(s.t.shrunk.is_empty() && s.t.incoming.wishes.is_empty());
}

/// Without the switch all of them were shown at once, none of them resident.
#[test]
fn off_nothing_waits() {
    let mut s = Many::new(2, false);
    let key = s.keys[0];
    let had = s.shown(0);
    assert!(s.t.shrink(key) > 0);
    s.t.sync_dirty();
    assert_ne!(s.shown(0), had);
    assert!(!s.t.host.backend.steps.borrow().iter().any(|s| matches!(s, Step::Resident(_))));
    assert_eq!((s.t.incoming.swap.held(), s.t.incoming.swap.tally), ((0, 0), Tally::default()));
}

/// A covered copy is made small out of itself: entries show the small one when its turn has come.
#[test]
fn a_copy_cut_out_of_itself_waits_too() {
    let mut s = Many::new(1, true);
    let (key, had) = (s.keys[0], s.shown(0));
    s.t.sync_dirty();
    let since = s.t.host.backend.steps.borrow().len();
    assert!(s.t.cut_from_copy(key, 4));
    assert_eq!((s.shown(0), s.t.textures[&key].dropped), (had, 0));
    // The backend is asked at the next sync; the work before that is what it waits for.
    s.t.host.backend.work.set(Some((7, 5)));
    s.t.sync_dirty();
    assert_eq!(s.shown(0), had);
    s.t.host.backend.work.set(Some((9, 7)));
    s.t.sync_dirty();
    let t = &s.t.textures[&key];
    assert_eq!((t.dropped, t.uploads, t.filled.held), (4, 1, usize::MAX));
    assert!(s.shown(0) != had && in_order(&s.t, s.shown(0)) && s.t.shrunk.contains(&key));
    assert!(!s.t.host.backend.steps.borrow()[since..].contains(&Step::Entry(had)));
}

/// An entry of a covered copy is emptied once the work committed before that was wanted is done.
#[test]
fn an_entry_is_emptied_after_the_work_that_may_read_it() {
    for on in [false, true] {
        let mut f = CoveredCopies::new();
        f.title.kept = kept::Kept::new(0);
        f.title.incoming.swap.on = on;
        let old = f.place(0, 64);
        let heap = f.show(old);
        f.title.sync_dirty();
        f.title.host.backend.work.set(RUNS);
        f.place(0x800, 16);
        f.title.sync_dirty();
        assert_eq!(heap.shows_texture(old), on, "under work in flight");
        if on {
            f.title.host.backend.work.set(Some((9, 4)));
            f.title.sync_dirty();
            assert!(heap.shows_texture(old));
            f.title.host.backend.work.set(Some((9, 5)));
            f.title.sync_dirty();
            assert!(!heap.shows_texture(old) && f.title.host.is_covered(old));
            assert!(f.title.incoming.swap.clears.is_empty());
        }
    }
}

/// The budget shrank a texture, and the submission being made names it. Its work has it whole, as
/// without the switch, since nothing in flight read the small copy; that counts as a wait when work in
/// flight named it, when a submission read it lately, or when it was asked for by an earlier one.
#[test]
fn a_shrunk_texture_is_whole_for_the_work_that_names_it() {
    for (case, whole) in [("off", true), ("unread", true), ("named", false), ("read", false), ("earlier", false), ("names unknown", false)] {
        let mut s = Many::new(1, case != "off");
        s.t.host.backend.work.set(None);
        let key = s.keys[0];
        assert!(s.t.shrink(key) > 0);
        s.t.sync_dirty();
        let small = s.shown(0);
        (s.t.gpu_epoch, s.t.retired_epoch) = (if case == "names unknown" { 0 } else { 8 }, 6);
        s.t.textures.get_mut(&key).unwrap().last_named_epoch = if case == "named" { 7 } else { 6 };
        s.t.host.backend.work.set(RUNS);
        let last = (case == "read").then(|| s.t.sync_serial - 1);
        s.t.restore_for_work(key, last);
        if case == "earlier" {
            // Its memory could not be read for the submission that asked.
            s.t.sync_serial += 1;
        }
        s.t.sync_dirty();
        assert_eq!((s.t.textures[&key].dropped == 0, s.shown(0) != small), (whole, whole), "{case}");
        let tally = s.t.incoming.swap.tally;
        assert_eq!((tally.unread, tally.other), (u64::from(case == "unread"), 0), "{case}");
        assert!(!whole || case == "off" || in_order(&s.t, s.shown(0)));
        s.t.host.backend.work.set(Some((9, 5)));
        s.t.sync_dirty();
        assert_eq!(s.t.textures[&key].dropped, 0, "{case}");
    }
}

/// As many finer textures at once as the phone counted in ten seconds, with the GPU a picture of 18
/// submissions behind and room for 45 of them at a time.
#[test]
fn many_finer_levels_come_as_fast_as_the_room_allows() {
    let mut s = Many::new(190, true);
    s.t.host.backend.work.set(None);
    let keys = s.keys.clone();
    for &key in &keys {
        assert!(s.t.shrink(key) > 0);
    }
    s.t.sync_dirty();
    s.t.incoming.swap.most = 45 * s.t.textures[&keys[0]].info.size as u64;
    for &key in &keys {
        s.t.restore_shrunk(key);
    }
    let whole = |s: &Many| keys.iter().filter(|k| s.t.textures[k].dropped == 0).count();
    let mut after = 0;
    while whole(&s) < 190 {
        s.t.host.backend.work.set(Some((1000 + after, 982 + after)));
        s.t.sync_dirty();
        after += 1;
        assert!(after <= 5 * 20, "{} after {after}", whole(&s));
    }
    assert_eq!(s.t.incoming.swap.tally.at_limit, 0);
}

/// The copy that is shown is written while a finer one waits, so that one is behind it. It keeps its
/// turn, is filled again when that comes, and is not shown before. Each write threw it away with its
/// time: a texture written at every third submission never became whole.
#[test]
fn a_texture_written_in_place_gets_its_finer_level_in_time() {
    for (behind, every) in [(1u64, 1u64), (3, 1), (3, 2), (3, 3), (6, 3)] {
        let mut s = scene(true, true);
        s.t.incoming.swap.limit = Duration::from_secs(3600);
        let end = finest(&s);
        // Read into the copy it has whenever it is written (`marks.rs`).
        s.t.textures.get_mut(&KEY).unwrap().hot_until = u64::MAX;
        s.map(end, s.info.size);
        let (mut n, mut last) = (0u64, 0x33);
        while s.dropped() != s.floor() {
            assert!(n <= behind + every, "GPU {behind} behind, written at each {every}: not whole after {n} submissions");
            s.t.host.backend.work.set(Some((100 + n, 100 + n - behind)));
            if n % every == every - 1 {
                last = 0x40 + n as u8;
                s.memory.fill(last);
                watch(|w| w.dirty.insert(KEY));
            }
            s.t.sync_dirty();
            assert_eq!(s.texel(10), last, "nothing older than what was shown");
            n += 1;
        }
        assert_eq!(s.texel(s.floor()), last);
    }
}
