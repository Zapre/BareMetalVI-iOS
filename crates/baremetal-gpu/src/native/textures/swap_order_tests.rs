//! Order and lifetime in `swap.rs`. The GPU of these tests reads every heap entry at any moment while
//! work runs, through indices the host does not see. A texture is there for a piece of work when it
//! was in the set of the queues, or in the heap's own set, when the work was committed. The queues' set
//! is the real one's bookkeeping (`baremetal-metal`'s `ahead/members.rs`), with its bounds and times.

use super::super::tests::{KEY, Scene};
use super::*;
use crate::native::host::mirror_tests::{Recording, Step};
use crate::native::list::NativeHeap;
use crate::native::memory::{PoolInfo, PoolObserver};
use crate::native::textures::marks::tests::{Tables, submit};
use baremetal_backend::resources::HeapKind;
use baremetal_formats::texture::{Desc, Swizzle};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Weak;

#[path = "../../../../baremetal-metal/src/ahead/members.rs"]
mod members;

const RUNS: Option<(u64, u64)> = Some((5, 4));

/// The set of the queues, at a time of the test's own.
#[derive(Clone)]
struct Set {
    members: Rc<RefCell<members::Members<(usize, Weak<usize>)>>>,
    inside: Rc<RefCell<HashSet<usize>>>,
    start: Instant,
    ms: Rc<Cell<u64>>,
    /// Textures that wait it had no room for, and those shown already.
    refused: Rc<Cell<u64>>,
    refused_shown: Rc<Cell<u64>>,
    commits: Rc<Cell<u64>>,
    looked: Rc<Cell<u64>>,
}

impl Set {
    fn of(t: &Title<Recording>) -> Self {
        let set = Self {
            members: Rc::default(),
            inside: Rc::default(),
            start: Instant::now(),
            ms: Rc::default(),
            refused: Rc::default(),
            refused_shown: Rc::default(),
            commits: Rc::default(),
            looked: Rc::default(),
        };
        let s = set.clone();
        *t.host.backend.set.borrow_mut() = Some(Box::new(move |asked, waits| {
            let what = members::For { waits, tight: false };
            let one = |(texture, bytes): &(Rc<usize>, u64)| {
                let has = s.members.borrow_mut().want(**texture, *bytes, what, s.now(), gone, || (**texture, Rc::downgrade(texture))).is_some();
                let refused = if waits { &s.refused } else { &s.refused_shown };
                refused.set(refused.get() + u64::from(!has));
                has
            };
            asked.iter().map(one).collect()
        }));
        set
    }
    fn now(&self) -> Instant {
        self.start + Duration::from_millis(self.ms.get())
    }
    /// Before a submission's command buffer is made (`Metal::ahead_round`). Work committed before keeps
    /// what it has. No allocation is both removed and added before one commit.
    fn commit(&self) {
        if !self.members.borrow().has_new() && self.ms.get() < self.looked.get() + 250 {
            return;
        }
        self.looked.set(self.ms.get());
        let (mut inside, mut added) = (self.inside.borrow_mut(), HashSet::new());
        let left = self.members.borrow_mut().settle(self.now(), gone, |&(texture, _)| assert!(added.insert(texture)));
        for (texture, _) in &left {
            assert!(inside.remove(texture) && !added.contains(texture), "removed and added before one commit");
        }
        self.commits.set(self.commits.get() + u64::from(!left.is_empty() || !added.is_empty()));
        for texture in added {
            assert!(inside.insert(texture), "added twice");
        }
    }
    fn has(&self, texture: usize) -> bool {
        self.inside.borrow().contains(&texture)
    }
}

fn gone((_, texture): &(usize, Weak<usize>)) -> bool {
    texture.strong_count() == 0
}

/// `count` textures of `side` texels and `mips` levels one after the other in title memory, each
/// shown by entry `i` of heap 0 and, under a second name for the same memory, of heap 1.
struct World {
    t: Title<Recording>,
    heaps: Vec<Rc<NativeHeap<Recording>>>,
    keys: Vec<usize>,
    twins: Vec<usize>,
    memory: Vec<u8>,
    size: usize,
    layout: Layout,
    pools: Arc<PoolTable>,
    pool: PoolInfo,
    side: u32,
    _records: Vec<Vec<[u32; 8]>>,
    _retained: Box<dyn std::any::Any>,
}

