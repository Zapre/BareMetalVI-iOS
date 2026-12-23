//! What is found ahead against the submit thread's own scans, while everything changes that may.

use super::*;
use crate::descriptor;
use crate::native::host::mirror_tests::Recording;
use crate::native::host::NativeHost;
use crate::native::list::{NativeHeap, Records, StageHeapAccess};
use crate::native::memory::{PoolInfo, PoolObserver};
use crate::native::textures::bake::{FastMode, HeapDrawScan, HeapFound, RootRef, Work, SCAN_FAST_HERE};
use baremetal_backend::resources::HeapKind;
use std::rc::Rc;

/// One draw in the first heap.
fn draw(binding: Binding, roots: Vec<FastRootEntry>, words: Vec<u32>) -> Recorded {
    let span = Span { start: 0, len: roots.len() as u16 };
    let commands = vec![Piece { dispatch: false, pipe: 0, heap: 0, roots: span }];
    Recorded { heaps: vec![0], pipes: [Vec::new(), vec![Some(Binding { heap: true, ..binding })]], roots, words, commands }
}

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) % n as u64) as usize
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    fn of<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())]
    }
}

const PAGE: usize = 0x1_0000;
/// Title addresses where nothing of this process lies.
const TITLE: usize = 0x2a00_0000_0000;
const PAGES: usize = 48;
const POOL_PAGES: usize = 16;
/// Each submission has entries of its own in every heap, as a title gives them out.
const REGIONS: usize = 8;
const REGION: usize = 256;
const ENTRIES: usize = REGIONS * REGION;

/// A list as the title's thread recorded it.
struct Recorded {
    heaps: Vec<usize>,
    /// The bindings of its compute and its graphics pipelines.
    pipes: [Vec<Option<Binding>>; 2],
    roots: Vec<FastRootEntry>,
    words: Vec<u32>,
    commands: Vec<Piece>,
}

struct World {
    r: Random,
    title: Title<Recording>,
    memory: Arc<PoolTable>,
    guest: bool,
    pools: Vec<PoolInfo>,
    /// Three resource heaps, the second in memory the title placed it in, and one of samplers.
    heaps: Vec<Rc<NativeHeap<Recording>>>,
    keys: Vec<usize>,
    made: usize,
    // The memory the pools and heaps are in.
    _pages: Vec<Vec<u64>>,
}

impl Drop for World {
    fn drop(&mut self) {
        self.heaps.iter().for_each(|h| heap_gone(h.start));
        self.keys.iter().for_each(|&k| descriptor::forget(k));
        SCAN_FAST_HERE.set(None);
    }
}

/// What the submit thread's two scans find: heap entries for draws and for dispatches, and names.
type Finds = ([Vec<(u64, Vec<usize>)>; 2], HashSet<usize>);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Change {
    Map,
    Unmap,
    Pool,
    /// A resource goes, and another one comes.
    Release,
    /// A buffer is registered anew, somewhere else.
    Move,
}

const CHANGES: [Change; 5] = [Change::Map, Change::Unmap, Change::Pool, Change::Release, Change::Move];

impl World {
    fn new(seed: u64, guest: bool) -> Self {
        SCAN_FAST_HERE.set(Some(FastMode::On));
        let mut r = Random(seed);
        let mut title = Title::new(Recording::default(), Arc::new(PoolTable::default()));
        if guest {
            title.host.set_guest_mode_on_for_tests();
        }
        let memory = title.host.memory();
        let mut pages = Vec::new();
        let mut pools = Vec::new();
        for id in 1..=2 {
            let mut bytes = vec![0u64; POOL_PAGES * PAGE / 8];
            for w in &mut bytes {
                let mut word = || if r.one_in(24) { r.below(ENTRIES) as u64 } else { 0x0400_0000 | r.below(1 << 24) as u64 };
                *w = word() | word() << 32;
            }
            pools.push(PoolInfo { id, base: bytes.as_mut_ptr() as usize, len: bytes.len() * 8, memory_entry: None });
            pages.push(bytes);
        }
        pools.iter().for_each(|p| memory.pool_created(p));
        let mut heaps = Vec::new();
        for i in 0..4 {
            let mut records = vec![0u64; ENTRIES * 4];
            let start = records.as_mut_ptr() as u64;
            let kind = if i == 3 { HeapKind::Sampler } else { HeapKind::Resource };
            let heap = title.host.heap(kind, start, ENTRIES).unwrap();
            // The submit thread may read them all; the helper has to ask for the second.
            heap.records.set(Records::Owned);
            if kind == HeapKind::Resource {
                heap_made(start, ENTRIES);
            }
            heaps.push(heap);
            pages.push(records);
        }
        let mut w = World { r, title, memory, guest, pools, heaps, keys: Vec::new(), made: 0, _pages: pages };
        for page in 0..PAGES {
            w.map(page);
        }
        w.memory.unmapped(TITLE + 5 * PAGE, PAGE);
        for _ in 0..14 {
            w.make();
        }
        w
    }

    fn env(&self) -> Env {
        Env { memory: self.memory.clone(), guest: self.guest, buffers: self.title.host.copy_buffers(), readable: |_, _| true }
    }

    fn address(&mut self) -> u64 {
        (TITLE + self.r.below(PAGES * PAGE / 256 - 32) * 256) as u64
    }

    fn map(&mut self, page: usize) {
        let pool = &self.pools[self.r.below(2)];
        let len = PAGE * (1 + self.r.below(2)).min(PAGES - page);
        let offset = self.r.below(POOL_PAGES - 1) * PAGE;
        self.memory.mapped(TITLE + page * PAGE, len, pool, offset);
    }

    /// A resource object: a buffer or a texture.
    fn make(&mut self) {
        // The address of an object is given out again once it is gone.
        let key = 0x3_0000_0000 + self.made % 64 * 64;
        self.made += 1;
        if self.keys.contains(&key) {
            return self.make();
        }
        self.keys.push(key);
        if self.r.one_in(5) {
            self.title.host.register_texture(key, &Rc::new(self.made));
        } else {
            self.place(key);
        }
    }

