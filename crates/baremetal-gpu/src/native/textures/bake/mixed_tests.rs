//! All repairs at once over a long random life of a title: textures are written with and without a word, covered by
//! other things, made small, their memory is taken away and mapped anew, records and tables are written over, and work of
//! both kinds reads them, with the ways of checking a table that the settings choose from. What work reads is what is in
//! memory, nothing is made again by turns once the title is quiet, and what is remembered of it does not grow.

use super::cloth::tests::{Draw, place};
use super::words::records_tests::{RECORD, TABLE_AT, WORDS, layer_sized, page_in, write_number};
use super::*;
use crate::native::host::mirror_tests::Recording;
use crate::native::list::{NativeList, Root, StageHeapAccess, StageHeapElem};
use crate::native::table_reach::{FORCED, Mode};
use crate::native::textures::marks::note;
use crate::native::textures::{HEAP_READ_KEEP, retained, watch};
use crate::native::typed_entries::TypedEntries;
use baremetal_backend::resources::DrawCall;

const ENTRIES: usize = 64;
const FIRST: usize = 8;
/// An entry for the things that are placed over textures.
const SPARE: usize = 60;

impl Title<Recording> {
    /// How many things the host remembers of textures, beside the textures themselves.
    fn remembered(&self) -> [usize; 8] {
        [
            self.marks.remembered(), self.once.remembered(), self.heap_read.len(), self.trimmed.len(), self.shrunk.len(),
            self.unloaded.len(), self.pending.len(), self.textures.len(),
        ]
    }
}

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n
    }
}

struct Tex {
    key: usize,
    at: usize,
    len: usize,
    value: u8,
    /// Nobody heard of its last store, and no work whose result is kept has read it since.
    silent: bool,
}

struct World {
    d: Draw,
    painter: Binding,
    /// Work of every picture, which reads entries of its table.
    person: Binding,
    tex: Vec<Tex>,
    rng: Rng,
    /// The entry the record of each material names.
    named: Vec<Option<usize>>,
    picture: u64,
    work: Option<u64>,
    what: String,
    /// What was done last, for a test that fails.
    done: Vec<(u64, usize, usize)>,
    /// Textures that were given up as covered, their entries emptied.
    emptied: usize,
}

impl World {
    fn new(seed: u64, mode: Mode, swap: bool) -> Self {
        let (mut d, _) = page_in(ENTRIES);
        let painter = d.b.clone();
        let places = (0..12).map(|n| (0x14000 + n * 0x3000, [32u32, 32], 1, 0x2000)).chain([
            (0x40000, [256, 128], 1, 0x20000),
            (0x68000, [256, 128], 1, 0x20000),
            (0xa0000, [256, 256], 4, 0x58000),
        ]);
        let mut tex = Vec::new();
        for (n, (at, side, mips, len)) in places.enumerate() {
            d.s.memory[at..at + len].fill(0x11);
            let key = layer_sized(&mut d, FIRST + n, at, side, mips);
            tex.push(Tex { key, at, len, value: 0x11, silent: false });
        }
        d.s.submit(&[]);
        let mut reads = TypedEntries::default();
        let entries: Vec<_> = (0..tex.len()).map(|n| StageHeapElem::Table { slot: 1, offset: (FIRST + n) as u32, writes: false }).collect();
        entries.iter().for_each(|e| if let StageHeapElem::Table { slot, offset, .. } = *e { assert!(reads.add(slot, offset)) });
        let person = Binding {
            ps_heap_access: Some(StageHeapAccess { bounded: entries, unbounded: false, unbounded_writes: false }),
            table_entries: vec![(0, 1), (1, (FIRST + tex.len()) as _)],
            table_reads: Some(reads),
            ..Binding::default()
        };
        // It has run in every picture so far.
        (1..=600).for_each(|p| _ = person.runs.keeps(p));
        FORCED.set(Some(mode));
        let t = &mut d.s.t;
        t.once.keeps.on = baremetal_core::switches::KEPT_WORK.on();
        (t.incoming.fill_first, t.incoming.swap.on) = (swap, swap);
        t.host.backend.ahead.set(true);
        t.kept = crate::native::textures::kept::Kept::new(0);
        let what = format!("seed {seed:#x}, {mode:?}, swap {swap}");
        Self { d, painter, person, tex, rng: Rng(seed), named: vec![None; 107], picture: 600, work: None, what, done: Vec::new(), emptied: 0 }
    }