fn layout_of(side: u32, mips: u32) -> Layout {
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
    fn new(count: usize, side: u32, mips: u32, on: bool, model: bool) -> (Self, Option<Set>) {
        let _retained = Box::new(retained::force(false));
        take_all_notes();
        let layout = layout_of(side, mips);
        let size = layout.size as usize;
        let memory = vec![0x11u8; count * size];
        let pool = PoolInfo { id: 1, base: memory.as_ptr() as usize, len: memory.len(), memory_entry: None };
        let pools = Arc::new(PoolTable::default());
        pools.pool_created(&pool);
        pools.mapped(pool.base, pool.len, &pool, 0);
        let mut t = Title::new(Recording::default(), pools.clone());
        t.marks = marks::Marks::new(true);
        // One written all the time is read less often than work names it, whatever shows it then.
        t.marks.large_every = 1;
        t.incoming.fill_first = true;
        t.incoming.swap.on = on;
        t.incoming.swap.limit = Duration::from_secs(3600);
        t.host.backend.keep_steps.set(true);
        t.host.backend.ahead.set(true);
        let set = model.then(|| Set::of(&t));
        let records = vec![vec![[0u32; 8]; 2 * count]; 2];
        let heaps: Vec<_> = records.iter().map(|r| t.host.heap(HeapKind::Resource, r.as_ptr() as u64, 2 * count).unwrap()).collect();
        let mut w = Self {
            t,
            heaps,
            keys: (0..count).map(|i| 0x71000 + i * 0x100).collect(),
            twins: (0..count).map(|i| 0x91000 + i * 0x100).collect(),
            memory,
            size,
            layout,
            pools,
            pool,
            side,
            _records: records,
            _retained,
        };
        for i in 0..count {
            w.make(i, 0);
        }
        for i in 0..count {
            w.make(i, 1);
        }
        w.t.sync_dirty();
        w.t.host.backend.work.set(RUNS);
        (w, set)
    }

    fn info(&self, i: usize) -> TextureInfo {
        TextureInfo {
            dimension: Dimension::Tex2d,
            format: 99,
            width: self.side,
            height: self.side,
            depth_or_layers: 1,
            flags: 0,
            size: self.size,
            layout: self.layout.clone(),
            memory: self.memory[i * self.size..].as_ptr(),
        }
    }

    fn make(&mut self, i: usize, heap: usize) {
        let key = [&self.keys, &self.twins][heap][i];
        self.t.texture_created(key, self.info(i));
        assert!(self.t.realize(key));
        // Entry `i` of its own heap, and one of the other.
        for (h, at) in [(heap, i), (1 - heap, self.keys.len() + i)] {
            let record = self._records[h][at].as_ptr() as u64;
            crate::descriptor::create_srv(std::ptr::null_mut(), key as _, std::ptr::null(), record);
            assert!(self.t.host.mirror(record).unwrap());
        }
    }

    fn shown(&self, heap: usize, i: usize) -> usize {
        self.heaps[heap].heap.borrow()[&i].0
    }

    /// The first byte of a host texture's coarsest level: which texture it shows.
    fn picture(&self, texture: usize) -> u8 {
        let texels = self.t.host.backend.texels.borrow();
        (0..16).rev().find_map(|m| texels.get(&(texture, m, 0))).map_or(0, |t| t[0])
    }

    /// Writes `value` over the bytes from `from` of block `i`, and the host hears of it.
    fn write(&mut self, i: usize, from: usize, value: u8) {
        let at = i * self.size;
        self.memory[at + from..at + self.size].fill(value);
        marks::note(self.memory.as_ptr() as usize + at + from, self.size - from);
    }

    fn finest(&self) -> usize {
        kept_end(&self.layout, 1)
    }

    fn map(&self, i: usize, from: usize) {
        let at = i * self.size + from;
        self.pools.mapped(self.pool.base + at, self.size - from, &self.pool, at);
    }

    fn unmap(&mut self, i: usize, from: usize) {
        let at = i * self.size + from;
        self.pools.unmapped(self.pool.base + at, self.size - from);
    }
}

impl Drop for World {
    fn drop(&mut self) {
        for &key in self.twins.iter().chain(&self.keys) {
            self.t.host.release_resource(key);
            self.t.texture_released(key);
            crate::descriptor::forget(key);
        }
    }
}

fn take_all_notes() {
    // It takes what other tests noted.
    drop(Tables::new(true));
}

fn finest_of(s: &Scene) -> usize {
    kept_end(&s.info.layout, s.floor() + 1)
}

fn scene(on: bool, coarse: bool) -> Scene {
    let whole = |t: &mut Title<Recording>| {
        t.incoming.fill_first = true;
        t.incoming.swap.on = on;
        t.marks = marks::Marks::new(true);
        t.host.backend.ahead.set(true);
    };
    let mapped = coarse.then(|| finest_of(&Scene::with(None, whole)));
    let s = Scene::with(mapped, whole);
    s.t.host.backend.work.set(RUNS);
    s
}

fn resident(t: &Title<Recording>, texture: usize) -> bool {
    t.host.backend.steps.borrow().contains(&Step::Resident(texture))
}

/// Textures wait to be read for want of room (`MOST`). The block of one of them gets another
/// texture. New work must see that one, as it does without the switch.
#[test]
fn a_wish_without_room_does_not_hide_the_next_texture() {
    let mut seen = Vec::new();
    for on in [false, true] {
        let (mut w, _) = World::new(12, 512, 10, on, false);
        w.t.host.backend.work.set(None);
        let keys = w.keys.clone();
        let whole = w.t.textures[&keys[0]].host_bytes;
        for &key in &keys {
            assert!(w.t.shrink(key) > 0);
        }
        w.t.sync_dirty();
        w.t.incoming.swap.most = 3 * whole + whole / 2;
        w.t.host.backend.work.set(RUNS);
        for &key in &keys {
            w.t.restore_shrunk(key);
        }
        w.t.sync_dirty();
        // Whichever has not been read.
        let left = (0..12).rev().find(|&i| w.t.incoming.is_wished(keys[i])).unwrap_or(11);
        w.write(left, 0, 0x44);
        let mut late = 0;
        for _ in 0..20 {
            submit(&mut w.t, &[keys[left]]);
            if w.picture(w.shown(0, left)) == 0x44 {
                break;
            }
            late += 1;
        }
        seen.push(late);
    }
    assert_eq!(seen, [0, 0], "submissions that were shown the last texture: off, on");
}

