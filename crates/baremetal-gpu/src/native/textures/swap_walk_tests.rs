//! What running work meets in lives of a careful title, which writes or unmaps memory only once no
//! running work reads the texture in it, as its fences make sure on the console. The model is that of
//! `swap_order_tests.rs`, beside held covered copies, shared copies, and tables.
//!
//! Known to fail here and not tested: a copy two mappings share goes with the first one's memory, and
//! the second one's work is without it for a submission; a write through the second mapping is found by
//! the scanner only; a texture the budget shrank is whole at once for work that names it, under other
//! work that reads its small copy at an index the host does not see ([`Title::restore_for_work`]).

use super::*;
use crate::native::textures::kept::Kept;

const BLOCK: usize = 1 << 19;
const OVER: usize = BLOCK / 8 * 3;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// 512 texels a side, ten levels.
    Large,
    /// 64 texels a side, seven levels.
    Small,
    /// 256 texels a side, one level.
    Flat,
    /// A colour table of 13 texels.
    Table,
}

impl Kind {
    fn of(self) -> (u32, u32, u32) {
        match self {
            Kind::Large => (512, 512, 10),
            Kind::Small => (64, 64, 7),
            Kind::Flat => (256, 256, 1),
            Kind::Table => (13, 1, 1),
        }
    }
    fn layout(self) -> Layout {
        let (width, height, mips) = self.of();
        let table = self == Kind::Table;
        Layout::new(&Desc {
            dimension: Dimension::Tex2d,
            width,
            height,
            depth: 1,
            mips,
            element_bytes: if table { 4 } else { 16 },
            block: if table { 1 } else { 4 },
            samples: 1,
            swizzle: if table { Swizzle::LINEAR } else { Swizzle::SW_4KB_S },
        })
        .unwrap()
    }
}

struct Reads {
    entry: usize,
    /// What it should see.
    want: u8,
    /// What the entry showed when the work was committed.
    had: u8,
}

struct Job {
    serial: u64,
    has: HashSet<usize>,
    reads: Vec<Reads>,
}

