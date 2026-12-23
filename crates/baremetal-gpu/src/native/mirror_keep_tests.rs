//! `BAREMETAL_MIRROR_KEEP` against the rule it replaces: hosts told the same random life of a title show the same in
//! every slot after every table, whichever rule they follow, and what `verify` compares by itself is always the same.
use super::*;
use crate::descriptor::View;
use crate::native::list::Records;
use crate::native::live::Live;
use crate::native::regions::Regions;
use gone_runs::GoneRuns;
use mirror_keep::Compared;
use std::collections::HashSet;

const PAGE: u64 = 1 << 16;
/// The title's addresses the views lie at, and how many 64 KiB pages of them.
const AT: u64 = 0x6a_0000_0000;
const PAGES: u64 = 48;
/// Where the title maps memory no view shows.
const FAR: u64 = 0x7a_0000_0000;
const POOL_PAGES: u64 = 64;
/// Where the pools lie.
const BASE: usize = 0x3000_0000_0000;

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }
    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }
}

#[derive(Clone, Copy)]
struct Setup {
    seed: u64,
    steps: usize,
    /// `BAREMETAL_REMIRROR`, `STRICT_SAMPLED`, `SAMPLED_REPLAY`.
    follow: buffer_epoch::Mode,
    strict: bool,
    /// `BAREMETAL_POOL_PAIRS=pages`: views over runs of pages; `live`: which also follow what is mapped.
    runs: bool,
    live: bool,
    limit: usize,
    dense: bool,
    disjoint: bool,
    /// The title's threads edit the pool table while a table is read.
    race: bool,
    /// `BAREMETAL_ENTRY_CACHE=1`.
    entries: bool,
}

const PHONE: Setup = Setup {
    seed: 0x243f_6a88_85a3_08d3,
    steps: 1500,
    follow: buffer_epoch::Mode::Ranges,
    strict: true,
    runs: true,
    live: false,
    limit: 8192,
    dense: true,
    disjoint: false,
    race: false,
    entries: false,
};

struct Side {
    h: NativeHost<Recording>,
    heaps: RefCell<Vec<Rc<NativeHeap<Recording>>>>,
}

fn side(keep: PrepMode, s: &Setup) -> Side {
    let mut h = NativeHost::new(Recording::default());
    (h.dense_entries, h.record_loads, h.fast_buffers, h.cache_mirrors, h.table_clean) = (s.dense, true, true, true, true);
    (h.follow_pool_views, h.follow_changed, h.table_ranges) = (true, true, true);
    h.quick_buffer_cleanup = PrepMode::On;
    h.pool_map_signature = PrepMode::On;
    h.entry_mode.set(if s.entries { EntryMode::On } else { EntryMode::Off });
    h.buffer_follow = s.follow;
    (h.strict_sampled, h.sampled_replay, h.disjoint_slots) = (s.strict, s.strict, s.disjoint);
    h.mirror_keep = keep;
    h.mirror_cache_limit = s.limit;
    if s.runs {
        h.regions = Some(RefCell::new(Regions::new(0, RUN_IDLE)));
        h.gone_runs = RefCell::new(GoneRuns::new(true).configured(Some(std::ffi::OsStr::new("paced"))));
    }
    if s.live {
        h.live = Some(Arc::new(Live::new(1 << 26, true)));
        h.runs_by_mapping = true;
    }
    h.backend.capture_details.set(true);
    h.backend.work.set(Some((1, 0)));
    Side { h, heaps: RefCell::default() }
}

/// What a slot shows and what the host notes of it, with what one host made by itself by a name both have.
#[derive(Clone, Debug, PartialEq)]
struct Slot {
    entry: Entry,
    detail: Option<EntryDetail>,
    /// Whether the buffer over a pool it names holds the view, and is still there. Which of a gone run's buffer (until
    /// its steps are through, `gone_runs`) and the next run's it is, is any.
    names: Option<(bool, bool)>,
    /// It shows its view through a span the host has let go of since.
    gone: bool,
    /// The record it was written from, the resource that names, and whether what it names is still as it was.
    stamp: Option<([u8; 12], Option<usize>, bool)>,
    /// The record it waits with, and whether a table's check would pass it over still.
    pending: Option<([u8; 12], bool)>,
    shown: Option<usize>,
    title: Option<(u64, u64, bool)>,
    unmapped: bool,
    typed: (bool, bool),
    twins: [Option<usize>; 3],
    words: [u32; 11],
}

#[derive(Clone, Debug, PartialEq)]
enum Entry {
    Never,
    Null,
    /// A view shown through a span: its size, and the pool memory at each of its pages. Which of several spans over
    /// the same pages it is, is any (`NativeHost::span` takes the first its map gives).
    Span(u32, Vec<Option<usize>>),
    Plane(usize, usize),
    /// Memory of the host's own: a span's that the slot no longer follows.
    Host(u32),
    Is(usize, u32),
}

/// Two hosts' states of a slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Alike {
    Same,
    /// Not the same, where the old rule leaves open which: two hosts of it differ there too.
    Open,
    No,
}

impl Slot {
    /// Whether the host looked at `record` in this slot, and whether what it noted then still holds.
    fn saw(&self, record: [u8; 12]) -> Option<bool> {
        self.pending.map(|(r, current)| (r, current)).or(self.stamp.map(|(r, _, current)| (r, current))).filter(|s| s.0 == record).map(|s| s.1)
    }

    /// `record`: the slot's now. `shows`: whether a mirror of it writes the slot. `bound`: a table with the slot was just
    /// read. `open`: the hosts differed in the slot before, and could.
    fn alike(&self, other: &Slot, record: [u8; 12], shows: bool, bound: bool, open: bool) -> Alike {
        // The null view, or a part of a span that reads zeros: `NativeHost::span` looks whether the view's first page is
        // mapped only where the span it takes is of an older generation.
        let unmapped = |s: &Slot| match &s.entry {
            Entry::Null => s.unmapped,
            Entry::Span(_, pages) => pages[0].is_none(),
            _ => false,
        };
        // A typed buffer view still waits for a program that needs it (`materialize_typed_buffers`) in one of them.
        let waits = self.typed.0 || other.typed.0;
        let raw = |s: &Slot| Slot {
            typed: (false, false),
            gone: false,
            detail: s.detail.map(|d| if waits && matches!(d, EntryDetail::Buffer(_)) { EntryDetail::Buffer(None) } else { d }),
            ..s.clone()
        };
        match (self.saw(record), other.saw(record)) {
            _ if self == other => Alike::Same,
            _ if unmapped(self) && unmapped(other) || raw(self) == raw(other) => Alike::Open,
            // A record that names nothing now leaves the slot as it was, but for the odd clear. The kept rule may find a
            // view retired before the next edit of the pool table, and no later.
            _ if !shows && (!bound || open || other.stamp.is_none()) => Alike::Open,
            // Which slots no table shows a host mirrors again, for the title's pages under them, depends on what they show.
            (a, b) if a != b && !bound => Alike::Open,
            // With `REMIRROR=ranges` a slot keeps the span it shows while the view's own pages stay. Once the span is let
            // go, `refresh_spans` looks for such slots only when another span is made or changes.
            _ if (self.gone || other.gone) && !bound => Alike::Open,
            // Neither host has written the slot since they could differ in it.
            _ if open && self.stamp.is_none() && other.stamp.is_none() => Alike::Open,
            (a, _) if a != Some(true) && open => Alike::Open,
            _ if open && self.shown.is_some() && self.shown == other.shown => Alike::Open,
            // The mirror that makes a depth texture's writable twin moves the texture's version after its own stamp was
            // made: that host looks at the slot once more, the one that had the twin does not.
            (Some(false), Some(true)) if self.stamp.map(|(r, key, _)| (r, key, true)) == other.stamp && raw(&Slot { stamp: other.stamp, ..self.clone() }) == raw(other) => Alike::Open,
            _ => Alike::No,
        }
    }
}