/// The world brings many new textures within two seconds, as when walking: they take the
/// whole room of the set. The textures that wait then have no mark.
#[test]
fn new_textures_do_not_take_the_room_of_those_that_wait() {
    let (mut w, set) = World::new(4, 512, 10, true, true);
    let set = set.unwrap();
    let keys = w.keys.clone();
    // Newly made textures of 5.3 MiB, four a submission, as `realize` hands them over.
    let mut fresh = Vec::new();
    for n in 0..7 {
        set.ms.set(set.ms.get() + 100);
        for _ in 0..4 {
            let tex = Rc::new(1_000_000 + fresh.len());
            w.t.host.backend.sizes.borrow_mut().insert(*tex, 5592 << 10);
            w.t.incoming.swap.shown_now(&tex);
            fresh.push(tex);
        }
        w.t.host.backend.work.set(Some((6 + n, 5 + n)));
        w.t.sync_dirty();
    }
    // Now a finer level comes for one that is shown.
    w.t.host.backend.work.set(None);
    assert!(w.t.shrink(keys[0]) > 0);
    w.t.sync_dirty();
    w.t.host.backend.work.set(Some((30, 29)));
    let had = w.shown(0, 0);
    w.t.restore_shrunk(keys[0]);
    set.ms.set(set.ms.get() + 100);
    w.t.sync_dirty();
    assert_eq!(w.shown(0, 0), had);
    assert_eq!(set.refused.get(), 0, "textures the set had no room for");
    // The work of that moment is done, newer work runs.
    w.t.host.backend.work.set(Some((40, 31)));
    w.t.sync_dirty();
    assert_ne!(w.shown(0, 0), had, "its turn came");
}

/// Others that wait have taken the whole room of the set. Those there was none for are asked for
/// again until there is: without a mark the limit ended their wait, under work that never had them.
#[test]
fn a_texture_the_set_had_no_room_for_is_not_shown_to_running_work() {
    let (mut w, set) = World::new(4, 512, 10, true, true);
    let set = set.unwrap();
    let keys = w.keys.clone();
    w.t.host.backend.work.set(None);
    for &key in &keys {
        assert!(w.t.shrink(key) > 0);
    }
    w.t.sync_dirty();
    // Everything of before has left.
    set.commit();
    set.ms.set(10_000);
    set.commit();
    let others: Vec<_> = (0..32).map(|n| Rc::new(1_000_000 + n)).collect();
    w.t.host.backend.sizes.borrow_mut().extend(others.iter().map(|t| (**t, 4 << 20)));
    assert!(w.t.host.backend.reside_ahead(&others, true).iter().all(|&has| has));
    set.commit();
    w.t.host.backend.work.set(Some((30, 29)));
    for &key in &keys {
        w.t.restore_shrunk(key);
    }
    w.t.sync_dirty();
    let had: Vec<_> = (0..4).map(|i| w.shown(0, i)).collect();
    assert_eq!((w.t.incoming.swap.held().0, set.refused.get()), (4, 4));
    let (mut whole_after, mut was) = (0, had.clone());
    for n in 0..100 {
        set.ms.set(set.ms.get() + 60);
        w.t.host.backend.work.set(Some((31 + n, 30 + n)));
        w.t.sync_dirty();
        let shown: Vec<_> = (0..4).map(|i| w.shown(0, i)).collect();
        let black = shown.iter().zip(&was).filter(|&(t, was)| t != was && !set.has(*t)).count();
        let tally = w.t.incoming.swap.tally;
        assert_eq!((black, tally.at_limit), (0, 0), "after {n} submissions, shown under running work without being resident: {tally:?}");
        set.commit();
        whole_after += usize::from(shown == had);
        was = shown;
    }
    assert_eq!(whole_after, 34, "one submission after the two seconds of the others");
}

/// A submission brings a texture that waits, other contents, and a texture made a moment ago. The set is
/// committed once for all of it: each commit costs the kernel milliseconds under the title's lock.
#[test]
fn a_submission_commits_the_set_once() {
    let (mut w, set) = World::new(6, 512, 10, true, true);
    let set = set.unwrap();
    let keys = w.keys.clone();
    w.t.host.backend.work.set(None);
    assert!(w.t.shrink(keys[0]) > 0);
    w.t.sync_dirty();
    set.ms.set(10_000);
    set.commit();
    set.commits.set(0);
    let mut commits = Vec::new();
    for n in 0..18u64 {
        w.t.host.backend.work.set(Some((30 + n, 29 + n)));
        if n == 4 {
            w.t.restore_shrunk(keys[0]);
            w.make_anew(5, &[0, 1]);
        }
        w.write(1 + (n as usize) % 4, 0, 0x40 + n as u8);
        submit(&mut w.t, &keys);
        set.commit();
        commits.push(set.commits.replace(0));
        set.ms.set(set.ms.get() + 16);
    }
    // Contents that change go into the copies there are: nothing new for the set.
    assert_eq!(commits.iter().enumerate().filter(|c| *c.1 > 0).collect::<Vec<_>>(), [(4, &1)], "(submission, commits)");
}

