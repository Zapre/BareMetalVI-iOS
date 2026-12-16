//! `BAREMETAL_POOL_TRACE=<file>`: what the pool runs' policy (`runs_idle`, `regions`) was given in a
//! run, so that the policy can be replayed on another machine (`pool_replay`, a test). One file per
//! run: a header, then records `[kind u8][length u32][payload]`, little-endian, in the order the host
//! made the calls.
//!
//! * [`Record::Follow`]: everything `NativeHost::follow_runs` passed to the policy: the frame, the
//!   title's count of texture pages, the pipelines first bound so far, the pool table's generation
//!   and the pool ranges a mapping changed over since the last follow (`None`: all), and per pool
//!   its id, base, length, whether it is paged, the pages the GPU can reach, the chunks that hold
//!   data (`None`: all) and the pages only sampled textures lie on. Page sets go as runs of pages.
//! * [`Record::Sweep`]: the pages a sweep of the use marks found marked, each with whether a run
//!   held it and whether a store or an atomic reached it. A sweep that found nothing is a record
//!   too: the policy's clock counts sweeps.
//! * [`Record::Ask`]: a range a command named (`run_for`).
//! * [`Record::Buffer`]: a run's buffer, or another buffer over pool memory, made, first named by
//!   work, or let go, with its size: what Metal wires.
//! * [`Record::Frame`]: the title's frame, and the system's wired memory when it was measured.
//!
//! Nothing of the title's memory goes in: page numbers, sizes and frames only.

use std::io::{self, Read, Write};

pub(crate) const MAGIC: [u8; 4] = *b"BMPT";
pub(crate) const VERSION: u32 = 1;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BufferEvent {
    Made,
    FirstUsed,
    Released,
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
    },
    Buffer {
        frame: u64,
        event: BufferEvent,
        id: u64,
        bytes: u64,
    },
    Frame {
        frame: u64,
        /// The system's wired memory in MiB, when measured.
        wired_mib: Option<u32>,
    },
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
            Record::Ask { frame, pool, at, size, root } => {
                o.u64(*frame);
                o.u64(*pool);
                o.u64(*at);
                o.u64(*size);
                o.u8(u8::from(*root));
                3
            }
            Record::Buffer { frame, event, id, bytes } => {
                o.u64(*frame);
                o.u8(match event {
                    BufferEvent::Made => 0,
                    BufferEvent::FirstUsed => 1,
                    BufferEvent::Released => 2,
                });
                o.u64(*id);
                o.u64(*bytes);
                4
            }
            Record::Frame { frame, wired_mib } => {
                o.u64(*frame);
                o.u32(wired_mib.unwrap_or(u32::MAX));
                5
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
pub(crate) fn read(mut r: impl Read) -> io::Result<(Header, Vec<Record>)> {
    let mut bytes = Vec::new();
    r.read_to_end(&mut bytes)?;
    if bytes.get(..4) != Some(&MAGIC[..]) {
        return Err(bad("not a pool trace"));
    }
    let mut i = In { bytes: &bytes, at: 4 };
    let version = i.u32()?;
    if version != VERSION {
        return Err(bad(&format!("version {version}, this reads {VERSION}")));
    }
    let header = Header {
        page: i.u64()?,
        chunk: i.u64()?,
        sweep_frames: i.u32()?,
        stream_pool: Some(i.u64()?).filter(|&p| p != u64::MAX),
    };
    let mut records = Vec::new();
    while i.at < bytes.len() {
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
            3 => Record::Ask { frame: b.u64()?, pool: b.u64()?, at: b.u64()?, size: b.u64()?, root: b.u8()? != 0 },
            4 => {
                let frame = b.u64()?;
                let event = match b.u8()? {
                    0 => BufferEvent::Made,
                    1 => BufferEvent::FirstUsed,
                    _ => BufferEvent::Released,
                };
                Record::Buffer { frame, event, id: b.u64()?, bytes: b.u64()? }
            }
            5 => Record::Frame { frame: b.u64()?, wired_mib: Some(b.u32()?).filter(|&w| w != u32::MAX) },
            _ => continue,
        };
        records.push(rec);
    }
    Ok((header, records))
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
            Record::Ask { frame: 17, pool: 3, at: 0x1_0008, size: 64, root: false },
            Record::Buffer { frame: 18, event: BufferEvent::FirstUsed, id: 5, bytes: 1 << 20 },
            Record::Frame { frame: 19, wired_mib: Some(6100) },
            Record::Frame { frame: 20, wired_mib: None },
        ];
        let mut w = Writer::new(Vec::new(), &header).unwrap();
        for r in &records {
            w.record(r).unwrap();
        }
        let bytes = w.into_inner();
        assert_eq!(read(&bytes[..]).unwrap(), (header, records));
        assert!(read(&bytes[..bytes.len() - 1]).is_err(), "a cut record is an error");
    }

    #[test]
    fn page_sets_go_as_runs() {
        let bits = vec![0b1110_0011u64, 1 << 63, 1];
        let runs = runs_of_bits(&bits);
        assert_eq!(runs, [(0, 2), (5, 3), (127, 2)]);
        assert_eq!(bits_of_runs(&runs, 192), bits);
    }
}
