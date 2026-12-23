//! `BAREMETAL_TABLE_AHEAD` and the quick run change nothing but time: hosts told the same random life of a title
//! hold the same in every slot after every table.
use super::mirror_cache::PrepMode;
use super::mirror_tests::Recording;
use super::*;
use crate::descriptor::View;
use crate::native::list::Records;
use crate::native::memory::{PoolInfo, PoolObserver};
use crate::native::regions::Regions;
use crate::native::table_ahead::Ahead;

const PAGE: u64 = 1 << 16;
/// The title's addresses the views lie at, and how many 64 KiB pages of them.
const AT: u64 = 0x6a_0000_0000;
const PAGES: u64 = 48;
/// Where the title maps memory no view shows.
const FAR: u64 = 0x7a_0000_0000;
const POOL_PAGES: u64 = 64;
/// Where the pools lie.
const BASE: usize = 0x3000_0000_0000;
const SLOTS: usize = 500;

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }
}

struct World {
    rng: Rng,
    hosts: Vec<(NativeHost<Recording>, Rc<NativeHeap<Recording>>)>,
    records: Vec<u32>,
    views: Vec<View>,
    pools: Vec<PoolInfo>,
    next_pool: usize,
    keys: [usize; 6],
    frame: u64,
}

/// What a slot holds. Memory a host made for itself has no address both know.
#[derive(Debug, PartialEq)]
struct Slot {
    entry: Option<(Option<usize>, u32)>,
    stamp: Option<([u8; 12], Option<(usize, u64)>, u64, bool)>,
    pending: Option<([u8; 12], u64, u64)>,
    title: Option<(u64, u64, Option<u64>)>,
    typed: (bool, bool),
    unmapped: bool,
    words: [u32; 8],
}

impl World {
    /// `keep`: both switches on that keep a slot whose pages stayed as they were, else as the environment has them.
    fn new(seed: u64, hosts: &[(PrepMode, usize)], keep: bool) -> World {
        let mut records = vec![0u32; SLOTS * 8];
        let start = records.as_mut_ptr() as u64;
        let hosts = hosts.iter().map(|&(quick, ahead)| {
            let mut h = NativeHost::new(Recording::default());
            (h.dense_entries, h.record_loads, h.fast_buffers, h.cache_mirrors, h.table_clean) = (true, true, true, true, true);
            (h.follow_pool_views, h.follow_changed, h.table_ranges, h.carry_pages) = (true, true, true, true);
            if keep {
                (h.mirror_keep, h.disjoint_slots) = (PrepMode::On, true);
            }
            h.quick_run = quick_run::Switch::new(quick);
            h.quick_buffer_cleanup = PrepMode::On;
            h.pool_map_signature = PrepMode::On;
            h.entry_mode.set(EntryMode::Off);
            h.regions = Some(RefCell::new(Regions::new(0, RUN_IDLE)));
            h.table_ahead = Ahead { entries: ahead, slots: ahead > 16 };
            h.backend.work.set(Some((1, 0)));
            let heap = h.heap(HeapKind::Resource, start, SLOTS).unwrap();
            heap.records.set(Records::Owned);
            h.view_addresses(&heap).unwrap();
            (h, heap)
        }).collect();
        let base = 0x5e00_0000_0000 + (seed as usize & 0xffff) * 0x1_0000;
        let mut w = World {
            rng: Rng(seed | 1), hosts, records, views: Vec::new(), pools: Vec::new(), next_pool: 0,
            keys: std::array::from_fn(|n| base + n * 0x100), frame: 100,
        };
        (0..3).for_each(|_| w.make_pool());
        (0..14).for_each(|_| w.map());
        (0..w.keys.len()).for_each(|n| w.make_buffer(n));
        w
    }

    fn each(&self, f: impl Fn(&NativeHost<Recording>)) {
        self.hosts.iter().for_each(|(h, _)| f(h));
    }