/// A random life with pauses, as for a pipeline to be made or in the background, after which everything's
/// time in the set is over ([`Set::commit`] looks at what each commit removes and adds).
#[test]
fn no_commit_both_removes_and_adds_a_texture() {
    let mut commits = 0;
    for seed in 1..=40u64 {
        const COUNT: usize = 8;
        let (mut w, set) = World::new(COUNT, 512, 10, true, true);
        let set = set.unwrap();
        let mut dice = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let mut mapped = [true; COUNT];
        for n in 0..200u64 {
            for _ in 0..dice.roll(3) {
                let i = dice.roll(COUNT);
                let from = w.finest();
                match dice.roll(6) {
                    0 => w.write(i, if mapped[i] { 0 } else { from }, n as u8 | 1),
                    1 | 2 => {
                        // One of the levels in between.
                        let m = 1 + dice.roll(3);
                        let level = i * w.size + kept_end(&w.layout, m + 1)..i * w.size + kept_end(&w.layout, m);
                        w.memory[level.clone()].fill(n as u8 | 1);
                        marks::note(w.memory.as_ptr() as usize + level.start, level.len());
                    }
                    3 => {
                        if mapped[i] { w.unmap(i, from) } else { w.map(i, from) }
                        mapped[i] = !mapped[i];
                    }
                    4 => _ = w.t.shrink(w.keys[i]),
                    _ => w.t.restore_shrunk(w.keys[i]),
                }
            }
            let pause = dice.roll(20) == 0;
            set.ms.set(set.ms.get() + if pause { 2500 } else { 50 });
            w.t.incoming.swap.limit = if pause { Duration::ZERO } else { Duration::from_secs(3600) };
            w.t.host.backend.work.set(Some((10 + n, if pause { 10 + n } else { 6 + n })));
            let named: Vec<usize> = (0..COUNT).filter(|_| dice.roll(3) == 0).map(|i| w.keys[i]).collect();
            submit(&mut w.t, &named);
            set.commit();
        }
        commits += set.commits.get();
    }
    assert!(commits > 1000, "only {commits} commits");
}

/// The GPU takes longer over the work of before than a member stays in the set: the texture that waits is
/// asked for again, so that it is there for all work since its mark.
#[test]
fn a_texture_that_waits_long_stays_resident() {
    let (mut w, set) = World::new(1, 512, 10, true, true);
    let set = set.unwrap();
    let key = w.keys[0];
    w.t.host.backend.work.set(None);
    assert!(w.t.shrink(key) > 0);
    w.t.sync_dirty();
    set.ms.set(10_000);
    set.commit();
    let had = w.shown(0, 0);
    w.t.restore_shrunk(key);
    for n in 0..12 {
        w.t.host.backend.work.set(Some((30 + n, 29)));
        w.t.sync_dirty();
        set.commit();
        assert_eq!(w.shown(0, 0), had);
        let x = w.t.incoming.swap.waiting.get_mut(&key).expect("waits");
        assert!(set.has(*x.tex), "after {} ms", 300 * n);
        // As long ago as the set's time says.
        x.turn.asked -= Duration::from_millis(300);
        set.ms.set(set.ms.get() + 300);
    }
    w.t.host.backend.work.set(Some((50, 30)));
    w.t.sync_dirty();
    assert_ne!(w.shown(0, 0), had);
}

/// The limit comes before there is room: the backend is asked once more before the texture is shown.
#[test]
fn the_limit_asks_for_a_texture_that_is_not_resident() {
    for full in [false, true] {
        let mut s = scene(true, true);
        s.t.host.backend.ahead.set(false);
        let had = s.shown();
        s.map(finest_of(&s), s.info.size);
        s.t.sync_dirty();
        assert_eq!(s.shown(), had);
        s.t.incoming.swap.limit = Duration::ZERO;
        s.t.host.backend.ahead.set(!full);
        s.t.sync_dirty();
        assert_eq!((s.dropped(), resident(&s.t, s.shown())), (s.floor(), !full));
        let tally = s.t.incoming.swap.tally;
        assert_eq!((tally.at_limit, tally.not_resident), (1, u64::from(full)));
    }
}

/// A texture is made with the levels mapped then; before its first submission more are
/// mapped, so it is made again. Its first work must have it resident.
#[test]
fn a_texture_made_again_before_its_first_fill_is_resident_for_its_first_work() {
    let mut got = Vec::new();
    for again in [false, true] {
        let (mut w, _) = World::new(2, 512, 10, true, false);
        let (key, twin) = (w.keys[1], w.twins[1]);
        for k in [twin, key] {
            w.t.host.release_resource(k);
            w.t.texture_released(k);
            crate::descriptor::forget(k);
        }
        let from = w.finest();
        if again {
            w.unmap(1, from);
        }
        w.make(1, 0);
        if again {
            assert_eq!(w.t.textures[&key].dropped, 1);
            w.map(1, from);
        }
        submit(&mut w.t, &[key]);
        submit(&mut w.t, &[key]);
        let shown = w.shown(0, 1);
        assert_eq!(w.t.textures[&key].dropped, 0);
        got.push(resident(&w.t, shown));
    }
    assert_eq!(got, [true, true], "made once, made again");
}

/// A GPU copy names a level a texture was made without: a new texture takes its place, which that
/// copy is to write. Work in flight samples the old one, and nothing can wait; the new one is filled,
/// resident for all work from then on, and counted.
#[test]
fn a_texture_made_whole_for_a_copy_is_resident_first_and_counted() {
    for (on, runs) in [(false, true), (true, true), (true, false)] {
        let mut s = scene(on, true);
        assert!(s.dropped() > 0);
        s.map(0, s.info.size);
        s.t.incoming.fill_copied = true;
        s.t.host.backend.work.set(RUNS.filter(|_| runs));
        let had = s.shown();
        assert!(s.t.full_levels(KEY));
        assert!(s.shown() != had && s.dropped() == 0 && s.texel(0) == 0x33);
        let steps = s.t.host.backend.steps.borrow();
        let at = |step| steps.iter().position(|&x| x == step);
        let (resident, entry) = (at(Step::Resident(s.shown())), at(Step::Entry(s.shown())));
        assert_eq!(resident.is_some_and(|r| Some(r) < entry), on);
        assert_eq!(s.t.incoming.swap.tally.for_copy, u64::from(on && runs));
    }
}

