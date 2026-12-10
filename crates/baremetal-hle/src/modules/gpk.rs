//! Phone packs (GPK2): the game's archives repacked to fit a phone (gta6-port `docs/STORAGE.md`; written by its
//! `tools/phonepack2.py`, `gpk_post.py`, `bootpack.py`). With `BAREMETAL_GPK_DIR=<folder>` and
//! `BAREMETAL_GPK_GAME=<the folder the title's files are looked up in>`, a file whose pack exists
//! (`<dir>/<path relative to the game folder>.gpk` beside `.gpk.done`) is read from the pack ALONE: the original
//! file is not opened and need not exist. Whatever the pack cannot answer fails the read with an error that names
//! the offset; nothing falls back silently.
//!
//! A pack stands for one original archive. Its entries tile the original file in order:
//!
//! | codec | name | what a read gets |
//! |---|---|---|
//! | 0 | RAW | the original bytes as stored (long stretches are split into entries of <= 256 MB) |
//! | 1 | XZ | a zlib stream stored as xz of its decoded bytes |
//! | 2 | DROPPED | a texture level's stream, not stored: rebuilt from level 1 or a half copy (TEX2 table) |
//! | 3 | BLOCK | a small zlib stream's decoded bytes inside a solid xz block |
//! | 4 | CHUNKED | original bytes in independent chunks (stored / raw deflate / xz); REPLACED: another file image, then zeros |
//! | 5 | MOVIE | a Bink clip replaced by a transcode: its head, a locator, zeros |
//! | 6 | ABSENT | a range a sparse (boot) pack does not hold: every read of it is [`Error::Absent`] |
//!
//! Flags: 1 LOSSY (the stored decode is not the original's: entropy-reduced texture blocks, zeroed BVH blobs),
//! 2 PRDX (stored reordered per field, undone here), 4 the builder did not check that libdeflate 12 rebuilds the
//! original stream (only matters to plain reads of the stream), 8 REPLACED.
//!
//! The title's reads arrive in three shapes:
//! - a DirectStorage zlib request (offset, compressed size -> decoded bytes): [`Pack::zlib_request`];
//! - a DirectStorage BCPack request: [`Pack::bcpack_request`];
//! - a plain read of a byte range (DirectStorage without a codec, `ReadFile`): [`Pack::read_plain`].
//!
//! Plain reads of XZ/BLOCK entries need the original zlib bytes, which are libdeflate level 12 of the decoded
//! bytes: [`Pack::set_deflater`] takes the compressor; without one such a read is [`Error::NeedsDeflater`].
//! Boot packs store what the recorded run read plain as RAW/CHUNKED, so they do not need it.
//!
//! No OS APIs beyond positioned file reads; the xz decoder is this module's own ([`xz`]). The same source is
//! unit-tested on a PC against expectations made with Python's liblzma/zlib from the original files
//! (gta6-port `tools/gpk_expect.py`; `GPK_TEST_DIR`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[path = "gpk/textures.rs"]
mod textures;
#[path = "gpk/xz.rs"]
pub mod xz;

/// Where a pack's bytes come from: positioned reads, callable from several threads.
pub trait Source: Send + Sync {
    fn read_at(&self, at: u64, out: &mut [u8]) -> std::io::Result<()>;
}

impl Source for std::fs::File {
    fn read_at(&self, mut at: u64, mut out: &mut [u8]) -> std::io::Result<()> {
        while !out.is_empty() {
            #[cfg(unix)]
            let n = std::os::unix::fs::FileExt::read_at(self, out, at)?;
            #[cfg(windows)]
            let n = std::os::windows::fs::FileExt::seek_read(self, out, at)?;
            if n == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            at += n as u64;
            out = &mut out[n..];
        }
        Ok(())
    }
}

impl Source for Vec<u8> {
    fn read_at(&self, at: u64, out: &mut [u8]) -> std::io::Result<()> {
        let at = at as usize;
        out.copy_from_slice(self.get(at..at + out.len()).ok_or(std::io::ErrorKind::UnexpectedEof)?);
        Ok(())
    }
}

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    /// The pack is malformed, or a stored stream does not decode.
    Format(String),
    /// A sparse pack does not hold this range of the original file.
    Absent { offset: u64 },
    /// A plain read of a LOSSY or DROPPED entry: there are no original bytes.
    NoOriginal { offset: u64 },
    /// A plain read of a packed stream, and no compressor was given ([`Pack::set_deflater`]).
    NeedsDeflater { offset: u64 },
    /// A read outside the original file.
    OutOfRange { offset: u64 },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => write!(f, "gpk: {e}"),
            Error::Format(s) => write!(f, "gpk: {s}"),
            Error::Absent { offset } => write!(f, "gpk: the pack does not hold the data at {offset:#x} (sparse pack)"),
            Error::NoOriginal { offset } => write!(f, "gpk: the entry at {offset:#x} has no original bytes (LOSSY or DROPPED)"),
            Error::NeedsDeflater { offset } => write!(f, "gpk: a plain read of the packed stream at {offset:#x} needs a libdeflate compressor"),
            Error::OutOfRange { offset } => write!(f, "gpk: {offset:#x} is outside the packed file"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Error {
        Error::Io(e)
    }
}

