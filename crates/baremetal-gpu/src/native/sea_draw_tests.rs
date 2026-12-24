//! The life of a buffer view the title makes ONCE and uses for the whole session, over upload memory
//! it rewrites every picture: the sea's quad table (4,300 records of 84 bytes, two copies in turn),
//! as the draw `VS_RasterizeQuad` + `PS_CoarseWaterHeightTopDown_RasterizeQuads` takes it from entry 0
//! of a five-entry table the title writes anew for every picture.
//!
//! What the draw needs of the slot it binds, every picture, whatever went before:
//! * the backend's entry shows the view's bytes in the pool (`VS`: `buffer_load ... idxen` through it);
//! * the buffer that entry names is one the host still holds;
//! * the slot's dword of the stride table (`t255`, which both stages read first: 0 sends them to the
//!   null buffer view, so every quad reads zeros) and its eight view-address dwords (`t1`).
//!
//! The host here is set as the phone's was in run boat-2 (24 Dec 2026, build 202612232000):
//! views over runs of pages, runs idle after 32 frames, gone runs released with entries mirrored
//! again, address-only views following their own range only, the quick run.
use super::*;
use crate::descriptor::View;
use crate::native::list::Records;
use crate::native::regions::Regions;

const PAGE: u64 = 1 << 16;
/// The pool of the title's upload memory: its own mapping (nothing reads it), and where the title maps it.
const BASE: usize = 0x3000_0000_0000;
const UPLOAD: u64 = 0x78_cd00_0000;
const UPLOAD_PAGES: u64 = 4096;
/// Other views the title made once and bound once, each in a run of its own: what release holds
/// besides, so that its paced rewrite has its 64 MiB.
const OTHERS: usize = 40;
const OTHERS_AT: u64 = UPLOAD + 1024 * PAGE;
/// The two copies of the quad table, as in the run.
const QUADS: [u64; 2] = [0x78_cdcf_0000, 0x78_cdd4_8300];
const RECORDS: u32 = 4300;
const STRIDE: u32 = 84;
/// The stream pool, whose mappings change all through play, and where the title maps its pages.
const STREAM_BASE: usize = 0x3400_0000_0000;
const STREAM: u64 = 0x70_0400_0000;
const STREAM_PAGES: u64 = 1024;
/// The title's heap: entry 0 and 1 hold the two views for good (the title's own place for them), the
/// rest is where it writes its tables.
const SLOTS: usize = 4096;
const TABLE: usize = 5;

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }
}

/// How the title and the phone go on in one life.
#[derive(Clone, Copy, Debug)]
struct Life {
    seed: u64,
    /// Pictures after which the title writes its tables where it wrote them before (its ring of
    /// per-picture memory); 0: always in a new place.
    ring: u64,
    /// `BAREMETAL_POOL_RELEASE_REWRITE`.
    rewrite: &'static str,
    /// Frames between two reads of the shaders' marks (8 in the installed build, 1 in the next).
    look: u64,
    /// Runs made at the start are at most this long, in pages (a view may then lie over two).
    longest: u64,
    /// A halt: from this picture on the GPU finishes nothing for this many submissions, and the
    /// stream pool's mappings change meanwhile.
    halt: Option<(u64, u64)>,
}

struct World {
    life: Life,
    rng: Rng,
    h: NativeHost<Recording>,
    heap: Rc<NativeHeap<Recording>>,
    records: Vec<u32>,
    upload: PoolInfo,
    stream: PoolInfo,
    frame: u64,
    /// The work mark of the next command buffer, and how many submissions the GPU is behind.
    mark: u64,
    behind: u64,
    /// What a slot that shows copy `n` held the first time, when nothing had happened yet.
    golden: [Option<Seen>; 2],
    next_table: usize,
}

/// What the GPU is given of a slot.
#[derive(Clone, Debug, PartialEq)]
struct Seen {
    entry: Option<(usize, u32)>,
    stride: u32,
    words: [u32; 8],
}