    fn place(&mut self, key: usize) {
        let (at, len) = (self.address(), self.r.of(&[16, 64, 256, 512, 2048]));
        self.title.host.register_buffer(key, at, len);
    }

    fn change(&mut self, what: Change) {
        let page = self.r.below(PAGES);
        match what {
            Change::Map => self.map(page),
            Change::Unmap => self.memory.unmapped(TITLE + page * PAGE, PAGE),
            Change::Pool => {
                let pool = self.r.of(&[0, 1]);
                self.memory.pool_released(&self.pools[pool]);
                self.memory.pool_created(&self.pools[pool]);
                for page in 0..PAGES / 2 {
                    self.map(page * 2);
                }
            }
            Change::Release => {
                let at = self.r.below(self.keys.len());
                let key = self.keys.swap_remove(at);
                // As `resource_release`: the epoch, the host under the lock, the views.
                crate::resource::object_changed();
                self.title.host.release_resource(key);
                descriptor::forget(key);
                self.make();
            }
            Change::Move => {
                let key = self.keys[self.r.below(self.keys.len())];
                match self.r.below(4) {
                    0 => self.title.host.release_resource(key),
                    1 => self.title.host.register_texture(key, &Rc::new(7)),
                    _ => self.place(key),
                }
            }
        }
    }

    /// The title fills entry `at` of `heap`.
    fn describe(&mut self, heap: usize, at: usize) {
        let handle = self.heaps[heap].start + at as u64 * STEP;
        let slot = handle as *mut [u32; 8];
        let raw = |first: u32, count: u32| {
            let mut d = [0; 10];
            (d[0], d[1], d[4], d[6], d[8]) = (39, 1, first, count, 1);
            d
        };
        let key = self.keys[self.r.below(self.keys.len())];
        let place = self.address();
        let view = match self.r.below(16) {
            0 | 1 => {
                // SAFETY: an entry of the heap, whose memory is `_pages`'.
                unsafe { slot.write([0; 8]) };
                return;
            }
            2 => {
                let word = self.r.below(ENTRIES) as u32;
                // SAFETY: as above.
                unsafe { slot.write([word; 8]) };
                return;
            }
            3..=5 => View::Constant(place, self.r.of(&[0, 16, 64, 256, 1024, 4096, 8192])),
            6 | 7 => View::Shader(key, None),
            8 => View::Shader(key, Some(raw(self.r.below(4) as u32, self.r.below(90) as u32))),
            9 => {
                let mut d = [0; 10];
                (d[1], d[2], d[4], d[5]) = (1, self.r.below(3) as u32, self.r.below(30) as u32, 16);
                View::Unordered(key, 0, Some(d))
            }
            10 => View::Unordered(key, 0, None),
            n @ 11..=13 => {
                let (mut res, mut d) = ([0; 14], [0; 16]);
                res[0] = 1;
                d[..10].copy_from_slice(&raw(0, self.r.of(&[1, 16, 72, 128, 129, 1024])));
                (d[10], d[11]) = (place as u32, (place >> 32) as u32);
                View::Placed(n == 13, res, d)
            }
            _ => {
                let (mut res, mut d) = ([0; 14], [0; 16]);
                (res[0], res[2]) = (3, 1 + self.r.below(4) as u32);
                (d[10], d[11]) = (place as u32, (place >> 32) as u32);
                View::Placed(false, res, d)
            }
        };
        let buffer = self.guest.then(|| crate::native::descriptors::buffer_words(&view, |k| self.title.host.buffer_of(k))).flatten();
        descriptor::record(handle, view);
        // The title's own descriptor of the buffer beside the record, most of the time.
        let words = match buffer {
            Some(words) if !self.r.one_in(4) => baremetal_backend::guest_descriptor::checked_words(words),
            _ if self.r.one_in(8) => [self.r.below(1 << 30) as u32; 5],
            _ => [0; 5],
        };
        // SAFETY: the entry's other 20 bytes.
        unsafe { ((handle + 12) as *mut [u32; 5]).write(words) };
    }

    fn binding(&mut self, stage: bool) -> Binding {
        let r = &mut self.r;
        let slots = |r: &mut Random, n: usize| (0..r.below(n)).map(|_| r.below(8) as u8).collect::<Vec<_>>();
        let texture_indices = (0..r.below(3)).map(|_| StageTextureIndex {
            table: r.below(6) as u8,
            entry: r.below(8) as u32,
            constants: r.below(6) as u8,
            dword: r.below(6) as u32,
            mask: r.of(&[!0, !3, 0x3f]),
            byte_offset: r.below(6) as u32 * 4,
            base_view: r.one_in(3).then(|| (r.below(6) as u8, r.below(8) as u32)),
            stride: r.of(&[0, 0, 16]),
            wide: false,
        });
        let texture_indices = texture_indices.collect();
        let bounded = (0..r.below(30)).map(|_| match r.below(6) {
            0 => StageHeapElem::Fixed { index: 3, writes: false },
            n => {
                let most = r.of(&[16, 16, 80]);
                StageHeapElem::Table { slot: r.below(6) as u8, offset: r.below(most) as u32, writes: n == 1 }
            }
        });
        let ps_heap_access = StageHeapAccess { bounded: bounded.collect(), unbounded: r.one_in(2), unbounded_writes: false };
        Binding {
            heap: r.one_in(2),
            views: slots(r, 5).into_iter().map(|s| (s, if r.one_in(4) { RootView::Srv } else { RootView::Cbv })).collect(),
            table_entries: slots(r, 4).into_iter().map(|s| (s, r.of(&[1, 8, 20, 40, 80]))).collect(),
            texture_indices,
            ps_heap_access: (!r.one_in(3)).then_some(ps_heap_access),
            ps: (stage && self.r.one_in(2)).then(|| Rc::new(self.binding(false))),
            ..Binding::default()
        }
    }

