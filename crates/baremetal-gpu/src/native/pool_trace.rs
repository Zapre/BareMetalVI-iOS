//! `BAREMETAL_POOL_TRACE=<file>`: what the pool runs' policy (`runs_idle`, `regions`) was given in a
//! run, so that the policy can be replayed on another machine (`pool_replay`, a test). One file per
//! run: a header, then records `[kind u8][length u32][payload]`, little-endian, in the order the host
//! made the calls.
//!
//! * [`Record::Follow`]: everything `NativeHost::follow_runs` passed to the policy
//!   (`follow::FollowInputs`): the frame, the title's count of texture pages, the pipelines first
//!   bound so far, the pool table's generation and the pool ranges a mapping changed over since the
//!   last follow (`None`: all), and per pool its id, base, length, whether it is paged, the pages
//!   the GPU can reach, the chunks that hold data (`None`: all) and the pages only sampled textures
//!   lie on. Page sets go as runs of pages.
//! * [`Record::FollowSame`]: a follow whose pools, count of texture pages and generation are those
//!   of the last `Follow` (no mapping changed): only its frame and the pipelines first bound. The
//!   host follows at least once a frame; a whole `Follow` is tens of KB.
//! * [`Record::Sweep`]: the pages a sweep of the use marks found marked, each with whether a run
//!   held it and whether a store or an atomic reached it. A sweep that found nothing is a record
//!   too: the policy's clock counts sweeps.
//! * [`Record::Ask`]: a range a command named (`run_for`).
//! * [`Record::Buffer`]: a buffer the host wraps over pool memory ([`BufferKind`]: a run's, a
//!   window's, a pool's, a pair's), made, first named by work, or let go, with its size: what Metal
//!   wires, and freed by Metal (its last reference gone). Its id is `(pool & 0xFF) << 56 | (first page & 0xFFFFFF) << 32 | sequence` ([`id_place`]),
//!   so buffers over the same pages can be told.
//! * [`Record::Frame`]: the title's frame and what was measured then ([`Sample`]): the system's
//!   wired memory, the footprint, Metal's allocation, texture copies, spans and the render warm-up's
//!   pipelines, for the wired estimate's terms.
//!
//! * Version 5, for writes into memory the title has since reused: [`Record::Map`] and
//!   [`Record::Unmap`] (the title's mappings over pool memory), [`Record::View`] (a heap entry's view
//!   over a pool range, made or mirrored again), [`Record::Write`] (a write the host or the GPU made
//!   into title memory: a texture copy back, a fill), and the title address of a command's range on
//!   [`Record::Ask`].
//!
//! Nothing of the title's memory goes in: addresses, page numbers, sizes and frames only.

// The reader and the page-set helpers are for the replay (tests, tools/pool-replay); the phone
// only writes.
#![cfg_attr(not(test), allow(dead_code))]

use std::io::{self, Read, Write};

pub(crate) const MAGIC: [u8; 4] = *b"BMPT";
pub(crate) const VERSION: u32 = 6;

/// A set of pages (or chunks) as runs `(first, count)`, in order.
pub(crate) type Runs = Vec<(u32, u32)>;

/// What the trace says of the machine it was made on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Header {
    pub page: u64,
    pub chunk: u64,
    pub sweep_frames: u32,
    /// The stream pool's id, if there was one.
    pub stream_pool: Option<u64>,
}

/// One pool as a follow saw it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PoolSeen {
    pub id: u64,
    pub base: u64,
    pub len: u64,
    pub paged: bool,
    /// Pages the GPU can reach.
    pub reach: Runs,
    /// Chunks that hold data; `None`: all.
    pub alive: Option<Runs>,
    /// Pages only sampled textures lie on (`BAREMETAL_POOL_TEXTURE_PAGES`).
    pub textures: Runs,
}