impl World {
    fn new(life: Life) -> World {
        let mut records = vec![0u32; SLOTS * 8];
        let start = records.as_mut_ptr() as u64;
        let mut h = NativeHost::new(Recording::default());
        (h.dense_entries, h.record_loads, h.fast_buffers, h.cache_mirrors, h.table_clean) = (true, true, true, true, true);
        (h.follow_pool_views, h.follow_changed, h.table_ranges, h.carry_pages) = (true, true, true, true);
        (h.strict_sampled, h.sampled_replay) = (true, true);
        h.buffer_follow = buffer_epoch::Mode::Ranges;
        h.quick_run = quick_run::Switch::new(PrepMode::On);
        h.quick_buffer_cleanup = PrepMode::On;
        h.pool_map_signature = PrepMode::On;
        h.entry_mode.set(EntryMode::Off);
        h.regions = Some(RefCell::new(Regions::new(0, RUN_IDLE)));
        h.live = Some(Arc::new(crate::native::live::Live::new(1 << 26, false)));
        h.runs_by_mapping = true;
        *h.runs_idle.borrow_mut() = crate::native::runs_idle::RunsIdle::new(Some(32)).remaps_keep_age(true);
        *h.gone_runs.borrow_mut() = gone_runs::GoneRuns::new(true).configured(Some(std::ffi::OsStr::new(life.rewrite)));
        h.backend.work.set(Some((1, 0)));
        let heap = h.heap(HeapKind::Resource, start, SLOTS).unwrap();
        heap.records.set(Records::Owned);
        h.view_addresses(&heap).unwrap();
        h.view_strides(&heap).unwrap();
        let upload = PoolInfo { id: 1, base: BASE, len: (UPLOAD_PAGES * PAGE) as usize, memory_entry: None };
        let stream = PoolInfo { id: 2, base: STREAM_BASE, len: (STREAM_PAGES * PAGE) as usize, memory_entry: None };
        for pool in [&upload, &stream] {
            h.memory.pool_created(pool);
        }
        h.memory.mapped(UPLOAD as usize, upload.len, &upload, 0);
        h.memory.mapped(STREAM as usize, stream.len, &stream, 0);
        // The runs there are when the world begins: none longer than the phone's cap lets them be.
        h.regions.as_ref().unwrap().borrow_mut().cover(upload.id, upload.len as u64, life.longest * PAGE, &|_| true);
        let mut w = World {
            life, rng: Rng(life.seed | 1), h, heap, records, upload, stream, frame: 100, mark: 1, behind: 0,
            golden: [None, None], next_table: 64,
        };
        // The title makes its two views once, in its own place for them.
        for (n, &at) in QUADS.iter().enumerate() {
            let (mut res, mut d) = ([0u32; 14], [0u32; 16]);
            (res[0], d[1], d[6], d[7], d[10], d[11]) = (1, 1, RECORDS, STRIDE, at as u32, (at >> 32) as u32);
            crate::descriptor::record(w.records[n * 8..].as_mut_ptr() as u64, View::Placed(false, res, d));
        }
        // And the others, bound once.
        for n in 0..OTHERS {
            let at = OTHERS_AT + n as u64 * 64 * PAGE + 0x100;
            let (mut res, mut d) = ([0u32; 14], [0u32; 16]);
            (res[0], d[1], d[6], d[7], d[10], d[11]) = (1, 1, 100, 16, at as u32, (at >> 32) as u32);
            crate::descriptor::record(w.records[(2 + n) * 8..].as_mut_ptr() as u64, View::Placed(false, res, d));
        }
        let binding = Binding { table_entries: vec![(0, OTHERS)], view_addresses: true, ..Binding::default() };
        w.h.remirror_tables(&[Some(Root::Table(w.heap.clone(), 2))], Some(&binding));
        w
    }

    fn seen(&self, slot: usize) -> Seen {
        let (strides, words) = (self.heap.strides.borrow(), self.heap.addresses.borrow());
        Seen {
            entry: self.heap.heap.borrow().get(&slot).copied(),
            // SAFETY: both tables have their dwords for every slot of the heap.
            stride: unsafe { strides.as_deref().unwrap().ptr().cast::<u32>().add(slot).read_unaligned() },
            words: unsafe { words.as_deref().unwrap().ptr().cast::<[u32; 8]>().add(slot).read_unaligned() },
        }
    }