impl From<xz::XzError> for Error {
    fn from(e: xz::XzError) -> Error {
        Error::Format(e.to_string())
    }
}

fn bad<T>(s: impl Into<String>) -> Result<T, Error> {
    Err(Error::Format(s.into()))
}

pub const RAW: u8 = 0;
pub const XZ: u8 = 1;
pub const DROPPED: u8 = 2;
pub const BLOCK: u8 = 3;
pub const CHUNKED: u8 = 4;
pub const MOVIE: u8 = 5;
pub const ABSENT: u8 = 6;

pub const LOSSY: u8 = 1;
pub const PRDX: u8 = 2;
pub const UNVERIFIED: u8 = 4;
pub const REPLACED: u8 = 8;

/// One row of the entry table.
#[derive(Clone, Copy, Debug)]
pub struct Entry {
    /// Offset in the original file, and the bytes of it this entry stands for.
    pub orig: u64,
    pub osz: u32,
    /// Decoded size (XZ, BLOCK, DROPPED), content size (CHUNKED), head size (MOVIE).
    pub dsz: u32,
    /// Stored offset; BLOCK: block index.
    pub at: u64,
    /// Stored size; BLOCK: offset inside the block.
    pub len: u32,
    pub codec: u8,
    pub flags: u8,
    /// CHUNKED: log2 of the chunk size.
    pub shift: u8,
}

/// A texture whose top level the pack dropped (one row of the TEX2 table).
#[derive(Clone, Debug)]
pub struct Texture {
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub mips: u32,
    pub format: u32,
    pub layout: u32,
    /// The texture's decoded run: first 4 KB page and page count.
    pub base: u32,
    pub run_pages: u32,
    /// Level 1 streams: (original offset, decoded page, decoded size, record codec: 8 zlib, 1-7 BCPack).
    pub level1: Vec<(u64, u32, u32, u8)>,
    /// A single-level texture: its half-resolution copy (stored offset, stored size, decoded size), xz.
    pub half: Option<(u64, u32, u32)>,
}

/// A replaced Bink clip.
#[derive(Clone, Copy, Debug)]
pub struct Movie {
    pub media_at: u64,
    pub media_size: u64,
    /// 1: Matroska (AV1 colour track, AV1 alpha track when `alpha`, Opus tracks).
    pub container: u32,
    pub alpha: bool,
    pub width: u32,
    pub height: u32,
    pub coded_width: u32,
    pub coded_height: u32,
    pub frames: u32,
    pub fps: (u32, u32),
    pub audio_tracks: u32,
}

type Deflater = Box<dyn Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync>;
type Cache<K> = Mutex<Vec<(K, Arc<Vec<u8>>)>>;

fn cached<K: PartialEq + Copy>(c: &Cache<K>, key: K) -> Option<Arc<Vec<u8>>> {
    c.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone())
}

fn keep<K>(c: &Cache<K>, key: K, v: &Arc<Vec<u8>>, max: usize) {
    let mut c = c.lock().unwrap_or_else(|e| e.into_inner());
    c.push((key, v.clone()));
    if c.len() > max {
        c.remove(0);
    }
}

