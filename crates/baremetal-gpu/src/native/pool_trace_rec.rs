//! The recorder of a pool trace (`pool_trace`, `BAREMETAL_POOL_TRACE`): what the host gives the
//! pool runs' policy and the buffers it makes, as records. Plain data, so a test reads back what it
//! wrote; `pool_trace_sink` opens the file and feeds it from the host.

use super::follow::FollowInputs;
use super::pool_trace::{self as pt, BufferEvent, BufferKind, Header, Mark, PoolSeen, Record, Sample, WriteSource, Writer};
use super::regions::PAGE;
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::sync::{Arc, Mutex, MutexGuard};

/// Bytes gathered before they go to the file.
const DRAIN: usize = 64 << 10;

/// What the format's writer writes into: the recorder's own buffer, drained to the file.
struct Pending(Arc<Mutex<Vec<u8>>>);

fn lock(p: &Mutex<Vec<u8>>) -> MutexGuard<'_, Vec<u8>> {
    p.lock().unwrap_or_else(|e| e.into_inner())
}

impl Write for Pending {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        lock(&self.0).extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) struct Recorder<W: Write> {
    w: Writer<Pending>,
    pending: Arc<Mutex<Vec<u8>>>,
    out: W,
    written: u64,
    cap: u64,
    stopped: bool,
    /// The count of texture pages, the pool table's generation and the pools of the last
    /// `Follow` written: a follow that matches is a `FollowSame`.
    last: Option<(u64, u64, Vec<PoolSeen>)>,
    /// Per pool, its texture pages as runs and the count and length they were found for.
    textures: HashMap<usize, (u64, u64, pt::Runs)>,
    /// Buffers made, by the host's key for them (their address): their id, kind and bytes.
    ids: HashMap<usize, (u64, BufferKind, u64)>,
    /// Buffers the host let go of whose last reference has not gone yet, by the same key.
    released: HashMap<usize, (u64, BufferKind, u64)>,
    /// Each heap entry's last view written (title address, pool range, length, writable, buffer): an
    /// entry mirrored again over the same is not written again.
    views: HashMap<u64, SeenView>,
    used: HashSet<usize>,
    next_id: u64,
}

impl<W: Write> Recorder<W> {
    /// A trace into `out` that stops once more than `cap` bytes went to it.
    pub fn new(out: W, header: &Header, cap: u64) -> io::Result<Self> {
        let pending = Arc::new(Mutex::new(Vec::new()));
        let w = Writer::new(Pending(pending.clone()), header)?;
        let mut r = Recorder {
            w,
            pending,
            out,
            written: 0,
            cap,
            stopped: false,
            last: None,
            textures: HashMap::new(),
            ids: HashMap::new(),
            released: HashMap::new(),
            views: HashMap::new(),
            used: HashSet::new(),
            next_id: 0,
        };
        r.drain();
        Ok(r)
    }

    /// Past the cap, or the file failed: nothing more is written.
    pub fn stopped(&self) -> bool {
        self.stopped
    }

    pub fn written(&self) -> u64 {
        self.written + lock(&self.pending).len() as u64
    }

    fn put(&mut self, r: &Record) {
        if self.stopped {
            return;
        }
        if self.w.record(r).is_err() {
            self.stopped = true;
        }
        if lock(&self.pending).len() >= DRAIN {
            self.drain();
        }
    }

    /// What was gathered goes to the file.
    pub fn drain(&mut self) {
        let mut p = lock(&self.pending);
        if p.is_empty() {
            return;
        }
        if self.stopped || self.out.write_all(&p).is_err() {
            self.stopped = true;
        }
        self.written += p.len() as u64;
        p.clear();
        if self.written > self.cap {
            self.stopped = true;
        }
    }

    pub fn into_inner(mut self) -> W {
        self.drain();
        self.out
    }