    /// A submission over the entries `region` of each heap, which nothing uses any more.
    fn submission(&mut self, region: usize) -> Vec<Recorded> {
        for heap in 0..3 {
            for _ in 0..REGION / 2 {
                let at = region * REGION + self.r.below(REGION);
                self.describe(heap, at);
            }
        }
        (0..1 + self.r.below(3)).map(|_| self.list(region)).collect()
    }

    fn list(&mut self, region: usize) -> Recorded {
        let heaps = (0..1 + self.r.below(5)).map(|_| if self.r.one_in(8) { 3 } else { self.r.below(3) }).collect::<Vec<_>>();
        let pipes = [(); 2].map(|()| (0..1 + self.r.below(3)).map(|_| (!self.r.one_in(6)).then(|| self.binding(true))).collect::<Vec<_>>());
        let mut l = Recorded { heaps, pipes, roots: Vec::new(), words: Vec::new(), commands: Vec::new() };
        for _ in 0..self.r.below(8) {
            let dispatch = self.r.one_in(3);
            let start = l.roots.len() as u32;
            // Some lists use more root parameters than the scans keep tables of.
            for _ in 0..if self.r.one_in(12) { 19 } else { self.r.below(8) } {
                let root = match self.r.below(8) {
                    0 => FastRootEntry::None,
                    1 => FastRootEntry::View(if self.r.one_in(6) { 0 } else { self.address() }),
                    2 | 3 => {
                        let words = Span { start: l.words.len() as u32, len: self.r.below(7) as u16 };
                        l.words.extend((0..words.len).map(|_| if self.r.one_in(3) { self.r.below(ENTRIES + 9) as u32 } else { self.r.below(40) as u32 * 4 }));
                        FastRootEntry::Constants(words)
                    }
                    _ => FastRootEntry::Table(self.r.below(l.heaps.len()) as u32, region * REGION + self.r.below(REGION - 90)),
                };
                l.roots.push(root);
            }
            let heap = l.heaps.iter().position(|&h| h != 3).filter(|_| !self.r.one_in(9)).map_or(NONE, |h| h as u32);
            let pipe = self.r.below(l.pipes[usize::from(!dispatch)].len()) as u32;
            let piece = Piece { dispatch, pipe, heap, roots: Span { start, len: (l.roots.len() as u32 - start) as u16 } };
            for _ in 0..1 + self.r.below(3) {
                l.commands.push(piece);
            }
        }
        l
    }

    /// What the title's thread hands on of a list.
    fn work(&self, l: &Recorded) -> ListWork {
        let facts = |pipes: &[Option<Binding>]| pipes.iter().map(|b| b.as_ref().map(BindingFacts::of)).collect();
        let heaps = l.heaps.iter().map(|&i| {
            let h = &self.heaps[i];
            Some(HeapFacts { start: h.start, count: h.count, resource: h.kind == HeapKind::Resource, owned: i != 1 })
        });
        let mut work = ListWork {
            heaps: heaps.collect(),
            compute: facts(&l.pipes[0]),
            graphics: facts(&l.pipes[1]),
            roots: l.roots.clone(),
            words: l.words.clone(),
            pieces: Vec::new(),
        };
        l.commands.iter().for_each(|c| work.add(*c));
        work
    }

    /// The submit thread's scans of the lists not `covered`, with what was found ahead in the others.
    fn finds(&self, lists: &[Recorded], covered: &[bool], draws: Option<&Draws>, names: Option<Names>) -> Finds {
        let host = &self.title.host;
        let mut scan = HeapDrawScan::new_fast(self.memory.clone(), true);
        let mut tables = Vec::new();
        for (l, _) in lists.iter().zip(covered).filter(|&(_, &covered)| !covered) {
            for c in &l.commands {
                let b = l.pipes[usize::from(!c.dispatch)][c.pipe as usize].as_ref();
                let roots = &l.roots[c.roots.range()];
                for (slot, root) in roots.iter().enumerate() {
                    let &FastRootEntry::Table(h, at) = root else { continue };
                    let h = &self.heaps[l.heaps[h as usize]];
                    let span = NativeHost::table_span(h, slot, at, b);
                    if h.kind == HeapKind::Resource && !span.is_empty() {
                        tables.push((h.start, span.start, span.end, true));
                    }
                }
                let Some(b) = b.filter(|b| c.heap != NONE && bake::is_heap_draw(b)) else { continue };
                let roots = roots.iter().enumerate().filter_map(|(slot, root)| {
                    let root = match *root {
                        FastRootEntry::None => return None,
                        FastRootEntry::View(at) => RootRef::View(at),
                        FastRootEntry::Table(h, at) => RootRef::Table(&self.heaps[l.heaps[h as usize]], at),
                        FastRootEntry::Constants(words) => RootRef::Constants(&l.words[words.range()]),
                    };
                    Some((slot, root))
                });
                let heap = &self.heaps[l.heaps[c.heap as usize]];
                if c.dispatch {
                    scan.visit_dispatch(&self.title, b, heap, roots, None);
                } else {
                    scan.visit_draw(&self.title, b, heap, roots, None);
                }
            }
        }
        let found: HeapFound<Recording> = draws
            .iter()
            .flat_map(|d| &d.found)
            .map(|f| {
                let heap = self.heaps[lists[f.list as usize].heaps[f.heap as usize]].clone();
                (heap, f.indices.clone(), "ahead".into(), f.commands, if f.dispatch { Work::Dispatches } else { Work::Draws })
            })
            .collect();
        scan.absorb(&self.title, &found);
        let mut keys = host.resources_named_from_tables(tables);
        keys.extend(names.into_iter().flat_map(|n| n.keys));
        (scan.found_sorted_by_work(), keys)
    }

    /// Everything by the submit thread itself.
    fn own(&self, lists: &[Recorded]) -> Finds {
        self.finds(lists, &vec![false; lists.len()], None, None)
    }
}