pub struct Pack<S: Source> {
    src: S,
    original_size: u64,
    entries: Vec<Entry>,
    blocks: Vec<(u64, u32, u32)>,
    textures: Vec<Texture>,
    /// A dropped stream's original offset: its texture and decoded page.
    dropped: HashMap<u64, (usize, u32)>,
    deflater: Option<Deflater>,
    block_cache: Cache<u32>,
    run_cache: Cache<usize>,
    zlib_cache: Cache<usize>,
    chunk_cache: Cache<(usize, usize)>,
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// zlib (RFC 1950) or raw deflate (RFC 1951) stream that must decode to exactly `want` bytes.
pub fn inflate(zlib: bool, src: &[u8], want: usize) -> Result<Vec<u8>, Error> {
    use miniz_oxide::inflate::core::{DecompressorOxide, decompress, inflate_flags as f};
    use miniz_oxide::inflate::TINFLStatus;
    let mut out = vec![0u8; want];
    let mut d = DecompressorOxide::new();
    let flags = f::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF | if zlib { f::TINFL_FLAG_PARSE_ZLIB_HEADER } else { 0 };
    let (status, _, written) = decompress(&mut d, src, &mut out, 0, flags);
    if status != TINFLStatus::Done || written != want {
        return bad(format!("deflate stream: {status:?}, {written} of {want} bytes"));
    }
    Ok(out)
}

/// A zlib stream decoded into `out`; the bytes written (the stream may end short of `out`, as Larp allows).
pub fn inflate_into(src: &[u8], out: &mut [u8]) -> Result<usize, Error> {
    use miniz_oxide::inflate::core::{DecompressorOxide, decompress, inflate_flags as f};
    use miniz_oxide::inflate::TINFLStatus;
    let mut d = DecompressorOxide::new();
    let (status, _, written) = decompress(&mut d, src, out, 0, f::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF | f::TINFL_FLAG_PARSE_ZLIB_HEADER);
    if status != TINFLStatus::Done {
        return bad(format!("zlib stream: {status:?}"));
    }
    Ok(written)
}

/// Undoes the builder's PRDX reordering in place (tools/prdx.py `forward`; same code as ttsynth's and Larp's):
/// a PRD0 resource whose data blocks were stored per field. False, leaving `d` as it was, when the header does not
/// parse the way the packer required.
pub fn prdx_inverse(d: &mut [u8]) -> bool {
    const V: u64 = 0x5000_0000;
    let rd = |d: &[u8], o: usize, n: usize| -> Option<u64> { d.get(o..o.checked_add(n)?).map(|b| b.iter().rev().fold(0u64, |a, &x| (a << 8) | x as u64)) };
    if d.len() < 0x50 || &d[0x10..0x14] != b"0DRP" {
        return false;
    }
    let (Some(bptr), Some(n)) = (rd(d, 0x38, 8), rd(d, 0x4C, 2)) else { return false };
    let Some(bptr) = bptr.checked_sub(V) else { return false };
    let mut todo = Vec::new();
    let mut spans = Vec::new();
    for k in 0..n as usize {
        let Some(at) = (bptr as usize).checked_add(16 * k) else { return false };
        let (Some(t), Some(sz), Some(p)) = (rd(d, at, 4), rd(d, at + 4, 4), rd(d, at + 8, 8)) else { return false };
        let Some(o) = p.checked_sub(V) else { return false };
        let (o, sz) = (o as usize, sz as usize);
        if o.checked_add(sz).is_none_or(|e| e > d.len()) {
            return false;
        }
        spans.push((o, o + sz));
        let kind: Option<(usize, &[usize], &[usize])> = match t {
            0x6c4d9553 => Some((16, &[4, 4, 4, 4], &[2])),
            0x17 => Some((8, &[4, 2, 1, 1], &[])),
            0xfb42c06a => Some((0x518, &[4; 0x518 / 4], &[])),
            _ => None,
        };
        if let Some((rec, w, delta)) = kind
            && sz >= rec
        {
            todo.push((o, sz, rec, w, delta));
        }
    }
    spans.sort_unstable();
    if spans.windows(2).any(|s| s[0].1 > s[1].0) || todo.is_empty() {
        return false;
    }
    for (o, sz, rec, widths, delta) in todo {
        let n = sz / rec;
        let src = d[o..o + n * rec].to_vec();
        let out = &mut d[o..o + n * rec];
        let (mut at, mut from) = (0usize, 0usize);
        for (k, &w) in widths.iter().enumerate() {
            let col = &src[from..from + n * w];
            if delta.contains(&k) {
                let mut acc = 0u32;
                for i in 0..n {
                    acc = acc.wrapping_add(u32::from_le_bytes(col[i * 4..i * 4 + 4].try_into().unwrap()));
                    out[i * rec + at..i * rec + at + 4].copy_from_slice(&acc.to_le_bytes());
                }
            } else {
                for i in 0..n {
                    out[i * rec + at..i * rec + at + w].copy_from_slice(&col[i * w..i * w + w]);
                }
            }
            at += w;
            from += n * w;
        }
    }
    true
}

impl<S: Source> Pack<S> {
    pub fn open(src: S) -> Result<Pack<S>, Error> {
        let mut h = [0u8; 48];
        src.read_at(0, &mut h)?;
        if &h[..4] != b"GPK2" || u32_at(&h, 4) != 2 {
            return bad("not a GPK2 pack");
        }
        let original_size = u64_at(&h, 8);
        let (n, nb, et, bt, tt) = (u32_at(&h, 16) as usize, u32_at(&h, 20) as usize, u64_at(&h, 24), u64_at(&h, 32), u64_at(&h, 40));
        let mut t = vec![0u8; n * 32];
        src.read_at(et, &mut t)?;
        let entries: Vec<Entry> = t
            .chunks_exact(32)
            .map(|e| Entry { orig: u64_at(e, 0), osz: u32_at(e, 8), dsz: u32_at(e, 12), at: u64_at(e, 16), len: u32_at(e, 24), codec: e[28], flags: e[29], shift: e[30] })
            .collect();
        let mut pos = 0;
        for e in &entries {
            if e.orig != pos {
                return bad(format!("entries do not tile the file at {pos:#x}"));
            }
            pos += e.osz as u64;
        }
        let mut b = vec![0u8; nb * 16];
        src.read_at(bt, &mut b)?;
        let blocks = b.chunks_exact(16).map(|e| (u64_at(e, 0), u32_at(e, 8), u32_at(e, 12))).collect();
        let (mut textures, mut dropped) = (Vec::new(), HashMap::new());
        if tt != 0 {
            // the table runs to the end of the file: its length comes from walking it
            let mut head = [0u8; 8];
            src.read_at(tt, &mut head)?;
            let tex2 = match &head[..4] {
                b"TEX2" => true,
                b"TEX1" => false,
                _ => return bad("bad texture table"),
            };
            let mut at = tt + 8;
            for _ in 0..u32_at(&head, 4) {
                let mut row = [0u8; 56];
                src.read_at(at, &mut row[..40])?;
                let w = |k: usize| u32_at(&row, 4 * k);
                let (n1, n0) = (w(8) as usize, w(9) as usize);
                at += 40;
                let half = if n1 == 0 {
                    let mut hb = [0u8; 16];
                    src.read_at(at, &mut hb)?;
                    at += 16;
                    Some((u64_at(&hb, 0), u32_at(&hb, 8), u32_at(&hb, 12)))
                } else {
                    None
                };
                let l1 = if tex2 { 20 } else { 12 };
                let mut rest = vec![0u8; n1 * l1 + n0 * 12];
                src.read_at(at, &mut rest)?;
                at += rest.len() as u64;
                let level1 = (0..n1)
                    .map(|i| {
                        let o = i * l1;
                        if tex2 { (u64_at(&rest, o), u32_at(&rest, o + 8), u32_at(&rest, o + 12), u32_at(&rest, o + 16) as u8) } else { (u64_at(&rest, o), u32_at(&rest, o + 8), 0, 8) }
                    })
                    .collect();
                for i in 0..n0 {
                    let o = n1 * l1 + i * 12;
                    dropped.insert(u64_at(&rest, o), (textures.len(), u32_at(&rest, o + 8)));
                }
                textures.push(Texture { width: w(0), height: w(1), depth: w(2), mips: w(3), format: w(4), layout: w(5), base: w(6), run_pages: w(7), level1, half });
            }
        }
        Ok(Pack {
            src,
            original_size,
            entries,
            blocks,
            textures,
            dropped,
            deflater: None,
            block_cache: Mutex::new(Vec::new()),
            run_cache: Mutex::new(Vec::new()),
            zlib_cache: Mutex::new(Vec::new()),
            chunk_cache: Mutex::new(Vec::new()),
        })
    }