fn slot(side: &Side, heap: &NativeHeap<Recording>, null: usize, planes: &HashMap<usize, (usize, usize)>, i: usize) -> Slot {
    let h = &side.h;
    let spanned = heap.spanned.borrow().get(&i).copied();
    let at = (&heap.heap as *const _ as usize, i);
    let names = h.backend.named.borrow().get(&at).map(|n| (n.wraps, n.alive.strong_count() != 0));
    let entry = match (heap.heap.borrow().get(&i).copied(), spanned) {
        (None, _) => Entry::Never,
        (Some((at, 0)), _) if at == null => Entry::Null,
        (Some((at, n)), Some(_)) => {
            let made = h.backend.span_pieces.borrow();
            let (base, pieces) = made.range(..=at).next_back().unwrap();
            let (from, page) = (at - base, PAGE as usize);
            let shows = |at: usize| pieces.iter().find(|p| (p.0..p.0 + p.2).contains(&at)).map(|p| p.1 + (at - p.0));
            let pages = (from / page..=(from + (n as usize).max(1) - 1) / page).map(|p| shows((p * page).max(from))).collect();
            Entry::Span(n, pages)
        }
        (Some((at, u32::MAX)), _) if planes.contains_key(&at) => Entry::Plane(planes[&at].0, planes[&at].1),
        (Some((_, n)), _) if names.is_some_and(|(wraps, _)| wraps.is_none()) => Entry::Host(n),
        (Some((at, n)), _) => Entry::Is(at, n),
    };
    let mut words = [0u32; 11];
    if let Some(p) = &*heap.addresses.borrow() {
        // SAFETY: the table has eight words a slot of the heap.
        words[..8].copy_from_slice(unsafe { std::slice::from_raw_parts(p.ptr().cast::<u32>().add(i * 8), 8) });
    }
    if let Some(p) = &*heap.strides.borrow() {
        for (k, base) in [0, baremetal_shader::emit::HEAP_VIEWS, baremetal_shader::emit::VIEW_KINDS].into_iter().enumerate() {
            if p.len() >= 4 * (base as usize + i + 1) {
                // SAFETY: inside the table, as just checked.
                words[8 + k] = unsafe { p.ptr().cast::<u32>().add(base as usize + i).read() };
            }
        }
    }
    let typed = heap.typed_pending.borrow();
    Slot {
        names: names.and_then(|(wraps, alive)| match (&entry, wraps) {
            (&Entry::Is(at, n), Some((start, len))) => Some((start <= at && at + n as usize <= start + len, alive)),
            _ => None,
        }),
        gone: matches!(entry, Entry::Span(..)) && spanned.is_some_and(|(key, version)| h.spans.borrow().get(&key).is_none_or(|s| s.version != version)),
        detail: h.backend.details.borrow().get(&at).copied().filter(|_| entry != Entry::Never),
        entry,
        stamp: heap.mirrored.borrow().get(&i).map(|s| {
            // A view with a counter names two objects, and its stamp no single one.
            let counts = matches!(crate::descriptor::view_records().get(s.record), Ok(View::Unordered(_, 1.., _)));
            let current = s.resources.map_or(!counts || s.epoch.get() == h.resources_epoch.get(), |(key, version)| h.resource_version(key) == version);
            (s.record, s.resources.map(|(key, _)| key), current)
        }),
        pending: heap.pending_mirror.borrow().get(&i).map(|p| (p.0, (p.1, p.2) == (h.memory.generation(), h.resources_epoch.get()))),
        shown: heap.shown(i),
        title: heap.title_views.borrow().get(&i).map(|&(addr, len, sig)| (addr, len, sig.is_some())),
        unmapped: heap.unmapped.borrow().contains_key(&i),
        typed: (typed.contains(i), typed.is_explicit(i)),
        twins: [&heap.twin_uavs, &heap.twin_srvs, &heap.depth_srvs].map(|m| m.borrow().get(&i).copied()),
        words,
    }
}

fn state(side: &Side) -> Vec<Vec<Slot>> {
    let null = side.h.null_view().unwrap().ptr() as usize;
    let planes: HashMap<usize, (usize, usize)> = side.h.twins.borrow().iter()
        .flat_map(|(&key, twin)| twin.iter().flat_map(move |t| t.planes.iter().enumerate().map(move |(n, p)| (*p.texture, (key, n)))))
        .collect();
    side.heaps.borrow().iter().map(|heap| (0..heap.count).map(|i| slot(side, heap, null, &planes, i)).collect()).collect()
}

/// One title, told to every host alike.
struct World {
    rng: Rng,
    s: Setup,
    sides: Rc<Vec<Side>>,
    records: Vec<Vec<u32>>,
    kinds: Vec<(HeapKind, usize)>,
    /// Views the title wrote, which it writes into other slots again.
    views: Vec<View>,
    samplers: Vec<View>,
    pools: Vec<PoolInfo>,
    next_pool: usize,
    next_texture: usize,
    keys: Keys,
    frame: u32,
    work: (u64, u64),
    /// The slots a host and the first one differ in where they may, by host, heap and slot.
    open: RefCell<HashSet<(usize, usize, usize)>>,
    /// The evicted textures each host asked for since they were evicted.
    asked: RefCell<Vec<HashSet<usize>>>,
    /// Slots of tables just read that were the same, and that could differ.
    bound: Cell<(u64, u64)>,
    /// The pool table's generation when views were last retired.
    retired: u64,
}

/// The objects of the title: their keys, unlike any other test's.
#[derive(Clone, Copy)]
struct Keys {
    buffers: [usize; 6],
    textures: [usize; 12],
    depths: [usize; 2],
    own: [usize; 2],
}

fn placed_buffer(rng: &mut Rng, address: u64) -> View {
    let (mut res, mut d) = ([0u32; 14], [0u32; 16]);
    res[0] = 1;
    (d[1], d[10], d[11]) = (1, address as u32, (address >> 32) as u32);
    let unordered = rng.one_in(3);
    let most = if rng.one_in(8) { 40_000 } else { 64 };
    let count = 1 + rng.below(most) as u32;
    let (at_count, at_stride) = if unordered { (4, 5) } else { (6, 7) };
    d[at_count] = count;
    match rng.below(3) {
        0 => d[8] = 1,
        1 => d[at_stride] = 4 << rng.below(3),
        _ => d[0] = [10, 28, 41][rng.below(3) as usize],
    }
    View::Placed(unordered, res, d)
}