    /// What is wrong with slot `slot`, which the draw of this picture reads copy `copy` through.
    fn wrong(&mut self, slot: usize, copy: usize) -> Option<String> {
        let seen = self.seen(slot);
        let at = BASE + (QUADS[copy] - UPLOAD) as usize;
        let size = RECORDS * STRIDE;
        if seen.entry != Some((at, size)) {
            return Some(format!("its entry shows {:x?}, not the table's {size} bytes at {at:#x} of the pool", seen.entry));
        }
        if seen.stride != STRIDE {
            return Some(format!("its stride dword is {}, not {STRIDE}: both stages then read the null buffer view or other records", seen.stride));
        }
        match &self.golden[copy] {
            None => self.golden[copy] = Some(seen),
            Some(first) if *first != seen => return Some(format!("it holds {seen:x?}, where the first slot of this copy held {first:x?}")),
            Some(_) => {}
        }
        let named = self.h.backend.named.borrow().get(&(&self.heap.heap as *const Heap as usize, slot)).cloned();
        match named {
            None => Some("its entry names no buffer".to_owned()),
            Some(n) if n.alive.strong_count() == 0 => Some("its entry names a buffer the host has let go of".to_owned()),
            Some(n) if !n.wraps.is_some_and(|(from, len)| from <= at && at + size as usize <= from + len) => {
                Some(format!("its entry names a buffer over {:x?}, which does not hold the table", n.wraps))
            }
            Some(_) => None,
        }
    }

    /// The stream pool's pages change hands, as they do all through play.
    fn stream_moves(&mut self) {
        let (page, pages) = (self.rng.below(STREAM_PAGES - 8), 1 + self.rng.below(8));
        let at = (STREAM + page * PAGE) as usize;
        if self.rng.below(3) == 0 {
            self.h.memory.unmapped(at, (pages * PAGE) as usize);
        } else {
            let offset = self.rng.below(STREAM_PAGES - pages) * PAGE;
            self.h.memory.mapped(at, (pages * PAGE) as usize, &self.stream, offset as usize);
        }
    }

    /// One submission of the title's: what the host does before it prepares the commands, the page
    /// table a draw of it takes, and the sea's draw with its table at `table` over copy `copy`.
    fn submit(&mut self, table: usize, copy: usize) -> Result<(), String> {
        // The GPU finishes what it was given `behind` submissions ago.
        self.mark += 1 + self.rng.below(3);
        self.h.backend.work.set(Some((self.mark, self.mark.saturating_sub(self.behind * 2))));
        let (h, frame) = (&self.h, self.frame);
        let step = |what: &str| if std::env::var_os("SEA_STEPS").is_some() { eprintln!("frame {frame} {what}") };
        h.submissions.set(h.submissions.get() + 1);
        step("spans");
        h.refresh_spans();
        h.forget_released();
        step("title pages");
        h.follow_title_pages();
        h.let_go_of_pools();
        step("gone runs");
        h.release_gone_runs_at(frame);
        h.prep_scope.set(h.prep_scope.get() + 1);
        step("page table");
        // Some program of the submission finds title memory by address: the page table is asked for.
        h.memory_table(&self.heap).map_err(|e| format!("no page table: {e}"))?;
        step("tables");
        let binding = Binding { table_entries: vec![(0, TABLE)], view_addresses: true, ..Binding::default() };
        h.remirror_tables(&[Some(Root::Table(self.heap.clone(), table))], Some(&binding));
        match self.wrong(table, copy) {
            Some(what) => Err(format!("frame {frame}, slot {table} (copy {copy}): {what}")),
            None => Ok(()),
        }
    }