    fn store(&mut self, n: usize, heard: bool) {
        let value = 1 + self.rng.below(250) as u8;
        let t = &mut self.tex[n];
        self.d.s.memory[t.at..t.at + t.len].fill(value);
        (t.value, t.silent) = (value, !heard);
        if heard {
            note(self.d.s.address(t.at), t.len);
        }
    }

    fn list(&mut self, of: Binding) -> NativeList<Recording> {
        self.d.b = of;
        let list = self.d.lists("mesh", DrawCall::Mesh { groups: [1, 1, 1] }).pop().unwrap().pop().unwrap();
        Rc::try_unwrap(list).unwrap_or_else(|_| panic!("nobody else has it"))
    }

    /// A submission of the page painter, of a person's draw, of both, or of nothing.
    fn submit(&mut self, paints: bool, draws: bool) {
        self.picture += 1;
        crate::frame::FOR_TEST.set(Some(self.picture));
        if let Some(mark) = &mut self.work {
            *mark += 1;
            self.d.s.t.host.backend.work.set(Some((*mark, *mark - 2)));
        }
        let mut lists = Vec::new();
        if paints {
            let painter = self.painter.clone();
            lists.push((self.list(painter), Vec::new()));
        }
        // Another draw has the program in every picture: no work whose result is kept, so its table alone says what it reads.
        self.person.runs.keeps(self.picture);
        if draws {
            let person = self.person.clone();
            lists.push((self.list(person), Vec::new()));
        }
        // `Title::submit` has the scan on the phone and the Mac only.
        self.d.s.t.keep_heap_draw_sources_in(lists.iter().map(|(l, _)| l), FastMode::On);
        self.d.s.t.submit(0x10, lists);
        self.d.s.t.host.backend.steps.borrow_mut().clear();
        for n in 0..self.tex.len() {
            let entry = FIRST + n;
            let painted = paints && self.named.contains(&Some(n));
            if self.tex[n].silent && painted {
                self.tex[n].silent = false;
            }
            if painted || draws && !self.tex[n].silent {
                let shown = self.d.s.shown(entry);
                assert_ne!(shown, 0, "nothing in entry {entry}, painted {painted}: {}, picture {}", self.what, self.picture);
                let small = self.tex[n].len <= 0x2000;
                if painted || small {
                    assert_eq!(self.d.s.texel(entry), self.tex[n].value, "entry {entry}, painted {painted}: {}, picture {}", self.what, self.picture);
                }
            }
        }
    }

    fn step(&mut self) {
        let (n, what) = (self.rng.below(self.tex.len()), self.rng.below(20));
        self.done.push((self.picture, what, n));
        match what {
            0..5 => self.store(n, true),
            5..8 => self.store(n, false),
            8 => {
                // Something else over its memory, while no work names it: it is given up and emptied.
                let (at, high) = (self.tex[n].at - 0x80, 8 + self.rng.below(4) as u32);
                self.work = None;
                self.d.s.t.host.backend.work.set(None);
                place(&mut self.d.s, SPARE, at, high);
                let rows = self.d.s.address(0x6000) as u64;
                crate::descriptor::record(self.d.s.records[SPARE].as_ptr() as u64, View::Constant(rows, 48));
                (0..HEAP_READ_KEEP + 8).for_each(|_| self.submit(false, false));
                self.emptied += usize::from(self.d.s.t.host.is_covered(self.tex[n].key));
            }
            9 => {
                // Its memory goes and comes back, with other bytes.
                let (at, len) = (self.tex[n].at, self.tex[n].len);
                self.d.s.unmap(at, len);
                (0..self.rng.below(3)).for_each(|_| self.submit(false, false));
                self.d.s.map(at, len);
                self.store(n, true);
            }
            10 | 11 => {
                let (m, name) = (self.rng.below(107), self.rng.below(4) != 0);
                write_number(&mut self.d, m, if name { FIRST + n } else { 0 });
                self.named[m] = name.then_some(n);
            }
            12 => {
                if self.work.is_none() {
                    _ = self.d.s.t.shrink_deep(self.tex[n].key);
                }
            }
            13 => {
                // The title makes the same view again, over the same record.
                let (side, mips) = match n { 0..12 => ([32, 32], 1), 12 | 13 => ([256, 128], 1), _ => ([256, 256], 4) };
                layer_sized(&mut self.d, FIRST + n, self.tex[n].at, side, mips);
                self.d.s.keys.pop();
            }
            14 => {
                self.work = match self.work { None => Some(10), Some(_) => None };
                self.d.s.t.host.backend.work.set(self.work.map(|m| (m, m - 2)));
            }
            15 => watch(|w| w.released(self.tex[n].key)),
            _ => {}
        }
        let (paints, draws) = (self.rng.below(3) == 0, self.rng.below(3) != 0);
        self.submit(paints, draws);
    }