    /// The compressor for plain reads of packed streams: zlib-wrapped libdeflate level 12 of the input (`None`
    /// on failure). The title's archives were written with it, so the result is the original stream.
    pub fn set_deflater(&mut self, f: impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static) {
        self.deflater = Some(Box::new(f));
    }

    pub fn original_size(&self) -> u64 {
        self.original_size
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn textures(&self) -> &[Texture] {
        &self.textures
    }

    /// The entry that starts at `offset`.
    pub fn entry_at(&self, offset: u64) -> Option<(usize, Entry)> {
        self.entries.binary_search_by_key(&offset, |e| e.orig).ok().map(|i| (i, self.entries[i]))
    }

    fn read(&self, at: u64, len: usize) -> Result<Vec<u8>, Error> {
        let mut v = vec![0u8; len];
        self.src.read_at(at, &mut v)?;
        Ok(v)
    }

    fn block(&self, i: u32) -> Result<Arc<Vec<u8>>, Error> {
        if let Some(b) = cached(&self.block_cache, i) {
            return Ok(b);
        }
        let Some(&(at, len, dsz)) = self.blocks.get(i as usize) else { return bad("no such block") };
        if len == 0 {
            return Err(Error::Absent { offset: at });
        }
        let d = xz::decode(&self.read(at, len as usize)?, dsz as usize)?;
        if d.len() != dsz as usize {
            return bad("block of another size");
        }
        let d = Arc::new(d);
        keep(&self.block_cache, i, &d, 16);
        Ok(d)
    }

    /// An XZ/BLOCK entry's bytes as stored (PRDX not undone).
    fn stored(&self, e: Entry) -> Result<Vec<u8>, Error> {
        match e.codec {
            XZ => {
                let d = xz::decode(&self.read(e.at, e.len as usize)?, e.dsz as usize)?;
                if d.len() != e.dsz as usize {
                    return bad(format!("stream at {:#x} decodes to another size", e.orig));
                }
                Ok(d)
            }
            BLOCK => {
                let b = self.block(e.at as u32)?;
                b.get(e.len as usize..e.len as usize + e.dsz as usize).map(<[u8]>::to_vec).ok_or_else(|| Error::Format("stream outside its block".into()))
            }
            _ => bad("not a stored stream"),
        }
    }

    /// An XZ/BLOCK entry's decoded bytes (PRDX undone; LOSSY entries: the pack's version).
    fn exact(&self, e: Entry) -> Result<Vec<u8>, Error> {
        let mut d = self.stored(e)?;
        if e.flags & PRDX != 0 && !prdx_inverse(&mut d) {
            return bad(format!("PRDX entry at {:#x} does not parse", e.orig));
        }
        Ok(d)
    }

    /// The decoded bytes of the stream that starts at `offset`: a stored stream (XZ, BLOCK) or a dropped texture
    /// level's stream (rebuilt). `None`: no such stream starts there (RAW/CHUNKED data: read it plain and decode).
    pub fn decoded(&self, offset: u64) -> Result<Option<Vec<u8>>, Error> {
        let Some((_, e)) = self.entry_at(offset) else { return Ok(None) };
        match e.codec {
            XZ | BLOCK => self.exact(e).map(Some),
            DROPPED => self.rebuilt(offset, e).map(Some),
            ABSENT => Err(Error::Absent { offset }),
            _ => Ok(None),
        }
    }

    /// A DirectStorage zlib request: the stream at `offset` (`source_size` compressed bytes) decoded into `out`.
    /// Returns the bytes written.
    pub fn zlib_request(&self, offset: u64, source_size: u32, out: &mut [u8]) -> Result<usize, Error> {
        if let Some(d) = self.decoded(offset)? {
            let n = d.len().min(out.len());
            out[..n].copy_from_slice(&d[..n]);
            return Ok(n);
        }
        let mut src = vec![0u8; source_size as usize];
        self.read_plain(offset, &mut src)?;
        inflate_into(&src, out)
    }

    /// A DirectStorage BCPack request (`codec` 1-7: the BC format): a dropped level is rebuilt, anything else is
    /// read plain and unpacked.
    pub fn bcpack_request(&self, offset: u64, source_size: u32, codec: u8, out: &mut [u8]) -> Result<usize, Error> {
        let d = match self.entry_at(offset) {
            Some((_, e)) if e.codec == DROPPED => self.rebuilt(offset, e)?,
            _ => {
                let mut src = vec![0u8; source_size as usize];
                self.read_plain(offset, &mut src)?;
                textures::unpack_stream(codec, &src, out.len()).map_err(Error::Format)?
            }
        };
        let n = d.len().min(out.len());
        out[..n].copy_from_slice(&d[..n]);
        Ok(n)
    }

    /// A dropped stream: its part of the texture's run, the top level rebuilt from level 1 or the half copy.
    fn rebuilt(&self, offset: u64, e: Entry) -> Result<Vec<u8>, Error> {
        let Some(&(k, page)) = self.dropped.get(&offset) else { return bad(format!("dropped stream at {offset:#x} is not in the texture table")) };
        let run = self.run(k)?;
        let t = &self.textures[k];
        let at = (page.checked_sub(t.base).ok_or_else(|| Error::Format("dropped stream before its run".into()))?) as usize * 4096;
        run.get(at..at + e.dsz as usize).map(<[u8]>::to_vec).ok_or_else(|| Error::Format("dropped stream outside its run".into()))
    }

    /// Texture `k`'s decoded run with its top level rebuilt (kept: a level is several streams).
    fn run(&self, k: usize) -> Result<Arc<Vec<u8>>, Error> {
        if let Some(r) = cached(&self.run_cache, k) {
            return Ok(r);
        }
        let t = &self.textures[k];
        let tex = textures::Tex { width: t.width, height: t.height, depth: t.depth, mips: t.mips, format: t.format, layout: t.layout };
        let mut run = vec![0u8; t.run_pages as usize * 4096];
        if let Some((at, len, dlen)) = t.half {
            if len == 0 {
                return Err(Error::Absent { offset: at });
            }
            let half = xz::decode(&self.read(at, len as usize)?, dlen as usize)?;
            textures::expand_half(&tex, &half, &mut run).map_err(Error::Format)?;
        } else {
            for &(off, page, dsize, codec) in &t.level1 {
                let Some((_, e)) = self.entry_at(off) else { return bad("level 1 stream is not an entry") };
                let d = if (1..=7).contains(&codec) {
                    // a BCPack stream, kept as the title's file has it
                    let raw = match e.codec {
                        RAW => self.read(e.at, e.len as usize)?,
                        ABSENT => return Err(Error::Absent { offset: off }),
                        _ => return bad("BCPack level 1 stream not stored raw"),
                    };
                    textures::unpack_stream(codec, &raw, dsize as usize).map_err(Error::Format)?
                } else {
                    match e.codec {
                        XZ | BLOCK => self.stored(e)?,
                        ABSENT => return Err(Error::Absent { offset: off }),
                        _ => return bad("level 1 stream not stored decoded"),
                    }
                };
                let at = (page.checked_sub(t.base).ok_or_else(|| Error::Format("level 1 before its run".into()))?) as usize * 4096;
                run.get_mut(at..at + d.len()).ok_or_else(|| Error::Format("level 1 outside the run".into()))?.copy_from_slice(&d);
            }
            textures::synth_top(&tex, &mut run).map_err(Error::Format)?;
        }
        let run = Arc::new(run);
        keep(&self.run_cache, k, &run, 8);
        Ok(run)
    }

    /// Entry `i`'s original zlib bytes: libdeflate 12 of its decoded bytes.
    fn original_zlib(&self, i: usize, e: Entry) -> Result<Arc<Vec<u8>>, Error> {
        if let Some(z) = cached(&self.zlib_cache, i) {
            return Ok(z);
        }
        if e.flags & LOSSY != 0 {
            return Err(Error::NoOriginal { offset: e.orig });
        }
        let Some(deflate) = &self.deflater else { return Err(Error::NeedsDeflater { offset: e.orig }) };
        let z = deflate(&self.exact(e)?).ok_or_else(|| Error::Format("the compressor failed".into()))?;
        if z.len() != e.osz as usize {
            return bad(format!("re-deflating the stream at {:#x} gives {} bytes, not {}", e.orig, z.len(), e.osz));
        }
        let z = Arc::new(z);
        keep(&self.zlib_cache, i, &z, 8);
        Ok(z)
    }

    fn chunk(&self, i: usize, e: Entry, k: usize) -> Result<Arc<Vec<u8>>, Error> {
        if let Some(c) = cached(&self.chunk_cache, (i, k)) {
            return Ok(c);
        }
        let size = 1usize << e.shift;
        let count = (e.dsz as usize).div_ceil(size);
        let table = self.read(e.at, 4 * (k + 1))?;
        let word = |j: usize| u32_at(&table, 4 * j);
        let before: u64 = (0..k).map(|j| (word(j) & 0x3FFF_FFFF) as u64).sum();
        let (stored, method) = ((word(k) & 0x3FFF_FFFF) as usize, word(k) >> 30);
        let want = if k + 1 == count { e.dsz as usize - k * size } else { size };
        if 4 * count as u64 + before + stored as u64 > e.len as u64 {
            return bad("chunk outside its entry");
        }
        let raw = self.read(e.at + 4 * count as u64 + before, stored)?;
        let d = match method {
            0 => raw,
            1 => inflate(false, &raw, want)?,
            2 => xz::decode(&raw, want)?,
            _ => return bad("chunk method"),
        };
        if d.len() != want {
            return bad("chunk of another size");
        }
        let d = Arc::new(d);
        keep(&self.chunk_cache, (i, k), &d, 16);
        Ok(d)
    }

    /// The original file's bytes `[offset, offset + out.len())`. `Ok(true)`: exactly the original's; `Ok(false)`:
    /// part of the range is a replacement (a re-encoded file image and zeros; a movie's head, locator and zeros).
    pub fn read_plain(&self, offset: u64, out: &mut [u8]) -> Result<bool, Error> {
        let Some(mut i) = self.entries.partition_point(|e| e.orig <= offset).checked_sub(1) else { return Err(Error::OutOfRange { offset }) };
        let (mut pos, end) = (offset, offset + out.len() as u64);
        let mut exact = true;
        while pos < end {
            let Some(&e) = self.entries.get(i) else { return Err(Error::OutOfRange { offset: pos }) };
            let e_end = e.orig + e.osz as u64;
            if pos >= e_end {
                return Err(Error::OutOfRange { offset: pos });
            }
            let a = (pos - e.orig) as usize;
            let n = (end.min(e_end) - pos) as usize;
            let dst = &mut out[(pos - offset) as usize..][..n];
            match e.codec {
                RAW => self.src.read_at(e.at + a as u64, dst)?,
                XZ | BLOCK => dst.copy_from_slice(&self.original_zlib(i, e)?[a..a + n]),
                CHUNKED => {
                    exact &= e.flags & REPLACED == 0;
                    let have = (e.dsz as usize).saturating_sub(a).min(n);
                    dst[have..].fill(0);
                    let size = 1usize << e.shift;
                    let mut at = a;
                    while at < a + have {
                        let k = at / size;
                        let c = self.chunk(i, e, k)?;
                        let from = at - k * size;
                        let m = (c.len() - from).min(a + have - at);
                        dst[at - a..at - a + m].copy_from_slice(&c[from..from + m]);
                        at += m;
                    }
                }
                MOVIE => {
                    exact = false;
                    let have = (e.dsz as usize).saturating_sub(a).min(n);
                    self.src.read_at(e.at + 56 + a as u64, &mut dst[..have])?;
                    dst[have..].fill(0);
                    // the locator, 32 bytes after the head: magic, token (this pack: the entry index), media size,
                    // container, flags
                    let rec = self.read(e.at, 56)?;
                    let mut locator = [0u8; 32];
                    locator[..8].copy_from_slice(b"GPKMOV1\0");
                    locator[8..16].copy_from_slice(&(i as u64).to_le_bytes());
                    locator[16..24].copy_from_slice(&rec[48..56]);
                    locator[24..32].copy_from_slice(&rec[8..16]);
                    let (lo, hi) = (e.dsz as usize, e.dsz as usize + 32);
                    for at in a.max(lo)..(a + n).min(hi) {
                        dst[at - a] = locator[at - lo];
                    }
                }
                DROPPED => return Err(Error::NoOriginal { offset: e.orig }),
                ABSENT => return Err(Error::Absent { offset: pos }),
                c => return bad(format!("codec {c}")),
            }
            pos += n as u64;
            i += 1;
        }
        Ok(exact)
    }

    /// The replaced clip a locator token names (the low 32 bits: the entry index), or the one at an offset.
    pub fn movie(&self, token: u64) -> Option<Movie> {
        let e = *self.entries.get(token as u32 as usize)?;
        if e.codec != MOVIE {
            return None;
        }
        let r = self.read(e.at, 56).ok()?;
        let w = |k: usize| u32_at(&r, 4 * k);
        if &r[..4] != b"MOV1" || w(1) != e.dsz {
            return None;
        }
        Some(Movie {
            media_at: e.at + 56 + e.dsz as u64,
            media_size: u64_at(&r, 48),
            container: w(2),
            alpha: w(3) & 1 != 0,
            width: w(4),
            height: w(5),
            coded_width: w(6),
            coded_height: w(7),
            frames: w(8),
            fps: (w(9), w(10)),
            audio_tracks: w(11),
        })
    }

    /// A movie's media bytes `[at, at + out.len())`.
    pub fn read_media(&self, m: &Movie, at: u64, out: &mut [u8]) -> Result<(), Error> {
        if at + out.len() as u64 > m.media_size {
            return Err(Error::OutOfRange { offset: at });
        }
        Ok(self.src.read_at(m.media_at + at, out)?)
    }
}

/// The pack of the title file at `host_path`, when packs are configured (module docs) and this file has one.
/// `Some(Err)`: the pack exists and cannot be used, which is an error for the caller, not a reason to read the
/// original.
pub fn for_host_path(host_path: &std::path::Path) -> Option<Result<Arc<Pack<std::fs::File>>, Error>> {
    static CONFIG: std::sync::OnceLock<Option<(std::path::PathBuf, std::path::PathBuf)>> = std::sync::OnceLock::new();
    let (dir, game) = CONFIG
        .get_or_init(|| Some((std::path::PathBuf::from(std::env::var_os("BAREMETAL_GPK_DIR")?), std::path::PathBuf::from(std::env::var_os("BAREMETAL_GPK_GAME")?))))
        .as_ref()?;
    let rel = host_path.strip_prefix(game).ok()?;
    let mut pack = dir.join(rel).into_os_string();
    pack.push(".gpk");
    let mut done = pack.clone();
    done.push(".done");
    if !std::path::Path::new(&done).exists() {
        if std::path::Path::new(&pack).exists() {
            marker_missing(&pack);
        }
        return None;
    }
    static OPEN: Mutex<Vec<(std::ffi::OsString, Arc<Pack<std::fs::File>>)>> = Mutex::new(Vec::new());
    let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, p)) = open.iter().find(|(k, _)| *k == pack) {
        return Some(Ok(p.clone()));
    }
    Some(
        std::fs::File::open(&pack)
            .map_err(Error::Io)
            .and_then(|f| {
                // A boot pack's marker records the pack's size: a pack of another size is not the one the marker
                // was written for (cut short on the way, or one of the two is from another build).
                let (len, said) = (f.metadata().map_err(Error::Io)?.len(), std::fs::read(&done).ok().and_then(|m| marker_pack_size(&m)));
                match said {
                    Some(n) if n != len => bad(format!("the pack is {len} bytes and its marker says {n}: one of the two is stale, or the pack was cut short on the way")),
                    _ => Pack::open(f),
                }
            })
            .map(|p| {
                let p = Arc::new(p);
                open.push((pack, p.clone()));
                p
            }),
    )
}