    fn make_pool(&mut self) {
        // A pool made later may lie where a released one lay.
        let base = (0..).map(|n| BASE + n * 0x1000_0000).find(|b| self.pools.iter().all(|p| p.base != *b)).unwrap();
        self.next_pool += 1;
        let pool = PoolInfo { id: self.next_pool, base, len: (POOL_PAGES * PAGE) as usize, memory_entry: None };
        self.each(|h| {
            h.memory.pool_created(&pool);
            h.regions.as_ref().unwrap().borrow_mut().cover(pool.id, pool.len as u64, 4 * PAGE, &|page| page % 9 != 0);
        });
        self.pools.push(pool);
    }

    fn map(&mut self) {
        let r = &mut self.rng;
        let pool = &self.pools[r.below(self.pools.len() as u64) as usize];
        let pages = 1 + r.below(8);
        let (at, offset) = (AT + r.below(PAGES - pages + 1) * PAGE, r.below(POOL_PAGES - pages) * PAGE);
        self.hosts.iter().for_each(|(h, _)| h.memory.mapped(at as usize, (pages * PAGE) as usize, pool, offset as usize));
    }

    /// One event of the title's threads, or of a page table's making.
    fn event(&mut self) {
        let n = self.rng.below(self.pools.len() as u64) as usize;
        let (page, pages) = (self.rng.below(PAGES), 1 + self.rng.below(3));
        match self.rng.below(24) {
            0..9 => {
                let at = (FAR + self.rng.below(4096) * PAGE) as usize;
                self.each(|h| h.memory.mapped(at, PAGE as usize, &self.pools[n], 0));
            }
            9..12 => self.map(),
            12 => self.each(|h| h.memory.unmapped((AT + page * PAGE) as usize, (pages * PAGE) as usize)),
            13 => {
                let pool = self.pools.swap_remove(n);
                self.each(|h| h.memory.pool_released(&pool));
                self.make_pool();
                (0..5).for_each(|_| self.map());
            }
            14..18 => {
                let (what, first, n_pages, longest) = (self.rng.below(4), self.rng.below(POOL_PAGES), 1 + self.rng.below(24), PAGE << self.rng.below(6));
                let hit = |page: u64| (first..first + n_pages).contains(&page);
                let (pool, frame) = (&self.pools[n], self.frame);
                self.each(|h| {
                    let mut runs = h.regions.as_ref().unwrap().borrow_mut();
                    let gone = match what {
                        0 => runs.collect(pool.id, &|page| !hit(page), frame + 2 * RUN_IDLE),
                        1 => runs.recut(pool.id, &hit, frame + 2 * RUN_IDLE),
                        _ => {
                            runs.cover(pool.id, pool.len as u64, longest, &hit);
                            Vec::new()
                        }
                    };
                    for (from, len) in gone {
                        if let Some(buf) = h.windows.borrow_mut().remove(&(pool.id, from as usize, len as usize)) {
                            h.gone_runs.borrow_mut().hold(pool.id, buf);
                        }
                    }
                });
            }
            // A run's buffer let go and made again, the run as it was.
            18 => self.each(|h| {
                let mut keys: Vec<_> = h.windows.borrow().keys().copied().collect();
                keys.sort_unstable();
                if let Some(key) = keys.get(page as usize % keys.len().max(1)) {
                    let buf = h.windows.borrow_mut().remove(key).unwrap();
                    h.gone_runs.borrow_mut().hold(key.0, buf);
                }
            }),
            19 | 20 => self.make_buffer(page as usize % self.keys.len()),
            21 => {
                let key = self.keys[page as usize % self.keys.len()];
                self.each(|h| if pages == 1 { h.forget_resource(key) } else { h.release_resource(key) });
            }
            22 => {
                // The title frees views; others take their entries of the view table.
                crate::descriptor::forget(self.keys[page as usize % self.keys.len()]);
            }
            _ => {}
        }
    }