    /// One picture: the title writes the sea's table (its view's record copied as bytes, as it copies
    /// every record), other tables beside it, and submits.
    fn picture(&mut self) -> Result<(), String> {
        self.frame += 1;
        crate::frame::FOR_TEST.set(Some(self.frame));
        let n = self.frame - 100;
        let copy = (n % 2) as usize;
        let table = match self.life.ring {
            0 => {
                self.next_table = if self.next_table + 3 * TABLE >= SLOTS { 64 } else { self.next_table + TABLE + self.rng.below(3) as usize };
                self.next_table
            }
            ring => 64 + ((n % ring) as usize) * 2 * TABLE,
        };
        assert!(table + TABLE <= SLOTS, "the table lies in the heap");
        let record: [u32; 8] = self.records[copy * 8..][..8].try_into().unwrap();
        self.records[table * 8..][..8].copy_from_slice(&record);
        // Its constants, at an address of this picture.
        for i in 3..TABLE {
            let at = UPLOAD + 0x10_0000 + (n % 64) * 0x4000 + i as u64 * 0x400;
            crate::descriptor::record(self.records[(table + i) * 8..].as_mut_ptr() as u64, View::Constant(at, 256));
        }
        let halted = self.life.halt.is_some_and(|(at, _)| n == at);
        if halted {
            let (_, submissions) = self.life.halt.unwrap();
            self.behind = submissions;
            (0..submissions).for_each(|_| self.stream_moves());
        } else {
            self.behind = self.rng.below(3);
        }
        (0..self.rng.below(4)).for_each(|_| self.stream_moves());
        for _ in 0..1 + self.rng.below(3) {
            self.submit(table, copy)?;
            if self.rng.below(2) == 0 {
                self.stream_moves();
            }
        }
        // The shaders' marks are read: nothing of the sea's table is among them (neither stage finds
        // it by address), and the runs are followed again when it is time.
        if n.is_multiple_of(self.life.look) {
            self.h.runs_idle.borrow_mut().swept(self.frame);
        }
        Ok(())
    }

    fn live(&mut self, pictures: u64) -> Result<(), String> {
        let end = (0..pictures).try_for_each(|_| self.picture());
        crate::frame::FOR_TEST.set(None);
        if std::env::var_os("SEA_SAY").is_some() {
            let census = self.h.regions.as_ref().unwrap().borrow().census();
            let gone = self.h.gone_runs.borrow();
            eprintln!(
                "{:?}: runs made {} dropped {} (now {} and {} over others), release freed {} KiB, entries mirrored again {:?}, entries written {}, buffers wrapped {}",
                self.life, census.made, census.dropped, census.runs, census.extra_runs, gone.tally.freed >> 10, gone.tally.rewrites,
                self.h.backend.writes.get(), self.h.backend.wraps.borrow().len(),
            );
        }
        end
    }
}

/// Every picture of a long session, the slot the sea's draw binds shows the quad table: its bytes in
/// the pool through a buffer the host holds, with the table's stride.
#[test]
fn the_sea_quads_view_shows_its_table_in_every_picture() {
    let mut lives = Vec::new();
    for seed in 1..=6u64 {
        for ring in [0, 3, 32] {
            for rewrite in ["paced", "1", "0"] {
                for (look, longest) in [(8, 64), (1, 64), (8, 3), (1, 5)] {
                    for halt in [None, Some((300, 40)), Some((40, 400))] {
                        lives.push(Life { seed: seed.wrapping_mul(0x9e37_79b9_7f4a_7c15), ring, rewrite, look, longest, halt });
                    }
                }
            }
        }
    }
    // `SEA_LIVES=from..to`: only those lives (each host keeps its tables of 16 MiB and more).
    let range = std::env::var("SEA_LIVES").ok().and_then(|v| {
        let (a, b) = v.split_once("..")?;
        Some(a.parse::<usize>().ok()?..b.parse::<usize>().ok()?)
    });
    let mut failed = Vec::new();
    for (n, life) in lives.iter().enumerate().filter(|(n, _)| range.as_ref().is_none_or(|r| r.contains(n))) {
        if let Err(e) = World::new(*life).live(1500) {
            eprintln!("life {n} {life:?}: {e}");
            failed.push(format!("{life:?}: {e}"));
        }
    }
    assert!(failed.is_empty(), "{} of {} lives:\n{}", failed.len(), lives.len(), failed.iter().take(12).cloned().collect::<Vec<_>>().join("\n"));
}