fn placed_texture(rng: &mut Rng, address: u64) -> View {
    let (mut res, mut d) = ([0u32; 14], [0u32; 16]);
    (res[0], d[0], d[1], d[10], d[11]) = (3, 28, 4, address as u32, (address >> 32) as u32);
    let unordered = rng.one_in(4);
    if !unordered {
        (d[4], d[5]) = (rng.below(2) as u32, 1 + rng.below(3) as u32);
    }
    View::Placed(unordered, res, d)
}

fn object_buffer(rng: &mut Rng, key: usize) -> View {
    let mut d = [0u32; 10];
    let unordered = rng.one_in(3);
    let (at_first, at_count, at_stride) = if unordered { (2, 4, 5) } else { (4, 6, 7) };
    (d[1], d[at_first], d[at_count]) = (1, rng.below(8) as u32, 1 + rng.below(64) as u32);
    match rng.below(3) {
        0 => d[8] = 1,
        1 => d[at_stride] = 16,
        _ => d[0] = [10, 28, 41][rng.below(3) as usize],
    }
    match (unordered, rng.below(8)) {
        (_, 0) => View::Shader(key, None),
        (true, 1 | 2) => View::Unordered(key, key + 1, Some(d)),
        (true, _) => View::Unordered(key, 0, Some(d)),
        (false, _) => View::Shader(key, Some(d)),
    }
}

fn object_texture(rng: &mut Rng, key: usize) -> View {
    match rng.below(5) {
        0 => View::Shader(key, None),
        1 => View::Unordered(key, 0, Some([28, 4, rng.below(2) as u32, 0, 0, 0, 0, 0, 0, 0])),
        _ => View::Shader(key, Some([28, 4, 0, 0, rng.below(3) as u32, 1 + rng.below(4) as u32, 0, (rng.below(3) as f32 * 0.5).to_bits(), 0, 0])),
    }
}

fn depth_view(rng: &mut Rng, key: usize) -> View {
    if rng.one_in(3) {
        View::Unordered(key, 0, Some([41, 4, 0, 0, 0, 0, 0, 0, 0, 0]))
    } else {
        View::Shader(key, Some([[41, 40][rng.below(2) as usize], 4, 0, 0, 0, 1 + rng.below(2) as u32, 0, 0, 0, 0]))
    }
}

impl World {
    fn new(s: Setup, modes: &[PrepMode]) -> World {
        let kinds = vec![(HeapKind::Resource, 420), (HeapKind::Resource, 90), (HeapKind::Sampler, 40)];
        let base = 0x5100_0000_0000 + (s.seed as usize & 0xffff) * 0x1_0000_0000;
        let key = |group: usize, n: usize| base + group * 0x10_0000 + n * 0x100;
        let mut w = World {
            rng: Rng(s.seed | 1),
            s,
            sides: Rc::new(modes.iter().map(|&m| side(m, &s)).collect()),
            records: kinds.iter().map(|&(kind, n)| vec![0u32; n * if kind == HeapKind::Sampler { 4 } else { 8 }]).collect(),
            kinds,
            views: Vec::new(),
            samplers: Vec::new(),
            pools: Vec::new(),
            next_pool: 0,
            next_texture: 1000,
            keys: Keys {
                buffers: std::array::from_fn(|n| key(1, n)),
                textures: std::array::from_fn(|n| key(2, n)),
                depths: std::array::from_fn(|n| key(3, n)),
                own: std::array::from_fn(|n| key(4, n)),
            },
            frame: 100,
            work: (1, 0),
            open: RefCell::default(),
            asked: RefCell::new(vec![HashSet::new(); modes.len()]),
            bound: Cell::default(),
            retired: 0,
        };
        for n in 0..w.kinds.len() {
            w.make_heap(n);
        }
        for _ in 0..3 {
            w.make_pool();
        }
        for _ in 0..12 {
            w.map();
        }
        for n in 0..w.keys.buffers.len() {
            w.make_buffer(n);
        }
        for n in 0..w.keys.textures.len() {
            w.make_texture(n);
        }
        for n in 0..w.keys.depths.len() {
            w.make_depth(n);
        }
        w
    }

    fn each(&self, f: impl Fn(&NativeHost<Recording>)) {
        self.sides.iter().for_each(|s| f(&s.h));
    }

    fn make_heap(&mut self, n: usize) {
        let (kind, count) = self.kinds[n];
        let start = self.records[n].as_mut_ptr() as u64;
        for s in self.sides.iter() {
            let heap = s.h.heap(kind, start, count).unwrap();
            heap.records.set(Records::Owned);
            let mut heaps = s.heaps.borrow_mut();
            if n < heaps.len() { heaps[n] = heap } else { heaps.push(heap) }
        }
    }

    fn make_pool(&mut self) -> usize {
        // A pool made later may lie where a released one lay.
        let taken: Vec<usize> = self.pools.iter().map(|p| p.base).collect();
        let base = (0..).map(|n| BASE + n * 0x1000_0000).find(|b| !taken.contains(b)).unwrap();
        self.next_pool += 1;
        let pool = PoolInfo { id: self.next_pool, base, len: (POOL_PAGES * PAGE) as usize, memory_entry: None };
        self.each(|h| h.memory.pool_created(&pool));
        self.pools.push(pool);
        self.pools.len() - 1
    }

    /// Maps some pages of a pool, mostly where views are.
    fn map(&mut self) {
        let r = &mut self.rng;
        let pool = r.below(self.pools.len() as u64) as usize;
        let pages = if r.one_in(4) { 1 + r.below(16) } else { 1 + r.below(4) };
        let at = AT + r.below(PAGES - pages + 1) * PAGE;
        // Often the pages follow the pool's as the title's do, so that long views lie in one run.
        let offset = if r.one_in(2) { ((at - AT) / PAGE + pool as u64 * 8) % (POOL_PAGES - pages) } else { r.below(POOL_PAGES - pages) } * PAGE;
        let pool = self.pools[pool].clone();
        self.each(|h| h.memory.mapped(at as usize, (pages * PAGE) as usize, &pool, offset as usize));
    }

    fn unmap(&mut self) {
        let r = &mut self.rng;
        let (page, pages) = (r.below(PAGES), 1 + r.below(3));
        let (at, len) = (AT + page * PAGE, pages * PAGE);
        self.each(|h| h.memory.unmapped(at as usize, len as usize));
    }

    /// The very same pages mapped again where they are.
    fn map_again(&mut self) {
        let at = AT + self.rng.below(PAGES) * PAGE;
        self.each(|h| {
            if let Some(m) = h.memory.mapping_at(at) {
                let pool = PoolInfo { id: m.pool, base: m.base, len: m.pool_len as usize, memory_entry: None };
                h.memory.mapped(m.at as usize, m.len as usize, &pool, m.offset as usize);
            }
        });
    }