    fn copies(&self) -> Vec<(u64, u64)> {
        self.tex.iter().map(|t| self.d.s.t.textures.get(&t.key).map_or((0, 0), |t| (t.serial, t.uploads))).collect()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        FORCED.set(None);
        crate::frame::FOR_TEST.set(None);
        if std::thread::panicking() {
            println!("materials name {:?}", self.named.iter().flatten().collect::<Vec<_>>());
            println!("picture, what, texture: {:?}", &self.done[self.done.len().saturating_sub(40)..]);
        }
    }
}

fn long(steps: usize, seeds: std::ops::Range<u64>) {
    assert_eq!((RECORD, WORDS.len()), (128, 3));
    assert!(TABLE_AT + 107 * RECORD <= 0x14000);
    use baremetal_core::switches::{EMPTIED_TABLES, KEPT_WORK, TEXTURE_RECORDS, TEXTURE_WORDS};
    if ![EMPTIED_TABLES.on(), KEPT_WORK.on(), TEXTURE_RECORDS.on(), TEXTURE_WORDS.on()].iter().all(|&on| on) {
        // Each is needed: without any one of them this fails.
        return;
    }
    let levels = retained::force(false);
    for seed in seeds {
        for (i, mode) in [Mode::Floor, Mode::Declared, Mode::Check].into_iter().enumerate() {
            let mut w = World::new(0x9e37_79b9_7f4a_7c15 ^ (seed * 3 + i as u64 + 1) << 20, mode, (seed + i as u64) % 2 == 0);
            let mut most = [0; 8];
            for step in 0..steps {
                w.step();
                if step < steps / 2 {
                    most = std::array::from_fn(|i| most[i].max(w.d.s.t.remembered()[i]));
                }
            }
            assert!(w.emptied >= 3, "only {} textures were given up as covered: {}", w.emptied, w.what);
            let end = w.d.s.t.remembered();
            assert!(
                end.iter().zip(most).all(|(&end, most)| end <= most + most / 8 + 16),
                "things remembered: at most {most:?} in the first half, {end:?} at the end: {}", w.what
            );
            // The title is quiet, and draws the same.
            w.work = None;
            w.d.s.t.host.backend.work.set(None);
            (0..200).for_each(|i| w.submit(i % 7 == 0, true));
            let was = w.copies();
            (0..300).for_each(|i| w.submit(i % 7 == 0, true));
            assert_eq!(w.copies(), was, "made or read again while nothing changes: {}", w.what);
        }
    }
    drop(levels);
}

#[test]
fn a_long_random_life_with_all_repairs() {
    long(400, 0..2);
}

#[test]
#[ignore = "minutes: BAREMETAL_TEST_SEEDS=<n> --release --ignored"]
fn a_much_longer_random_life() {
    let seeds = std::env::var("BAREMETAL_TEST_SEEDS").ok().and_then(|n| n.parse().ok()).unwrap_or(10);
    long(4000, 100..100 + seeds);
}