    /// A follow (`follow::follow_pools`): its inputs, and the pool ranges a mapping changed over
    /// that its `pool_ranges` gave (`None`: its `changed` did not reach back).
    pub fn follow(&mut self, inp: &FollowInputs, mapped: Option<Vec<(u64, u64, u64)>>) {
        let pools: Vec<PoolSeen> = inp
            .pools
            .iter()
            .map(|p| PoolSeen {
                id: p.id as u64,
                base: p.base as u64,
                len: p.len,
                paged: p.paged,
                reach: pt::runs_of_bits(p.reach),
                alive: p.alive.map(pt::runs_of_bits),
                textures: self.textures_of(inp, p.id, p.len),
            })
            .collect();
        let same = mapped.as_ref().is_some_and(Vec::is_empty)
            && self.last.as_ref().is_some_and(|(c, g, l)| *c == inp.counted && *g == inp.generation && *l == pools);
        if same {
            self.put(&Record::FollowSame { frame: inp.frame, first_bound: inp.first_bound });
            return;
        }
        let record = Record::Follow {
            frame: inp.frame,
            counted: inp.counted,
            first_bound: inp.first_bound,
            generation: inp.generation,
            mapped,
            pools,
        };
        self.put(&record);
        if let Record::Follow { pools, .. } = record {
            self.last = Some((inp.counted, inp.generation, pools));
        }
    }

    /// Pool `pool`'s pages only sampled textures lie on: found again when the title's count of
    /// them or the pool's length changed.
    fn textures_of(&mut self, inp: &FollowInputs, pool: usize, len: u64) -> pt::Runs {
        if let Some((counted, l, runs)) = self.textures.get(&pool)
            && *counted == inp.counted
            && *l == len
        {
            return runs.clone();
        }
        let mut runs: pt::Runs = Vec::new();
        for page in 0..len.div_ceil(PAGE) {
            if (inp.texture)(pool, page) {
                match runs.last_mut() {
                    Some((first, n)) if u64::from(*first + *n) == page => *n += 1,
                    _ => runs.push((page as u32, 1)),
                }
            }
        }
        self.textures.insert(pool, (inp.counted, len, runs.clone()));
        runs
    }

    /// A sweep of the use marks, with what it found (none is a record too).
    pub fn sweep(&mut self, frame: u64, marks: Vec<Mark>) {
        self.put(&Record::Sweep { frame, marks });
    }

    pub fn frame(&mut self, frame: u64, sample: Sample) {
        self.put(&Record::Frame { frame, sample });
    }

    /// A range a command named (`run_for`), once its run was found or made; `title_at` where the
    /// caller had the title's address.
    pub fn ask(&mut self, frame: u64, pool: usize, at: u64, size: u64, root: bool, title_at: Option<u64>) {
        self.put(&Record::Ask { frame, pool: pool as u64, at, size, root, title_at });
    }

    /// The title mapped `[title_at, +len)` over `pool` from `offset` (for the GPU or not).
    pub fn map(&mut self, frame: u64, title_at: u64, len: u64, (pool, offset): (Option<usize>, u64), gpu: bool) {
        self.put(&Record::Map { frame, title_at, len, pool: pool.map(|p| p as u64), offset, gpu });
    }

    pub fn unmap(&mut self, frame: u64, title_at: u64, len: u64) {
        self.put(&Record::Unmap { frame, title_at, len });
    }

    /// Heap entry `entry` (its descriptor's address) got a view over `[offset, +len)` of `pool`, named
    /// at `title_at`, over `buffer`; `again`: the entry had a view before.
    #[allow(clippy::too_many_arguments)]
    pub fn view(&mut self, frame: u64, entry: u64, title_at: u64, (pool, offset): (usize, u64), len: u64, writable: bool, again: bool, buffer: ViewBuffer) {
        let buffer = match buffer {
            ViewBuffer::Key(key) => self.ids.get(&key).map(|&(id, _, _)| id),
            ViewBuffer::Id(id) => id,
        };
        let seen = (title_at, pool, offset, len, writable, buffer);
        if self.views.insert(entry, seen) == Some(seen) {
            return;
        }
        self.put(&Record::View { frame, entry, title_at, pool: pool as u64, offset, len, writable, again, buffer });
    }

    /// The buffer (its id) heap entry `entry`'s last view written is over, if one was written.
    pub fn entry_buffer(&self, entry: u64) -> Option<u64> {
        self.views.get(&entry).and_then(|v| v.5)
    }

    /// The host (or the GPU, as the host knows) wrote `[title_at, +len)` through `[offset, +len)` of `pool`.
    pub fn write(&mut self, frame: u64, title_at: u64, len: u64, (pool, offset): (usize, u64), source: WriteSource) {
        self.put(&Record::Write { frame, title_at, len, pool: pool as u64, offset, source });
    }