static GO_ON: fn() -> bool = || false;

/// What is found ahead is what the submit thread finds when it gets there, or it is refused: whatever
/// is mapped, unmapped, released, made and moved in between. Without the question whether it still
/// holds, each kind of change does lead to something else being found.
#[test]
fn what_is_found_ahead_is_found_later_or_refused() {
    let mut would_have_missed = HashMap::<(bool, usize), u32>::default();
    let (mut kept, mut refused, mut found, mut named, mut only_there) = (0, 0, 0, 0, 0);
    for guest in [false, true] {
        let mut w = World::new(0x51a1_7e57 + u64::from(guest), guest);
        let env = w.env();
        let mut memo = Memo::default();
        for round in 0..5000 {
            let lists = w.submission(round % REGIONS);
            // A list executed again is not handed on.
            let mut work: Vec<_> = lists.iter().map(|l| Some(w.work(l))).collect();
            if w.r.one_in(4) {
                let at = w.r.below(work.len());
                work[at] = None;
            }
            let of = |w: &World, covered: &[bool], d: Option<&Draws>, n: Option<Names>| w.finds(&lists, covered, d, n);
            let draws = draws(&env, &work, &mut memo, &GO_ON).expect("nothing in its way");
            let names = names(&env, &work, &mut memo, &GO_ON).expect("nothing in its way");
            let covered = draws.covered.clone();
            assert_eq!(covered, names.covered);
            assert!(covered.iter().zip(&work).all(|(&c, w)| c == w.is_some()));
            let kind = w.r.below(CHANGES.len() + 1);
            for _ in 0..w.r.below(4) {
                if let Some(&change) = CHANGES.get(kind) {
                    w.change(change);
                }
            }
            let own = w.own(&lists);
            let still = [
                draws.still_true(&w.memory, &w.title.host.copy_buffers()),
                names.still_true(&w.memory, &w.title.host.copy_buffers()),
            ];
            // The commands counted, each kind of work and heap apart.
            for f in &draws.found {
                let l = &lists[f.list as usize];
                assert!(l.commands.iter().any(|c| (c.dispatch, c.pipe, c.heap) == (f.dispatch, f.pipe, f.heap)));
            }
            let walked = (names.tables.clone(), names.tickets.clone());
            let ahead = of(&w, &covered, Some(&draws), Some(names));
            for (part, still) in [(0, still[0]), (1, still[1])] {
                let same = if part == 0 { ahead.0 == own.0 } else { ahead.1 == own.1 };
                assert!(same || !still, "round {round}, guest {guest}, part {part}: {:?}", CHANGES.get(kind));
                if !same {
                    *would_have_missed.entry((part == 1, kind)).or_default() += 1;
                }
                if still { kept += 1 } else { refused += 1 }
            }
            found += own.0.iter().flatten().map(|(_, ix)| ix.len()).sum::<usize>();
            named += own.1.len();
            // The look at the same entries as the work is encoded finds what was written since.
            if still[1] {
                for _ in 0..w.r.below(20) {
                    let (heap, at) = (w.r.below(3), round % REGIONS * REGION + w.r.below(REGION));
                    w.describe(heap, at);
                }
                let left = w.title.host.named_since().expect("read in place");
                w.title.host.walked_ahead(&walked.0, &walked.1);
                let since = w.title.host.named_since().expect("read in place");
                let now = w.own(&lists).1;
                assert!(since.is_subset(&now), "round {round}");
                assert!(now.iter().all(|k| ahead.1.contains(k) || since.contains(k)), "round {round}");
                only_there += usize::from(!now.iter().all(|k| ahead.1.contains(k) || left.contains(k)));
            }
        }
    }
    assert!(found > 50_000 && named > 20_000, "{found} entries, {named} names");
    assert!(kept > refused && refused > 500, "{kept} kept, {refused} refused");
    assert!(only_there > 500, "{only_there} looks needed the entries gone over ahead");
    // The question is what keeps them right: without it all of these are wrong.
    let missed = |names: bool, change: Change| {
        let kind = CHANGES.iter().position(|&c| c == change).unwrap();
        would_have_missed.get(&(names, kind)).copied().unwrap_or(0)
    };
    for change in CHANGES {
        assert!(missed(false, change) > 5, "{change:?}: {would_have_missed:?}");
    }
    assert!(missed(true, Change::Release) > 10, "{would_have_missed:?}");
}

/// Ends the helper also when a check fails: the scope waits for it.
struct End<'a>(&'a Line);

impl Drop for End<'_> {
    fn drop(&mut self) {
        self.0.end();
    }
}

/// The same with the helper on its thread, and submissions and changes that come while it reads.
#[test]
fn submissions_arrive_while_the_helper_reads() {
    let mut w = World::new(0x7e57_0b5e, false);
    let line = Line::new(w.env());
    let mut waiting = VecDeque::new();
    let (mut arrived, mut draws, mut names) = (0, [0; 2], [0; 2]);
    std::thread::scope(|s| {
        s.spawn(|| line.run());
        let _end = End(&line);
        line.synced(0, false);
        for step in 0..30_000 {
            match w.r.below(8) {
                0..=2 if waiting.len() < 6 => {
                    let lists = w.submission(arrived % REGIONS);
                    let stamp = Stamp::next();
                    line.push(Ahead::new(stamp, lists.iter().map(|l| (!w.r.one_in(9)).then(|| w.work(l))).collect()));
                    waiting.push_back((stamp, lists));
                    arrived += 1;
                }
                3 => {
                    let change = w.r.of(&CHANGES);
                    w.change(change);
                }
                4 => std::thread::yield_now(),
                5 if w.r.one_in(8) => std::thread::sleep(Duration::from_micros(200)),
                _ => {
                    let Some((stamp, lists)) = waiting.pop_front() else { continue };
                    let ready = line.begin(stamp);
                    let host = &w.title.host;
                    let own = w.own(&lists);
                    for (got, count) in [(ready.draws.is_some(), &mut draws), (ready.names.is_some(), &mut names)] {
                        count[0] += usize::from(got);
                    }
                    if let Some(d) = ready.draws.filter(|d| d.still_true(&w.memory, &host.copy_buffers())) {
                        assert_eq!(w.finds(&lists, &d.covered, Some(&d), None).0, own.0, "step {step}");
                        draws[1] += 1;
                    }
                    if let Some(n) = ready.names.filter(|n| n.still_true(&w.memory, &host.copy_buffers())) {
                        let covered = n.covered.clone();
                        assert_eq!(w.finds(&lists, &covered, None, Some(n)).1, own.1, "step {step}");
                        names[1] += 1;
                    }
                    line.synced(0, false);
                }
            }
        }
    });
    let some = |[made, used]: [usize; 2]| made > arrived / 10 && used > arrived / 20;
    assert!(arrived > 3000 && some(draws) && some(names), "{arrived} arrived; draws {draws:?}, names {names:?} made and used");
}