/// A page a sweep found marked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Mark {
    pub pool: u64,
    pub page: u32,
    /// A run held it when the sweep looked.
    pub held: bool,
    /// A store or an atomic reached it (not only loads).
    pub wrote: bool,
}

/// What a [`Record::Frame`] measured, each in MiB but the counts (`None`: not measured).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sample {
    /// The system's wired memory (`host_statistics64`).
    pub wired_mib: Option<u32>,
    pub footprint_mib: Option<u32>,
    /// Metal's `currentAllocatedSize`.
    pub metal_allocated_mib: Option<u32>,
    pub texture_copies_mib: Option<u32>,
    /// What the texture budget counts.
    pub texture_budget_counted_mib: Option<u32>,
    pub spans_mib: Option<u32>,
    /// The render warm-up's pipelines held, waiting and taken (`baremetal_metal::render_warm_held`).
    pub warm_waiting: Option<u32>,
    pub warm_taken: Option<u32>,
    /// Buffers over title memory Metal let go of (their last reference went:
    /// `metal::POOL_BUFFERS_FREED`), runs, spans and other wraps of title memory alike, whatever let
    /// them go: release or not. And, with `BAREMETAL_POOL_RELEASE_GONE_RUNS`, runs made again for the
    /// heap entries release mirrored again instead of letting a gone run's buffer go (what views keep
    /// alive in its place). Both in MiB since launch. The per-buffer [`BufferEvent::Freed`] covers
    /// runs only.
    pub released_mib: Option<u32>,
    pub view_kept_mib: Option<u32>,
}

impl Sample {
    /// Only wired measured.
    pub fn wired(mib: u32) -> Sample {
        Sample { wired_mib: Some(mib), ..Sample::default() }
    }

    fn fields(&self) -> [Option<u32>; 10] {
        [
            self.wired_mib,
            self.footprint_mib,
            self.metal_allocated_mib,
            self.texture_copies_mib,
            self.texture_budget_counted_mib,
            self.spans_mib,
            self.warm_waiting,
            self.warm_taken,
            self.released_mib,
            self.view_kept_mib,
        ]
    }

    fn of(f: [Option<u32>; 10]) -> Sample {
        let [
            wired_mib,
            footprint_mib,
            metal_allocated_mib,
            texture_copies_mib,
            texture_budget_counted_mib,
            spans_mib,
            warm_waiting,
            warm_taken,
            released_mib,
            view_kept_mib,
        ] = f;
        Sample {
            wired_mib,
            footprint_mib,
            metal_allocated_mib,
            texture_copies_mib,
            texture_budget_counted_mib,
            spans_mib,
            warm_waiting,
            warm_taken,
            released_mib,
            view_kept_mib,
        }
    }
}