/// The title writes a finer level and takes it back before the turn of the first came.
#[test]
fn a_level_written_and_taken_back_does_not_come_later() {
    let mut all = Vec::new();
    for on in [false, true] {
        let mut s = scene(on, false);
        let (floor, layout) = (s.floor(), s.info.layout.clone());
        // One level in between holds zeros, so the finer level is not written in place.
        let hole = kept_end(&layout, floor + 2)..kept_end(&layout, floor + 1);
        s.memory[hole.clone()].fill(0);
        marks::note(s.memory.as_ptr() as usize + hole.start, hole.len());
        s.t.host.backend.work.set(None);
        submit(&mut s.t, &[KEY]);
        submit(&mut s.t, &[KEY]);
        s.t.host.backend.work.set(RUNS);
        let from = finest_of(&s);
        let len = s.info.size - from;
        assert_eq!(s.texel(floor), 0x33);
        s.memory[from..].fill(0x44);
        marks::note(s.memory.as_ptr() as usize + from, len);
        submit(&mut s.t, &[KEY]);
        s.memory[from..].fill(0x33);
        marks::note(s.memory.as_ptr() as usize + from, len);
        submit(&mut s.t, &[KEY]);
        let wrong = (0..200u64)
            .filter(|n| {
                s.t.host.backend.work.set(Some((20 + n, 19 + n)));
                submit(&mut s.t, &[KEY]);
                s.texel(floor) != 0x33
            })
            .count();
        all.push(wrong);
    }
    assert_eq!(all, [0, 0], "of 200 submissions after memory holds 0x33 again, those that see 0x44: off, on");
}

/// A shrunk texture is made whole while the title writes one of its levels again and again.
#[test]
fn a_texture_written_all_the_time_becomes_whole_too() {
    let mut whole = Vec::new();
    for on in [false, true] {
        let mut s = scene(on, false);
        s.t.host.backend.work.set(None);
        assert!(s.t.shrink(KEY) > 0);
        s.t.sync_dirty();
        let small = s.dropped();
        s.t.host.backend.work.set(RUNS);
        let layout = s.info.layout.clone();
        // The finest level the small copy has.
        let level = kept_end(&layout, small + 1)..kept_end(&layout, small);
        let mut after = None;
        for n in 0..60u64 {
            // Every fifth submission, so it does not count as written all the time.
            if n % 5 == 0 {
                s.memory[level.clone()].fill(0x40 + n as u8);
                marks::note(s.memory.as_ptr() as usize + level.start, level.len());
            }
            s.t.restore_shrunk(KEY);
            // Six submissions a picture, and the GPU is a picture behind.
            s.t.host.backend.work.set(Some((10 + n, 10 + n - 6)));
            submit(&mut s.t, &[KEY]);
            if s.dropped() == s.floor() && after.is_none() {
                after = Some(n);
            }
        }
        whole.push(after);
    }
    assert!(whole[1].is_some_and(|n| n < 20), "submissions until whole: off {:?}, on {:?}", whole[0], whole[1]);
}

/// Finer levels come one after the other, each a new texture with a mark of its own; the
/// time of the first counts for all.
#[test]
fn levels_that_come_one_by_one_are_not_shown_under_running_work() {
    let (mut w, _) = World::new(1, 512, 10, true, false);
    let key = w.keys[0];
    w.t.host.backend.work.set(None);
    let ends: Vec<usize> = (0..5).map(|m| kept_end(&w.layout, m)).collect();
    // Only the levels from the fifth on.
    w.unmap(0, ends[4]);
    for k in [w.twins[0], key] {
        w.t.host.release_resource(k);
        w.t.texture_released(k);
        crate::descriptor::forget(k);
    }
    w.make(0, 0);
    submit(&mut w.t, &[key]);
    assert_eq!(w.t.textures[&key].dropped, 4);
    w.t.textures.get_mut(&key).unwrap().last_named_epoch = 1;
    w.t.incoming.swap.limit = Duration::from_millis(200);
    let mut mark = 10;
    let mut early = Vec::new();
    for m in (0..4).rev() {
        // A level every 60 ms, and the GPU needs 80 ms for what is in flight.
        let at = ends[m + 1];
        w.pools.mapped(w.pool.base + at, ends[m] - at, &w.pool, at);
        w.t.host.backend.work.set(Some((mark, mark - 2)));
        submit(&mut w.t, &[key]);
        std::thread::sleep(Duration::from_millis(60));
        mark += 1;
        w.t.host.backend.work.set(Some((mark, mark - 2)));
        early.push(w.t.incoming.swap.tally.at_limit);
    }
    submit(&mut w.t, &[key]);
    let tally = w.t.incoming.swap.tally;
    assert_eq!(tally.at_limit, 0, "shown before its turn: {early:?}, {tally:?}");
}