/// Waits up to ten seconds.
fn until(what: &str, mut is: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !is() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_micros(100));
    }
}

/// Once the submit thread has asked for a scan the helper reads nothing for it any more, and it
/// begins none it was too late for.
#[test]
fn the_helper_reads_nothing_for_a_submission_taken() {
    let task = Task::<u32>::new();
    let reading = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            task.run(|stop| {
                reading.store(true, Ordering::SeqCst);
                until("told to stop", || stop.load(Ordering::Relaxed));
                std::thread::sleep(Duration::from_millis(5));
                reading.store(false, Ordering::SeqCst);
                None
            });
        });
        until("begun", || reading.load(Ordering::SeqCst));
        assert!(matches!(task.collect(Duration::from_millis(1)), Got::Late));
        assert!(!reading.load(Ordering::SeqCst), "still at it");
    });
    let task = Task::<u32>::new();
    assert!(task.is_open());
    assert!(matches!(task.collect(Duration::ZERO), Got::NotBegun));
    task.run(|_| panic!("the submission is taken"));
    let task = Task::new();
    task.run(|_| Some(7));
    assert!(matches!(task.collect(Duration::ZERO), Got::Made(Some(7))));
}

/// A heap the title released is not read, what was found in it before is refused, and the release
/// waits while the helper reads. Memory the title placed a heap in is asked for first.
#[test]
fn a_heap_released_is_left_alone() {
    let mut w = World::new(0x4ea9, false);
    let env = w.env();
    let mut memo = Memo::default();
    let mut lists = Vec::new();
    // A list that reads its tables in the first heap and in the second, which the title placed.
    for heap in [0, 1] {
        w.submission(0);
        lists.push(Recorded { heaps: vec![heap], ..draw(Binding::default(), vec![FastRootEntry::Table(0, 3)], Vec::new()) });
    }
    let work = lists.iter().map(|l| [Some(w.work(l))]).collect::<Vec<_>>();
    let closed = Env { readable: |_, _| false, ..w.env() };
    for (i, readable) in [(0, true), (1, false)] {
        assert_eq!(draws(&closed, &work[i], &mut memo, &GO_ON).is_some(), readable);
        assert_eq!(names(&closed, &work[i], &mut memo, &GO_ON).is_some(), readable);
        assert!(draws(&env, &work[i], &mut memo, &|| true).is_none(), "told to stop");
        assert!(names(&env, &work[i], &mut memo, &|| true).is_none(), "told to stop");
    }
    let d = draws(&env, &work[0], &mut memo, &GO_ON).unwrap();
    let n = names(&env, &work[0], &mut memo, &GO_ON).unwrap();
    let holds = || (d.still_true(&w.memory, &w.title.host.copy_buffers()), n.still_true(&w.memory, &w.title.host.copy_buffers()));
    assert_eq!(holds(), (true, true));
    let start = w.heaps[0].start;
    let gone = AtomicBool::new(false);
    std::thread::scope(|s| {
        let reads = live();
        s.spawn(|| {
            heap_gone(start);
            gone.store(true, Ordering::SeqCst);
        });
        std::thread::sleep(Duration::from_millis(20));
        assert!(!gone.load(Ordering::SeqCst), "released while it is read");
        drop(reads);
        until("released", || gone.load(Ordering::SeqCst));
    });
    assert_eq!(holds(), (false, false));
    // Another heap in the same place is another heap.
    heap_made(start, ENTRIES);
    assert_eq!(holds(), (false, false));
    assert!(draws(&env, &work[0], &mut memo, &GO_ON).is_some());
    heap_gone(start);
    assert!(draws(&env, &work[0], &mut memo, &GO_ON).is_none() && names(&env, &work[0], &mut memo, &GO_ON).is_none());
}

/// The words that lead to a texture index are as much of what was read as a buffer looked through.
#[test]
fn a_word_followed_to_a_texture_index_is_watched() {
    let w = World::new(0x3a7e, false);
    let pages = [3, 7, 11];
    for (at, page) in pages.into_iter().enumerate() {
        let (key, place) = (0x3_1000_0000 + at * 64, (TITLE + page * PAGE) as u64);
        w.memory.mapped(place as usize, PAGE, &w.pools[0], at * PAGE);
        w.title.host.register_buffer(key, place, 2048);
        descriptor::record(w.heaps[0].start + at as u64 * STEP, View::Shader(key, None));
    }
    // One offset is a root constant, the other a word of the second buffer.
    let index = StageTextureIndex { table: 0, entry: 0, constants: 1, dword: 1, mask: 0x3c, byte_offset: 256, base_view: None, stride: 0, wide: false };
    let from_view = StageTextureIndex { entry: 2, base_view: Some((0, 1)), ..index };
    let binding = Binding { texture_indices: vec![index, from_view], ..Binding::default() };
    let words = FastRootEntry::Constants(Span { start: 0, len: 2 });
    let list = draw(binding, vec![FastRootEntry::Table(0, 0), words], vec![!0, 8]);
    for (at, page) in pages.into_iter().enumerate() {
        let d = draws(&w.env(), &[Some(w.work(&list))], &mut Memo::default(), &GO_ON).unwrap();
        let holds = || d.still_true(&w.memory, &w.title.host.copy_buffers());
        w.memory.mapped(TITLE + 9 * PAGE, PAGE, &w.pools[1], 0);
        assert!(holds());
        w.memory.mapped(TITLE + page * PAGE, PAGE, &w.pools[1], at * PAGE);
        assert!(!holds(), "the word in buffer {at}");
    }
    (0..3).for_each(|at| descriptor::forget(0x3_1000_0000 + at * 64));
}