struct Rig {
    t: Title<Recording>,
    set: Set,
    heap_set: HeapSet,
    heap_every: u64,
    pool: PoolInfo,
    memory: Vec<u8>,
    heap: Rc<NativeHeap<Recording>>,
    records: Vec<[u32; 8]>,
    keys: Vec<usize>,
    kinds: Vec<Kind>,
    blocks: usize,
    running: Vec<Job>,
    next: u64,
    /// Entry, what was wrong, and what the work should have seen: each once per piece of work.
    faults: Vec<(u64, usize, &'static str)>,
    seen: HashSet<(u64, usize, &'static str)>,
    _retained: Box<dyn std::any::Any>,
}

impl Rig {
    fn new(blocks: usize, entries: usize, on: bool) -> Self {
        let _retained = Box::new(retained::force(false));
        take_all_notes();
        let memory = vec![0x11u8; 2 * blocks * BLOCK];
        let pool = PoolInfo { id: 1, base: memory.as_ptr() as usize, len: memory.len(), memory_entry: None };
        let pools = Arc::new(PoolTable::default());
        pools.pool_created(&pool);
        // Mapped twice: block `b` is at `b` and at `blocks + b`.
        pools.mapped(pool.base, blocks * BLOCK, &pool, 0);
        pools.mapped(pool.base + blocks * BLOCK, blocks * BLOCK, &pool, 0);
        let mut t = Title::new(Recording::default(), pools);
        t.covered_clear = true;
        t.marks = marks::Marks::new(true);
        t.incoming.fill_first = true;
        t.incoming.swap.on = on;
        t.incoming.swap.limit = Duration::from_secs(3600);
        t.kept = Kept::new(16 << 10);
        t.kept.hold = 128 << 20;
        t.host.backend.keep_steps.set(true);
        t.host.backend.ahead.set(true);
        t.gpu_epoch = 1;
        let set = Set::of(&t);
        let records = vec![[0u32; 8]; entries];
        let heap = t.host.heap(HeapKind::Resource, records.as_ptr() as u64, records.len()).unwrap();
        Self {
            t,
            set,
            heap_set: HeapSet::default(),
            heap_every: 500,
            pool,
            memory,
            heap,
            records,
            keys: vec![0; entries],
            kinds: vec![Kind::Table; entries],
            blocks,
            running: Vec::new(),
            next: 1,
            faults: Vec::new(),
            seen: HashSet::new(),
            _retained,
        }
    }

    /// Where the second mapping has byte `at` of the first.
    fn second(&self, at: usize) -> usize {
        at + self.blocks * BLOCK
    }

    /// The title's store engine fills `size` bytes at `at` of the pool: both mappings see them, and the
    /// host hears of the one it wrote through.
    fn fill(&mut self, at: usize, size: usize, value: u8, noted: bool) {
        for at in [at, self.second(at)] {
            self.memory[at..at + size].fill(value);
        }
        if noted {
            marks::note(self.pool.base + at, size);
        }
    }

    /// The title makes a view of `kind` at `at` and writes it into `entry`.
    fn place(&mut self, entry: usize, at: usize, kind: Kind) {
        let (width, height, _) = kind.of();
        let layout = kind.layout();
        let address = (self.pool.base + at) as u64;
        let key = placed_key(address, &[width; 14]);
        let info = TextureInfo {
            dimension: Dimension::Tex2d,
            format: if kind == Kind::Table { 28 } else { 98 },
            width,
            height,
            depth_or_layers: 1,
            flags: 0,
            size: layout.size as usize,
            layout,
            memory: address as *const u8,
        };
        self.t.placed_view(address, key, self.pool.id, info, true);
        (self.keys[entry], self.kinds[entry]) = (key, kind);
        let record = self.records[entry].as_ptr() as u64;
        crate::descriptor::create_srv(std::ptr::null(), key as _, std::ptr::null(), record);
        assert!(self.t.host.mirror(record).unwrap());
    }

    fn map(&self, from: usize, to: usize) {
        let at = |b: usize| if b >= self.blocks * BLOCK { b - self.blocks * BLOCK } else { b };
        self.t.host.memory().mapped(self.pool.base + from, to - from, &self.pool, at(from));
    }

    fn unmap(&self, from: usize, to: usize) {
        self.t.host.memory().unmapped(self.pool.base + from, to - from);
    }

    fn shown(&self, entry: usize) -> Option<usize> {
        self.heap.heap.borrow().get(&entry).filter(|e| e.1 == u32::MAX).map(|e| e.0)
    }

    /// The first texel of the coarsest level of a host texture: 0 for one that is not filled.
    fn picture(&self, texture: Option<usize>) -> u8 {
        let texels = self.t.host.backend.texels.borrow();
        texture.and_then(|t| (0..16).rev().find_map(|m| texels.get(&(t, m, 0)))).map_or(0, |t| t[0])
    }

    fn see(&self, entry: usize) -> u8 {
        self.picture(self.shown(entry))
    }

    /// What running work reads now through the entries it has.
    fn look(&mut self) {
        let mut found = Vec::new();
        for job in &self.running {
            for r in &job.reads {
                let shown = self.shown(r.entry);
                let sees = self.picture(shown);
                let what = match shown {
                    None => "an empty entry",
                    Some(t) if !job.has.contains(&t) => "a texture that is not resident for it",
                    Some(_) if sees == 0 => "a texture that is not filled",
                    Some(_) if sees != r.want && sees == r.had => continue,
                    Some(_) if sees != r.want => "another picture",
                    _ => continue,
                };
                found.push((job.serial, r.entry, what));
            }
        }
        for f in found {
            if self.seen.insert(f) {
                self.faults.push(f);
            }
        }
    }

    fn marks_of(&self) {
        let done = self.running.iter().map(|r| r.serial).min().unwrap_or(self.next);
        self.t.host.backend.work.set(Some((self.next, done)));
    }

    /// A submission `ms` after the last one. Its work reads the entries `named` through indices the host
    /// sees and `hidden` through others, and is to see the pictures given.
    fn submit(&mut self, ms: u64, named: &[(usize, u8)], hidden: &[(usize, u8)]) {
        self.look();
        self.set.ms.set(self.set.ms.get() + ms);
        self.marks_of();
        let mut keys: Vec<usize> = named.iter().map(|&(e, _)| self.t.owner_of(self.keys[e])).collect();
        keys.sort_unstable();
        keys.dedup();
        for &key in &keys {
            let last = self.t.heap_read.get(&key).copied();
            self.t.restore_for_work(key, last);
            if let Some(t) = self.t.textures.get_mut(&key) {
                t.used = self.t.budget.serial;
            }
        }
        submit(&mut self.t, &keys);
        // The scanner of the process runs beside the test: what it finds, and when, is no part of this.
        let all: Vec<usize> = self.t.textures.keys().copied().collect();
        watch(|s| all.iter().for_each(|&k| s.released(k)));
        self.look();
        // The host's own books of what work in flight names.
        self.t.gpu_epoch += 1;
        let epoch = self.t.gpu_epoch;
        for key in &keys {
            if let Some(t) = self.t.textures.get_mut(key) {
                t.last_named_epoch = epoch;
            }
        }
        self.set.commit();
        if self.set.ms.get() >= self.heap_set.at + self.heap_every {
            self.heap_set.inside = (0..self.keys.len()).filter_map(|e| self.shown(e)).collect();
            self.heap_set.at = self.set.ms.get();
        }
        let mut has = self.set.inside.borrow().clone();
        has.extend(self.heap_set.inside.iter().copied());
        has.extend(named.iter().filter_map(|&(e, _)| self.shown(e)));
        let reads = named.iter().chain(hidden).map(|&(entry, want)| Reads { entry, want, had: self.see(entry) }).collect();
        self.running.push(Job { serial: self.next, has, reads });
        self.next += 1;
        self.look();
        self.marks_of();
    }

    /// The GPU is `behind` submissions behind now.
    fn finish(&mut self, behind: usize) {
        self.look();
        while self.running.len() > behind {
            self.running.remove(0);
        }
        // `retire_gpu_epochs`: one epoch for each submission here.
        self.t.retired_epoch = self.running.first().map_or(self.t.gpu_epoch, |r| self.t.gpu_epoch - (self.next - r.serial));
        self.marks_of();
    }

    fn dropped(&self, entry: usize) -> usize {
        self.t.textures[&self.t.owner_of(self.keys[entry])].dropped
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        for &key in &self.keys {
            self.t.host.release_resource(key);
            self.t.texture_released(key);
            crate::descriptor::forget(key);
        }
    }
}

/// The world brings in more new contents with one picture than a sync reads (`READ_AGAIN`, 16 MiB): the work
/// that names them is committed, and those left are read for the next submission, under that work.
#[test]
fn contents_read_too_late_are_not_missing_for_the_work_that_wanted_them() {
    let mut seen = Vec::new();
    for on in [false, true] {
        const N: usize = 72;
        let mut r = Rig::new(N, N, on);
        for i in 0..N {
            r.fill(i * BLOCK, BLOCK, 0x22, true);
            r.place(i, i * BLOCK, Kind::Large);
        }
        let old: Vec<_> = (0..N).map(|i| (i, 0x22)).collect();
        for _ in 0..80 {
            r.submit(15, &old, &[]);
            r.finish(3);
        }
        r.finish(0);
        assert!(r.faults.is_empty(), "{:?}", r.faults);
        // The next textures come into their blocks, and views of them are made.
        for i in 0..N {
            r.fill(i * BLOCK, BLOCK, 0x44, true);
            r.place(i, i * BLOCK, Kind::Large);
        }
        let new: Vec<_> = (0..N).map(|i| (i, 0x44)).collect();
        for _ in 0..6 {
            r.submit(15, &new, &[]);
            r.finish(3);
        }
        assert!((0..N).all(|i| r.see(i) == 0x44));
        let first = r.running.first().map(|j| j.serial);
        let tally = r.t.incoming.swap.tally;
        seen.push((r.faults.len(), r.faults.first().copied(), first, tally.other, tally.other_named));
    }
    assert_eq!(seen[1].0, 0, "entries that running work found without a resident texture: off {:?}; on {:?}", seen[0], seen[1]);
}

/// The title fills a block with its own stores after it made the view, and the host finds that later (a look
/// or the scanner): the work in flight named the new contents.
#[test]
fn contents_found_late_are_not_missing_for_the_work_that_wanted_them() {
    let mut seen = Vec::new();
    for kind in [Kind::Large, Kind::Flat, Kind::Table] {
        let mut r = Rig::new(1, 1, true);
        r.fill(0, BLOCK, 0x22, true);
        r.place(0, 0, kind);
        for _ in 0..80 {
            r.submit(15, &[(0, 0x22)], &[]);
            r.finish(3);
        }
        r.finish(0);
        // Nobody hears of these bytes.
        r.fill(0, BLOCK, 0x44, false);
        for _ in 0..6 {
            r.submit(15, &[(0, 0x44)], &[]);
            r.finish(3);
        }
        let key = r.keys[0];
        // The scanner comes round.
        r.finish(3);
        r.marks_of();
        watch(|w| w.dirty.insert(key));
        let now = std::mem::take(&mut r.faults);
        assert!(now.is_empty(), "{now:?}");
        r.submit(15, &[(0, 0x44)], &[]);
        assert_eq!(r.see(0), 0x44, "{kind:?}");
        seen.push((kind, r.faults.clone()));
    }
    assert!(seen.iter().all(|s| s.1.is_empty()), "what running work met (submission, entry): {seen:?}");
}

/// The same with one finer level than there was: the coarser ones go into the copy that running work
/// reads, and only the finer one waits.
#[test]
fn finer_contents_found_late_are_not_missing_for_the_work_that_wanted_them() {
    let mut r = Rig::new(1, 1, true);
    let finest = kept_end(&Kind::Large.layout(), 1);
    r.fill(0, BLOCK, 0x22, true);
    r.unmap(finest, BLOCK);
    r.place(0, 0, Kind::Large);
    for _ in 0..80 {
        r.submit(15, &[(0, 0x22)], &[]);
        r.finish(3);
    }
    r.finish(0);
    assert_eq!(r.dropped(0), 1);
    r.fill(0, BLOCK, 0x44, false);
    r.submit(15, &[(0, 0x44)], &[]);
    r.map(finest, BLOCK);
    let key = r.keys[0];
    watch(|w| w.dirty.insert(key));
    r.submit(15, &[(0, 0x44)], &[]);
    assert_eq!((r.see(0), r.dropped(0)), (0x44, 1));
    r.finish(1);
    r.submit(15, &[(0, 0x44)], &[]);
    r.finish(0);
    r.submit(15, &[(0, 0x44)], &[]);
    assert_eq!((r.see(0), r.dropped(0)), (0x44, 0));
    assert!(r.faults.is_empty(), "{:?}", r.faults);
}

/// Three pictures at three a second are a second of work in flight: the turn has not come when `LIMIT` ends
/// the wait, though the mark is there and the wait would end by itself.
#[test]
fn the_limit_does_not_end_a_wait_that_ends_by_itself() {
    let mut r = Rig::new(1, 1, true);
    r.t.incoming.swap.limit = LIMIT;
    let kept_from = kept_end(&Kind::Large.layout(), 1);
    r.fill(0, BLOCK, 0x22, true);
    r.unmap(0, kept_from.min(BLOCK));
    r.map(0, kept_from);
    r.unmap(kept_from, BLOCK);
    r.place(0, 0, Kind::Large);
    for _ in 0..80 {
        r.submit(15, &[(0, 0x22)], &[]);
        r.finish(3);
    }
    assert_eq!(r.dropped(0), 1);
    r.map(kept_from, BLOCK);
    // 17 submissions a picture, three pictures a second, and the GPU three pictures behind.
    let start = Instant::now();
    let mut n = 0;
    while r.dropped(0) > 0 {
        r.submit(20, &[], &[(0, 0x22)]);
        r.finish(51);
        std::thread::sleep(Duration::from_millis(20));
        n += 1;
        assert!(n < 200, "never whole");
    }
    r.look();
    let t = r.t.incoming.swap.tally;
    assert!(r.faults.is_empty(), "{} pieces of running work without the texture; whole after {n} submissions, {} ms; at the limit {}, waited {}", r.faults.len(), start.elapsed().as_millis(), t.at_limit, t.waited);
}

/// A held covered copy is made small while the textures that wait fill their room.
#[test]
fn a_held_copy_made_small_waits_though_others_fill_the_room() {
    let mut seen = Vec::new();
    for full in [false, true] {
        let mut r = Rig::new(4, 8, true);
        // Room for one held whole.
        r.t.kept.hold = 1 << 20;
        for i in 0..4 {
            r.fill(i * BLOCK, BLOCK, 0x21 + i as u8, true);
            r.place(i, i * BLOCK, Kind::Large);
        }
        for _ in 0..80 {
            r.submit(15, &[(0, 0x21), (1, 0x22), (2, 0x23), (3, 0x24)], &[]);
            r.finish(3);
        }
        r.finish(0);
        if full {
            // Another texture waits for its turn and has the room.
            let key = r.keys[3];
            assert!(r.t.shrink(key) > 0);
            r.submit(15, &[], &[]);
            r.finish(0);
            r.t.incoming.swap.most = 300_000;
        }
        // Work goes on that reads the first three through indices the host does not see.
        let hidden = [(0, 0x21), (1, 0x22), (2, 0x23)];
        for _ in 0..90 {
            r.submit(15, &[], &hidden);
            r.finish(20);
        }
        if full {
            // It goes on waiting: the work of before does not end here.
            r.t.restore_shrunk(r.keys[3]);
            r.submit(15, &[], &hidden);
            assert_eq!(r.t.incoming.swap.held().0, 1);
        }
        for i in 0..3 {
            r.fill(i * BLOCK + OVER, Kind::Small.layout().size as usize, 0x77, true);
            r.place(4 + i, i * BLOCK + OVER, Kind::Small);
        }
        for _ in 0..200 {
            r.submit(15, &[], &hidden);
            r.finish(20);
        }
        assert!(r.t.kept.cuts() > 0, "some were made small: {} held, {} bytes", r.t.kept.len(), r.t.kept.bytes());
        seen.push((r.t.incoming.swap.tally.at_limit, r.faults.len(), r.faults.first().copied()));
    }
    assert_eq!((seen[0].1, seen[1].1), (0, 0), "running work without its texture: room {:?}; no room {:?}", seen[0], seen[1]);
}

#[derive(Default, Clone, Debug)]
struct Sum {
    met: HashMap<&'static str, usize>,
    first: Option<(u64, usize, &'static str)>,
    late: usize,
    work: usize,
    left: usize,
    coarse: usize,
    tally: Tally,
    cuts: usize,
    shared: usize,
}

/// What the title has in one block, by where its views are.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Holds {
    /// One large texture, seen through the first mapping, the second, or both.
    Large,
    /// A small one placed over the middle of the large one.
    Small,
}

/// What the title is going to do with a block once no work reads it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Plan {
    Large,
    Small,
    Unmap,
    Map,
    Flat,
    Table,
}

/// Which parts are on.
#[derive(Clone, Copy, Debug)]
struct Parts {
    on: bool,
    /// Pieces of work in flight, at most.
    behind: usize,
    /// The title fills blocks with its own stores after it made the view.
    silent: bool,
    /// Work goes on reading covered textures through indices the host does not see.
    strays: bool,
}

/// A careful title over `BLOCKS` blocks, with every part of the texture code on.
fn walk(seed: u64, steps: usize, p: Parts) -> Sum {
    const BLOCKS: usize = 12;
    const TABLE_AT: usize = 0x70000;
    const FLAT_AT: usize = 0x60000;
    // Entries of a block: the large one, the same through the second mapping, the small one over it, a
    // flat one, a table.
    const ALL: usize = 5;
    let large = Kind::Large.layout();
    let (size, finest, small) = (large.size as usize, kept_end(&large, 1), Kind::Small.layout().size as usize);
    let mut r = Rig::new(BLOCKS, ALL * BLOCKS, p.on);
    r.t.kept.hold = 3 << 20;
    let mut dice = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut value = 0x20u8;
    let mut next = |v: &mut u8| {
        *v = *v % 0xf0 + 1;
        *v
    };
    let mut large_is = [0u8; BLOCKS];
    let mut small_is = [0u8; BLOCKS];
    let (mut flat_is, mut table_is) = ([0u8; BLOCKS], [0u8; BLOCKS]);
    let mut holds = [Holds::Large; BLOCKS];
    // Which views of the large one the title uses, and whether its finest level is mapped.
    let mut views = [[true, false]; BLOCKS];
    let mut whole = [true; BLOCKS];
    let mut sum = Sum::default();
    let (mut plans, mut table_at) = ([None::<Plan>; BLOCKS], 0);
    for b in 0..BLOCKS {
        large_is[b] = next(&mut value);
        flat_is[b] = next(&mut value);
        table_is[b] = next(&mut value);
        r.fill(b * BLOCK, size, large_is[b], true);
        r.fill(b * BLOCK + FLAT_AT, 1 << 16, flat_is[b], true);
        r.fill(b * BLOCK + TABLE_AT, 256, table_is[b], true);
        r.place(ALL * b, b * BLOCK, Kind::Large);
        r.place(ALL * b + 3, b * BLOCK + FLAT_AT, Kind::Flat);
        r.place(ALL * b + 4, b * BLOCK + TABLE_AT, Kind::Table);
    }
    r.finish(0);
    r.submit(600, &[], &[]);
    r.submit(15, &[], &[]);
    let quiet = 400;
    for step in 0..steps + quiet {
        let reads = |r: &Rig, e: usize| r.running.iter().any(|j| j.reads.iter().any(|x| x.entry == e && x.want != 0));
        // A table that is written for every picture, in a ring of four.
        if step < steps && step % 17 == 0 {
            let b = step / 17 % 4;
            if !reads(&r, ALL * b + 4) {
                table_is[b] = next(&mut value);
                r.fill(b * BLOCK + TABLE_AT, 256, table_is[b], step % 2 == 0);
                r.place(ALL * b + 4, b * BLOCK + TABLE_AT, Kind::Table);
                table_at = b;
            }
        }
        // The title stops using what it is going to change, and changes it once no work reads it.
        for _ in 0..if step < steps { dice.roll(3) } else { 0 } {
            let b = dice.roll(BLOCKS);
            let what = match dice.roll(12) {
                0..3 => Plan::Large,
                3 | 4 => Plan::Small,
                5 => Plan::Unmap,
                6 => Plan::Map,
                8 | 9 => Plan::Flat,
                10 if b >= 4 => Plan::Table,
                _ => continue,
            };
            if plans[b].is_none() {
                plans[b] = Some(what);
            }
        }
        for b in 0..BLOCKS {
            let Some(plan) = plans[b] else { continue };
            let e = ALL * b;
            let busy_large = reads(&r, e) || reads(&r, e + 1);
            let busy = busy_large || reads(&r, e + 2);
            let silent = p.silent && dice.roll(4) == 0;
            let waits = match plan {
                Plan::Large | Plan::Small => busy,
                Plan::Unmap => busy_large,
                Plan::Map => false,
                Plan::Flat => reads(&r, e + 3),
                Plan::Table => reads(&r, e + 4),
            };
            if waits {
                continue;
            }
            plans[b] = None;
            match plan {
                Plan::Large => {
                    if !whole[b] {
                        r.map(b * BLOCK, b * BLOCK + size);
                        r.map(r.second(b * BLOCK), r.second(b * BLOCK) + size);
                        whole[b] = true;
                    }
                    large_is[b] = next(&mut value);
                    if !silent {
                        r.fill(b * BLOCK, size, large_is[b], true);
                    }
                    views[b] = [[true, false], [false, true], [true, true], [true, true]][dice.roll(4)];
                    if views[b][0] {
                        r.place(e, b * BLOCK, Kind::Large);
                    }
                    if views[b][1] {
                        r.place(e + 1, r.second(b * BLOCK), Kind::Large);
                    }
                    if silent {
                        r.fill(b * BLOCK, size, large_is[b], false);
                    }
                    holds[b] = Holds::Large;
                }
                Plan::Small if whole[b] => {
                    small_is[b] = next(&mut value);
                    r.fill(b * BLOCK + OVER, small, small_is[b], true);
                    r.place(e + 2, b * BLOCK + OVER, Kind::Small);
                    holds[b] = Holds::Small;
                }
                Plan::Map if !whole[b] && holds[b] == Holds::Large => {
                    r.map(b * BLOCK + finest, b * BLOCK + size);
                    r.map(r.second(b * BLOCK) + finest, r.second(b * BLOCK) + size);
                    whole[b] = true;
                }
                Plan::Unmap if whole[b] && holds[b] == Holds::Large => {
                    r.unmap(b * BLOCK + finest, b * BLOCK + size);
                    r.unmap(r.second(b * BLOCK) + finest, r.second(b * BLOCK) + size);
                    whole[b] = false;
                }
                Plan::Flat => {
                    flat_is[b] = next(&mut value);
                    r.fill(b * BLOCK + FLAT_AT, 1 << 16, flat_is[b], !silent);
                    r.place(e + 3, b * BLOCK + FLAT_AT, Kind::Flat);
                }
                Plan::Table => {
                    table_is[b] = next(&mut value);
                    r.fill(b * BLOCK + TABLE_AT, 256, table_is[b], !silent);
                    r.place(e + 4, b * BLOCK + TABLE_AT, Kind::Table);
                }
                _ => {}
            }
        }
        let (mut named, mut hidden) = (Vec::new(), Vec::new());
        for b in 0..BLOCKS {
            for (i, used, is) in [
                (0, holds[b] == Holds::Large && views[b][0] && !matches!(plans[b], Some(Plan::Large | Plan::Small | Plan::Unmap)), large_is[b]),
                (1, holds[b] == Holds::Large && views[b][1] && !matches!(plans[b], Some(Plan::Large | Plan::Small | Plan::Unmap)), large_is[b]),
                (2, holds[b] == Holds::Small && !matches!(plans[b], Some(Plan::Large | Plan::Small)), small_is[b]),
                (3, plans[b] != Some(Plan::Flat), flat_is[b]),
                (4, plans[b] != Some(Plan::Table) && (b >= 4 || b == table_at), table_is[b]),
            ] {
                if used && dice.roll(3) == 0 {
                    if dice.roll(3) == 0 { &mut hidden } else { &mut named }.push((ALL * b + i, is));
                }
            }
            if p.strays && holds[b] == Holds::Small && dice.roll(3) == 0 {
                let i = usize::from(!views[b][0]);
                // It sees its last picture, which the host holds: `want` is what it had.
                let had = r.see(ALL * b + i);
                if had != 0 {
                    hidden.push((ALL * b + i, had));
                }
            }
        }
        r.submit(5 + dice.roll(20) as u64, &named, &hidden);
        let last = r.running.last().unwrap();
        sum.late += last.reads.iter().filter(|x| x.had != x.want).count();
        sum.work += last.reads.len();
        if step >= steps + quiet - 60 {
            r.finish(0);
        } else {
            let behind = dice.roll(p.behind) + 1;
            if r.running.len() > behind && dice.roll(3) == 0 {
                r.finish(behind);
            }
            if r.running.len() > p.behind {
                r.finish(p.behind);
            }
        }
        sum.cuts += r.t.kept.take_made_small() as usize;
        sum.shared += r.t.copies_of.len();
        // What nothing shows is gone.
        let mut alive: HashSet<usize> = (0..r.keys.len()).filter_map(|e| r.shown(e)).collect();
        alive.extend(r.t.textures.values().map(|t| *t.texture));
        alive.extend(r.t.incoming.swap.waiting.values().map(|w| *w.tex));
        r.t.host.backend.texels.borrow_mut().retain(|k, _| alive.contains(&k.0));
        r.t.host.backend.steps.borrow_mut().clear();
    }
    for b in 0..BLOCKS {
        let used = [
            (0, holds[b] == Holds::Large && views[b][0], large_is[b]),
            (1, holds[b] == Holds::Large && views[b][1], large_is[b]),
            (2, holds[b] == Holds::Small, small_is[b]),
            (3, true, flat_is[b]),
            (4, true, table_is[b]),
        ];
        for (i, _, is) in used.into_iter().filter(|u| u.1) {
            let e = ALL * b + i;
            sum.left += usize::from(r.see(e) != is);
            let floor = usize::from(i < 2 && !whole[b]);
            let t = r.t.textures.get(&r.t.owner_of(r.keys[e]));
            sum.coarse += usize::from(t.is_none_or(|t| t.dropped > floor));
        }
    }
    for f in &r.faults {
        *sum.met.entry(f.2).or_default() += 1;
    }
    sum.first = r.faults.first().copied();
    sum.tally = r.t.incoming.swap.tally;
    sum
}

const CAREFUL: Parts = Parts { on: true, behind: 51, silent: false, strays: false };

/// Whether running work met nothing wrong in the lives of `seeds`, and all entries showed what memory
/// holds at their end, whole.
fn clean(name: &str, p: Parts, seeds: u64) -> bool {
    let sums: Vec<Sum> = (1..=seeds).map(|seed| walk(seed, 600, p)).collect();
    let add = |f: fn(&Sum) -> usize| sums.iter().map(f).sum::<usize>();
    let met: Vec<_> = sums.iter().zip(1..).filter(|(s, _)| !s.met.is_empty()).map(|(s, seed)| (seed, s.first, &s.met)).collect();
    println!(
        "{name}: reads {}, of them late {}, at the end wrong {} coarse {}; made small {}, shared {}, waited {}, in place {}, others {}; met {met:?}",
        add(|s| s.work), add(|s| s.late), add(|s| s.left), add(|s| s.coarse), add(|s| s.cuts), add(|s| s.shared),
        add(|s| s.tally.waited as usize), add(|s| s.tally.in_place as usize), add(|s| s.tally.other as usize)
    );
    met.is_empty() && add(|s| s.left + s.coarse) == 0
}

/// Running work never loses a texture, no entry is empty, and in the end all of them show what memory
/// holds, whole.
#[test]
fn a_careful_titles_work_never_loses_its_textures() {
    let all = Parts { silent: true, strays: true, ..CAREFUL };
    assert!(!clean("off", Parts { on: false, ..all }, 2));
    assert!(clean("plain", CAREFUL, 6));
    assert!(clean("all", all, 12));
}

/// The title clears the memory of a texture that is shown, or gets fresh pages for it, before it fills it
/// again: the picture stays for a while (`ZEROS_HOLD`), however its last change was shown.
#[test]
fn zeros_wait_after_a_level_that_was_written_in_place() {
    let mut black = Vec::new();
    for finer_only in [false, true] {
        let mut r = Rig::new(1, 1, true);
        r.fill(0, BLOCK, 0x22, true);
        r.place(0, 0, Kind::Large);
        for _ in 0..80 {
            r.submit(15, &[(0, 0x22)], &[]);
            r.finish(3);
        }
        let from = if finer_only { kept_end(&Kind::Large.layout(), 1) } else { 0 };
        r.fill(from, BLOCK - from, 0x44, true);
        for _ in 0..6 {
            r.submit(15, &[(0, 0x44)], &[]);
            r.finish(3);
        }
        r.fill(0, BLOCK, 0, true);
        let mut n = 0;
        while r.see(0) != 0 && n < 100 {
            r.submit(15, &[(0, 0)], &[]);
            r.finish(3);
            n += 1;
        }
        black.push((finer_only, r.t.incoming.swap.tally.in_place, n));
    }
    assert!(black.iter().all(|b| b.2 > 20), "(only the finest level written, times in place, black after submissions): {black:?}");
}

/// A finer copy waits when the next contents are written and its time is over: the submission that names
/// them is not to be shown the finer copy of the last ones.
#[test]
fn the_limit_does_not_show_the_last_picture_to_work_that_wants_the_next() {
    let mut late = Vec::new();
    for over in [false, true] {
        let (mut w, _) = World::new(1, 512, 10, true, false);
        let key = w.keys[0];
        w.t.host.backend.work.set(None);
        assert!(w.t.shrink(key) > 0);
        w.t.sync_dirty();
        w.t.host.backend.work.set(Some((10, 5)));
        w.t.restore_shrunk(key);
        submit(&mut w.t, &[]);
        assert_eq!(w.t.incoming.swap.held().0, 1);
        if over {
            w.t.incoming.swap.limit = Duration::ZERO;
        }
        w.write(0, 0, 0x44);
        let mut n = 0;
        while n < 40 {
            w.t.host.backend.work.set(Some((11 + n, 5)));
            submit(&mut w.t, &[key]);
            if w.picture(w.shown(0, 0)) == 0x44 {
                break;
            }
            n += 1;
        }
        late.push((over, n));
    }
    assert!(late.iter().all(|l| l.1 == 0), "(time over, submissions shown the last contents): {late:?}");
}

/// A scene change brings more new contents than the set of the queues takes, and new work reads them
/// through indices the host does not see.
#[test]
fn a_scene_change_leaves_no_new_work_without_its_textures() {
    let mut met = Vec::new();
    // Large ones a submission: 110 and 670 MiB a second at 68 submissions.
    for rate in [5usize, 30] {
        const N: usize = 400;
        let mut r = Rig::new(N, N, true);
        for i in 0..N {
            r.fill(i * BLOCK, BLOCK, 0x22, true);
            r.place(i, i * BLOCK, Kind::Large);
        }
        let all: Vec<_> = (0..N).map(|i| (i, 0x22)).collect();
        for _ in 0..80 {
            r.submit(15, &all, &[]);
            r.finish(3);
        }
        r.finish(0);
        let mut is = vec![0x22u8; N];
        let (mut reads, mut works) = (0, 0);
        for n in 0..136 {
            if n < 100 {
                for k in 0..rate {
                    let i = (n * rate + k) % N;
                    is[i] = is[i] % 0xf0 + 1;
                    r.fill(i * BLOCK, BLOCK, is[i], true);
                    r.place(i, i * BLOCK, Kind::Large);
                }
            }
            let had = r.faults.len();
            // Each piece of work reads a tenth of them at indices the host does not see.
            let some: Vec<_> = (0..N).filter(|i| (i * 7 + n) % 10 == 0).map(|i| (i, is[i])).collect();
            reads += some.len();
            r.submit(15, &[], &some);
            works += usize::from(r.faults.len() > had);
            r.finish(0);
        }
        met.push((rate, r.faults.len(), reads, works, r.t.incoming.swap.tally.not_resident));
    }
    assert!(met.iter().all(|m| m.1 == 0), "(new textures a submission, reads without the texture, of reads, pieces of work of 136, shown not resident) {met:?}");
}