/// What a buffer over pool memory is: the replay makes runs (and their pairs) itself per policy,
/// and takes the others as the trace has them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BufferKind {
    Run,
    Window,
    Pool,
    Pair,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BufferEvent {
    Made,
    FirstUsed,
    /// The host let go of it (it may still be named, by heap entries or pairs).
    Released,
    /// Metal let go of it: the backend's last reference went.
    Freed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Record {
    Follow {
        frame: u64,
        counted: u64,
        first_bound: u64,
        generation: u64,
        /// Pool ranges `(pool, offset, length)` a mapping changed over since the last follow;
        /// `None`: every page (the log did not reach back).
        mapped: Option<Vec<(u64, u64, u64)>>,
        pools: Vec<PoolSeen>,
    },
    FollowSame {
        frame: u64,
        first_bound: u64,
    },
    Sweep {
        frame: u64,
        marks: Vec<Mark>,
    },
    Ask {
        frame: u64,
        pool: u64,
        at: u64,
        size: u64,
        root: bool,
        /// The title address the range was named at (version 5).
        title_at: Option<u64>,
    },
    /// The title mapped `[title_at, title_at + len)` over `pool` from byte `offset` (`pool` None: not
    /// over a pool), for the GPU (`gpu`) or for the CPU only.
    Map {
        frame: u64,
        title_at: u64,
        len: u64,
        pool: Option<u64>,
        offset: u64,
        gpu: bool,
    },
    /// The title unmapped `[title_at, title_at + len)`.
    Unmap {
        frame: u64,
        title_at: u64,
        len: u64,
    },
    /// Heap entry `entry` got a view over `[offset, offset + len)` of `pool`, which the title named at
    /// `title_at`; `again`: mirrored again over what is there now (release, a change of pages). A view
    /// over a span (a title range across mappings, its own buffer) has `pool` u64::MAX, `offset` 0 and
    /// the title range's length.
    View {
        frame: u64,
        entry: u64,
        title_at: u64,
        pool: u64,
        offset: u64,
        len: u64,
        writable: bool,
        again: bool,
        /// The buffer the view is over, by its [`Record::Buffer`] id (version 6); `None`: none, or the
        /// null view.
        buffer: Option<u64>,
    },
    /// The host or the GPU wrote `[title_at, title_at + len)` of title memory, through
    /// `[offset, offset + len)` of `pool`; `title_at` u64::MAX where the recorder does not know it
    /// (a refund paid after a piece, which knows only the buffer).
    Write {
        frame: u64,
        title_at: u64,
        len: u64,
        pool: u64,
        offset: u64,
        source: WriteSource,
    },
    Buffer {
        frame: u64,
        event: BufferEvent,
        kind: BufferKind,
        id: u64,
        bytes: u64,
    },
    Frame {
        frame: u64,
        sample: Sample,
    },
}

/// Who made a [`Record::Write`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WriteSource {
    /// A texture copied back into title memory.
    CopyBack,
    /// A fill or clear the host made.
    Fill,
    /// A store of the GPU's the host knows of (a resolve, a copy into a buffer).
    Gpu,
    Other,
}

impl WriteSource {
    fn code(self) -> u8 {
        match self {
            WriteSource::CopyBack => 0,
            WriteSource::Fill => 1,
            WriteSource::Gpu => 2,
            WriteSource::Other => 3,
        }
    }

    fn of(code: u8) -> WriteSource {
        match code {
            0 => WriteSource::CopyBack,
            1 => WriteSource::Fill,
            2 => WriteSource::Gpu,
            _ => WriteSource::Other,
        }
    }
}

/// A buffer id's pool and first page (the recorder's ids since 422539f6).
pub(crate) fn id_place(id: u64) -> (u64, u64) {
    (id >> 56, (id >> 32) & 0xFF_FFFF)
}

/// Pages set in a bitmap (a bit per page), as runs.
pub(crate) fn runs_of_bits(bits: &[u64]) -> Runs {
    let mut out: Runs = Vec::new();
    for (w, &word) in bits.iter().enumerate() {
        let mut word = word;
        while word != 0 {
            let b = word.trailing_zeros();
            let page = (w as u32) * 64 + b;
            match out.last_mut() {
                Some((first, n)) if *first + *n == page => *n += 1,
                _ => out.push((page, 1)),
            }
            word &= word - 1;
        }
    }
    out
}

/// A bitmap of `pages` bits from runs.
pub(crate) fn bits_of_runs(runs: &[(u32, u32)], pages: u64) -> Vec<u64> {
    let mut bits = vec![0u64; pages.div_ceil(64) as usize];
    for &(first, n) in runs {
        for page in u64::from(first)..(u64::from(first) + u64::from(n)).min(pages) {
            bits[(page / 64) as usize] |= 1 << (page % 64);
        }
    }
    bits
}

struct Out<'a>(&'a mut Vec<u8>);

impl Out<'_> {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn runs(&mut self, runs: &[(u32, u32)]) {
        self.u32(runs.len() as u32);
        for &(a, n) in runs {
            self.u32(a);
            self.u32(n);
        }
    }
}