/// The copy of the registered buffers logs what changes, and says so when it has forgotten some of it.
#[test]
fn the_log_of_buffers_tells_what_changed() {
    let buffers = Buffers::default();
    let since = |n| buffers.read().changed_since(n).map(|keys| keys.collect::<Vec<_>>());
    buffers.set(1, Some((0x100, 16)));
    buffers.set(1, Some((0x100, 16)));
    buffers.set(2, None);
    assert_eq!((since(0), since(1)), (Some(vec![1]), Some(vec![])));
    buffers.set(1, None);
    buffers.set(3, Some((0x200, 16)));
    assert_eq!((since(0), since(2)), (Some(vec![3, 1, 1]), Some(vec![3])));
    for key in 0..Buffers::LOG {
        buffers.set(key, Some((key as u64, 8)));
    }
    assert_eq!((since(2), since(3).map(|keys| keys.len())), (None, Some(Buffers::LOG)));
    let lies = |key| buffers.read().lies(key);
    assert_eq!((lies(1), lies(Buffers::LOG)), (Some((1, 8)), None));
}

/// Constants in memory of no pool are a resource's own: once any resource went they are not trusted.
#[test]
fn memory_of_a_resource_is_not_trusted_after_a_release() {
    let w = World::new(0x0b57, false);
    let own = vec![5u32; bake::CBV_BYTES / 4];
    let constants = Binding { views: vec![(0, RootView::Cbv)], ..Binding::default() };
    let list = draw(constants, vec![FastRootEntry::View(own.as_ptr() as u64)], Vec::new());
    let d = draws(&w.env(), &[Some(w.work(&list))], &mut Memo::default(), &GO_ON).unwrap();
    assert_eq!(d.found[0].indices, [5]);
    let holds = || d.still_true(&w.memory, &w.title.host.copy_buffers());
    assert!(holds());
    crate::resource::object_changed();
    assert!(!holds());
}

/// The helper takes the next submission's draws, then its names once they are due, and looks at the
/// draws of those behind it, but not at their names: those are taken once a frame.
#[test]
fn the_helper_takes_what_comes_next_first() {
    let mut w = World::new(0x0f1e, false);
    let line = Line::new(w.env());
    let mut push = || {
        let lists = w.submission(0);
        let ahead = Ahead::new(Stamp::next(), lists.iter().map(|l| Some(w.work(l))).collect());
        line.push(ahead.clone());
        ahead
    };
    let all: Vec<_> = (0..DEEP + 2).map(|_| push()).collect();
    std::thread::scope(|s| {
        s.spawn(|| line.run());
        let _end = End(&line);
        until("draws", || all[..DEEP].iter().all(|a| matches!(*a.draws.state(), State::Done(Some(_)))));
        // The names wait until the submit thread said of which frame it has some.
        std::thread::sleep(Duration::from_millis(5));
        assert!(all[DEEP..].iter().all(|a| a.draws.is_open()) && all.iter().all(|a| a.names.is_open()));
        let frame = crate::frame::current();
        line.synced(frame.max(1), false);
        std::thread::sleep(Duration::from_millis(5));
        assert!(frame == 0 || all[0].names.is_open(), "this frame's names are taken");
        line.synced(frame.max(1), true);
        until("names", || !all[0].names.is_open());
        assert!(all[1..].iter().all(|a| a.names.is_open()));
        // A submission nobody handed on leaves the others where they are.
        let ready = line.begin(Stamp::next());
        assert!(ready.draws.is_none() && ready.names.is_none() && line.queue().waiting.len() == all.len());
        line.synced(0, false);
        until("made", || matches!(*all[0].names.state(), State::Done(_)));
        let ready = line.begin(all[0].stamp);
        assert!(ready.draws.is_some() && ready.names.is_some());
        until("one more", || !all[DEEP].draws.is_open());
        assert!(all[1].names.is_open(), "not before the submit thread has made its own");
        line.synced(0, false);
        until("the next names", || !all[1].names.is_open());
    });
}

/// A scan told to stop gives up within 256 entries and at the next command, also in a table longer than
/// that and in many small ones that touch. What it finds in those is what the submit thread finds.
#[test]
fn a_scan_told_to_stop_gives_up_soon() {
    let mut w = World::new(0x5709, false);
    (0..REGIONS).for_each(|region| drop(w.submission(region)));
    let env = w.env();
    let mut memo = Memo::default();
    let long = Binding { table_entries: vec![(0, 1900)], ..Binding::default() };
    let small = Binding { table_entries: vec![(0, 24)], ..Binding::default() };
    let mut many = draw(small, (0..79).map(|i| FastRootEntry::Table(0, i * 24)).collect(), Vec::new());
    many.commands = (0..79).map(|start| Piece { dispatch: false, pipe: 0, heap: 0, roots: Span { start, len: 1 } }).collect();
    for (list, commands) in [(draw(long, vec![FastRootEntry::Table(0, 7)], Vec::new()), 1), (many, 79)] {
        let (work, lists) = ([Some(w.work(&list))], [list]);
        let asked = std::cell::Cell::new(0);
        let at = |last: usize| {
            asked.set(0);
            move |asked: &std::cell::Cell<usize>| {
                asked.set(asked.get() + 1);
                asked.get() == last
            }
        };
        let never = at(0);
        let d = draws(&env, &work, &mut memo, &|| never(&asked)).unwrap();
        let looks_draws = asked.get();
        let never = at(0);
        let n = names(&env, &work, &mut memo, &|| never(&asked)).unwrap();
        let looks_names = asked.get();
        assert!(looks_draws >= commands.max(1900 / LOOK) && looks_names >= 1900 / LOOK, "{looks_draws}, {looks_names}");
        for last in 1..=looks_draws {
            let stop = at(last);
            assert!(draws(&env, &work, &mut memo, &|| stop(&asked)).is_none() && asked.get() == last, "draws, look {last}");
        }
        for last in 1..=looks_names {
            let stop = at(last);
            assert!(names(&env, &work, &mut memo, &|| stop(&asked)).is_none() && asked.get() == last, "names, look {last}");
        }
        assert_eq!(w.finds(&lists, &[true], Some(&d), Some(n)), w.own(&lists));
    }
}