/// Says, once per pack, that a pack is there without its marker and is therefore not used. The marker
/// (`<pack>.done`) is the last thing the pack's builder writes, so a pack without one may be half built: the reader
/// requires it on every host, the phone included, where the pack's whole file arrived but the builder's word that it
/// was finished did not. To the title the file is then absent, which is why this is an error line and names the fix.
fn marker_missing(pack: &std::ffi::OsStr) {
    static SAID: Mutex<Vec<std::ffi::OsString>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.iter().any(|p| p == pack) {
        return;
    }
    said.push(pack.to_owned());
    tracing::error!(
        pack = %std::path::Path::new(pack).display(),
        "pack present WITHOUT its marker: NOT used, and the title is told its file is absent. Copy <pack>.done beside the pack (the builder writes it last; a transfer that leaves *.done files out loses it)"
    );
}

/// The pack size a marker records (`"pack": <bytes>`, what `bootpack.py` writes); `None` for the other markers
/// (empty files, or JSON without that field).
fn marker_pack_size(marker: &[u8]) -> Option<u64> {
    let text = std::str::from_utf8(marker).ok()?;
    let rest = text[text.find("\"pack\"")? + 6..].trim_start().strip_prefix(':')?.trim_start();
    let digits = &rest[..rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len())];
    digits.parse().ok()
}