struct In<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl In<'_> {
    fn take(&mut self, n: usize) -> io::Result<&[u8]> {
        let end = self.at.checked_add(n).filter(|&e| e <= self.bytes.len()).ok_or_else(|| bad("record ends early"))?;
        let s = &self.bytes[self.at..end];
        self.at = end;
        Ok(s)
    }
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn runs(&mut self) -> io::Result<Runs> {
        let n = self.u32()? as usize;
        if n > self.bytes.len() / 8 {
            return Err(bad("too many runs"));
        }
        (0..n).map(|_| Ok((self.u32()?, self.u32()?))).collect()
    }
}

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("pool trace: {what}"))
}

/// Writes a trace.
pub(crate) struct Writer<W: Write> {
    out: W,
    buf: Vec<u8>,
}

impl<W: Write> Writer<W> {
    pub fn new(mut out: W, header: &Header) -> io::Result<Self> {
        let mut buf = Vec::new();
        let mut o = Out(&mut buf);
        o.u32(VERSION);
        o.u64(header.page);
        o.u64(header.chunk);
        o.u32(header.sweep_frames);
        o.u64(header.stream_pool.map_or(u64::MAX, |p| p));
        out.write_all(&MAGIC)?;
        out.write_all(&buf)?;
        Ok(Writer { out, buf: Vec::new() })
    }

    pub fn record(&mut self, r: &Record) -> io::Result<()> {
        self.buf.clear();
        let mut o = Out(&mut self.buf);
        let kind = match r {
            Record::Follow { frame, counted, first_bound, generation, mapped, pools } => {
                o.u64(*frame);
                o.u64(*counted);
                o.u64(*first_bound);
                o.u64(*generation);
                match mapped {
                    None => o.u8(0),
                    Some(m) => {
                        o.u8(1);
                        o.u32(m.len() as u32);
                        for &(pool, offset, n) in m {
                            o.u64(pool);
                            o.u64(offset);
                            o.u64(n);
                        }
                    }
                }
                o.u32(pools.len() as u32);
                for p in pools {
                    o.u64(p.id);
                    o.u64(p.base);
                    o.u64(p.len);
                    o.u8(u8::from(p.paged));
                    o.runs(&p.reach);
                    match &p.alive {
                        None => o.u8(0),
                        Some(a) => {
                            o.u8(1);
                            o.runs(a);
                        }
                    }
                    o.runs(&p.textures);
                }
                1
            }
            Record::Sweep { frame, marks } => {
                o.u64(*frame);
                o.u32(marks.len() as u32);
                for m in marks {
                    o.u64(m.pool);
                    o.u32(m.page);
                    o.u8(u8::from(m.held) | u8::from(m.wrote) << 1);
                }
                2
            }
            Record::Ask { frame, pool, at, size, root, title_at } => {
                o.u64(*frame);
                o.u64(*pool);
                o.u64(*at);
                o.u64(*size);
                o.u8(u8::from(*root));
                o.u64(title_at.unwrap_or(u64::MAX));
                3
            }
            Record::Map { frame, title_at, len, pool, offset, gpu } => {
                o.u64(*frame);
                o.u64(*title_at);
                o.u64(*len);
                o.u64(pool.unwrap_or(u64::MAX));
                o.u64(*offset);
                o.u8(u8::from(*gpu));
                7
            }
            Record::Unmap { frame, title_at, len } => {
                o.u64(*frame);
                o.u64(*title_at);
                o.u64(*len);
                8
            }
            Record::View { frame, entry, title_at, pool, offset, len, writable, again, buffer } => {
                o.u64(*frame);
                o.u64(*entry);
                o.u64(*title_at);
                o.u64(*pool);
                o.u64(*offset);
                o.u64(*len);
                o.u8(u8::from(*writable) | u8::from(*again) << 1);
                o.u64(buffer.unwrap_or(u64::MAX));
                9
            }
            Record::Write { frame, title_at, len, pool, offset, source } => {
                o.u64(*frame);
                o.u64(*title_at);
                o.u64(*len);
                o.u64(*pool);
                o.u64(*offset);
                o.u8(source.code());
                10
            }
            Record::Buffer { frame, event, kind, id, bytes } => {
                o.u64(*frame);
                o.u8(match event {
                    BufferEvent::Made => 0,
                    BufferEvent::FirstUsed => 1,
                    BufferEvent::Released => 2,
                    BufferEvent::Freed => 3,
                });
                o.u8(match kind {
                    BufferKind::Run => 0,
                    BufferKind::Window => 1,
                    BufferKind::Pool => 2,
                    BufferKind::Pair => 3,
                    BufferKind::Other => 4,
                });
                o.u64(*id);
                o.u64(*bytes);
                4
            }
            Record::Frame { frame, sample } => {
                o.u64(*frame);
                for f in sample.fields() {
                    o.u32(f.unwrap_or(u32::MAX));
                }
                5
            }
            Record::FollowSame { frame, first_bound } => {
                o.u64(*frame);
                o.u64(*first_bound);
                6
            }
        };
        self.out.write_all(&[kind])?;
        self.out.write_all(&(self.buf.len() as u32).to_le_bytes())?;
        self.out.write_all(&self.buf)
    }