    fn far_edit(&mut self) {
        let r = &mut self.rng;
        let (pool, page, offset) = (r.below(self.pools.len() as u64) as usize, r.below(4096), r.below(POOL_PAGES));
        let (pool, on) = (self.pools[pool].clone(), !r.one_in(3));
        let at = (FAR + page * PAGE) as usize;
        self.each(|h| if on { h.memory.mapped(at, PAGE as usize, &pool, (offset * PAGE) as usize) } else { h.memory.unmapped(at, PAGE as usize) });
    }

    fn release_pool(&mut self) {
        let n = self.rng.below(self.pools.len() as u64) as usize;
        let pool = self.pools.swap_remove(n);
        self.each(|h| h.memory.pool_released(&pool));
        self.make_pool();
        for _ in 0..5 {
            self.map();
        }
    }

    /// Runs made and dropped, as a page table's making does it.
    fn runs(&mut self) {
        if self.s.live {
            self.each(|h| { let _ = h.follow_runs(); });
            return;
        }
        if !self.s.runs {
            return;
        }
        let r = &mut self.rng;
        let (pool, what) = (r.below(self.pools.len() as u64) as usize, r.below(4));
        let (first, n) = (r.below(POOL_PAGES), 1 + r.below(24));
        let longest = PAGE << r.below(6);
        let (pool, frame) = (self.pools[pool].clone(), u64::from(self.frame));
        let hit = |page: u64| (first..first + n).contains(&page);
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

    fn make_buffer(&mut self, n: usize) {
        let addr = AT + self.rng.below(PAGES - 1) * PAGE + self.rng.below(200) * 256;
        let (key, own) = (self.keys.buffers[n], self.rng.one_in(4).then(|| self.keys.own[n % 2]));
        self.each(|h| h.register_buffer(key, addr, 16 << 10));
        if let Some(own) = own {
            // Memory of the host's own, in no pool.
            let addr = 0x4100_0000_0000 + (n as u64 % 2) * PAGE;
            self.each(|h| if !h.resources.borrow().contains_key(&own) { h.register_own_buffer(own, addr, PAGE) });
        }
    }

    fn make_texture(&mut self, n: usize) {
        self.next_texture += 1;
        let (key, id) = (self.texture_key(n), self.next_texture);
        self.each(|h| {
            h.register_texture(key, &Rc::new(id));
            h.remirror_shown(key);
        });
    }

    /// The last textures are ones the title placed in memory a view names by address.
    fn texture_key(&self, n: usize) -> usize {
        if n < 8 {
            return self.keys.textures[n];
        }
        let mut res = [0u32; 14];
        res[0] = 3;
        crate::native::textures::placed_key(AT + (n as u64 - 8) * 5 * PAGE, &res)
    }

    fn make_depth(&mut self, n: usize) {
        self.next_texture += 1;
        let (key, id) = (self.keys.depths[n], Rc::new(self.next_texture));
        let desc = TextureDesc { mips: 2, ..TextureDesc::d2(Format::D32Float, 8, 8) };
        self.each(|h| {
            h.register_texture(key, &id);
            h.register_depth(key, &id, &desc);
            h.remirror_shown(key);
        });
    }

    fn objects(&mut self) {
        let (n, what) = (self.rng.below(12) as usize, self.rng.below(18));
        let texture = self.texture_key(n);
        match what {
            0..4 => self.make_texture(n),
            4 | 5 => {
                self.each(|h| h.evict_texture(texture));
                self.asked.borrow_mut().iter_mut().for_each(|a| { a.remove(&texture); });
            }
            6 => {
                self.each(|h| h.release_resource(texture));
                self.retire(texture);
            }
            7 => self.each(|h| h.cover_texture(texture)),
            8 => self.each(|h| {
                h.placed_again(texture);
                h.remirror_shown(texture);
            }),
            9 | 10 => {
                let levels = self.rng.below(3) as usize;
                self.each(|h| h.set_dropped_levels(texture, levels, 4));
            }
            11 => self.make_depth(n % 2),
            12 => self.make_buffer(n % 6),
            13 => {
                let key = self.keys.buffers[n % 6];
                self.each(|h| h.release_resource(key));
                self.retire(key);
            }
            14 => {
                let key = [self.keys.buffers[n % 6], texture, self.keys.depths[n % 2]][self.rng.below(3) as usize];
                self.each(|h| h.forget_resource(key));
                self.retire(key);
            }
            15 => {
                let key = self.keys.own[n % 2];
                self.each(|h| h.release_resource(key));
                self.retire(key);
            }
            // The views of an object go before the host hears of its release.
            _ => {
                let key = [self.keys.buffers[n % 6], texture, self.keys.depths[n % 2]][self.rng.below(3) as usize];
                self.retire(key);
            }
        }
    }

    fn retire(&mut self, key: usize) {
        crate::descriptor::forget(key);
        self.retired = self.sides[0].h.memory.generation();
    }

    fn new_view(&mut self) -> View {
        let r = &mut self.rng;
        let keys = &self.keys;
        let (buffer, texture) = (keys.buffers[r.below(6) as usize], keys.textures[r.below(8) as usize]);
        let (depth, own) = (keys.depths[r.below(2) as usize], keys.own[r.below(2) as usize]);
        let address = AT + r.below(PAGES) * PAGE + r.below(256) * 256;
        match r.below(20) {
            0..3 => View::Constant(address, 16 << r.below(5)),
            3 => View::Constant(address, (PAGE * (1 + r.below(5)) + 256) as u32),
            4..7 => placed_buffer(r, address),
            7..9 => object_buffer(r, buffer),
            9..13 => object_texture(r, texture),
            13..15 => {
                let address = AT + r.below(4) * 5 * PAGE;
                placed_texture(r, address)
            }
            15 => depth_view(r, depth),
            16 => View::Constant(0, 256),
            17 => [
                View::Shader(0, Some([41, 1, 0, 0, 0, 0, 4, 0, 0, 0])),
                View::Unordered(0, 0, Some([41, 1, 0, 0, 4, 0, 0, 0, 0, 0])),
                View::Shader(0, Some([28, 4, 0, 0, 0, 1, 0, 0, 0, 0])),
                placed_buffer(r, 0),
            ][r.below(4) as usize].clone(),
            18 => object_buffer(r, own),
            // An object no one registered.
            _ => View::Shader(keys.textures[0] ^ 0x55aa_0000, None),
        }
    }

    fn new_sampler(&mut self) -> View {
        let mut w = [0u32; 13];
        (w[0], w[4]) = (self.rng.below(4) as u32, self.rng.below(5) as u32);
        w[1..4].fill(1 + self.rng.below(3) as u32);
        View::Sampler(w)
    }

    /// The title writes some slots: mostly views it wrote elsewhere before.
    fn write(&mut self) -> Vec<(usize, usize)> {
        let mut written = Vec::new();
        for _ in 0..self.rng.below(14) {
            let n = [0, 0, 0, 0, 1, 2][self.rng.below(6) as usize];
            let (kind, count) = self.kinds[n];
            let i = self.rng.below(count as u64) as usize;
            let step = if kind == HeapKind::Sampler { 16 } else { 32 };
            let handle = self.records[n].as_mut_ptr() as u64 + (i * step) as u64;
            let words = step / 4;
            match self.rng.below(24) {
                0 => self.records[n][i * words..][..3].fill(0),
                1 => self.records[n][i * words..][..3].copy_from_slice(&[0xdead_beef, 1, 2]),
                _ => {
                    let known = if kind == HeapKind::Sampler { &self.samplers } else { &self.views };
                    let view = if known.len() > 20 && !self.rng.one_in(4) {
                        known[known.len() - 1 - self.rng.below(known.len().min(160) as u64) as usize].clone()
                    } else {
                        let view = if kind == HeapKind::Sampler { self.new_sampler() } else { self.new_view() };
                        if kind == HeapKind::Sampler { self.samplers.push(view.clone()) } else { self.views.push(view.clone()) }
                        view
                    };
                    crate::descriptor::record(handle, view);
                }
            }
            if kind == HeapKind::Resource && !self.samplers.is_empty() && self.rng.one_in(40) {
                // A record a sampler heap holds too.
                crate::descriptor::record(handle, self.samplers[self.rng.below(self.samplers.len() as u64) as usize].clone());
            }
            written.push((n, i));
        }
        written
    }

    /// What the title's threads do while its command lists are executed too.
    fn meanwhile(&mut self) {
        match self.rng.below(32) {
            0..12 => self.far_edit(),
            12..16 => self.map(),
            16 | 17 => self.unmap(),
            18 => self.map_again(),
            19..22 => self.runs(),
            _ => {}
        }
    }

    /// What the title's threads do to the pool table while a table is read, each at some write of each host's own.
    fn racing(&mut self) {
        for _ in 0..1 + self.rng.below(5) {
            let r = &mut self.rng;
            let pages = 1 + r.below(6);
            let at = (AT + r.below(PAGES - pages + 1) * PAGE) as usize;
            let len = (pages * PAGE) as usize;
            let pool = self.pools[r.below(self.pools.len() as u64) as usize].clone();
            let offset = (r.below(POOL_PAGES - pages) * PAGE) as usize;
            let what = r.below(4);
            for side in self.sides.iter() {
                let (memory, pool) = (side.h.memory.clone(), pool.clone());
                let edit = move || if what == 0 { memory.unmapped(at, len) } else { memory.mapped(at, len, &pool, offset) };
                let when = side.h.backend.writes.get() + 1 + self.rng.below(60);
                let mut meanwhile = side.h.backend.meanwhile.borrow_mut();
                // In the order the title made them, on every host.
                let when = meanwhile.first().map_or(when, |m| m.0.max(when));
                meanwhile.insert(0, (when, Box::new(edit)));
            }
        }
    }

    /// The title's threads are through with what [`Self::racing`] began.
    fn raced(&self) {
        self.each(|h| while let Some((_, act)) = { let act = h.backend.meanwhile.borrow_mut().pop(); act } { act() });
    }

    /// `bound`: the heaps' slots just read by a table.
    fn check(&self, what: &str, step: usize, bound: &[(usize, std::ops::Range<usize>)]) {
        let first = state(&self.sides[0]);
        let shows: Vec<Vec<bool>> = (0..first.len()).map(|heap| (0..first[heap].len())
            .map(|i| self.view_in(heap, i).is_some_and(|v| self.shows(&v))).collect()).collect();
        let mut open = self.open.borrow_mut();
        let (mut same, mut any) = self.bound.get();
        let just_retired = self.retired == self.sides[0].h.memory.generation();
        // A depth texture gets its writable twin when a view that writes it is first mirrored, in a slot no table shows too.
        let twinned = |side: &Side, key: Option<usize>| key.is_some_and(|k| side.h.twins.borrow().get(&k).is_some_and(|t| t.is_some()));
        for (n, side) in self.sides.iter().enumerate().skip(1) {
            let other = state(side);
            for (heap, (a, b)) in first.iter().zip(&other).enumerate() {
                for (i, (a, b)) in a.iter().zip(b).enumerate() {
                    let bound = bound.iter().any(|(n, at)| *n == heap && at.contains(&i));
                    if bound && b.stamp.is_some() && let (Some(key), Some(View::Unordered(..) | View::Placed(true, ..))) = (b.shown, self.view_in(heap, i)) {
                        assert!(side.h.unordered.borrow().contains(&key), "step {step}, host {n}: texture {key:x} is not noted as shaders' to write");
                    }
                    let twins = twinned(&self.sides[0], a.shown) != twinned(side, a.shown);
                    match a.alike(b, self.record(heap, i), shows[heap][i], bound, open.contains(&(n, heap, i)) || twins || just_retired && !shows[heap][i]) {
                        Alike::Same => {
                            same += u64::from(bound && shows[heap][i]);
                            open.remove(&(n, heap, i));
                        }
                        Alike::Open => {
                            any += u64::from(bound && shows[heap][i]);
                            open.insert((n, heap, i));
                        }
                        Alike::No => panic!("{what}, step {step}, host {n}, heap {heap}, slot {i} ({:x?}):\n{a:x?}\n{b:x?}", self.view_in(heap, i)),
                    }
                }
            }
        }
        self.bound.set((same, any));
    }

    fn record(&self, heap: usize, i: usize) -> [u8; 12] {
        let words = if self.kinds[heap].0 == HeapKind::Sampler { 4 } else { 8 };
        let mut record = [0u8; 12];
        for (to, from) in record.chunks_exact_mut(4).zip(&self.records[heap][i * words..]) {
            to.copy_from_slice(&from.to_ne_bytes());
        }
        record
    }

    /// Whether a mirror of `view` writes its slot now.
    fn shows(&self, view: &View) -> bool {
        let h = &self.sides[0].h;
        match h.decode_view(view) {
            Some(Decoded::Image { resource, .. }) => {
                resource == 0 || h.is_covered(resource) || matches!(h.resources.borrow().get(&resource), Some(Res::Texture(_)))
            }
            decoded => decoded.is_some(),
        }
    }

    fn view_in(&self, heap: usize, i: usize) -> Option<View> {
        crate::descriptor::view_records().get(self.record(heap, i)).ok().cloned()
    }

    fn step(&mut self, step: usize) {
        if self.rng.one_in(3) {
            self.frame += 1;
        }
        mirror_keep::FRAME.with(|f| f.set(Some(self.frame)));
        // Submitted work finishes some submissions later.
        self.work.0 += 1;
        if self.rng.one_in(2) {
            self.work.1 = self.work.0 - self.rng.below(3);
        }
        self.each(|h| h.backend.work.set(Some(self.work)));
        let written = self.write();
        if self.rng.one_in(4) {
            self.objects();
        }
        if self.rng.one_in(60) {
            self.release_pool();
        }
        for _ in 0..self.rng.below(4) {
            self.meanwhile();
        }
        if self.rng.one_in(3) {
            // The device writes the descriptors as the title makes them, not only where a table is bound.
            for &(n, i) in &written {
                let bytes = if self.kinds[n].0 == HeapKind::Sampler { 16 } else { 32 };
                let handle = self.records[n].as_ptr() as u64 + (i * bytes) as u64;
                self.each(|h| { let _ = h.mirror(handle); });
            }
        }
        if step % 97 == 40 {
            let n = self.rng.below(3) as usize;
            let start = self.records[n].as_ptr() as u64;
            self.each(|h| h.drop_heap(start));
            self.make_heap(n);
        }
        if step % 97 == 70 {
            // The tables are made of what the slots say now, which is not what some were written from.
            // Images only: the slots of other views keep the words of what was there with the old rule too.
            let image = |w: &World, i| matches!(w.view_in(0, i).and_then(|v| w.sides[0].h.decode_view(&v)), Some(Decoded::Image { .. }));
            let mut swaps: Vec<(usize, usize)> = (0..400).map(|_| (self.rng.below(420) as usize, self.rng.below(420) as usize)).collect();
            swaps.retain(|&(a, b)| image(self, a) && image(self, b));
            let swap = |records: &mut Vec<u32>, (a, b): (usize, usize)| (0..8).for_each(|w| records.swap(a * 8 + w, b * 8 + w));
            swaps.iter().for_each(|&s| swap(&mut self.records[0], s));
            for side in self.sides.iter() {
                side.h.view_strides(&side.heaps.borrow()[0]).unwrap();
                side.h.view_addresses(&side.heaps.borrow()[step / 97 % 2]).unwrap();
            }
            swaps.iter().rev().for_each(|&s| swap(&mut self.records[0], s));
            // The old rule looks again at some kinds of slot only after an edit.
            self.far_edit();
        }
        if step % 331 == 200 {
            // More edits than the pool table's log keeps, the title's own among them.
            self.map();
            self.each(|h| (0..17_000).for_each(|n| h.memory.unmapped((FAR + (n % 4096) * PAGE) as usize, PAGE as usize)));
        }
        let frame = u64::from(self.frame);
        self.each(|h| {
            h.submissions.set(h.submissions.get() + 1);
            h.refresh_spans();
            h.flush_twin_remirror();
            h.forget_released();
            h.refresh_pending_own();
            h.follow_title_pages();
            h.let_go_of_pools();
            h.release_gone_runs_at(frame);
            h.prep_scope.set(h.prep_scope.get() + 1);
        });
        self.check("submission start", step, &[]);
        let pools: Vec<usize> = self.pools.iter().map(|p| p.id).collect();
        self.each(|h| assert_eq!(h.overdue_snapshots(&pools), 0, "step {step}: snapshots of what is gone are held"));
        self.ask(step, false);
        let sides = self.sides.clone();
        let scopes: Vec<_> = sides.iter().map(|s| s.h.clean_tables.begin(step % 5 != 0)).collect();
        for _ in 0..1 + self.rng.below(5) {
            let n = [0, 0, 0, 1][self.rng.below(4) as usize];
            let (at, width) = (self.rng.below(self.kinds[n].1 as u64) as usize, 1 + self.rng.below(90) as usize);
            let (sat, typed) = (self.rng.below(40) as usize, self.rng.one_in(2));
            let binding = Binding { table_entries: vec![(0, width), (1, 24)], typed_buffers: typed, ..Binding::default() };
            let race = self.s.race && self.rng.one_in(3);
            if race {
                self.racing();
            }
            for side in sides.iter() {
                let heaps = side.heaps.borrow();
                let roots = [Some(Root::Table(heaps[n].clone(), at)), Some(Root::Table(heaps[2].clone(), sat))];
                side.h.remirror_tables(&roots, Some(&binding));
                side.h.materialize_typed_buffers(&roots, Some(&binding), Some(&heaps[n]));
            }
            if race {
                // Which edits a slot was written before is each host's own: the next submission settles it.
                self.raced();
                break;
            }
            self.check("table", step, &[(n, at..(at + width).min(self.kinds[n].1)), (2, sat..(sat + 24).min(40))]);
            self.ask(step, true);
            for _ in 0..self.rng.below(3) {
                self.meanwhile();
            }
        }
        drop(scopes);
    }

    /// The evicted textures the hosts ask for: one a table names, every host asked for since it was evicted.
    fn ask(&self, step: usize, table: bool) {
        let mut asked = self.asked.borrow_mut();
        let now: Vec<Vec<usize>> = self.sides.iter().map(|s| s.h.take_wanted()).collect();
        for (asked, now) in asked.iter_mut().zip(&now) {
            asked.extend(now);
        }
        for key in now.iter().flatten().filter(|_| table) {
            assert!(asked.iter().all(|a| a.contains(key)), "step {step}: a host never asked for texture {key:x}");
        }
    }

    fn forget(&self) {
        mirror_keep::FRAME.with(|f| f.set(None));
        let keys = self.keys;
        for key in keys.buffers.iter().chain(&keys.textures).chain(&keys.depths).chain(&keys.own) {
            crate::descriptor::forget(*key);
        }
        crate::descriptor::forget(keys.textures[0] ^ 0x55aa_0000);
    }
}

/// The comparison itself: two hosts of the old rule agree, so what the others differ in is the rule's.
#[test]
fn two_hosts_of_the_old_rule_show_the_same() {
    for s in [PHONE, Setup { live: true, ..PHONE }, Setup { runs: false, ..PHONE }] {
        let mut w = World::new(s, &[PrepMode::Off, PrepMode::Off]);
        (0..s.steps).for_each(|step| w.step(step));
        w.forget();
    }
}

/// Runs `s` with the old rule, the kept one and `verify`; returns each host's writes, and what `verify` compared.
fn compare(name: &str, s: Setup) -> ([u64; 3], Compared) {
    let mut w = World::new(s, &[PrepMode::Off, PrepMode::On, PrepMode::Verify]);
    for step in 0..s.steps {
        w.step(step);
        let compared = w.sides[2].h.mirror_compared.get();
        assert_eq!(compared.different, 0, "{name}, step {step}: verify found a kept descriptor that differs");
    }
    w.forget();
    let writes = [0, 1, 2].map(|n| w.sides[n].h.backend.writes.get());
    let compared = w.sides[2].h.mirror_compared.get();
    let (same, any) = w.bound.get();
    println!("{name}: writes old {} kept {} verify {}, compared {compared:?}, snapshots {} / {}, slots of tables read {same} the same, {any} open", writes[0], writes[1], writes[2],
        w.sides[0].h.mirror_cache.borrow().len(), w.sides[1].h.mirror_cache.borrow().len());
    assert!(any * 50 < same, "{name}: too much left open: {any} slots against {same}");
    (writes, compared)
}

#[test]
fn a_kept_host_shows_what_the_old_one_does_through_a_random_life() {
    let (writes, compared) = compare("phone", PHONE);
    assert!(writes[1] * 10 < writes[0] * 9, "the kept rule must save writes: {writes:?}");
    assert!(compared.same > 5_000, "{compared:?}");
}

#[test]
fn a_kept_host_shows_the_same_with_runs_that_follow_the_mappings() {
    let (_, compared) = compare("live runs", Setup { live: true, seed: 0x1319_8a2e_0370_7344, ..PHONE });
    assert!(compared.same > 5_000, "{compared:?}");
}

#[test]
fn a_kept_host_shows_the_same_without_runs_and_with_every_other_switch_off() {
    let plain = Setup { runs: false, strict: false, follow: buffer_epoch::Mode::Off, seed: 0xa409_3822_299f_31d0, ..PHONE };
    let (_, compared) = compare("whole pools", plain);
    assert!(compared.same > 5_000, "{compared:?}");
    compare("whole pools, sparse", Setup { dense: false, seed: 0x082e_fa98_ec4e_6c89, steps: 700, ..plain });
    compare("disjoint slots", Setup { disjoint: true, seed: 0x4528_21e6_38d0_1377, steps: 700, ..PHONE });
}

#[test]
fn a_kept_host_shows_the_same_when_its_cache_is_too_small() {
    let (_, compared) = compare("small cache", Setup { limit: 24, seed: 0xbe54_66cf_34e9_0c6c, ..PHONE });
    assert!(compared.same > 500, "{compared:?}");
}

#[test]
fn a_kept_host_settles_as_the_old_one_after_edits_made_while_a_table_is_read() {
    for (name, seed, modes) in [("control", 0x2545_f491_4f6c_dd1du64, [PrepMode::Off, PrepMode::Off]), ("kept", 0x9216_d5d9_8979_fb1b, [PrepMode::Off, PrepMode::On])] {
        for n in 0..6u64 {
            let s = Setup { race: true, seed: seed.wrapping_add(n * 0x1_0000_0000), runs: n % 3 != 2, live: n % 3 == 1, entries: n >= 4, ..PHONE };
            let mut w = World::new(s, &modes);
            (0..s.steps).for_each(|step| w.step(step));
            w.forget();
            println!("{name} {n}: slots {:?}", w.bound.get());
        }
    }
}

/// An edit of a view's pages between the look at the pool table a table's reading starts with and the view's slot: the
/// view made again shows the new pages, as with the old rule, and `verify` must not call that a difference.
#[test]
fn verify_does_not_blame_the_rule_for_an_edit_made_meanwhile() {
    let compared = |s: Setup| {
        let mut w = World::new(s, &[PrepMode::Off, PrepMode::Verify]);
        (0..s.steps).for_each(|step| w.step(step));
        w.forget();
        w.sides[1].h.mirror_compared.get()
    };
    for n in 0..4u64 {
        let c = compared(Setup { race: true, seed: 0xc0ac_29b7_c97c_50dd + (n << 33), live: n % 2 == 1, ..PHONE });
        println!("{n}: {c:?}");
        assert!(c.same > 2_000 && c.different == 0, "{c:?}");
        assert!(c.raced > 0 && c.raced * 100 < c.same, "the test must have such edits, and few: {c:?}");
    }
}

/// What single events cost the thread that submits, with as many snapshots as the cache takes.
#[test]
fn events_that_end_snapshots_stay_cheap() {
    const RECORDS: usize = 8000;
    let base = 0x5b00_0000_0000usize;
    let side = side(PrepMode::On, &PHONE);
    let h = &side.h;
    h.backend.capture_details.set(false);
    let pool = PoolInfo { id: 1, base: BASE, len: (4096 * PAGE) as usize, memory_entry: None };
    h.memory.pool_created(&pool);
    h.memory.mapped(AT as usize, (4096 * PAGE) as usize, &pool, 0);
    h.register_texture(base, &Rc::new(1));
    let mut words = vec![0u32; (RECORDS + 1) * 8];
    for i in 0..RECORDS {
        let (mut res, mut d) = ([0u32; 14], [0u32; 16]);
        let at = AT + (i as u64 % 4000) * PAGE + (i as u64 / 4000) * 256;
        res[0] = 1;
        (d[0], d[1], d[6], d[10], d[11]) = (28, 1, 64, at as u32, (at >> 32) as u32);
        crate::descriptor::record(words[i * 8..].as_mut_ptr() as u64, View::Placed(false, res, d));
    }
    crate::descriptor::record(words[RECORDS * 8..].as_mut_ptr() as u64, View::Shader(base, Some([28, 4, 0, 0, 0, 1, 0, 0, 0, 0])));
    let start = words.as_ptr() as u64;
    let heap = h.heap(HeapKind::Resource, start, RECORDS + 1).unwrap();
    heap.records.set(Records::Owned);
    (0..=RECORDS).for_each(|i| assert!(h.mirror(start + 32 * i as u64).unwrap()));
    assert_eq!(h.mirror_cache.borrow().len(), RECORDS + 1);
    let least = |n: usize, mut f: Box<dyn FnMut() + '_>| (0..n).map(|_| { let t = std::time::Instant::now(); f(); t.elapsed() }).min().unwrap();
    // A round of gone runs' buffers no snapshot names (600 to 1,000 on the phone).
    let gone: Vec<Rc<RecordedBuffer>> = (0..1000).map(|n| Rc::new(h.backend.wrap_title_memory((0x7000_0000 + n * 65536) as *mut u8, 65536).unwrap())).collect();
    let round = least(5, Box::new(|| h.forget_cached_buffers(&gone)));
    assert_eq!(h.mirror_cache.borrow().len(), RECORDS + 1);
    // One texture that changes again and again, its view made again each time.
    let image = start + 32 * RECORDS as u64;
    for n in 0..20_000 {
        h.set_dropped_levels(base, 1 + n % 2, 4);
        assert!(h.mirror(image).unwrap());
    }
    let change = least(5, Box::new(|| {
        h.set_dropped_levels(base, 1 + h.dropped_count(base) % 2, 4);
        assert!(h.mirror(image).unwrap());
    }));
    println!("1,000 gone buffers against {} snapshots: {round:?}; a change of a texture that changed 20,000 times: {change:?}", h.mirror_cache.borrow().len());
    crate::descriptor::forget(base);
    // Times say something of an optimised build only; ten times what this took on a busy PC (0.13 ms and 2.6 us).
    if !cfg!(debug_assertions) {
        assert!(round < std::time::Duration::from_micros(1500), "{round:?}");
        assert!(change < std::time::Duration::from_micros(26), "{change:?}");
    }
}

/// More worlds than the build's own tests go through: `BAREMETAL_KEEP_WORLDS=<n>` of them, from `BAREMETAL_KEEP_SEED`.
#[test]
#[ignore = "long: many random worlds"]
fn a_kept_host_shows_the_same_in_many_worlds() {
    let number = |name: &str, default: u64| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default);
    let (worlds, first) = (number("BAREMETAL_KEEP_WORLDS", 40), number("BAREMETAL_KEEP_SEED", 1));
    // Two hosts of the old rule in the same worlds, for what the comparison has to leave open.
    let control = number("BAREMETAL_KEEP_CONTROL", 0) != 0;
    for n in first..first + worlds {
        let seed = n.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let s = Setup {
            seed,
            runs: n % 4 != 3,
            live: n % 4 == 1,
            strict: n % 5 != 4,
            follow: if n % 7 == 6 { buffer_epoch::Mode::Off } else { buffer_epoch::Mode::Ranges },
            limit: [8192, 8192, 40, 200][(n / 3 % 4) as usize],
            dense: n % 6 != 5,
            disjoint: n % 11 == 10,
            race: n % 2 == 0,
            entries: n % 5 == 4,
            ..PHONE
        };
        if control {
            let mut w = World::new(s, &[PrepMode::Off, PrepMode::Off]);
            (0..s.steps).for_each(|step| w.step(step));
            w.forget();
            println!("world {n}: control");
        } else {
            compare(&format!("world {n}"), s);
        }
    }
}