    fn make_buffer(&mut self, n: usize) {
        let (at, pages) = (AT + self.rng.below(PAGES - 4) * PAGE + self.rng.below(64) * 256, 1 + self.rng.below(4));
        self.each(|h| h.register_buffer(self.keys[n], at, pages * PAGE));
    }

    fn view(&mut self) -> View {
        let r = &mut self.rng;
        let address = AT + r.below(PAGES) * PAGE + r.below(256) * 256;
        let key = self.keys[r.below(6) as usize];
        match r.below(16) {
            0..8 => View::Constant(address, 16 << r.below(5)),
            8 => View::Constant(address, (PAGE * (1 + r.below(5)) + 256) as u32),
            9..12 => {
                let (mut res, mut d) = ([0u32; 14], [0u32; 16]);
                (res[0], d[1], d[10], d[11]) = (1, 1, address as u32, (address >> 32) as u32);
                let unordered = r.below(3) == 0;
                let (count, stride) = if unordered { (4, 5) } else { (6, 7) };
                d[count] = 1 + r.below(64) as u32;
                match r.below(3) {
                    0 => d[8] = 1,
                    1 => d[stride] = 4 << r.below(3),
                    _ => d[0] = [10, 28, 41][r.below(3) as usize],
                }
                View::Placed(unordered, res, d)
            }
            12..15 => {
                let mut d = [0u32; 10];
                let unordered = r.below(3) == 0;
                let (first, count, stride) = if unordered { (2, 4, 5) } else { (4, 6, 7) };
                (d[1], d[first], d[count], d[stride]) = (1, r.below(8) as u32, 1 + r.below(64) as u32, 16);
                match (unordered, r.below(6)) {
                    (_, 0) => View::Shader(key, None),
                    (true, 1 | 2) => View::Unordered(key, self.keys[r.below(6) as usize], Some(d)),
                    (true, _) => View::Unordered(key, 0, Some(d)),
                    _ => View::Shader(key, Some(d)),
                }
            }
            _ => View::Constant(0, 256),
        }
    }

    fn write(&mut self) {
        for _ in 0..self.rng.below(60) {
            let i = self.rng.below(SLOTS as u64) as usize;
            match self.rng.below(30) {
                0 => self.records[i * 8..][..3].fill(0),
                1 => self.records[i * 8..][..3].copy_from_slice(&[0xdead_beef, 1, 2]),
                _ => {
                    if self.views.len() < 20 || self.rng.below(8) == 0 {
                        let view = self.view();
                        self.views.push(view);
                    }
                    let back = self.rng.below(self.views.len().min(120) as u64) as usize;
                    let view = self.views[self.views.len() - 1 - back].clone();
                    crate::descriptor::record(self.records[i * 8..].as_mut_ptr() as u64, view);
                }
            }
        }
    }

    fn slot(&self, n: usize, i: usize) -> Slot {
        let (h, heap) = &self.hosts[n];
        // With both switches that keep a slot whose pages stayed as they were, one host may write it again where
        // another does not. The mappings can be cut otherwise by then, so the two have other signatures of the
        // same pages. An older one is safe: where it differs from the present one the slot is written once more.
        let kept = h.disjoint_slots && h.mirror_keep != PrepMode::Off;
        let words = heap.addresses.borrow();
        let typed = heap.typed_pending.borrow();
        Slot {
            entry: heap.heap.borrow().get(&i).map(|&(at, len)| ((BASE..BASE + 0x1_0000_0000).contains(&at).then_some(at), len)),
            stamp: heap.mirrored.borrow().get(&i).map(|s| (s.record, s.resources, s.epoch.get(), s.quick_buffer)),
            pending: heap.pending_mirror.borrow().get(&i).copied(),
            title: heap.title_views.borrow().get(&i).map(|&(at, len, sig)| (at, len, sig.map(|sig| if kept { 0 } else { sig }))),
            typed: (typed.contains(i), typed.is_explicit(i)),
            unmapped: heap.unmapped.borrow().contains_key(&i),
            // SAFETY: the table has eight words a slot of the heap.
            words: unsafe { words.as_deref().unwrap().ptr().cast::<[u32; 8]>().add(i).read_unaligned() },
        }
    }