/// Hundreds of buffers may come and go between a scan and its use: the submit thread asks for each
/// whether the scan went by it, with the title lock held.
#[test]
fn buffers_that_come_and_go_elsewhere_cost_the_question_little() {
    let w = World::new(0xb0f5, false);
    let buffers = w.title.host.copy_buffers();
    let mut read = Read::begin(&w.env());
    // More than one submission of the title's goes by, and no order to find one in.
    read.asked = (0..40_000).map(|i| i * 7919 % 40_000 * 64).collect();
    read.seal();
    for i in 0..1000 {
        buffers.set(0x9_0000_0000 + i * 64, Some((0x1000, 64)));
    }
    let ask = || {
        let from = Instant::now();
        assert!(read.still_true(&w.memory, &buffers));
        from.elapsed()
    };
    let best = (0..20).map(|_| ask()).min().unwrap();
    println!("asked after 1,000 buffers came: {best:?}");
    assert!(best < Duration::from_millis(1), "{best:?}");
    buffers.set(64 * 39_999, Some((0x1000, 64)));
    assert!(!read.still_true(&w.memory, &buffers));
}

/// Two results differ either because one of the scans is wrong or because the title wrote in between,
/// and it writes all the while.
#[test]
fn verify_blames_a_scan_only_for_what_both_find_in_the_same_bytes() {
    // What the two scans find, look by look: the submit thread's from the first on.
    let judged = |ahead: u32, own: &[u32], again: &[Option<u32>]| {
        let (mut own, mut again) = (own.iter().copied().cycle(), again.iter().copied().cycle());
        judge(&ahead, own.next().unwrap(), || own.next().unwrap(), || again.next().unwrap())
    };
    assert_eq!(judged(5, &[5], &[None]), Verdict::Same);
    assert_eq!(judged(4, &[5], &[Some(5)]), Verdict::Written);
    assert_eq!(judged(4, &[5], &[Some(4)]), Verdict::Differs);
    assert_eq!(judged(4, &[5, 6, 6], &[Some(4)]), Verdict::Differs, "written once meanwhile");
    assert_eq!(judged(4, &[5], &[Some(9), Some(5)]), Verdict::Written, "written, and written back");
    assert_eq!(judged(4, &[5, 6], &[Some(4)]), Verdict::Restless, "never the same around the other");
    assert_eq!(judged(4, &[5], &[None]), Verdict::Restless);
}

/// `verify` on a title that keeps the rule: nothing an executed list binds is written, but what lies
/// right behind is, for the next lists, and both scans read that too.
#[test]
fn verify_takes_the_titles_next_writes_for_what_they_are() {
    let w = World::new(0xc0de, false);
    let page = w.pools[0].base as *mut u32;
    w.memory.mapped(TITLE + 3 * PAGE, PAGE, &w.pools[0], 0);
    // SAFETY: the pool's first page.
    (0..PAGE / 4).for_each(|i| unsafe { page.add(i).write_volatile(0x3f80_0000) });
    let entry = |at: u64| w.heaps[0].start + at * STEP;
    // SAFETY: entries of the heap.
    (0..64).for_each(|at| unsafe { (entry(at) as *mut [u32; 8]).write([0; 8]) });
    let key = 0x3_2000_0000;
    descriptor::record(entry(0), View::Shader(key, None));
    // The shader reads the 256 bytes of constants bound, and a table of 8 entries.
    let binding = Binding { views: vec![(0, RootView::Cbv)], table_entries: vec![(1, 8)], ..Binding::default() };
    let lists = [draw(binding, vec![FastRootEntry::View((TITLE + 3 * PAGE) as u64), FastRootEntry::Table(0, 0)], Vec::new())];
    let work = [Some(w.work(&lists[0]))];
    let scan = || {
        let mut memo = Memo::default();
        (draws(&w.env(), &work, &mut memo, &GO_ON).unwrap(), names(&w.env(), &work, &mut memo, &GO_ON).unwrap())
    };
    let judged = |(d, n): (Draws, Names)| {
        let host = &w.title.host;
        assert!(d.still_true(&w.memory, &host.copy_buffers()) && n.still_true(&w.memory, &host.copy_buffers()));
        let found = |(d, n): (Draws, Names)| w.finds(&lists, &[true], Some(&d), Some(n));
        let (ahead, own) = (found((d, n)), w.own(&lists));
        let draws = judge(&ahead.0, own.0, || w.own(&lists).0, || Some(found(scan()).0));
        (draws, judge(&ahead.1, own.1, || w.own(&lists).1, || Some(found(scan()).1)))
    };
    assert_eq!(judged(scan()), (Verdict::Same, Verdict::Same));
    let ahead = scan();
    // The next list's constants go right behind, and its table.
    // SAFETY: the pool's first page.
    unsafe { page.add(64).write_volatile(7) };
    descriptor::record(entry(8), View::Shader(key + 64, None));
    assert_eq!(judged(ahead), (Verdict::Written, Verdict::Written));
    // Also while another thread goes on writing there.
    let over = AtomicBool::new(false);
    let mut met = [0u32; 4];
    std::thread::scope(|s| {
        let (page, over) = (page as usize, &over);
        s.spawn(move || {
            for i in 0.. {
                if over.load(Ordering::Relaxed) {
                    return;
                }
                // SAFETY: as above.
                unsafe { (page as *mut u32).add(64 + i % 900).write_volatile(i as u32 % 2000) };
                (0..i % 7 * 300).for_each(|_| std::hint::spin_loop());
            }
        });
        let end = Instant::now() + Duration::from_secs(20);
        while met[1..].iter().sum::<u32>() < 100 && Instant::now() < end {
            let ahead = scan();
            (0..1000).for_each(|_| std::hint::spin_loop());
            met[judged(ahead).0 as usize] += 1;
        }
        over.store(true, Ordering::Relaxed);
    });
    println!("while the title writes behind the constants: {met:?} (the same, written, restless, wrong)");
    assert!(met[Verdict::Differs as usize] == 0 && met[1..].iter().sum::<u32>() == 100, "{met:?}");
    // A scan that goes by other rules is found out: this one is of a list with nothing bound.
    let none = [Some(w.work(&draw(Binding::default(), Vec::new(), Vec::new())))];
    let wrong = || {
        let mut memo = Memo::default();
        (draws(&w.env(), &none, &mut memo, &GO_ON).unwrap(), names(&w.env(), &none, &mut memo, &GO_ON).unwrap())
    };
    let found = |(d, n): (Draws, Names)| w.finds(&lists, &[true], Some(&d), Some(n));
    let (ahead, own) = (found(wrong()), w.own(&lists));
    assert_eq!(judge(&ahead.0, own.0, || w.own(&lists).0, || Some(found(wrong()).0)), Verdict::Differs);
    assert_eq!(judge(&ahead.1, own.1, || w.own(&lists).1, || Some(found(wrong()).1)), Verdict::Differs);
    descriptor::forget(key);
    descriptor::forget(key + 64);
}