    pub fn into_inner(self) -> W {
        self.out
    }
}

/// Reads a whole trace: its header and records. A record of an unknown kind is skipped.
pub(crate) fn read(r: impl Read) -> io::Result<(Header, Vec<Record>)> {
    read_cut(r, false).map(|(h, recs, _)| (h, recs))
}

/// [`read`], and with `cut_ok` a trace that ends inside a record (one still being written, an upload
/// in progress) gives its whole records; the flag says it was cut.
pub(crate) fn read_cut(mut r: impl Read, cut_ok: bool) -> io::Result<(Header, Vec<Record>, bool)> {
    let mut bytes = Vec::new();
    r.read_to_end(&mut bytes)?;
    if bytes.get(..4) != Some(&MAGIC[..]) {
        return Err(bad("not a pool trace"));
    }
    let mut i = In { bytes: &bytes, at: 4 };
    let version = i.u32()?;
    // Version 3 is version 4 with a sample of 8 fields (no release figures); version 4 is version 5
    // without a title address on Ask; version 5 is version 6 without the buffer on View.
    if !(3..=VERSION).contains(&version) {
        return Err(bad(&format!("version {version}, this reads 3 to {VERSION}")));
    }
    let header = Header {
        page: i.u64()?,
        chunk: i.u64()?,
        sweep_frames: i.u32()?,
        stream_pool: Some(i.u64()?).filter(|&p| p != u64::MAX),
    };
    let mut records = Vec::new();
    let mut cut = false;
    while i.at < bytes.len() {
        let left = bytes.len() - i.at;
        if cut_ok && (left < 5 || left - 5 < u32::from_le_bytes([bytes[i.at + 1], bytes[i.at + 2], bytes[i.at + 3], bytes[i.at + 4]]) as usize) {
            cut = true;
            break;
        }
        let kind = i.u8()?;
        let len = i.u32()? as usize;
        let body = i.take(len)?;
        let mut b = In { bytes: body, at: 0 };
        let rec = match kind {
            1 => {
                let (frame, counted, first_bound, generation) = (b.u64()?, b.u64()?, b.u64()?, b.u64()?);
                let mapped = match b.u8()? {
                    0 => None,
                    _ => {
                        let n = b.u32()? as usize;
                        Some((0..n).map(|_| Ok((b.u64()?, b.u64()?, b.u64()?))).collect::<io::Result<Vec<_>>>()?)
                    }
                };
                let n = b.u32()? as usize;
                let mut pools = Vec::with_capacity(n.min(1024));
                for _ in 0..n {
                    let (id, base, len, paged) = (b.u64()?, b.u64()?, b.u64()?, b.u8()? != 0);
                    let reach = b.runs()?;
                    let alive = if b.u8()? == 0 { None } else { Some(b.runs()?) };
                    let textures = b.runs()?;
                    pools.push(PoolSeen { id, base, len, paged, reach, alive, textures });
                }
                Record::Follow { frame, counted, first_bound, generation, mapped, pools }
            }
            2 => {
                let frame = b.u64()?;
                let n = b.u32()? as usize;
                let marks = (0..n)
                    .map(|_| {
                        let (pool, page, flags) = (b.u64()?, b.u32()?, b.u8()?);
                        Ok(Mark { pool, page, held: flags & 1 != 0, wrote: flags & 2 != 0 })
                    })
                    .collect::<io::Result<Vec<_>>>()?;
                Record::Sweep { frame, marks }
            }
            3 => {
                let (frame, pool, at, size, root) = (b.u64()?, b.u64()?, b.u64()?, b.u64()?, b.u8()? != 0);
                let title_at = if version >= 5 { Some(b.u64()?).filter(|&a| a != u64::MAX) } else { None };
                Record::Ask { frame, pool, at, size, root, title_at }
            }
            7 => {
                let (frame, title_at, len) = (b.u64()?, b.u64()?, b.u64()?);
                let pool = Some(b.u64()?).filter(|&p| p != u64::MAX);
                Record::Map { frame, title_at, len, pool, offset: b.u64()?, gpu: b.u8()? != 0 }
            }
            8 => Record::Unmap { frame: b.u64()?, title_at: b.u64()?, len: b.u64()? },
            9 => {
                let (frame, entry, title_at, pool, offset, len) = (b.u64()?, b.u64()?, b.u64()?, b.u64()?, b.u64()?, b.u64()?);
                let flags = b.u8()?;
                let buffer = if version >= 6 { Some(b.u64()?).filter(|&id| id != u64::MAX) } else { None };
                Record::View { frame, entry, title_at, pool, offset, len, writable: flags & 1 != 0, again: flags & 2 != 0, buffer }
            }
            10 => {
                let (frame, title_at, len, pool, offset) = (b.u64()?, b.u64()?, b.u64()?, b.u64()?, b.u64()?);
                Record::Write { frame, title_at, len, pool, offset, source: WriteSource::of(b.u8()?) }
            }
            4 => {
                let frame = b.u64()?;
                let event = match b.u8()? {
                    0 => BufferEvent::Made,
                    1 => BufferEvent::FirstUsed,
                    3 => BufferEvent::Freed,
                    _ => BufferEvent::Released,
                };
                let kind = match b.u8()? {
                    0 => BufferKind::Run,
                    1 => BufferKind::Window,
                    2 => BufferKind::Pool,
                    3 => BufferKind::Pair,
                    _ => BufferKind::Other,
                };
                Record::Buffer { frame, event, kind, id: b.u64()?, bytes: b.u64()? }
            }
            5 => {
                let frame = b.u64()?;
                let mut f = [None; 10];
                let fields = if version == 3 { 8 } else { 10 };
                for v in &mut f[..fields] {
                    *v = Some(b.u32()?).filter(|&w| w != u32::MAX);
                }
                Record::Frame { frame, sample: Sample::of(f) }
            }
            6 => Record::FollowSame { frame: b.u64()?, first_bound: b.u64()? },
            _ => continue,
        };
        records.push(rec);
    }
    Ok((header, records, cut))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trace_reads_back_as_written() {
        let header = Header { page: 1 << 16, chunk: 64 << 20, sweep_frames: 8, stream_pool: Some(3) };
        let records = vec![
            Record::Follow {
                frame: 10,
                counted: 2,
                first_bound: 900,
                generation: 7,
                mapped: Some(vec![(3, 0x10000, 0x20000)]),
                pools: vec![PoolSeen {
                    id: 3,
                    base: 0x7000_0000,
                    len: 1 << 30,
                    paged: true,
                    reach: vec![(0, 5), (9, 2)],
                    alive: None,
                    textures: vec![(4, 1)],
                }],
            },
            Record::Follow { frame: 11, counted: 2, first_bound: 900, generation: 7, mapped: None, pools: vec![] },
            Record::Sweep { frame: 16, marks: vec![Mark { pool: 3, page: 9, held: true, wrote: true }] },
            Record::Sweep { frame: 24, marks: vec![] },
            Record::Ask { frame: 17, pool: 3, at: 0x1_0008, size: 64, root: false, title_at: Some(0x7000_1008) },
            Record::Ask { frame: 17, pool: 3, at: 0x2_0000, size: 64, root: true, title_at: None },
            Record::Map { frame: 17, title_at: 0x7000_0000, len: 0x10_0000, pool: Some(3), offset: 0, gpu: true },
            Record::Map { frame: 17, title_at: 0x7100_0000, len: 0x1_0000, pool: None, offset: 0, gpu: false },
            Record::Unmap { frame: 18, title_at: 0x7000_0000, len: 0x1_0000 },
            Record::View { frame: 18, entry: 77, title_at: 0x7000_2000, pool: 3, offset: 0x2000, len: 0x100, writable: true, again: false, buffer: Some(5) },
            Record::View { frame: 18, entry: 78, title_at: 0x7000_2000, pool: 3, offset: 0x2000, len: 0x100, writable: false, again: true, buffer: None },
            Record::Write { frame: 18, title_at: 0x7000_3000, len: 0x400, pool: 3, offset: 0x3000, source: WriteSource::CopyBack },
            Record::Buffer { frame: 18, event: BufferEvent::FirstUsed, kind: BufferKind::Window, id: 5, bytes: 1 << 20 },
            Record::Buffer { frame: 18, event: BufferEvent::Released, kind: BufferKind::Pair, id: 6, bytes: 1 << 16 },
            Record::Buffer { frame: 19, event: BufferEvent::Freed, kind: BufferKind::Pair, id: 6, bytes: 1 << 16 },
            Record::FollowSame { frame: 12, first_bound: 950 },
            Record::Frame { frame: 19, sample: Sample::wired(6100) },
            Record::Frame {
                frame: 20,
                sample: Sample {
                    footprint_mib: Some(2700),
                    warm_waiting: Some(4096),
                    warm_taken: Some(12),
                    released_mib: Some(300),
                    view_kept_mib: Some(40),
                    ..Sample::default()
                },
            },
        ];
        let mut w = Writer::new(Vec::new(), &header).unwrap();
        for r in &records {
            w.record(r).unwrap();
        }
        let bytes = w.into_inner();
        assert_eq!(read(&bytes[..]).unwrap(), (header.clone(), records.clone()));
        assert!(read(&bytes[..bytes.len() - 1]).is_err(), "a cut record is an error");
        // Unless a cut trace is asked for: then its whole records, however little of the last is there.
        let whole = &records[..records.len() - 1];
        assert_eq!(read_cut(&bytes[..bytes.len() - 1], true).unwrap(), (header.clone(), whole.to_vec(), true));
        assert_eq!(read_cut(&bytes[..bytes.len() - 44], true).unwrap(), (header.clone(), whole.to_vec(), true));
        assert_eq!(read_cut(&bytes[..], true).unwrap(), (header, records, false));
    }

    #[test]
    fn page_sets_go_as_runs() {
        let bits = vec![0b1110_0011u64, 1 << 63, 1];
        let runs = runs_of_bits(&bits);
        assert_eq!(runs, [(0, 2), (5, 3), (127, 2)]);
        assert_eq!(bits_of_runs(&runs, 192), bits);
    }
}