/// A kept snapshot is judged by the kept rule alone. A quick run (`BAREMETAL_QUICK_REPLAY`) asks the old one, so with
/// `BAREMETAL_MIRROR_KEEP` it leaves every snapshot to the ordered path, which replays it.
#[test]
fn a_quick_run_leaves_kept_snapshots_to_the_ordered_path() {
    const N: usize = 64;
    let texture = Box::new(0u64);
    let key = &*texture as *const u64 as usize;
    for keep in [PrepMode::Off, PrepMode::On] {
        let mut side = side(keep, &PHONE);
        side.h.quick_run = quick_run::Switch::new(PrepMode::On);
        side.h.replay_in_run = true;
        let h = &side.h;
        h.register_texture(key, &Rc::new(50));
        let mut records = vec![0u32; N * 8];
        let heap = h.heap(HeapKind::Resource, records.as_mut_ptr() as u64, N).unwrap();
        heap.records.set(Records::Owned);
        crate::descriptor::record(records.as_mut_ptr() as u64, View::Shader(key, Some([28, 4, 0, 0, 0, 1, 0, 0, 0, 0])));
        let first: [u32; 8] = records[..8].try_into().unwrap();
        let binding = Binding { table_entries: vec![(0, N)], ..Binding::default() };
        for slot in 0..N {
            records[slot * 8..][..8].copy_from_slice(&first);
            h.remirror_tables(&[Some(Root::Table(heap.clone(), 0))], Some(&binding));
        }
        let (inside, all) = (h.replayed_in_run.get(), h.backend.replays.get());
        assert!(all >= N as u64 / 2, "{keep:?}: {all} replays");
        assert_eq!(inside != 0, keep == PrepMode::Off, "{keep:?}: {inside} of {all} replays inside a run");
        crate::descriptor::forget(key);
    }
}