    /// Whether every host holds what the first does.
    fn alike(&self) -> Result<(), String> {
        for n in 1..self.hosts.len() {
            let (a, b) = (self.hosts[0].0.backend.writes.get(), self.hosts[n].0.backend.writes.get());
            // Without the quick run (the last host) an entry is now and then written once more.
            if a != b && n + 1 != self.hosts.len() {
                return Err(format!("host {n}: {b} writes, not {a}"));
            }
            if let Some(i) = (0..SLOTS).find(|&i| self.slot(0, i) != self.slot(n, i)) {
                return Err(format!("host {n}, slot {i}:\n{:x?}\n{:x?}", self.slot(0, i), self.slot(n, i)));
            }
        }
        Ok(())
    }

    fn step(&mut self) -> Result<(), String> {
        self.frame += 1;
        self.write();
        (0..self.rng.below(4)).for_each(|_| self.event());
        let frame = self.frame;
        self.each(|h| {
            h.submissions.set(h.submissions.get() + 1);
            h.refresh_spans();
            h.forget_released();
            h.follow_title_pages();
            h.let_go_of_pools();
            h.release_gone_runs_at(frame);
            h.prep_scope.set(h.prep_scope.get() + 1);
        });
        for _ in 0..1 + self.rng.below(5) {
            let (at, width) = (self.rng.below(SLOTS as u64) as usize, 1 + self.rng.below(90) as usize);
            let binding = Binding { table_entries: vec![(0, width)], typed_buffers: self.rng.below(2) == 0, ..Binding::default() };
            for (h, heap) in &self.hosts {
                let root = [Some(Root::Table(heap.clone(), at))];
                h.remirror_tables(&root, Some(&binding));
                h.materialize_typed_buffers(&root, Some(&binding), Some(heap));
            }
            self.alike()?;
            if self.rng.below(2) == 0 {
                self.event();
            }
        }
        Ok(())
    }

    /// Runs `steps` of the life; the step two hosts differed after, if one was.
    fn live(&mut self, steps: usize) -> Result<(), String> {
        let end = (0..steps).try_for_each(|n| self.step().map_err(|e| format!("step {n}, {e}")));
        self.keys.iter().for_each(|&key| crate::descriptor::forget(key));
        end
    }
}

#[test]
fn looking_ahead_leaves_every_slot_as_it_was() {
    use PrepMode::{Off, On};
    let worlds = std::env::var("BAREMETAL_TABLE_WORLDS").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(4);
    for seed in (1..=worlds).map(|n| n.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1) {
        let mut w = World::new(seed, &[(On, 0), (On, 16), (On, 17), (Off, 0)], false);
        w.live(1500).unwrap_or_else(|e| panic!("seed {seed:x}: {e}"));
        let looked = |n: usize| w.hosts[n].0.looked_at.get();
        assert!(looked(1) > 1_000 && looked(2) > looked(1), "too little was looked at ahead");
        assert_eq!((looked(0), looked(3)), (0, 0), "nothing is looked at with the switch off");
    }
}

/// `BAREMETAL_MIRROR_KEEP` and `BAREMETAL_DISJOINT_SLOTS` together: in this world a host without the quick run wrote a
/// slot again that the other kept, and the two differed by the signature alone.
#[test]
fn both_ways_to_keep_a_slot_leave_every_slot_as_it_was() {
    let mut w = World::new(0x3c6e_f372_fe94_f82b, &[(PrepMode::On, 0), (PrepMode::Off, 0)], true);
    w.live(800).unwrap_or_else(|e| panic!("{e}"));
}