/// The title may map other memory where it placed a heap: what was found in it before is refused.
#[test]
fn a_placed_heap_mapped_anew_is_read_again() {
    let mut w = World::new(0x91ac, false);
    let list = Recorded { heaps: vec![1], ..draw(Binding::default(), vec![FastRootEntry::Table(0, 3)], Vec::new()) };
    w.submission(0);
    let (env, work, mut memo) = (w.env(), [Some(w.work(&list))], Memo::default());
    let d = draws(&env, &work, &mut memo, &GO_ON).unwrap();
    let n = names(&env, &work, &mut memo, &GO_ON).unwrap();
    let holds = || (d.still_true(&w.memory, &w.title.host.copy_buffers()), n.still_true(&w.memory, &w.title.host.copy_buffers()));
    assert_eq!(holds(), (true, true));
    w.memory.mapped(w.heaps[1].start as usize & !(PAGE - 1), PAGE, &w.pools[1], 0);
    assert_eq!(holds(), (false, false));
}

/// As [`memory_of_a_resource_is_not_trusted_after_a_release`], for the single word an index is in: the
/// buffer around it is too long to be looked through.
#[test]
fn a_word_of_a_resource_is_not_trusted_after_a_release() {
    let w = World::new(0x0b58, false);
    let own = vec![9u32; 16_384];
    let (mut res, mut d) = ([0; 14], [0; 16]);
    res[0] = 1;
    (d[0], d[1], d[4], d[6], d[8]) = (39, 1, 0, 16_384, 1);
    let place = own.as_ptr() as u64;
    (d[10], d[11]) = (place as u32, (place >> 32) as u32);
    // SAFETY: entries of the heap.
    (0..64).for_each(|at| unsafe { ((w.heaps[0].start + at * STEP) as *mut [u32; 8]).write([0; 8]) });
    descriptor::record(w.heaps[0].start, View::Placed(false, res, d));
    let index = StageTextureIndex { table: 0, entry: 0, constants: 1, dword: 0, mask: !3, byte_offset: 0, base_view: None, stride: 0, wide: false };
    let binding = Binding { texture_indices: vec![index], ..Binding::default() };
    let list = draw(binding, vec![FastRootEntry::Table(0, 0), FastRootEntry::Constants(Span { start: 0, len: 1 })], vec![8]);
    let d = draws(&w.env(), &[Some(w.work(&list))], &mut Memo::default(), &GO_ON).unwrap();
    assert!(d.found[0].indices.contains(&9), "{:?}", d.found[0].indices);
    let holds = || d.still_true(&w.memory, &w.title.host.copy_buffers());
    assert!(holds());
    crate::resource::object_changed();
    assert!(!holds());
}

/// A scan waited for in vain says that the helper has no core: the submit thread waits for no other until
/// it met none half done in 32 submissions.
#[test]
fn after_a_late_scan_none_is_waited_for() {
    let mut w = World::new(0x1a7e, false);
    let quickest = (0..5).map(|_| {
        let line = Line::new(w.env());
        // No helper: a scan is begun and never done, or not begun.
        let mut begin = |state: State<Draws>| {
            let lists = w.submission(0);
            let a = Ahead::new(Stamp::next(), lists.iter().map(|l| Some(w.work(l))).collect());
            *a.draws.state() = state;
            line.push(a.clone());
            let from = Instant::now();
            assert!(line.begin(a.stamp).draws.is_none());
            from.elapsed()
        };
        assert!(begin(State::Running) >= PATIENCE);
        let none = (0..NO_CORE).map(|_| begin(State::Running)).sum::<Duration>();
        for _ in 0..NO_CORE {
            begin(State::Open);
        }
        assert!(begin(State::Running) >= PATIENCE, "one more try");
        none
    });
    let quickest = quickest.min().unwrap();
    assert!(quickest < PATIENCE * NO_CORE / 2, "{quickest:?}");
}