    /// A buffer over pool memory was made at byte `at` of pool `pool`; `key` is the host's for it
    /// until it is let go. Its id says where it is ([`buffer_id`]).
    pub fn made(&mut self, frame: u64, key: usize, kind: BufferKind, bytes: u64, (pool, at): (usize, u64)) {
        // An address used again before its buffer's end was seen: that one ended first.
        self.freed(frame, key);
        let id = buffer_id(pool, at, self.next_id);
        self.next_id += 1;
        self.ids.insert(key, (id, kind, bytes));
        self.put(&Record::Buffer { frame, event: BufferEvent::Made, kind, id, bytes });
    }

    /// Buffers a submission names: those named for the first time are now used (wired).
    pub fn named(&mut self, frame: u64, keys: impl IntoIterator<Item = usize>) {
        for key in keys {
            if let Some(&(id, kind, bytes)) = self.ids.get(&key)
                && self.used.insert(key)
            {
                self.put(&Record::Buffer { frame, event: BufferEvent::FirstUsed, kind, id, bytes });
            }
        }
    }

    pub fn released(&mut self, frame: u64, key: usize) {
        if let Some((id, kind, bytes)) = self.ids.remove(&key) {
            self.used.remove(&key);
            self.released.insert(key, (id, kind, bytes));
            self.put(&Record::Buffer { frame, event: BufferEvent::Released, kind, id, bytes });
        }
    }

    /// The last reference to the buffer at `key` went: Metal let go of it. A buffer the host had not
    /// let go of yet is let go of first.
    pub fn freed(&mut self, frame: u64, key: usize) {
        self.released(frame, key);
        if let Some((id, kind, bytes)) = self.released.remove(&key) {
            self.put(&Record::Buffer { frame, event: BufferEvent::Freed, kind, id, bytes });
        }
    }
}

/// A view as last written for an entry: title address, pool, offset, length, writable, buffer.
type SeenView = (u64, usize, u64, u64, bool, Option<u64>);

/// The buffer a view is over: the host's key for it (the recorder knows its id while it is made and
/// not let go), or an id already known (`None`: none, or not one the trace has).
#[derive(Clone, Copy, Debug)]
pub(crate) enum ViewBuffer {
    Key(usize),
    Id(Option<u64>),
}

/// A buffer's id in the trace: its pool in the top 8 bits, the page it starts at in the pool in
/// the next 24, a count of the buffers made so far in the low 32 (two buffers may start at one
/// page). With its record's bytes, where it lies: the runs' overlaps are read off the trace.
pub(crate) fn buffer_id(pool: usize, at: u64, n: u64) -> u64 {
    ((pool as u64 & 0xFF) << 56) | (((at / PAGE) & 0xFF_FFFF) << 32) | (n & 0xFFFF_FFFF)
}

#[cfg(test)]
mod tests {
    use super::super::follow::PoolIn;
    use super::*;

    fn header() -> Header {
        Header { page: PAGE, chunk: 16 * PAGE, sweep_frames: 8, stream_pool: Some(3) }
    }

    fn inputs<'a>(frame: u64, generation: u64, reach: &'a [u64], texture: &'a dyn Fn(usize, u64) -> bool) -> FollowInputs<'a> {
        FollowInputs {
            frame,
            counted: 1,
            first_bound: frame * 2,
            generation,
            chunk: 16 * PAGE,
            pools: vec![PoolIn { id: 3, base: 0x1000_0000, len: 16 * PAGE, reach, alive: None, paged: false }],
            texture,
            changed: &|_| Some(Vec::new()),
            pool_ranges: &|_, _| Vec::new(),
            over: &|_, _| Vec::new(),
            wired_over: false,
        }
    }