impl Pack<std::fs::File> {
    /// A second handle on the pack's file (for owners that must hold a file).
    pub fn file(&self) -> std::io::Result<std::fs::File> {
        self.src.try_clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_marker_gives_the_pack_size_only_when_it_records_one() {
        assert_eq!(marker_pack_size(br#"{"boot": true, "original": 4407626384, "kept": 147748799, "pack": 136505820, "entries": 4092}"#), Some(136505820));
        assert_eq!(marker_pack_size(br#"{"pack":7}"#), Some(7));
        assert_eq!(marker_pack_size(b""), None);
        assert_eq!(marker_pack_size(br#"{"out_size": 168927338, "post": null}"#), None);
        assert_eq!(marker_pack_size(br#"{"pack": "x"}"#), None);
    }

    fn fnv(b: &[u8]) -> u64 {
        b.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &x| (h ^ x as u64).wrapping_mul(0x0100_0000_01b3))
    }

    /// `GPK_TEST_DIR`: a folder of `NAME.gpk` + `NAME.expect` (gta6-port `tools/gpk_expect.py`: what Python's
    /// liblzma and zlib make of the pack and the original file). Game data: the folder is outside any repository,
    /// and without the variable nothing is checked.
    #[test]
    fn packs_read_as_expected() {
        let Some(dir) = std::env::var_os("GPK_TEST_DIR") else { return };
        let mut packs = 0;
        for f in std::fs::read_dir(dir).unwrap() {
            let path = f.unwrap().path();
            if path.extension().is_none_or(|e| e != "expect") {
                continue;
            }
            let pack = Pack::open(std::fs::File::open(path.with_extension("gpk")).unwrap()).unwrap();
            let mut count = std::collections::BTreeMap::<String, u32>::new();
            for line in std::fs::read_to_string(&path).unwrap().lines() {
                let p: Vec<&str> = line.split(' ').collect();
                let (offset, a, b) = (p[1].parse::<u64>().unwrap(), p[2].parse::<usize>().unwrap(), p[3].parse::<usize>().unwrap());
                let hash = u64::from_str_radix(p[4], 16).unwrap();
                match p[0] {
                    "zlib" => {
                        let mut out = vec![0u8; b];
                        let n = pack.zlib_request(offset, a as u32, &mut out).unwrap_or_else(|e| panic!("{line}: {e}"));
                        assert!(n == b && fnv(&out) == hash, "{line}: decoded bytes differ");
                    }
                    "plain" | "image" => {
                        let mut out = vec![0u8; a];
                        let exact = pack.read_plain(offset, &mut out).unwrap_or_else(|e| panic!("{line}: {e}"));
                        assert!(fnv(&out) == hash, "{line}: bytes differ");
                        assert_eq!(exact, p[0] == "plain", "{line}");
                    }
                    "dropped" => {
                        let mut out = vec![0u8; b];
                        let n = pack.zlib_request(offset, a as u32, &mut out).unwrap_or_else(|e| panic!("{line}: {e}"));
                        assert_eq!(n, b, "{line}");
                        assert!(matches!(pack.read_plain(offset, &mut [0u8; 1]), Err(Error::NoOriginal { .. })), "{line}");
                    }
                    "absent" => {
                        let mut out = vec![0u8; a];
                        assert!(matches!(pack.read_plain(offset, &mut out), Err(Error::Absent { .. })), "{line}: not refused as absent");
                    }
                    other => panic!("unknown expectation {other}"),
                }
                *count.entry(p[0].to_string()).or_default() += 1;
            }
            println!("{}: {count:?} as expected", path.file_stem().unwrap().to_string_lossy());
            packs += 1;
        }
        assert!(packs > 0, "no .expect files");
    }

    /// A pack built in memory: a RAW entry reads back, an ABSENT one and a read past the end are refused.
    #[test]
    fn a_pack_in_memory_reads_back() {
        // header + one RAW entry + one ABSENT entry
        let payload = b"hello, pack".to_vec();
        let mut f = vec![0u8; 48];
        let at = f.len() as u64;
        f.extend_from_slice(&payload);
        let et = f.len() as u64;
        let row = |orig: u64, osz: u32, dsz: u32, at: u64, len: u32, codec: u8| {
            let mut r = Vec::new();
            r.extend_from_slice(&orig.to_le_bytes());
            r.extend_from_slice(&osz.to_le_bytes());
            r.extend_from_slice(&dsz.to_le_bytes());
            r.extend_from_slice(&at.to_le_bytes());
            r.extend_from_slice(&len.to_le_bytes());
            r.extend_from_slice(&[codec, 0, 0, 0]);
            r
        };
        f.extend(row(0, payload.len() as u32, 0, at, payload.len() as u32, RAW));
        f.extend(row(payload.len() as u64, 100, 0, 0, 0, ABSENT));
        let bt = f.len() as u64;
        f[..4].copy_from_slice(b"GPK2");
        f[4..8].copy_from_slice(&2u32.to_le_bytes());
        f[8..16].copy_from_slice(&(payload.len() as u64 + 100).to_le_bytes());
        f[16..20].copy_from_slice(&2u32.to_le_bytes());
        f[24..32].copy_from_slice(&et.to_le_bytes());
        f[32..40].copy_from_slice(&bt.to_le_bytes());
        let pack = Pack::open(f).unwrap();
        let mut out = [0u8; 4];
        assert!(pack.read_plain(7, &mut out).unwrap());
        assert_eq!(&out[..4], b"pack");
        assert!(matches!(pack.read_plain(8, &mut [0u8; 8]), Err(Error::Absent { offset: 11 })));
        assert!(matches!(pack.read_plain(200, &mut [0u8; 1]), Err(Error::OutOfRange { .. })));
    }
}
