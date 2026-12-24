//! `BAREMETAL_TABLE_AHEAD` and the quick run change nothing but time: hosts told the same random life of a title
//! hold the same in every slot after every table.
use super::mirror_cache::PrepMode;
use super::mirror_tests::{EntryDetail, Recording};
use super::*;
use crate::descriptor::View;
use crate::native::list::Records;
use crate::native::memory::{PoolInfo, PoolObserver};
use crate::native::regions::Regions;
use crate::native::table_ahead::Ahead;
use crate::native::typed_entries::{Rule, TypedEntries};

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
    /// The programs say which entries they open as typed buffers, which the hosts after the first
    /// go by (`BAREMETAL_TYPED_VIEWS=entry`).
    by_entry: bool,
    /// One world at a time: they take their views from one table, where a freed one goes to the next that asks.
    _alone: std::sync::MutexGuard<'static, ()>,
}

static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
        let alone = ALONE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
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
            keys: std::array::from_fn(|n| base + n * 0x100), frame: 100, by_entry: false, _alone: alone,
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

    /// What a program opens as typed buffers, of a table of `width` entries; `None`: nobody knows.
    fn opened(&mut self, width: usize) -> Option<TypedEntries> {
        let mut set = TypedEntries::default();
        set.elsewhere = self.rng.below(3) == 0;
        for _ in 0..self.rng.below(5) {
            assert!(set.add(0, self.rng.below(width as u64 + 9) as u32));
        }
        (self.rng.below(12) != 0).then_some(set)
    }

    /// The first entry of the table at `at` that `binding` opens as a typed buffer, over memory that is mapped, and
    /// that host `n` shows without its texture.
    fn left_without(&self, n: usize, binding: &Binding, at: usize) -> Option<usize> {
        let (h, heap) = &self.hosts[n];
        let (views, resources) = (crate::descriptor::view_records(), h.resources.borrow());
        let reach = at..(at + binding.table_entries[0].1.max(16)).min(SLOTS);
        let wanted = |i: &usize| binding.typed_buffers && binding.typed_entries.is_none_or(|set| set.list().contains(&(0, i - at)));
        reach.filter(wanted).find(|&i| {
            views.get(h.entry_record(heap, i)).is_ok_and(|view| {
                matches!(decode(view, &resources), Some(Decoded::Buffer { addr, size })
                    if addr != 0 && size != 0 && h.memory.signature(addr & !(PAGE - 1), PAGE).is_some())
                    && typed_buffer(view, &resources).is_some()
            }) && !matches!(h.backend.details.borrow().get(&(std::ptr::from_ref(&heap.heap) as usize, i)), Some(EntryDetail::Buffer(Some(_))))
        })
    }

    /// Whether every host shows a program what the first does, which gives a texture to all it may
    /// open: the entries it opens as typed buffers with theirs, the others but for theirs.
    fn opened_alike(&self, binding: &Binding, at: usize) -> Result<(), String> {
        let texture = |n: usize, i: usize| {
            let (h, heap) = &self.hosts[n];
            h.backend.details.borrow().get(&(std::ptr::from_ref(&heap.heap) as usize, i)).copied()
        };
        // Any other is mirrored again before a table's program reads it, or is a view the title freed.
        let current = |n: usize, i: usize| {
            let (h, heap) = &self.hosts[n];
            heap.mirrored.borrow().get(&i).is_some_and(|s| {
                s.record == h.entry_record(heap, i)
                    && h.stamp_current(s, h.memory.generation(), h.resources_epoch.get())
                    && crate::descriptor::view_records().get(s.record).is_ok()
            })
        };
        let reach = at..(at + binding.table_entries[0].1.max(16)).min(SLOTS);
        let wanted = |i: usize| {
            binding.typed_buffers
                && reach.contains(&i)
                && binding.typed_entries.is_none_or(|set| set.list().contains(&(0, i - at)))
        };
        let anywhere = binding.heap_typed_buffers && binding.typed_entries.is_none_or(|set| set.elsewhere);
        if let Some((n, i)) = (0..self.hosts.len()).find_map(|n| Some((n, self.left_without(n, binding, at)?))) {
            return Err(format!("host {n}, slot {i} of {reach:?} is opened as typed and has no texture: {:x?}", self.slot(n, i)));
        }
        for (n, i) in (1..self.hosts.len()).flat_map(|n| (0..SLOTS).map(move |i| (n, i))) {
            let (first, here) = (self.slot(0, i), self.slot(n, i));
            let (all, mark) = (first.typed, here.typed);
            let (given, shown) = (texture(0, i), texture(n, i));
            let same = (first.entry, first.words) == (here.entry, here.words);
            // With `ranges` a mirror stays while no page under it changes, also with what an earlier program made of it,
            // or could not make while its memory was gone: which hosts have a texture then is chance. That none is
            // missing is looked at above.
            let kept = self.hosts[0].0.buffer_follow == buffer_epoch::Mode::Ranges;
            let right = match (current(0, i), current(n, i)) {
                (a, b) if kept => same || !(a && b),
                (true, true) if given == shown => same && mark == all,
                // Left without its texture, it keeps its mark for the program that needs it.
                (true, true) => same && shown == Some(EntryDetail::Buffer(None)) && mark.0 && !wanted(i),
                (a, b) => a == b || !reach.contains(&i),
            };
            if !right || wanted(i) && mark.0 || anywhere && mark.1 {
                return Err(format!("host {n}, slot {i} of {reach:?}, wanted: {}\n{given:?} {all:?} {first:x?}\n{shown:?} {mark:?} {here:x?}", wanted(i)));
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
            let mut binding = Binding { table_entries: vec![(0, width)], typed_buffers: self.rng.below(2) == 0, ..Binding::default() };
            if self.by_entry {
                binding.typed_entries = self.opened(width);
                // The program names every entry it declares, and what it opens.
                let mut reads = TypedEntries::default();
                assert!((0..width as u32).all(|n| reads.add(0, n)));
                binding.table_reads = TypedEntries::join(Some(reads), binding.typed_entries);
                binding.heap_typed_buffers = binding.typed_buffers && self.rng.below(3) == 0;
            }
            for (h, heap) in &self.hosts {
                let root = [Some(Root::Table(heap.clone(), at))];
                h.remirror_tables(&root, Some(&binding));
                h.materialize_typed_buffers(&root, Some(&binding), Some(heap));
            }
            if self.by_entry { self.opened_alike(&binding, at)? } else { self.alike()? }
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

/// `BAREMETAL_TABLE_REACH=declared`: every entry the programs declare shows the same as with at least
/// 16 checked, over submissions whose tables overlap, and the title's other entries are left alone.
#[test]
fn a_table_checked_as_far_as_declared_shows_the_same() {
    use crate::native::table_reach::{FORCED, Mode};
    const MODES: [Mode; 3] = [Mode::Floor, Mode::Declared, Mode::Check];
    let (mut bound, mut shorter) = (0, 0);
    for seed in 1..=4u64 {
        let mut w = World::new(seed.wrapping_mul(0x2545_f491_4f6c_dd1d) | 1, &[(PrepMode::On, 0); 3], false);
        for step in 0..1200 {
            w.frame += 1;
            w.write();
            (0..w.rng.below(4)).for_each(|_| w.event());
            let frame = w.frame;
            w.each(|h| {
                h.submissions.set(h.submissions.get() + 1);
                h.refresh_spans();
                h.forget_released();
                h.follow_title_pages();
                h.let_go_of_pools();
                h.release_gone_runs_at(frame);
                h.prep_scope.set(h.prep_scope.get() + 1);
            });
            let tables: Vec<_> = (0..1 + w.rng.below(12)).map(|_| {
                let (at, width) = (w.rng.below(SLOTS as u64) as usize, w.rng.below(24) as usize);
                let mut reads = TypedEntries::default();
                (0..width as u32).for_each(|n| assert!(n % 5 == 3 || reads.add(0, n)));
                // Now and then one whose reads nobody knows, or that lie past what it declares.
                let known = w.rng.below(6);
                let reads = match known {
                    0 => None,
                    1 => {
                        assert!(reads.add(0, width as u32));
                        Some(reads)
                    }
                    _ => Some(reads),
                };
                let typed_buffers = w.rng.below(3) == 0;
                (at, width, Binding { table_entries: vec![(0, width)], typed_buffers, table_reads: reads, ..Binding::default() })
            }).collect();
            let mut scopes = Vec::new();
            w.hosts.iter().for_each(|(h, _)| scopes.push(h.clean_tables.begin(true)));
            for (at, width, binding) in &tables {
                for ((h, heap), mode) in w.hosts.iter().zip(MODES) {
                    FORCED.set(Some(mode));
                    let root = [Some(Root::Table(heap.clone(), *at))];
                    h.remirror_tables(&root, Some(binding));
                    h.materialize_typed_buffers(&root, Some(binding), Some(heap));
                }
                FORCED.set(None);
                for (n, i) in (1..3).flat_map(|n| (*at..(at + width).min(SLOTS)).map(move |i| (n, i))) {
                    let [a, b] = [w.slot(0, i), w.slot(n, i)];
                    // One emptied after an attempt that failed, whose view the title has freed or whose
                    // memory it has unmapped shows nothing, or what an earlier table made of it.
                    let record = w.hosts[0].0.entry_record(&w.hosts[0].1, i);
                    let gone = record == [0; 12]
                        || crate::descriptor::view_records().get(record).is_err();
                    let nothing = |s: &Slot| s.entry.is_none_or(|e| e == (None, 0));
                    if (gone || a.unmapped || b.unmapped) && (nothing(&a) || nothing(&b)) {
                        continue;
                    }
                    let shown = |s: &Slot| (s.entry, s.words, s.stamp.map(|s| s.0), s.title.map(|t| (t.0, t.1)));
                    // One whose memory is gone keeps what its slot showed before, whichever that was.
                    if a.pending.is_some() && a.pending == b.pending {
                        continue;
                    }
                    assert!(shown(&a) == shown(&b), "seed {seed} step {step}, host {n}, entry {} of {width}:\n{a:x?}\n{b:x?}", i - at);
                }
                bound += 1;
            }
            drop(scopes);
        }
        let writes = |n: usize| w.hosts[n].0.backend.writes.get();
        assert_eq!(writes(0), writes(2), "check changes nothing");
        shorter += usize::from(writes(1) * 10 < writes(0) * 9);
        w.keys.iter().for_each(|&key| crate::descriptor::forget(key));
    }
    assert!(bound > 20_000 && shorter == 4, "{bound} tables, less written in {shorter} worlds");
}

/// The town's switches together (`TABLE_REACH=declared`, `TYPED_VIEWS=entry,quick`, `TABLE_AHEAD=16`)
/// against none, in the same life with the title's heap released now and then and made again at the
/// same address: whatever a program names shows the same, and what it opens as typed has its texture.
#[test]
fn the_towns_switches_together_show_what_none_of_them_shows() {
    use crate::native::table_reach::{FORCED, Mode};
    let worlds = std::env::var("BAREMETAL_TABLE_WORLDS").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(4);
    let (mut named, mut typed, mut heaps) = (0, 0, 0);
    for seed in 1..=worlds {
        let mut w = World::new(seed.wrapping_mul(0x9e6d_62d0_6f6a_9a9b) | 1, &[(PrepMode::On, 0), (PrepMode::On, 16)], seed % 2 == 0);
        for (h, _) in &mut w.hosts {
            h.backend.capture_details.set(true);
            h.replay_in_run = true;
            // Every other pair of worlds as the phone has it (`BAREMETAL_REMIRROR=ranges`).
            if seed % 4 > 1 { h.buffer_follow = buffer_epoch::Mode::Ranges; }
        }
        w.hosts[1].0.typed_rule = Rule::of(Some("entry,quick"));
        for step in 0..1500 {
            w.frame += 1;
            if w.rng.below(120) == 0 {
                // The title frees the heap and makes one where it lay, with or without its old records.
                if w.rng.below(2) == 0 { w.records.fill(0); }
                let start = w.records.as_ptr() as u64;
                for (h, heap) in &mut w.hosts {
                    h.drop_heap(start);
                    // Noted by the heap's place in our memory, which the next one may take.
                    h.backend.details.borrow_mut().clear();
                    *heap = h.heap(HeapKind::Resource, start, SLOTS).unwrap();
                    heap.records.set(Records::Owned);
                    h.view_addresses(heap).unwrap();
                }
                heaps += 1;
            }
            w.write();
            (0..w.rng.below(4)).for_each(|_| w.event());
            let frame = w.frame;
            w.each(|h| {
                h.submissions.set(h.submissions.get() + 1);
                h.refresh_spans();
                h.forget_released();
                h.follow_title_pages();
                h.let_go_of_pools();
                h.release_gone_runs_at(frame);
                h.prep_scope.set(h.prep_scope.get() + 1);
            });
            // Tables over each other, of programs that declare other lengths of them.
            let near = w.rng.below(SLOTS as u64 - 40);
            let tables: Vec<_> = (0..1 + w.rng.below(12)).map(|_| {
                let (at, width) = ((near + w.rng.below(40)) as usize, 1 + w.rng.below(30) as usize);
                let mut opened = w.opened(width);
                if w.rng.below(3) != 0 { opened = opened.map(|o| {
                    // Most programs open what they declare.
                    let mut set = TypedEntries::default();
                    set.elsewhere = o.elsewhere;
                    o.list().into_iter().filter(|&(_, n)| n < width).for_each(|(_, n)| assert!(set.add(0, n as u32)));
                    set
                }); }
                let mut reads = TypedEntries::default();
                (0..width as u32).for_each(|n| assert!(n % 5 == 3 || reads.add(0, n)));
                let binding = Binding {
                    table_entries: vec![(0, width)], typed_buffers: w.rng.below(3) != 0, typed_entries: opened,
                    table_reads: TypedEntries::join(Some(reads), opened), ..Binding::default()
                };
                (at, width, binding)
            }).collect();
            let mut scopes = Vec::new();
            w.hosts.iter().for_each(|(h, _)| scopes.push(h.clean_tables.begin(true)));
            for (at, width, binding) in tables {
                let known = binding.table_reads.map(|r| r.list());
                for ((h, heap), mode) in w.hosts.iter().zip([Mode::Floor, Mode::Declared]) {
                    FORCED.set(Some(mode));
                    let root = [Some(Root::Table(heap.clone(), at))];
                    h.remirror_tables(&root, Some(&binding));
                    h.materialize_typed_buffers(&root, Some(&binding), Some(heap));
                }
                FORCED.set(None);
                let known = known.unwrap_or_else(|| (0..width).map(|n| (0, n)).collect());
                for i in known.into_iter().filter(|&(_, n)| n < width.max(16)).map(|(_, n)| at + n).filter(|&i| i < SLOTS) {
                    let [a, b] = [w.slot(0, i), w.slot(1, i)];
                    let record = w.hosts[0].0.entry_record(&w.hosts[0].1, i);
                    let gone = record == [0; 12] || crate::descriptor::view_records().get(record).is_err();
                    let nothing = |s: &Slot| s.entry.is_none_or(|e| e == (None, 0));
                    // As in the test above: a view that is gone shows nothing or what the slot showed before.
                    if (gone || a.unmapped || b.unmapped) && (nothing(&a) || nothing(&b)) || a.pending.is_some() && a.pending == b.pending {
                        continue;
                    }
                    let shown = |s: &Slot| (s.entry, s.words, s.stamp.map(|s| s.0));
                    assert!(shown(&a) == shown(&b), "seed {seed} step {step}, entry {} of {width}:\n{a:x?}\n{b:x?}", i - at);
                    named += 1;
                }
                if let Some(i) = binding.typed_entries.filter(|_| binding.typed_buffers).and_then(|_| w.left_without(1, &binding, at)) {
                    panic!("seed {seed} step {step}: entry {} of {width} is opened as typed and has no texture: {:x?}", i - at, w.slot(1, i));
                }
                typed += usize::from(binding.typed_buffers);
            }
            drop(scopes);
        }
        w.keys.iter().for_each(|&key| crate::descriptor::forget(key));
    }
    assert!(named > 100_000 && typed > 10_000 && heaps > 20, "too little happened: {named} entries, {typed} programs with typed buffers, {heaps} heaps");
}

/// `BAREMETAL_MIRROR_KEEP` and `BAREMETAL_DISJOINT_SLOTS` together: in this world a host without the quick run wrote a
/// slot again that the other kept, and the two differed by the signature alone.
#[test]
fn both_ways_to_keep_a_slot_leave_every_slot_as_it_was() {
    let mut w = World::new(0x3c6e_f372_fe94_f82b, &[(PrepMode::On, 0), (PrepMode::Off, 0)], true);
    w.live(800).unwrap_or_else(|e| panic!("{e}"));
}

/// A program with computed indices gives an entry the texture of the record the title has there now.
/// The record it was mirrored from, put back, shows its own view again.
#[test]
fn an_entry_written_twice_since_a_table_shows_its_own_view() {
    let mut w = World::new(5, &[(PrepMode::On, 0)], false);
    let (h, heap) = &w.hosts[0];
    h.backend.capture_details.set(true);
    let pool = PoolInfo { id: 9, base: BASE + 0x9000_0000, len: 1 << 20, memory_entry: None };
    h.memory.mapped(AT as usize, pool.len, &pool, 0);
    let view = |page: u64, format: u32| {
        let (mut res, mut d) = ([0u32; 14], [0u32; 16]);
        let address = AT + page * PAGE;
        res[0] = 1;
        (d[0], d[1], d[6], d[10], d[11]) = (format, 1, 16, address as u32, (address >> 32) as u32);
        View::Placed(false, res, d)
    };
    let at = w.records[3 * 8..].as_mut_ptr();
    // SAFETY: a record's bytes in the heap the test holds.
    let bytes = || unsafe { at.cast::<[u8; 12]>().read_volatile() };
    let root = |first| [Some(Root::Table(heap.clone(), first))];
    let table = Binding { table_entries: vec![(0, 4)], ..Binding::default() };
    let shown = || (heap.heap.borrow()[&3].0, h.backend.details.borrow()[&(std::ptr::from_ref(&heap.heap) as usize, 3)]);
    crate::descriptor::record(at as u64, view(1, 41));
    let first = bytes();
    h.remirror_tables(&root(0), Some(&table));
    assert_eq!(shown(), (pool.base + PAGE as usize, EntryDetail::Buffer(None)));
    crate::descriptor::record(at as u64, view(2, 10));
    let computed = Binding { typed_buffers: true, heap_typed_buffers: true, ..table.clone() };
    h.materialize_typed_buffers(&root(100), Some(&computed), Some(heap));
    assert_eq!(shown(), (pool.base + 2 * PAGE as usize, EntryDetail::Buffer(Some((Format::Rgba16Float, false)))));
    // SAFETY: as above.
    unsafe { at.cast::<[u8; 12]>().write_volatile(first) };
    let typed = Binding { typed_buffers: true, ..table };
    h.remirror_tables(&root(0), Some(&typed));
    h.materialize_typed_buffers(&root(0), Some(&typed), Some(heap));
    assert_eq!(shown(), (pool.base + PAGE as usize, EntryDetail::Buffer(Some((Format::R32Float, false)))));
}

/// `entry,quick`: a structured view that a program opens as typed keeps a snapshot with its texture,
/// so each later table that shows it writes that one again. The view beside it gets neither.
#[test]
fn a_structured_view_opened_as_typed_keeps_its_texture() {
    for mode in [PrepMode::On, PrepMode::Off, PrepMode::Verify] {
        let mut w = World::new(7, &[(mode, 0)], false);
        let (h, heap) = &mut w.hosts[0];
        h.typed_rule = Rule::of(Some("entry,quick"));
        h.replay_in_run = true;
        let pool = PoolInfo { id: 9, base: BASE + 0x9000_0000, len: 1 << 20, memory_entry: None };
        h.memory.mapped(AT as usize, pool.len, &pool, 0);
        let start = w.records.as_mut_ptr() as u64;
        let slot = |n: usize| start + n as u64 * 32;
        for n in 0..2u32 {
            let (mut res, mut d) = ([0u32; 14], [0u32; 16]);
            let address = AT + u64::from(n) * PAGE;
            res[0] = 1;
            (d[1], d[6], d[7], d[10], d[11]) = (1, 16, 4, address as u32, (address >> 32) as u32);
            crate::descriptor::record(slot(n as usize), View::Placed(false, res, d));
        }
        let mut opens = TypedEntries::default();
        assert!(opens.add(0, 1));
        let program = Binding { typed_buffers: true, typed_entries: Some(opens), table_entries: vec![(0, 2)], ..Binding::default() };
        for first in (0..60).step_by(2) {
            // SAFETY: two records' bytes, copied inside the heap the test holds, as the title copies them.
            unsafe { std::ptr::copy(slot(0) as *const u8, slot(first) as *mut u8, 64) };
            let root = [Some(Root::Table(heap.clone(), first))];
            h.remirror_tables(&root, Some(&program));
            h.materialize_typed_buffers(&root, Some(&program), Some(heap));
            let marks = heap.typed_pending.borrow();
            assert_eq!((marks.contains(first), marks.contains(first + 1)), (true, false), "{mode:?} {first}");
        }
        assert_eq!((h.typed_views(), h.backend.replays.get()), (30, 29), "{mode:?}");
    }
}

/// `BAREMETAL_TYPED_VIEWS=entry` and `entry,quick`: fewer textures, and none that a program opens is
/// missing.
#[test]
fn a_program_finds_every_entry_it_opens_as_typed_with_its_texture() {
    use PrepMode::{Off, On};
    let worlds = std::env::var("BAREMETAL_TABLE_WORLDS").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(4);
    // Each with the mirrors kept as the environment has it and as the phone has it (`BAREMETAL_REMIRROR=ranges`).
    for (n, ranges) in (1..=worlds).flat_map(|n| [(n, false), (n, true)]) {
        let seed = n.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut w = World::new(seed, &[(On, 0), (On, 0), (Off, 0), (On, 0), (Off, 0), (PrepMode::Verify, 0)], n % 2 == 0);
        w.by_entry = true;
        let rules = [None, Some("entry"), Some("entry"), Some("entry,quick"), Some("entry,quick"), Some("entry,quick")];
        for ((h, _), rule) in w.hosts.iter_mut().zip(rules) {
            h.backend.capture_details.set(true);
            h.replay_in_run = true;
            h.typed_rule = Rule::of(rule);
            if ranges {
                h.buffer_follow = buffer_epoch::Mode::Ranges;
            }
        }
        w.live(1500).unwrap_or_else(|e| panic!("seed {seed:x}, ranges {ranges}: {e}"));
        let made: Vec<_> = w.hosts.iter().map(|(h, _)| h.typed_views()).collect();
        assert!(made[0] > 5_000 && made[1..].iter().all(|&n| n > 500 && n * 2 < made[0]), "textures of each host: {made:?}");
        // Structured views that only get a mark take the quick path, which says itself what it does.
        let quick: Vec<_> = w.hosts.iter().map(|(h, _)| h.quick_mirrored.get()).collect();
        assert!(quick[3] > quick[1] + 1_000, "views on the quick path of each host: {quick:?}");
        assert_eq!(w.hosts[5].0.quick_run.differences(), 0);
    }
}