/// Two textures with the same coarse levels (flat ones) in one block: new work sees the next one.
#[test]
fn the_next_texture_with_the_same_coarse_levels_is_shown_at_once() {
    let mut seen = Vec::new();
    for on in [false, true] {
        let (mut w, _) = World::new(1, 512, 10, on, false);
        let key = w.keys[0];
        w.t.host.backend.work.set(None);
        assert!(w.t.shrink(key) > 0);
        w.t.sync_dirty();
        w.t.host.backend.work.set(RUNS);
        // All but the levels of 32 texels and less: 256 texels a side and down are what it shows.
        let from = kept_end(&w.layout, 4);
        w.write(0, from, 0x44);
        w.t.restore_shrunk(key);
        submit(&mut w.t, &[key]);
        let shown = w.shown(0, 0);
        let dropped = w.t.textures[&key].dropped;
        let texels = w.t.host.backend.texels.borrow();
        seen.push(texels.get(&(shown, 3 - dropped, 0)).map_or(0, |t| t[0]));
    }
    assert_eq!(seen, [0x44, 0x44], "the level of 64 texels that new work sees: off, on");
}

/// Small textures go on coming: one larger than the room gets its turn.
#[test]
fn a_large_texture_is_read_while_small_ones_come() {
    let (mut w, _) = World::new(12, 512, 10, true, false);
    w.t.host.backend.work.set(None);
    let keys = w.keys.clone();
    let whole = w.t.textures[&keys[0]].host_bytes;
    for &key in &keys {
        assert!(w.t.shrink(key) > 0);
    }
    w.t.sync_dirty();
    // Room for one and a half of them: two never fit together, and none is read beside another.
    w.t.incoming.swap.most = whole + whole / 2;
    let mut whole_after = vec![None; 12];
    for n in 0..120 {
        for &key in &keys {
            w.t.restore_shrunk(key);
        }
        w.t.host.backend.work.set(Some((10 + n, 7 + n)));
        submit(&mut w.t, &keys);
        for i in 0..12 {
            if w.t.textures[&keys[i]].dropped == 0 && whole_after[i].is_none() {
                whole_after[i] = Some(n);
            }
        }
    }
    assert!(whole_after.iter().all(Option::is_some), "{whole_after:?}");
}

/// The budget wants a texture small in the submission in which the next texture came into its block.
/// The small copy is made of the new contents: new work must see them.
#[test]
fn a_smaller_copy_of_the_next_texture_is_shown_at_once() {
    let mut late = Vec::new();
    for on in [false, true] {
        let (mut w, _) = World::new(1, 512, 10, on, false);
        let key = w.keys[0];
        w.write(0, 0, 0x44);
        assert!(w.t.shrink(key) > 0);
        let mut n = 0;
        // Six submissions a picture, and the GPU a picture behind; at last the turn comes.
        while n < 40 {
            w.t.host.backend.work.set(Some((10 + n, 4 + n)));
            submit(&mut w.t, &[key]);
            if w.picture(w.shown(0, 0)) == 0x44 {
                break;
            }
            n += 1;
        }
        let other = w.t.incoming.swap.tally.other;
        late.push((n, other));
    }
    assert_eq!(late[1].0, late[0].0, "submissions that name the texture and see the last one: off, on (with those counted as another picture) {late:?}");
}

/// A piece of work with its queue.
struct Work {
    serial: u64,
    /// What it has for its whole life.
    has: HashSet<usize>,
}