    /// What the host gives goes in as the format's records, in order: a follow like the last is
    /// a `FollowSame`, a buffer's first use is said once, and its end ends it.
    #[test]
    fn a_trace_reads_back_as_the_host_gave_it() {
        let texture = |_: usize, page: u64| (4..6).contains(&page);
        let mut r = Recorder::new(Vec::new(), &header(), u64::MAX).unwrap();
        let reach = [0b1111_1111u64];
        r.follow(&inputs(10, 7, &reach, &texture), Some(Vec::new()));
        r.follow(&inputs(11, 7, &reach, &texture), Some(Vec::new()));
        r.follow(&inputs(12, 7, &reach, &texture), Some(vec![(3, 0, PAGE)]));
        r.made(12, 0xA0, BufferKind::Run, 8 * PAGE, (3, 2 * PAGE));
        r.named(12, [0xA0, 0xB0]);
        r.named(13, [0xA0]);
        r.ask(13, 3, 2 * PAGE, 4096, true, None);
        r.map(14, 0x78_0000_0000, 4 * PAGE, (Some(3), 2 * PAGE), true);
        r.view(14, 0x1_0000_0020, 0x78_0000_0100, (3, 2 * PAGE + 0x100), 0x80, true, false, ViewBuffer::Key(0xA0));
        r.view(15, 0x1_0000_0020, 0x78_0000_0100, (3, 2 * PAGE + 0x100), 0x80, true, true, ViewBuffer::Id(Some(ID)));
        assert_eq!(r.entry_buffer(0x1_0000_0020), Some(ID));
        r.write(15, 0x78_0000_0200, 64, (3, 2 * PAGE + 0x200), WriteSource::CopyBack);
        r.unmap(15, 0x78_0000_0000, 4 * PAGE);
        r.sweep(16, vec![Mark { pool: 3, page: 2, held: true, wrote: false }]);
        r.frame(16, Sample::wired(6100));
        r.released(17, 0xA0);
        r.released(17, 0xA0);
        r.freed(19, 0xA0);
        r.freed(19, 0xA0);
        r.freed(19, 0xB0);
        let (h, records) = pt::read(&r.into_inner()[..]).unwrap();
        assert_eq!(h, header());
        // Pool 3, page 2, the first buffer made.
        const ID: u64 = 3 << 56 | 2 << 32;
        assert_eq!(buffer_id(3, 2 * PAGE, 0), ID);
        let pool = PoolSeen { id: 3, base: 0x1000_0000, len: 16 * PAGE, paged: false, reach: vec![(0, 8)], alive: None, textures: vec![(4, 2)] };
        assert_eq!(
            records,
            [
                Record::Follow { frame: 10, counted: 1, first_bound: 20, generation: 7, mapped: Some(vec![]), pools: vec![pool.clone()] },
                Record::FollowSame { frame: 11, first_bound: 22 },
                Record::Follow { frame: 12, counted: 1, first_bound: 24, generation: 7, mapped: Some(vec![(3, 0, PAGE)]), pools: vec![pool] },
                Record::Buffer { frame: 12, event: BufferEvent::Made, kind: BufferKind::Run, id: ID, bytes: 8 * PAGE },
                Record::Buffer { frame: 12, event: BufferEvent::FirstUsed, kind: BufferKind::Run, id: ID, bytes: 8 * PAGE },
                Record::Ask { frame: 13, pool: 3, at: 2 * PAGE, size: 4096, root: true, title_at: None },
                Record::Map { frame: 14, title_at: 0x78_0000_0000, len: 4 * PAGE, pool: Some(3), offset: 2 * PAGE, gpu: true },
                Record::View { frame: 14, entry: 0x1_0000_0020, title_at: 0x78_0000_0100, pool: 3, offset: 2 * PAGE + 0x100, len: 0x80, writable: true, again: false, buffer: Some(ID) },
                Record::Write { frame: 15, title_at: 0x78_0000_0200, len: 64, pool: 3, offset: 2 * PAGE + 0x200, source: WriteSource::CopyBack },
                Record::Unmap { frame: 15, title_at: 0x78_0000_0000, len: 4 * PAGE },
                Record::Sweep { frame: 16, marks: vec![Mark { pool: 3, page: 2, held: true, wrote: false }] },
                Record::Frame { frame: 16, sample: Sample::wired(6100) },
                Record::Buffer { frame: 17, event: BufferEvent::Released, kind: BufferKind::Run, id: ID, bytes: 8 * PAGE },
                Record::Buffer { frame: 19, event: BufferEvent::Freed, kind: BufferKind::Run, id: ID, bytes: 8 * PAGE },
            ]
        );
    }

    /// Past its cap the trace stops whole records short, and what went in still reads.
    #[test]
    fn a_trace_stops_at_its_cap() {
        let mut r = Recorder::new(Vec::new(), &header(), 1000).unwrap();
        for f in 0..200_000u64 {
            r.frame(f, Sample::wired(6000));
        }
        assert!(r.stopped());
        let bytes = r.into_inner();
        assert!(bytes.len() < 1000 + DRAIN + 64, "{}", bytes.len());
        let (_, records) = pt::read(&bytes[..]).unwrap();
        assert!(!records.is_empty());
    }
}