/// What either rule makes again in a heavy frame: 70 submissions, each with an edit of the pool table before it and a
/// table of 110 slots the title just wrote with some of its 2,800 records, as it does with the next part of its ring.
#[test]
fn a_kept_host_replays_what_an_edit_made_the_old_one_make_again() {
    const RECORDS: usize = 2800;
    const TABLE: usize = 110;
    const RING: usize = TABLE * 256;
    const FRAMES: u32 = 24;
    let base = 0x5900_0000_0000usize;
    // Without edits, with edits beside the views, with edits of the views' own pages.
    let made: [[u64; 2]; 3] = std::array::from_fn(|edits| {
        [PrepMode::Off, PrepMode::On].map(|mode| {
            let side = side(mode, &PHONE);
            let h = &side.h;
            h.backend.capture_details.set(false);
            let pool = PoolInfo { id: 1, base: BASE, len: (1024 * PAGE) as usize, memory_entry: None };
            h.memory.pool_created(&pool);
            h.memory.mapped(AT as usize, (1024 * PAGE) as usize, &pool, 0);
            let mut rng = Rng(77);
            for n in 0..600 {
                h.register_texture(base + n * 0x100, &Rc::new(n));
                // Sampled over its own pages, which `REMIRROR=ranges` and `SAMPLED_REPLAY` go by.
                h.record_sampled_range(base + n * 0x100, AT + n as u64 * PAGE, PAGE);
            }
            let mut words = vec![0u32; RECORDS * 8];
            for i in 0..RECORDS {
                // Two images to a typed buffer.
                let view = if i % 3 != 2 {
                    View::Shader(base + (i % 600) * 0x100, Some([28, 4, 0, 0, 0, 1 + (i / 600) as u32, 0, 0, 0, 0]))
                } else {
                    let (mut res, mut d) = ([0u32; 14], [0u32; 16]);
                    let at = AT + rng.below(1000) * PAGE + rng.below(200) * 256;
                    res[0] = 1;
                    (d[0], d[1], d[6], d[10], d[11]) = (28, 1, 64, at as u32, (at >> 32) as u32);
                    View::Placed(false, res, d)
                };
                crate::descriptor::record(words[i * 8..].as_mut_ptr() as u64, view);
            }
            let mut ring = vec![0u32; RING * 8];
            let heap = h.heap(HeapKind::Resource, ring.as_mut_ptr() as u64, RING).unwrap();
            heap.records.set(Records::Owned);
            let binding = Binding { table_entries: vec![(0, TABLE)], typed_buffers: true, ..Binding::default() };
            let (mut at, mut time) = (0, std::time::Duration::ZERO);
            let (mut writes, mut replays) = (0, 0);
            for frame in 0..FRAMES {
                // The first half warms the snapshots.
                if frame == FRAMES / 2 {
                    (writes, replays, time) = (h.backend.writes.get(), h.backend.replays.get(), std::time::Duration::ZERO);
                }
                mirror_keep::FRAME.with(|f| f.set(Some(frame)));
                for edit in 0..70u64 {
                    at = (at + TABLE) % RING;
                    for slot in at..at + TABLE {
                        let from = rng.below(RECORDS as u64) as usize * 8;
                        ring[slot * 8..][..8].copy_from_slice(&words[from..from + 8]);
                    }
                    let clock = std::time::Instant::now();
                    let page = rng.below(1000) * PAGE;
                    match edits {
                        0 => {}
                        1 => h.memory.mapped((FAR + edit * PAGE) as usize, PAGE as usize, &pool, page as usize),
                        _ => h.memory.mapped((AT + page) as usize, PAGE as usize, &pool, (rng.below(1000) * PAGE) as usize),
                    }
                    h.refresh_spans();
                    h.follow_title_pages();
                    h.prep_scope.set(h.prep_scope.get() + 1);
                    h.remirror_tables(&[Some(Root::Table(heap.clone(), at))], Some(&binding));
                    time += clock.elapsed();
                }
            }
            let frames = u64::from(FRAMES / 2);
            let (writes, replays) = ((h.backend.writes.get() - writes) / frames, (h.backend.replays.get() - replays) / frames);
            println!("edits {edits}, {}: {writes} entries a frame, {replays} replayed, {:.2} ms", if mode == PrepMode::On { "kept" } else { "old" }, time.as_secs_f64() * 1e3 / frames as f64);
            writes - replays
        })
    });
    mirror_keep::FRAME.with(|f| f.set(None));
    (0..600).for_each(|n| crate::descriptor::forget(base + n * 0x100));
    assert!(made[1][0] > 1000 && made[1][1] == 0, "{made:?}");
    assert!(made[2][1] * 5 < made[2][0], "{made:?}");
}