#[derive(Default, Debug, Clone, PartialEq)]
struct Found {
    /// Entries (by texture) that running work can follow to a texture it does not have: those the
    /// switch counts itself (other picture, limit), and the rest.
    counted: u64,
    uncounted: Vec<(u32, &'static str)>,
    /// Textures shown by an entry to newly committed work that does not have them.
    new_work: Vec<(u32, &'static str)>,
    /// Submissions that name a texture and are shown another one than its memory holds.
    last_picture: u64,
    refused: u64,
    /// At the end: textures that wait, and those that do not show what memory holds.
    left: (usize, usize),
    /// The most submissions one texture waited.
    waited: u32,
}

struct Dice(u64);

impl Dice {
    fn roll(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

impl World {
    /// The title lets go of texture `i` under the name of `heap`, or both, and makes it anew.
    fn make_anew(&mut self, i: usize, heaps: &[usize]) {
        for &heap in heaps {
            let key = [&self.keys, &self.twins][heap][i];
            self.t.host.release_resource(key);
            self.t.texture_released(key);
            crate::descriptor::forget(key);
        }
        for &heap in heaps {
            self.make(i, heap);
        }
    }
}

/// The set a heap has of its own: what its entries show, at most every half second.
#[derive(Default)]
struct HeapSet {
    inside: HashSet<usize>,
    at: u64,
}

/// A random life of the title: textures of several levels and of one, each under two names in two
/// heaps, three queues whose work ends in any order, work encoded and committed later.
fn life(seed: u64, on: bool, side: u32, steps: u32, most: Option<u64>) -> Found {
    const COUNT: usize = 10;
    let (mut w, set) = World::new(COUNT, side, if seed % 5 == 4 { 1 } else { 10 }, on, true);
    let set = set.unwrap();
    if let Some(textures) = most {
        w.t.incoming.swap.most = textures * w.t.textures[&w.keys[0]].host_bytes;
    }
    let mut dice = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut f = Found::default();
    let mut running: Vec<Work> = Vec::new();
    let mut held: Vec<(u64, Vec<usize>)> = Vec::new();
    let mut next = 1u64;
    let mut heap_sets = [HeapSet::default(), HeapSet::default()];
    let mut picture = [0x11u8; COUNT];
    let mut mapped = [true; COUNT];
    let mut value = 0x20u8;
    let mut ages: HashMap<usize, u32> = HashMap::new();
    let several = w.layout.mips.len() > 1;
    let shown_all = |w: &World| -> Vec<Vec<usize>> {
        let all: Vec<Vec<usize>> = (0..2).map(|h| (0..2 * COUNT).map(|i| w.shown(h, i)).collect()).collect();
        // The entries of one texture never part.
        for (h, keys) in [&w.keys, &w.twins].into_iter().enumerate() {
            for i in 0..COUNT {
                assert_eq!((all[h][i], all[1 - h][COUNT + i]), (all[h][i], all[h][i]), "seed {seed}");
                // One made anew beside its twin shows the twin's copy.
                let t = &w.t.textures[&w.t.owner_of(keys[i])];
                assert_eq!(all[h][i], *t.texture, "seed {seed}");
            }
        }
        all
    };
    // Textures the title made since the last submission: work of before is the title's own care.
    let mut made: HashSet<(usize, usize)> = HashSet::new();
    let marks_of = |w: &World, running: &[Work], next: u64| {
        let done = running.iter().map(|r| r.serial).min().unwrap_or(next);
        w.t.host.backend.work.set(Some((next, done)));
    };
    for h in &mut heap_sets {
        h.inside = shown_all(&w).concat().into_iter().collect();
    }
    let mut before = shown_all(&w);
    let quiet = steps / 2;
    for step in 0..steps + quiet {
        set.ms.set(set.ms.get() + 4 + dice.roll(20) as u64);
        let mut did = "nothing";
        let mut copied = false;
        let tally = w.t.incoming.swap.tally;
        if step < steps {
            for _ in 0..dice.roll(3) {
                let i = dice.roll(COUNT);
                let key = if dice.roll(2) == 0 { w.keys[i] } else { w.twins[i] };
                match dice.roll(12) {
                    0 | 1 => {
                        did = "next texture";
                        // All of it: one of which a part is missing is read late with the switch or without.
                        if !mapped[i] {
                            w.map(i, w.finest());
                            mapped[i] = true;
                        }
                        value = value % 0xf0 + 1;
                        picture[i] = value;
                        w.write(i, 0, value);
                    }
                    2 | 3 if several && mapped[i] => {
                        did = "finer level";
                        let from = w.finest();
                        value = value % 0xf0 + 1;
                        w.write(i, from, value);
                    }
                    4 | 5 if several => {
                        did = "mapping";
                        let from = w.finest();
                        // One whose next picture was not read yet stays whole: without a part it is read
                        // late with the switch or without.
                        let read = [0, 1].iter().all(|&h| w.picture(w.shown(h, i)) == picture[i]);
                        if !mapped[i] {
                            w.map(i, from);
                            mapped[i] = true;
                        } else if read {
                            w.unmap(i, from);
                            mapped[i] = false;
                        }
                    }
                    6 | 7 if several => {
                        did = "shrink";
                        w.t.shrink(key);
                    }
                    8 | 9 if several => {
                        did = "restore";
                        w.t.restore_shrunk(key);
                    }
                    10 if several && dice.roll(4) == 0 && mapped[i] => {
                        copied = true;
                        w.t.full_levels(key);
                    }
                    11 => {
                        did = "made anew";
                        let heap = usize::from(key == w.twins[i]);
                        let from = w.finest();
                        let late = several && dice.roll(2) == 0;
                        if late && mapped[i] {
                            w.unmap(i, from);
                        }
                        // Under one name it shows the copy of the other.
                        let both = dice.roll(2) == 0;
                        w.make_anew(i, if both { &[0, 1] } else { std::slice::from_ref(&heap) });
                        if late {
                            w.map(i, from);
                            mapped[i] = true;
                        }
                        made.extend([(heap, i), (1 - heap, COUNT + i)]);
                        if both {
                            made.extend([(1 - heap, i), (heap, COUNT + i)]);
                        }
                    }
                    _ => {}
                }
            }
        }
        if copied {
            did = "copy";
        }
        // The title's calls may write entries themselves.
        let check = |w: &World, before: &mut Vec<Vec<usize>>, running: &[Work], f: &mut Found, did: &'static str, tally: Tally, made: &HashSet<(usize, usize)>| {
            let now = shown_all(w);
            let mut lost = HashSet::new();
            for (h, entries) in now.iter().enumerate() {
                for (i, &t) in entries.iter().enumerate() {
                    if t != before[h][i] && !made.contains(&(h, i)) && running.iter().any(|r| !r.has.contains(&t)) {
                        lost.insert(t);
                    }
                }
            }
            let new = w.t.incoming.swap.tally;
            let all = |t: &Tally| t.other + t.at_limit + t.for_copy;
            let counted = (all(&new) - all(&tally)).min(lost.len() as u64);
            f.counted += counted;
            f.uncounted.extend(std::iter::repeat_n((step, did), lost.len() - counted as usize));
            *before = now;
        };
        check(&w, &mut before, &running, &mut f, did, tally, &made);
        // A submission: its textures, then its work.
        let mut named: Vec<usize> = (0..COUNT).filter(|_| dice.roll(3) == 0).collect();
        named.dedup();
        marks_of(&w, &running, next);
        let keys: Vec<usize> = named.iter().map(|&i| w.keys[i]).collect();
        let tally = w.t.incoming.swap.tally;
        submit(&mut w.t, &keys);
        // The process's scanner runs beside the test; what it finds and when is no part of the life.
        watch(|s| w.keys.iter().chain(&w.twins).for_each(|&key| s.released(key)));
        check(&w, &mut before, &running, &mut f, "sync", tally, &made);
        made.clear();
        for &i in &named {
            f.last_picture += u64::from(w.picture(before[0][i]) != picture[i]);
        }
        held.push((next, named.iter().map(|&i| before[0][i]).collect()));
        next += 1;
        // Some of it is committed later than work that began after it.
        while held.len() > 2 || !held.is_empty() && dice.roll(3) != 0 {
            let (serial, names) = held.remove(dice.roll(held.len()));
            set.commit();
            for (h, s) in heap_sets.iter_mut().enumerate() {
                if set.ms.get() >= s.at + 500 {
                    s.inside = before[h].iter().copied().collect();
                    s.at = set.ms.get();
                }
            }
            let mut has: HashSet<usize> = set.inside.borrow().clone();
            has.extend(heap_sets.iter().flat_map(|s| s.inside.iter().copied()));
            has.extend(names);
            let entries: HashSet<usize> = before.concat().into_iter().collect();
            let refused = set.refused.get() + set.refused_shown.get() != f.refused;
            for _ in entries.difference(&has) {
                f.new_work.push((step, if refused { "refused" } else { "had no room before or never asked for" }));
            }
            f.refused = set.refused.get() + set.refused_shown.get();
            running.push(Work { serial, has });
        }
        // The GPU is up to eight behind, and never idle.
        while running.len() > 8 || running.len() > 1 && dice.roll(2) == 0 {
            running.remove(dice.roll(running.len()));
        }
        marks_of(&w, &running, next);
        let now: HashMap<usize, u32> =
            w.t.incoming.swap.waiting.values().map(|x| (*x.tex, ages.get(&*x.tex).map_or(1, |n| n + 1))).collect();
        f.waited = now.values().copied().max().unwrap_or(0).max(f.waited);
        ages = now;
        // What nothing shows is gone.
        let mut alive: HashSet<usize> = before.concat().into_iter().collect();
        alive.extend(w.t.textures.values().map(|t| *t.texture));
        alive.extend(w.t.incoming.swap.waiting.values().map(|w| *w.tex));
        w.t.host.backend.texels.borrow_mut().retain(|k, _| alive.contains(&k.0));
        w.t.host.backend.steps.borrow_mut().clear();
    }
    let wrong = (0..COUNT).filter(|&i| w.picture(before[0][i]) != picture[i]).count();
    f.left = (w.t.incoming.swap.held().0, wrong);
    f
}

/// Lives without the switch and with it. With it running work never follows an entry to a texture it
/// does not have, but for those the switch counts (another picture, a copy), and new work has all of
/// them; without it both happen all the time. New work never sees the last picture of a block either
/// way, and in the end nothing waits for long and every entry shows what memory holds.
fn lives(side: u32, steps: u32, seeds: u64, most: Option<u64>) {
    for on in [false, true] {
        let lives: Vec<Found> = (1..=seeds).map(|seed| life(seed, on, side, steps, most)).collect();
        for (n, f) in lives.iter().enumerate() {
            let first = f.uncounted.first().or(f.new_work.first());
            assert_eq!(first.is_none(), on, "seed {}, the first step and call: {first:?}", n + 1);
            assert_eq!((f.last_picture, f.left.1), (0, 0), "seed {}, on: {on}", n + 1);
            assert!(f.waited < 100, "seed {}: {} submissions", n + 1, f.waited);
        }
    }
}

/// Textures of 0.3 MiB, so neither bound is met.
#[test]
fn random_lives() {
    lives(512, 400, 40, None);
}

/// Textures of 5.3 MiB: twenty of them come within the two seconds of the set.
#[test]
fn random_lives_of_large_textures() {
    lives(2048, 150, 8, None);
}

/// Room for one texture that waits.
#[test]
fn random_lives_with_little_room() {
    lives(512, 400, 40, Some(1));
}

/// A large texture between small ones that keep coming: it is read when nothing waits, or when it
/// fits beside what does.
#[test]
fn a_texture_larger_than_the_room_is_read_while_others_wait() {
    let mut after = Vec::new();
    for on in [false, true] {
        let (mut w, _) = World::new(8, 512, 10, on, false);
        let keys = w.keys.clone();
        w.t.host.backend.work.set(None);
        for &key in &keys {
            assert!(w.t.shrink(key) > 0);
        }
        w.t.sync_dirty();
        // Texture 0 stands for the large one: the room is less than it, and the others are written
        // back to small after they were shown whole.
        let whole = 349_552;
        w.t.incoming.swap.most = whole + whole / 2;
        w.t.restore_shrunk(keys[7]);
        let mut done = None;
        for n in 0..200u64 {
            w.t.host.backend.work.set(Some((10 + n, 10 + n - 4)));
            // The others asked long before: the oldest wish goes first.
            for &key in &keys[..7] {
                if w.t.textures[&key].dropped == 0 {
                    w.t.shrink(key);
                } else {
                    w.t.restore_shrunk(key);
                }
            }
            w.t.restore_shrunk(keys[7]);
            submit(&mut w.t, &keys);
            if w.t.textures[&keys[7]].dropped == 0 && done.is_none() {
                done = Some(n);
            }
        }
        after.push(done);
    }
    assert!(after[1].is_some(), "{after:?}");
}

#[path = "swap_walk_tests.rs"]
mod walk;
