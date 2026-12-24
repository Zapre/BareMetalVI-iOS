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
//! | 7 | ZSTD | a zlib stream stored as zstd of its decoded bytes, filtered and with a dictionary where that helps ([`packed`]) |
//!
//! The version in a pack's header says what its rows may be: 2, everything but ZSTD; 3, ZSTD too, and the rows of the
//! block table that ZSTD rows name are their dictionaries. Everything else is the same in both.
//!
//! Flags: 1 LOSSY (the stored decode is not the original's: entropy-reduced texture blocks, zeroed BVH blobs),
//! 2 PRDX (stored reordered per field, undone here), 4 the builder did not check that libdeflate 12 rebuilds the
//! original stream (only matters to plain reads of the stream), 8 REPLACED, 16 UNPACKED (the stream is a BCPack one in
//! the original; the row holds its decoded bytes).
//!
//! The title's reads arrive in three shapes:
//! - a DirectStorage zlib request (offset, compressed size -> decoded bytes): [`Pack::zlib_request`];
//! - a DirectStorage BCPack request: [`Pack::bcpack_request`];
//! - a plain read of a byte range (DirectStorage without a codec, `ReadFile`): [`Pack::read_plain`].
//!
//! Plain reads of XZ/BLOCK entries need the original zlib bytes, which are libdeflate level 12 of the decoded
//! bytes: [`Pack::set_deflater`] takes the compressor; without one such a read is [`Error::NeedsDeflater`].
//! Boot packs store what the recorded run read plain as RAW/CHUNKED, so they do not need it. A pack that holds the
//! whole archive gets one when it is opened by path ([`Pack::answer_every_read`]).
//!
//! A payload called xz here may also be zstd, with or without a dictionary: its first bytes say ([`payload`]).
//!
//! No OS APIs beyond positioned file reads; the xz decoder is this module's own ([`xz`]). The same source is
//! unit-tested on a PC against expectations made with Python's liblzma/zlib from the original files
//! (gta6-port `tools/gpk_expect.py`; `GPK_TEST_DIR`).
//!
//! What a pack costs in memory (the phone gives the whole app about 6.6 GB, and every archive of the game is
//! open at once):
//! - **The entry table stays in the pack.** A row is 32 bytes and the largest archive has 2.2 million of them
//!   (70 MB as a `Vec`; about 300 MB for all the packs of the game). In memory a pack keeps the original offset
//!   of every [`PAGE_ROWS`]-th row (8 bytes per 128 rows: 137 KB for that archive) and reads the 4 KB page of the
//!   table a lookup lands in, with the [`PAGES_KEPT`] pages used last kept parsed.
//! - **The texture table stays in the pack** too: 4 bytes per texture (where its row is) and 16 per dropped
//!   stream (which texture, where in its run) are kept; a row is read when a level is rebuilt.
//! - **Decoded data kept between reads** (solid blocks, rebuilt texture runs, chunks, re-deflated streams) is
//!   one store for all packs with one budget in bytes ([`set_cache_budget`], `BAREMETAL_GPK_CACHE_MB`, 32 MiB
//!   unless said otherwise), least recently used out first. It used to be per pack and counted in items (16
//!   blocks of up to 2 MB, 8 runs of up to 22 MB, 16 chunks of 256 KB, 8 streams, for each of 79 packs).
//! - A request's own buffers (the stored bytes read, the decoded bytes) live for that request only. With a store
//!   larger than the usual, streams stored alone as xz are kept in it too ([`stream_room`]).
//!
//! [`cache_use`] and [`Pack::index_bytes`] give the numbers.
//!
//! **Misses of a sparse pack, fetched live.** A sparse pack holds what recorded runs read; the phone's own run
//! reads other things, and a refused read ends the title. With a [`MissSource`] set ([`set_miss_source`]), a
//! plain read that reaches a range the pack does not hold (codec ABSENT, nothing else) asks the source for the
//! ORIGINAL archive's bytes of that range, serves them, and keeps them in an overlay beside the pack,
//! `<pack>.gpk.more`, which is read before a miss is declared and survives restarts. Every miss is also a line
//! of a list (`gpk-misses.txt` in the pack folder, [`miss_list`]) for the next pack build. Details at [`More`].
//! Without a source a miss is [`Error::Absent`], as before (ranges an earlier run fetched are still served).
//!
//! **A read never fails for the link.** The source is a link that drops (the phone on mobile data, the PC's server
//! restarting), and a read that fails ends the title. So a fetch that fails is asked again after a pause, for as
//! long as it takes, and the title's read stays pending meanwhile as it would on a slow disk ([`wait`] has the
//! pauses). The read fails only when the source ANSWERS that it does not have the bytes (an error of kind
//! `NotFound`, see [`MissSource`]). A large range is fetched [`MISS_STEP`] at a time and each step is kept in the
//! overlay when it arrives, so a link that drops in the middle costs one step, not the read. While reads wait,
//! [`waiting_line`] is one line for the screen (`waiting for the PC: 3 reads, 42 s`) and the log gets a line when
//! the first read begins to wait, one a minute, and one when none waits any more.
//!
//! **Misses with local files only** ([`use_local_overlays_only`]) stay misses, and the title repeats a loose read
//! that fails for as long as it runs. [`Pack::read_file`] is what `ReadFile` reads through: it plays a movie over
//! its holes ([`clips`]), and makes any other hole cheap to ask for ([`gaps`]), as `BAREMETAL_OFFLINE_GAPS` says;
//! without that setting it is [`Pack::read_plain`].

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};

#[path = "gpk/clips.rs"]
mod clips;
#[path = "gpk/gaps.rs"]
pub(crate) mod gaps;
#[path = "gpk/payload.rs"]
pub mod payload;
#[path = "gpk/textures.rs"]
mod textures;
#[path = "gpk/shared.rs"]
mod shared;
#[path = "gpk/held.rs"]
mod held;
pub(crate) use held::offline;
#[path = "gpk/views.rs"]
mod views;
#[path = "gpk/unshown.rs"]
mod unshown;
#[path = "gpk/formats.rs"]
mod formats;
#[cfg(test)]
#[allow(unused_imports)] // (tools/gpk-check takes this file without the rest of the crate)
pub(crate) use formats::tests::index as texture_index;
#[path = "gpk/wait.rs"]
pub mod wait;
#[path = "gpk/xz.rs"]
pub mod xz;
#[path = "gpk/packed.rs"]
mod packed;

#[allow(unused_imports)] // (tools/gpk-check takes this file without the rest of the crate)
pub(crate) use clips::{by_the_library, reading};
pub use gaps::Refused;

/// Where a pack's bytes come from: positioned reads, callable from several threads.
pub trait Source: Send + Sync {
    fn read_at(&self, at: u64, out: &mut [u8]) -> std::io::Result<()>;
    /// The pack's length in bytes.
    fn size(&self) -> std::io::Result<u64>;
}

impl Source for std::fs::File {
    fn size(&self) -> std::io::Result<u64> {
        Ok(self.metadata()?.len())
    }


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

/// A pack read past the file cache (`F_NOCACHE`, [`uncache`]) reads the same bytes, at any offset and length.
#[cfg(all(test, target_vendor = "apple"))]
#[test]
fn a_file_read_past_the_cache_reads_the_same_bytes() {
    use std::io::Write as _;
    use std::os::fd::AsRawFd;
    let path = std::env::temp_dir().join(format!("gpk-nocache-{}", std::process::id()));
    let bytes: Vec<u8> = (0..200_000u32).map(|i| (i * 7 + 3) as u8).collect();
    std::fs::File::create(&path).unwrap().write_all(&bytes).unwrap();
    let file = std::fs::File::open(&path).unwrap();
    // SAFETY: a flag on the descriptor just opened.
    assert_ne!(unsafe { libc::fcntl(file.as_raw_fd(), libc::F_NOCACHE, 1) }, -1);
    for (at, len) in [(0usize, 4096usize), (3, 70_001), (65_535, 2), (199_990, 10)] {
        let mut out = vec![0u8; len];
        Source::read_at(&file, at as u64, &mut out).unwrap();
        assert_eq!(out, bytes[at..at + len], "{at}+{len}");
    }
    let _ = std::fs::remove_file(path);
}

impl Source for Vec<u8> {
    fn size(&self) -> std::io::Result<u64> {
        Ok(self.len() as u64)
    }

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
    /// A sparse pack does not hold this range, and the miss source ([`set_miss_source`]) answered that it does
    /// not have it either (or gave something else than was asked, or what it gave could not be kept). Never a
    /// failure of the link to the source: a read waits for that.
    Fetch { offset: u64, why: String },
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
            Error::Fetch { offset, why } => write!(f, "gpk: the pack does not hold the data at {offset:#x} (sparse pack) and fetching it failed: {why}"),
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
pub const ZSTD: u8 = 7;

pub const LOSSY: u8 = 1;
pub const PRDX: u8 = 2;
pub const UNVERIFIED: u8 = 4;
pub const REPLACED: u8 = 8;
pub const UNPACKED: u8 = 16;

/// One row of the entry table.
#[derive(Clone, Copy, Debug)]
pub struct Entry {
    /// Offset in the original file, and the bytes of it this entry stands for.
    pub orig: u64,
    pub osz: u32,
    /// Decoded size (XZ, BLOCK, ZSTD, DROPPED), content size (CHUNKED), head size (MOVIE).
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
    /// The streams dropped levels are rebuilt from, mostly level 1's: (original offset, decoded page, decoded size,
    /// record codec: 8 zlib, 1-7 BCPack).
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

/// Rows of the entry table read and parsed together: 128 rows are 4,096 bytes of the pack.
pub const PAGE_ROWS: usize = 128;
/// Parsed pages of the entry table a pack keeps, the most recently used (4 KB each), when nothing else is said.
pub const PAGES_KEPT: usize = 8;

/// `BAREMETAL_PACK_PAGES`: pages kept, at least [`PAGES_KEPT`]. A page that is not kept costs a request a second read
/// of the flash (the packs are read past the file cache) before its own, and with it another wait for a core.
fn pages_kept_of(asked: Option<&str>) -> usize {
    asked.and_then(|n| n.trim().parse().ok()).unwrap_or(PAGES_KEPT).clamp(PAGES_KEPT, 1024)
}

fn pages_kept() -> usize {
    static KEPT: OnceLock<usize> = OnceLock::new();
    *KEPT.get_or_init(|| pages_kept_of(baremetal_core::switches::PACK_PAGES.var().ok().as_deref()))
}

/// What the store of decoded data may hold when nothing else is said (bytes, all packs together).
pub const CACHE_DEFAULT: usize = 32 << 20;

/// What a kept buffer is: a solid block (block index), a texture's rebuilt run (texture index), an entry's
/// re-deflated stream (entry index), a chunk of a CHUNKED entry (entry index, chunk index), a stream stored alone
/// as xz (original offset).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Kind {
    Block,
    Run,
    Zlib,
    Chunk,
    Stream,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Key {
    pack: u64,
    kind: Kind,
    a: u64,
    b: u64,
}

/// Decoded data kept between reads, for all packs: bounded in bytes, least recently used out first.
struct Kept {
    budget: usize,
    bytes: usize,
    peak: usize,
    clock: u64,
    hits: u64,
    misses: u64,
    items: HashMap<Key, (u64, Arc<Vec<u8>>)>,
    /// Last use (the clock's value then) -> item: the first is the next to go.
    order: BTreeMap<u64, Key>,
}

impl Kept {
    fn shrink_to(&mut self, limit: usize) {
        while self.bytes > limit {
            let Some((_, key)) = self.order.pop_first() else { break };
            if let Some((_, v)) = self.items.remove(&key) {
                self.bytes -= v.len();
            }
        }
    }
}

fn kept() -> std::sync::MutexGuard<'static, Kept> {
    static KEPT: OnceLock<Mutex<Kept>> = OnceLock::new();
    KEPT.get_or_init(|| {
        // megabytes; 0 keeps nothing (every read decodes again)
        let budget = baremetal_core::switches::GPK_CACHE_MB.var().ok().and_then(|v| v.trim().parse::<usize>().ok()).map_or(CACHE_DEFAULT, |mb| mb.saturating_mul(1 << 20));
        Mutex::new(Kept { budget, bytes: 0, peak: 0, clock: 0, hits: 0, misses: 0, items: HashMap::new(), order: BTreeMap::new() })
    })
    .lock()
    .unwrap_or_else(|e| e.into_inner())
}

fn cached(key: Key) -> Option<Arc<Vec<u8>>> {
    let mut k = kept();
    k.clock += 1;
    let now = k.clock;
    let Some((used, v)) = k.items.get_mut(&key) else {
        k.misses += 1;
        return None;
    };
    let (before, v) = (std::mem::replace(used, now), v.clone());
    k.order.remove(&before);
    k.order.insert(now, key);
    k.hits += 1;
    Some(v)
}

/// Keeps `v` under `key`; whatever was used longest ago goes until the store is within its budget. A buffer
/// larger than the whole budget is not kept.
fn keep(key: Key, v: &Arc<Vec<u8>>) {
    let mut k = kept();
    if v.len() > k.budget {
        return;
    }
    k.clock += 1;
    let now = k.clock;
    if let Some((before, old)) = k.items.insert(key, (now, v.clone())) {
        k.order.remove(&before);
        k.bytes -= old.len();
    }
    k.order.insert(now, key);
    k.bytes += v.len();
    let budget = k.budget;
    k.shrink_to(budget);
    k.peak = k.peak.max(k.bytes);
}

/// The largest stream stored alone that is kept between reads: a 32nd of the store, and none with the usual store or a
/// smaller one. Only xz is kept: it takes ten times as long to unpack as zstd or zlib. The parts of the map no recorded
/// play has been to are in that form, and a play asks for a place's streams again and again: with 128 MiB instead of 32
/// it unpacks 13 to 29 % less xz (four recorded plays; 12 to 17 % by the solid blocks alone).
fn stream_room() -> usize {
    let budget = kept().budget;
    if budget > CACHE_DEFAULT { budget / 32 } else { 0 }
}

/// The store of decoded data, all packs together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheUse {
    pub budget: usize,
    /// Bytes held now, and the most ever held.
    pub bytes: usize,
    pub peak: usize,
    pub items: usize,
    /// Lookups answered from the store, and those that had to decode.
    pub hits: u64,
    pub misses: u64,
}

pub fn cache_use() -> CacheUse {
    let k = kept();
    CacheUse { budget: k.budget, bytes: k.bytes, peak: k.peak, items: k.items.len(), hits: k.hits, misses: k.misses }
}

/// Sets how many bytes of decoded data the reader may keep between reads (all packs together); what is over
/// goes at once. 0: nothing is kept.
pub fn set_cache_budget(bytes: usize) {
    let mut k = kept();
    k.budget = bytes;
    k.shrink_to(bytes);
}

/// Gives the ORIGINAL archive's bytes for a range a sparse pack does not hold (the phone's link to the PC).
pub trait MissSource: Send + Sync {
    /// The bytes `[offset, offset + len)` of the original file `archive`: the title-relative path with forward
    /// slashes as the pack names it (`levels.rpf`, `pack/story000/story000.rpf`, `data/ttdb/ui/ttdb_ui.ttpf`).
    /// Exactly `len` bytes, or an error; another number of bytes fails the read that asked. `len` is
    /// [`MISS_STEP`] at most: a larger range is asked for in steps.
    ///
    /// **What the error's kind says.** `std::io::ErrorKind::NotFound`: the source ANSWERED that it does not have
    /// these bytes and would answer the same again (no such file, a range past its end, a request it refuses).
    /// That fails the read. Every other kind is the link (not reached, cut off, timed out, busy): the read stays
    /// pending and `fetch` is called again for the same bytes after a pause ([`wait::pause`]), for as long as it
    /// takes. So an implementation bounds each call (a time limit of its own) and never needs to give up for
    /// good; one that cannot tell the two apart returns another kind, and the read waits.
    ///
    /// Called on the thread that reads (a DirectStorage worker, or a title thread inside `ReadFile`), with no
    /// lock of this module held; several threads may call at once, never two for the same bytes of one archive.
    fn fetch(&self, archive: &str, offset: u64, len: u32) -> std::io::Result<Vec<u8>>;
}

static MISS_SOURCE: std::sync::RwLock<Option<Arc<dyn MissSource>>> = std::sync::RwLock::new(None);
static LOCAL_OVERLAYS: OnceLock<()> = OnceLock::new();

/// Call once at startup, before opening any packs. Existing .add and .more records remain
/// usable, but a missing range fails locally and a torn or foreign overlay is left untouched.
pub fn use_local_overlays_only() {
    let _ = LOCAL_OVERLAYS.set(());
}

/// Whether movies play over the holes in the offline files ([`clips`]).
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub(crate) fn movies_go_on() -> bool {
    LOCAL_OVERLAYS.get().is_some() && matches!(gaps::Policy::set(), gaps::Policy::Movies { .. })
}

/// Sets where ranges a sparse pack does not hold are fetched from. Without one a miss is [`Error::Absent`].
pub fn set_miss_source(src: Box<dyn MissSource>) {
    *MISS_SOURCE.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::from(src));
    WAITS.ask_again();
}

/// Back to no source: misses are refused again (ranges already in an overlay are still served), and a read that
/// waits for the source fails ([`Error::Fetch`]).
pub fn clear_miss_source() {
    *MISS_SOURCE.write().unwrap_or_else(|e| e.into_inner()) = None;
    WAITS.ask_again();
}

fn miss_source() -> Option<Arc<dyn MissSource>> {
    MISS_SOURCE.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The list every miss is appended to (a host can name it, [`set_miss_list`]): its file, and the file opened for
/// appending, with the lines not yet written to it. Lines go through that buffer, written once a second by a
/// thread of its own ([`flush_miss_list`]): world entry lists thousands of reads, one per distinct read, from the
/// DirectStorage workers, and each line used to open, write and close the file with the list locked. A kill loses
/// at most the last second's lines.
struct MissList {
    path: std::path::PathBuf,
    out: Option<std::io::BufWriter<std::fs::File>>,
}

static MISS_LIST: Mutex<Option<MissList>> = Mutex::new(None);

/// Names the file every miss is appended to. Unset, it is `gpk-misses.txt` in the pack folder
/// (`BAREMETAL_GPK_DIR`). One line per read that reached a range its pack does not hold:
/// `M <archive> <offset> <length> <ms since the reader's first use> <outcome> <bytes fetched> <ms the fetch took>`
/// with the range as the title asked for it, which is what the next pack build needs (gta6-port
/// `tools/bootpack.py` takes the file as one more trace). Outcomes: `fetched`, `kept` (answered from the overlay
/// alone), `failed` (the source did), `absent` (no source). A read is listed once a run per outcome.
pub fn set_miss_list(path: std::path::PathBuf) {
    // (the list it replaces writes its last lines as it goes)
    *MISS_LIST.lock().unwrap_or_else(|e| e.into_inner()) = Some(MissList { path, out: None });
}

fn set_default_miss_list(path: std::path::PathBuf) {
    let mut list = MISS_LIST.lock().unwrap_or_else(|e| e.into_inner());
    if list.is_none() {
        *list = Some(MissList { path, out: None });
    }
}

/// The file misses are listed in, once a pack was opened by path or a host named one.
pub fn miss_list() -> Option<std::path::PathBuf> {
    MISS_LIST.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|l| l.path.clone())
}

fn since_first_use() -> u128 {
    static FIRST: OnceLock<std::time::Instant> = OnceLock::new();
    FIRST.get_or_init(std::time::Instant::now).elapsed().as_millis()
}

fn list_miss(archive: &str, offset: u64, len: usize, outcome: &str, fetched: u64, took_ms: u128) {
    add_line(&format!("M {archive} {offset} {len} {} {outcome} {fetched} {took_ms}\n", since_first_use()));
}

/// Adds a line to the list of misses. (Its readers take lines that start with `M ` and leave others.)
fn add_line(line: &str) {
    use std::io::Write;
    let mut list = MISS_LIST.lock().unwrap_or_else(|e| e.into_inner());
    let Some(list) = list.as_mut() else { return };
    if list.out.is_none() {
        match std::fs::OpenOptions::new().append(true).create(true).open(&list.path) {
            Ok(file) => list.out = Some(std::io::BufWriter::with_capacity(64 << 10, file)),
            Err(error) => {
                tracing::warn!(list = %list.path.display(), %error, "gpk: a miss could not be added to the list");
                return;
            }
        }
        start_flushing();
    }
    // (whole lines into the buffer, under the lock: lines of several threads do not mix)
    if let Some(out) = list.out.as_mut()
        && let Err(error) = out.write_all(line.as_bytes())
    {
        tracing::warn!(list = %list.path.display(), %error, "gpk: a miss could not be added to the list");
    }
}

/// Writes the miss list's buffered lines to its file ([`MissList`]). A thread does it once a second; a reader of
/// the file calls it first.
pub fn flush_miss_list() {
    use std::io::Write;
    let mut list = MISS_LIST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(list) = list.as_mut()
        && let Some(out) = list.out.as_mut()
        && let Err(error) = out.flush()
    {
        tracing::warn!(list = %list.path.display(), %error, "gpk: lines of the miss list could not be written");
    }
}

/// The thread that writes the miss list once a second, started with the list's first line.
fn start_flushing() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("gpk miss list".into()).spawn(|| loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            flush_miss_list();
        });
        if let Err(error) = spawned {
            tracing::warn!(%error, "gpk: no thread writes the miss list: its lines are written when the buffer fills");
        }
    });
}

static FETCHES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FETCHED_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FETCH_FAILURES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FETCH_RETRIES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// A number of its own for every fetch, for [`wait::pause`].
static FETCH_SALT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FROM_OVERLAY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static REFUSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Misses of sparse packs since the start, all packs together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MissUse {
    /// Calls of the miss source that gave their bytes, and the bytes.
    pub fetches: u64,
    pub fetched_bytes: u64,
    /// Reads that failed because the source answered that it does not have the bytes (or what it gave could
    /// not be kept).
    pub failures: u64,
    /// Calls of the source that failed on the link and were made again (the read waited).
    pub retries: u64,
    /// Reads of absent ranges answered from an overlay alone (fetched earlier, in this run or another).
    pub from_overlay: u64,
    /// Reads refused as absent: no source was set. (Of a movie that plays over its holes: the holes it reached.)
    pub refused: u64,
    /// Movies with holes that play as whole ones, with local files only.
    pub movies: u64,
}

pub fn miss_use() -> MissUse {
    use std::sync::atomic::Ordering::Relaxed;
    MissUse { fetches: FETCHES.load(Relaxed), fetched_bytes: FETCHED_BYTES.load(Relaxed), failures: FETCH_FAILURES.load(Relaxed), retries: FETCH_RETRIES.load(Relaxed), from_overlay: FROM_OVERLAY.load(Relaxed), refused: REFUSED.load(Relaxed), movies: clips::MADE_WHOLE.load(Relaxed) }
}

/// A fetch asks for the read rounded out to whole pages of this size (inside the absent range): the title reads
/// an archive's 16-byte header and then the table behind it, a stream and then its neighbour; a page more costs
/// less than a second round trip on a slow link.
pub const MISS_PAGE: u64 = 4096;

/// A fetch asks the source for this much at most in one call; a larger range is asked for in steps, and each
/// step is kept in the overlay when it arrives. So a link that drops in the middle of a large read (the recorded
/// runs' largest is 27 MB) costs one step when the fetch is asked again, not all that had arrived.
pub const MISS_STEP: u64 = 1 << 20;

/// The reads that wait for the source now.
static WAITS: wait::Waits = wait::Waits::new();

/// While reads wait for the miss source (its link failed and their fetches are asked again): how many, and for
/// how long the oldest has.
pub fn waiting() -> Option<(usize, std::time::Duration)> {
    WAITS.now(std::time::Instant::now())
}

/// One line for the screen while reads wait for the miss source: `waiting for the PC: 3 reads, 42 s` (the reads
/// that wait now, the age of the oldest). `None` while none waits. Cheap: one short lock.
pub fn waiting_line() -> Option<String> {
    WAITS.line(std::time::Instant::now())
}

/// Reads that wait for the source ask again now instead of at the end of their pauses: for a host that learns
/// that its link is back. (A fetch that arrives does the same for the others on its own.)
pub fn ask_again() {
    WAITS.ask_again();
}

/// The pause before a fetch that failed `tries` times in a row is asked again ([`wait::pause`]; the tests do
/// not sit through it).
fn pause_before(tries: u32, salt: u64) -> std::time::Duration {
    let pause = wait::pause(tries, salt);
    if cfg!(test) { pause / 40 } else { pause }
}

/// A read that waits for the source: counted from a fetch of its own that failed on the link (or from finding the
/// bytes it needs in a fetch that waits) until that fetch arrives or the read returns. `since`: when the read
/// began, which is what its age on the screen counts from (its fetch may have tried for a while before it failed).
struct Waited {
    id: u64,
    since: std::time::Instant,
}

impl Waited {
    fn begin(since: std::time::Instant, archive: &str, offset: u64, len: usize, why: &str) -> Waited {
        let (id, first) = WAITS.begin(since);
        if first {
            tracing::warn!(archive, offset, len, why, "gpk: a fetch failed on the link to the PC: the read stays pending and the fetch is asked again until it arrives (no read fails for the link; one line a minute while reads wait)");
        } else {
            tracing::debug!(archive, offset, len, why, "gpk: one more read waits for the PC");
        }
        Waited { id, since }
    }
}

impl Drop for Waited {
    fn drop(&mut self) {
        if let Some(over) = WAITS.end(self.id, std::time::Instant::now()) {
            tracing::warn!(reads = over.reads, seconds = over.lasted.as_secs(), "gpk: no read waits for the PC any more");
        }
    }
}

/// CRC-32 (the zlib one). `crc32fast` uses the CPU's CRC instructions (arm64's `crc32x`): a piece of up to
/// 1 MiB is checked the first time a run serves from it, and world entry serves gigabytes from the overlays.
fn crc32(data: &[u8]) -> u32 {
    crc32fast::hash(data)
}

fn write_at(file: &std::fs::File, mut at: u64, mut data: &[u8]) -> std::io::Result<()> {
    while !data.is_empty() {
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::write_at(file, data, at)?;
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_write(file, data, at)?;
        if n == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        at += n as u64;
        data = &data[n..];
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverlayFile {
    Add,
    More,
    Extra,
}

/// One range in an overlay: original offset and length, where its bytes are in the file, their CRC, whether
/// this run has checked it, and which file it is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Piece {
    offset: u64,
    len: u32,
    at: u64,
    crc: u32,
    checked: bool,
    source: OverlayFile,
}

struct MoreState {
    loaded: bool,
    /// An incomplete index, partial conflict or discarded record cannot prove a clean hole.
    uncertain: bool,
    /// Shared with the reads, which read it with the state unlocked ([`More::read_parts`]).
    file: Option<Arc<std::fs::File>>,
    /// `<pack>.gpk.add`, if there is one: only ever read.
    added: Option<Arc<std::fs::File>>,
    /// Optional .gpk.extra, read last in local mode. Existing records always win.
    extra: Option<Arc<std::fs::File>>,
    /// Where the next record goes: the end of the last whole record.
    end: u64,
    /// By offset, never overlapping.
    pieces: Vec<Piece>,
    /// Ranges being fetched now.
    in_flight: Vec<(u64, u64)>,
    /// How many of the threads that fetch them wait for the source (their last call failed on the link).
    stuck: usize,
    said: bool,
    /// Reads already in the miss list in this run: (offset, length, outcome).
    listed: std::collections::HashSet<(u64, usize, &'static str)>,
}

/// The overlay of a sparse pack, `<pack>.gpk.more`: original bytes of ranges the pack does not hold, fetched
/// from the [`MissSource`] when the title first read them.
///
/// - **What it can answer:** a plain read inside an ABSENT entry, which is how every read of such a range
///   arrives (a DirectStorage zlib or BCPack request on it reads its source plain and decodes it); and a plain
///   read of a stream the pack holds decoded and exact (XZ, BLOCK) when no compressor is set to rebuild its
///   original bytes with (`NeedsDeflater` otherwise): the same bytes either way, the original file's. A fetch asks
///   for the read rounded out to [`MISS_PAGE`] and cut to the absent entry, less what the overlay has: never for
///   bytes the pack can give. Transformed entries are never fetched. In local mode only, a plain read
///   of a dropped or lossy stream can use a complete checked original range, including from a second
///   immutable supplement (.gpk.extra). Decoded requests continue to use the base pack.
/// - **The file:** `GPKMORE1`, the original archive's size (an overlay of another archive is started over), then
///   records appended one after another: `MORE`, length, original offset, CRC-32 of the data, CRC-32 of those
///   20 bytes, the data. A record is written with one write and counts once it is whole: at opening the file is
///   walked by the record heads, and what follows the last whole one (a torn write) is cut off. A record's data
///   is checked against its CRC the first time a run serves from it; one that fails is forgotten and fetched
///   again.
/// - **Threads:** reads of several threads fetch at the same time; a read that needs bytes another thread is
///   already fetching waits for them instead of asking twice.
/// - **`<pack>.gpk.add`**, beside it: the same format, made on the PC (gta6-port `tools/make_more.py`) from what a
///   newer pack build holds and the pack on the phone does not. Read like the overlay, before it, and never
///   written, cut or started over here, so it can be carried or synced like a pack and replaced by a newer one;
///   a piece of it that fails its check is fetched (into `.gpk.more`). It is how additions reach the phone
///   without every changed pack travelling whole.
struct More {
    archive: String,
    path: std::path::PathBuf,
    local_only: bool,
    /// What a hole costs in local mode ([`gaps`]).
    gaps: gaps::Policy,
    /// `path` with `add` for `more`.
    add_path: std::path::PathBuf,
    state: Mutex<MoreState>,
    views: OnceLock<Option<Box<views::Directory>>>,
    arrived: std::sync::Condvar,
}

const MORE_MAGIC: &[u8; 8] = b"GPKMORE1";
const MORE_HEAD: u64 = 16;
const MORE_RECORD: usize = 24;

/// The parts of `[a, b)` no piece covers.
fn uncovered(pieces: &[Piece], a: u64, b: u64) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    let mut at = a;
    for p in &pieces[pieces.partition_point(|p| p.offset + p.len as u64 <= a)..] {
        if p.offset >= b {
            break;
        }
        if p.offset > at {
            out.push((at, p.offset));
        }
        at = at.max(p.offset + p.len as u64);
    }
    if at < b {
        out.push((at, b));
    }
    out
}

impl More {
    fn new(archive: String, path: std::path::PathBuf) -> More {
        let add_path = path.with_extension("add");
        let local_only = LOCAL_OVERLAYS.get().is_some();
        More {
            archive, path, add_path, local_only, views: OnceLock::new(),
            gaps: if local_only { gaps::Policy::set() } else { gaps::Policy::Plain },
            state: Mutex::new(MoreState {
                loaded: false, uncertain: false, file: None, added: None, extra: None, end: MORE_HEAD,
                pieces: Vec::new(), in_flight: Vec::new(), stuck: 0, said: false,
                listed: std::collections::HashSet::new(),
            }),
            arrived: std::sync::Condvar::new(),
        }
    }

    /// Walks an overlay file's records by their heads from behind its header and takes them as pieces; returns
    /// where the last whole record ends.
    fn walk(
        file: &std::fs::File, len: u64, original_size: u64, st: &mut MoreState, source: OverlayFile,
        mut partial: Option<&mut Vec<Piece>>,
    ) -> u64 {
        let pieces = &mut st.pieces;
        // An ordered .extra can fill thousands of holes between .add and .more.
        // Merge the earlier index as we walk, without sorting the file's records:
        // their on-disk order decides which one wins a conflict.
        let prior = if source == OverlayFile::Extra { std::mem::take(pieces) } else { Vec::new() };
        let mut prior = prior.into_iter().peekable();
        let mut at = MORE_HEAD;
        let mut rec = [0u8; MORE_RECORD];
        while at + MORE_RECORD as u64 <= len && Source::read_at(file, at, &mut rec).is_ok() {
            let (n, offset) = (u32_at(&rec, 4), u64_at(&rec, 8));
            if &rec[..4] != b"MORE" || u32_at(&rec, 20) != crc32(&rec[..20]) || at + MORE_RECORD as u64 + n as u64 > len {
                break; // a torn or foreign tail: not a record
            }
            if n != 0 && offset.checked_add(n as u64).is_some_and(|e| e <= original_size) {
                let piece = Piece { offset, len: n, at: at + MORE_RECORD as u64, crc: u32_at(&rec, 16), checked: false, source };
                let end = offset + n as u64;
                // All earlier records that could overlap this one must be present
                // before deciding. The remaining suffix starts at or beyond end.
                while let Some(old) = prior.next_if(|p| p.offset < end) {
                    pieces.push(old);
                }
                if pieces.last().is_none_or(|p| p.offset + u64::from(p.len) <= offset) {
                    pieces.push(piece);
                } else {
                    let gaps = uncovered(pieces, offset, end);
                    if gaps == [(offset, end)] {
                        let k = pieces.partition_point(|p| p.offset < offset);
                        pieces.insert(k, piece);
                    } else if !gaps.is_empty() {
                        st.uncertain = true;
                        if u64::from(n) <= MISS_STEP && let Some(later) = partial.as_deref_mut() {
                            // Revisit partial local fetches only after all three files have loaded.
                            later.push(piece);
                        }
                    }
                }
            } else {
                st.uncertain = true;
            }
            at += MORE_RECORD as u64 + n as u64;
        }
        pieces.extend(prior); // also after a malformed header or torn tail
        st.uncertain |= at != len;
        at
    }

    /// Open an immutable supplemental file. Never truncate it or take a record that overlaps
    /// an earlier source, even if only part of that record would overlap.
    fn supplement(path: &std::path::Path, original_size: u64, st: &mut MoreState, source: OverlayFile) -> Option<Arc<std::fs::File>> {
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    st.uncertain = true;
                    tracing::warn!(overlay = %path.display(), %error, "gpk: cannot open supplement");
                }
                return None;
            }
        };
        let mut head = [0u8; MORE_HEAD as usize];
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        if len < MORE_HEAD || Source::read_at(&file, 0, &mut head).is_err() || &head[..8] != MORE_MAGIC || u64_at(&head, 8) != original_size {
            st.uncertain = true;
            tracing::warn!(overlay = %path.display(), "gpk: invalid or unrelated supplement ignored");
            return None;
        }
        let before = st.pieces.len();
        let end = Self::walk(&file, len, original_size, st, source, None);
        if end < len {
            tracing::warn!(overlay = %path.display(), left = len - end, "gpk: ignoring incomplete supplement tail");
        }
        tracing::info!(overlay = %path.display(), ranges = st.pieces.len() - before,
            bytes = st.pieces.iter().filter(|p| p.source == source).map(|p| p.len as u64).sum::<u64>(),
            "gpk: ranges added on the PC are served beside the pack");
        Some(Arc::new(file))
    }

    /// Open once in priority order. Existing .add and .more ranges retain their meaning even if
    /// .extra is damaged or overlaps. A missing .more file does not disable the offline supplement.
    fn load(&self, st: &mut MoreState, original_size: u64) {
        if st.loaded {
            return;
        }
        st.loaded = true;
        st.added = Self::supplement(&self.add_path, original_size, st, OverlayFile::Add);
        let mut partial = Vec::new();
        self.load_more(st, original_size, self.local_only.then_some(&mut partial));
        if self.local_only {
            st.extra = Self::supplement(&self.path.with_extension("extra"), original_size, st, OverlayFile::Extra);
            for piece in partial {
                Self::recover_edges(st, piece);
            }
        }
    }

    /// An offline fetch can straddle an original range supplied later in .add. Preserve the
    /// entire active index, including .extra. Use only uncovered portions of a normal-sized
    /// fetch whose checksum and every byte shared with checked .add records agree. Rejection
    /// leaves the existing readers and their validation state untouched.
    fn recover_edges(st: &mut MoreState, piece: Piece) {
        let (Some(more), Some(added)) = (&st.file, &st.added) else { return };
        let (start, end) = (piece.offset, piece.offset + u64::from(piece.len));
        let gaps = uncovered(&st.pieces, start, end);
        if gaps.is_empty() || gaps == [(start, end)] { return; }
        let first = st.pieces.partition_point(|p| p.offset + u64::from(p.len) <= start);
        let overlapping = &st.pieces[first..];
        let overlaps = &overlapping[..overlapping.partition_point(|p| p.offset < end)];
        if overlaps.iter().any(|p| p.source != OverlayFile::Add || u64::from(p.len) > MISS_STEP) {
            return;
        }
        let mut fetched = vec![0; piece.len as usize];
        if Source::read_at(&**more, piece.at, &mut fetched).is_err() || crc32(&fetched) != piece.crc {
            return;
        }
        let mut existing = Vec::new();
        for p in overlaps {
            existing.resize(p.len as usize, 0);
            if Source::read_at(&**added, p.at, &mut existing).is_err() || crc32(&existing) != p.crc {
                return;
            }
            let lo = start.max(p.offset);
            let hi = end.min(p.offset + u64::from(p.len));
            if existing[(lo - p.offset) as usize..(hi - p.offset) as usize]
                != fetched[(lo - start) as usize..(hi - start) as usize]
            {
                return;
            }
        }
        for (lo, hi) in gaps {
            let k = st.pieces.partition_point(|p| p.offset < lo);
            let part = &fetched[(lo - start) as usize..(hi - start) as usize];
            // Retain a checksum for the fragment so its first use also validates the disk read.
            st.pieces.insert(k, Piece {
                offset: lo, len: part.len() as u32, at: piece.at + (lo - start),
                crc: crc32(part), checked: false, source: OverlayFile::More,
            });
        }
    }

    fn load_more(&self, st: &mut MoreState, original_size: u64, partial: Option<&mut Vec<Piece>>) {
        let mut head = [0u8; MORE_HEAD as usize];
        let file = match std::fs::OpenOptions::new().read(true).write(!self.local_only).create(!self.local_only).truncate(false).open(&self.path) {
            Ok(f) => f,
            Err(error) if self.local_only => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    st.uncertain = true;
                    tracing::warn!(overlay = %self.path.display(), %error, "gpk: offline overlay cannot be read");
                }
                return;
            }
            Err(error) => {
                tracing::error!(overlay = %self.path.display(), %error, "gpk: the overlay for fetched ranges cannot be opened: nothing fetched can be kept, so nothing is fetched");
                return;
            }
        };
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        let ours = len >= MORE_HEAD && Source::read_at(&file, 0, &mut head).is_ok() && &head[..8] == MORE_MAGIC && u64_at(&head, 8) == original_size;
        if !ours {
            if self.local_only {
                st.uncertain = true;
                tracing::warn!(overlay = %self.path.display(), "gpk: ignoring unrelated or incomplete overlay offline");
                return;
            }
            if len != 0 {
                tracing::warn!(overlay = %self.path.display(), "gpk: the overlay is not one of this archive: started over");
            }
            head[..8].copy_from_slice(MORE_MAGIC);
            head[8..].copy_from_slice(&original_size.to_le_bytes());
            if let Err(error) = file.set_len(0).and_then(|()| write_at(&file, 0, &head)) {
                tracing::error!(overlay = %self.path.display(), %error, "gpk: the overlay for fetched ranges cannot be written: nothing is fetched");
                return;
            }
        } else {
            let before = st.pieces.len();
            let at = Self::walk(&file, len, original_size, st, OverlayFile::More, partial);
            st.end = at;
            if at < len && self.local_only {
                tracing::warn!(overlay = %self.path.display(), skipped = len - at, "gpk: ignoring torn tail offline");
            } else if at < len {
                tracing::warn!(overlay = %self.path.display(), cut = len - at, "gpk: the overlay ends in a torn record: cut off");
                let _ = file.set_len(at);
            }
            if st.pieces.len() != before {
                tracing::info!(overlay = %self.path.display(), ranges = st.pieces.len() - before, bytes = st.pieces.iter().filter(|p| p.source == OverlayFile::More).map(|p| p.len as u64).sum::<u64>(), "gpk: ranges fetched in earlier runs are served from the overlay");
            }
        }
        st.file = Some(Arc::new(file));
    }

    /// One line of the miss list for a read of this pack's absent ranges; the same read with the same outcome is
    /// listed once a run. (Call without the state locked.)
    fn note(&self, pos: u64, len: usize, outcome: &'static str, fetched: u64, took_ms: u128) {
        if self.state.lock().unwrap_or_else(|e| e.into_inner()).listed.insert((pos, len, outcome)) {
            list_miss(&self.archive, pos, len, outcome, fetched, took_ms);
        }
    }

    /// Appends one fetched range as a record and takes it into the index.
    fn append(&self, st: &mut MoreState, offset: u64, data: &[u8]) -> std::io::Result<()> {
        let Some(file) = &st.file else { return Err(std::io::Error::other("no overlay file")) };
        let crc = crc32(data);
        let mut rec = Vec::with_capacity(MORE_RECORD + data.len());
        rec.extend_from_slice(b"MORE");
        rec.extend_from_slice(&(data.len() as u32).to_le_bytes());
        rec.extend_from_slice(&offset.to_le_bytes());
        rec.extend_from_slice(&crc.to_le_bytes());
        let head_crc = crc32(&rec);
        rec.extend_from_slice(&head_crc.to_le_bytes());
        rec.extend_from_slice(data);
        write_at(file, st.end, &rec)?;
        let k = st.pieces.partition_point(|p| p.offset < offset);
        st.pieces.insert(k, Piece { offset, len: data.len() as u32, at: st.end + MORE_RECORD as u64, crc, checked: true, source: OverlayFile::More });
        st.end += rec.len() as u64;
        Ok(())
    }

    /// The pieces that cover `[pos, end)`, with the files they are in: under the lock, only where things are.
    /// `None` if a piece's file is not open (no piece is taken without it).
    fn parts(st: &MoreState, pos: u64, end: u64) -> Option<Vec<(Piece, Arc<std::fs::File>)>> {
        let first = st.pieces.partition_point(|p| p.offset + p.len as u64 <= pos);
        st.pieces[first..]
            .iter()
            .take_while(|p| p.offset < end)
            .map(|p| Some((*p, match p.source {
                OverlayFile::Add => st.added.clone(),
                OverlayFile::More => st.file.clone(),
                OverlayFile::Extra => st.extra.clone(),
            }?)))
            .collect()
    }

    /// Copies `[pos, pos + dst.len())` out of `parts`, with the state unlocked: several threads read one archive's
    /// overlays at once (world entry serves gigabytes from them, from the six DirectStorage workers). A piece not
    /// checked yet in this run is read whole and checked against its CRC first. `Err(Some(piece))`: its data
    /// failed the check (or could not be read for it); `Err(None)`: a checked piece could not be read.
    fn read_parts(parts: &[(Piece, Arc<std::fs::File>)], pos: u64, dst: &mut [u8]) -> Result<(), Option<Piece>> {
        let end = pos + dst.len() as u64;
        for (p, file) in parts {
            let (a, b) = (pos.max(p.offset), end.min(p.offset + p.len as u64));
            let out = &mut dst[(a - pos) as usize..(b - pos) as usize];
            if p.checked {
                Source::read_at(&**file, p.at + (a - p.offset), out).map_err(|_| None)?;
            } else {
                let mut whole = vec![0u8; p.len as usize];
                if Source::read_at(&**file, p.at, &mut whole).is_err() || crc32(&whole) != p.crc {
                    return Err(Some(*p));
                }
                out.copy_from_slice(&whole[(a - p.offset) as usize..(b - p.offset) as usize]);
            }
        }
        Ok(())
    }

    /// Where `piece` is in `st.pieces` now (others may have come or gone while the state was unlocked): the one
    /// whose data is at the same place in the same file.
    fn find(st: &MoreState, piece: &Piece) -> Option<usize> {
        let k = st.pieces.partition_point(|p| p.offset < piece.offset);
        st.pieces.get(k).is_some_and(|p| p.at == piece.at && p.source == piece.source).then_some(k)
    }

    /// The original bytes `[pos, pos + dst.len())`, which lie inside the absent entry `[lo, hi)`: from the overlay,
    /// fetching what it lacks.
    fn read(&self, original_size: u64, lo: u64, hi: u64, pos: u64, dst: &mut [u8]) -> Result<(), Error> {
        use std::sync::atomic::Ordering::Relaxed;
        let end = pos + dst.len() as u64;
        let entered = std::time::Instant::now();
        let mut fetched = false;
        // (set once this read waits for the source; declared before the lock, so it ends after the lock is gone)
        let mut waited: Option<Waited> = None;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.load(&mut st, original_size);
        loop {
            let gaps = uncovered(&st.pieces, pos, end);
            if gaps.is_empty() {
                // Where the bytes are, under the lock; the reads, and a piece's first check, without it.
                let Some(parts) = Self::parts(&st, pos, end) else { return bad("no overlay file") };
                drop(st);
                let read = Self::read_parts(&parts, pos, dst);
                st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                match read {
                    Ok(()) => {
                        for (p, _) in parts.iter().filter(|(p, _)| !p.checked) {
                            if let Some(k) = Self::find(&st, p) {
                                st.pieces[k].checked = true;
                            }
                        }
                        drop(st);
                        if !fetched {
                            // Connected runs record hits for the next sparse pack build. Offline runs
                            // retain only missing ranges for diagnosis, avoiding a write for each hit.
                            FROM_OVERLAY.fetch_add(1, Relaxed);
                            if !self.local_only {
                                self.note(pos, dst.len(), "kept", 0, 0);
                            }
                        }
                        return Ok(());
                    }
                    Err(Some(p)) => {
                        st.uncertain = true;
                        tracing::error!(archive = %self.archive, overlay = ?p.source, offset = p.offset, len = p.len, "gpk: a range in the overlay failed its check and was discarded from the index");
                        if let Some(k) = Self::find(&st, &p) {
                            st.pieces.remove(k);
                        }
                    }
                    Err(None) if self.local_only => return Err(Error::Io(std::io::Error::other(format!("offline overlay read failed in {} at {pos:#x}", self.archive)))),
                    Err(None) => {}
                }
                continue; // a piece failed its check and is gone: the range has a gap now (or a read failed: again)
            }
            if self.local_only || st.file.is_none() || miss_source().is_none() {
                drop(st);
                REFUSED.fetch_add(1, Relaxed);
                if self.gaps != gaps::Policy::Plain {
                    gaps::say_missing(&self.archive, gaps[0].0, gaps[0].1 - gaps[0].0);
                } else if self.local_only {
                    tracing::error!(archive = %self.archive, offset = gaps[0].0, bytes = gaps[0].1 - gaps[0].0, "gpk: required range is missing offline");
                }
                self.note(pos, dst.len(), "absent", 0, 0);
                return Err(Error::Absent { offset: gaps[0].0 });
            }
            // the read rounded out to pages, inside the absent entry, less what is here already
            let want = uncovered(&st.pieces, (pos / MISS_PAGE * MISS_PAGE).max(lo), (end.div_ceil(MISS_PAGE) * MISS_PAGE).min(hi));
            if want.iter().any(|w| st.in_flight.iter().any(|f| w.0 < f.1 && f.0 < w.1)) {
                // another thread is fetching some of it: wait for that, then look again. (While a fetch of this
                // pack waits for the source, this read waits for it too and is counted with them; the fetching
                // threads wake this one when that changes.)
                if st.stuck == 0 {
                    waited = None;
                } else if waited.is_none() {
                    waited = Some(Waited::begin(entered, &self.archive, pos, dst.len(), "the bytes are in a fetch that waits"));
                }
                st = self.arrived.wait(st).unwrap_or_else(|e| e.into_inner());
                continue;
            }
            st.in_flight.extend(want.iter().copied());
            drop(st);
            let started = std::time::Instant::now();
            let salt = FETCH_SALT.fetch_add(0x9E37_79B9, Relaxed);
            let (mut steps, mut bytes) = (0u64, 0u64);
            let mut failed = None;
            let mut stuck = false;
            'fetch: for &(from, to) in &want {
                let mut a = from;
                while a < to {
                    let b = to.min(a + MISS_STEP);
                    let mut tries = 0u32;
                    let data = loop {
                        let arrivals = WAITS.arrivals();
                        // (the source as it is now: a host may set another one, or take it away, while a read waits)
                        let Some(source) = miss_source() else {
                            failed = Some((a, "the source of misses was taken away".to_string()));
                            break 'fetch;
                        };
                        match source.fetch(&self.archive, a, (b - a) as u32) {
                            Ok(data) if data.len() as u64 == b - a => break data,
                            Ok(data) => failed = Some((a, format!("{} bytes came for the {} asked", data.len(), b - a))),
                            // the source's answer, which asking again would not change
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => failed = Some((a, error.to_string())),
                            // the link: the read stays pending, and the same bytes are asked for again
                            Err(error) => {
                                let why = error.to_string();
                                tries += 1;
                                FETCH_RETRIES.fetch_add(1, Relaxed);
                                if waited.is_none() {
                                    waited = Some(Waited::begin(entered, &self.archive, pos, dst.len(), &why));
                                }
                                if !std::mem::replace(&mut stuck, true) {
                                    self.state.lock().unwrap_or_else(|e| e.into_inner()).stuck += 1;
                                    self.arrived.notify_all();
                                }
                                if let Some(line) = WAITS.failed(&why, std::time::Instant::now()) {
                                    tracing::warn!(archive = self.archive, offset = a, tries, "gpk: {line}");
                                }
                                WAITS.pause(arrivals, pause_before(tries, salt));
                                continue;
                            }
                        }
                        break 'fetch;
                    };
                    // the source answers (again): the reads that pause ask now, and this one waits no more
                    WAITS.arrived();
                    // (`tries` 0: this read only waited for another's fetch, which has said so)
                    if let Some(waited) = waited.take()
                        && tries != 0
                    {
                        tracing::info!(archive = self.archive, offset = a, len = b - a, tries, pending_ms = waited.since.elapsed().as_millis() as u64, "gpk: a fetch that failed on the link has arrived: its read goes on");
                    }
                    // kept as it arrives: if a later step fails, or the run ends, this one is not asked for again
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if std::mem::replace(&mut stuck, false) {
                        st.stuck -= 1;
                        self.arrived.notify_all();
                    }
                    if let Err(error) = self.append(&mut st, a, &data) {
                        failed = Some((a, format!("keeping what was fetched in {}: {error}", self.path.display())));
                        break 'fetch;
                    }
                    drop(st);
                    steps += 1;
                    bytes += data.len() as u64;
                    a = b;
                }
            }
            let took = started.elapsed().as_millis();
            st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.in_flight.retain(|f| !want.contains(f));
            if stuck {
                st.stuck -= 1;
            }
            self.arrived.notify_all();
            FETCHES.fetch_add(steps, Relaxed);
            FETCHED_BYTES.fetch_add(bytes, Relaxed);
            if let Some((offset, why)) = failed {
                drop(st);
                FETCH_FAILURES.fetch_add(1, Relaxed);
                self.note(pos, dst.len(), "failed", bytes, took);
                tracing::error!(archive = self.archive, offset, len = dst.len(), why, "gpk: a range the pack does not hold could not be fetched, and not for the link (the source's answer, or what it gave): the read fails");
                return Err(Error::Fetch { offset, why });
            }
            if !std::mem::replace(&mut st.said, true) {
                tracing::warn!(archive = self.archive, offset = pos, len = dst.len(), overlay = %self.path.display(), "gpk: the pack does not hold a range the title reads: fetched, kept in the overlay and listed for the next pack build (said once per pack)");
            }
            fetched = true;
            drop(st);
            self.note(pos, dst.len(), "fetched", bytes, took);
            st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        }
    }
}

fn next_pack_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub struct Pack<S: Source> {
    shared: shared::Shared,
    src: S,
    /// This pack in the store of decoded data.
    id: u64,
    /// The header's version: 3 allows ZSTD rows.
    version: u32,
    original_size: u64,
    /// The entry table, left in the pack: where it starts, its rows, and the original offset of every
    /// [`PAGE_ROWS`]-th row.
    table_at: u64,
    count: usize,
    firsts: Vec<u64>,
    pages: Mutex<Vec<(usize, Arc<Vec<Entry>>)>>,
    /// How many of them, at most ([`pages_kept`]).
    pages_kept: usize,
    blocks: Vec<(u64, u32, u32)>,
    /// The texture table, left in the pack: where it starts, its kind, and each row's start relative to it
    /// (one more than there are textures: the last is the table's end).
    tex_at: u64,
    tex2: bool,
    tex_rows: Vec<u32>,
    /// Dropped streams by original offset: the texture, and the stream's first 4 KB page inside the texture's run
    /// (`u32::MAX`: the table puts it before the run).
    dropped: Vec<(u64, u32, u32)>,
    /// No row is ABSENT: the pack answers for every byte of the original file.
    whole: bool,
    deflater: Option<Deflater>,
    /// Where ranges this (sparse) pack does not hold come from and are kept ([`Pack::keep_misses`]).
    more: Option<More>,
    /// The movies read so far, with local files only ([`Pack::read_file`]).
    clips: clips::Clips,
    /// Streams that are answered without being read ([`unshown`]).
    unshown: unshown::Streams,
    /// What the archive's own index says of its streams, once asked ([`Pack::texture_stream`]).
    formats: formats::Formats,
}

/// Backing stays alive until the caller copies the bytes into its own destination.
/// Blocks can be shared even when the requested ranges differ.
pub(crate) enum Decoded {
    Stream(Arc<Vec<u8>>),
    Block(Arc<Vec<u8>>, std::ops::Range<usize>),
    Private(Vec<u8>),
}

impl std::ops::Deref for Decoded {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            Self::Stream(v) => v,
            Self::Block(v, range) => &v[range.clone()],
            Self::Private(v) => v,
        }
    }
}

impl Decoded {
    fn into_vec(self) -> Vec<u8> {
        match self {
            Self::Stream(v) => Arc::unwrap_or_clone(v),
            Self::Block(v, range) => v[range].to_vec(),
            Self::Private(v) => v,
        }
    }
}

impl<S: Source> Drop for Pack<S> {
    fn drop(&mut self) {
        packed::DICTIONARIES_KEPT.forget(self.id);
        let mut k = kept();
        let gone: Vec<(Key, u64)> = k.items.iter().filter(|(key, _)| key.pack == self.id).map(|(key, (used, _))| (*key, *used)).collect();
        for (key, used) in gone {
            if let Some((_, v)) = k.items.remove(&key) {
                k.bytes -= v.len();
            }
            k.order.remove(&used);
        }
    }
}

fn parse_row(e: &[u8]) -> Entry {
    Entry { orig: u64_at(e, 0), osz: u32_at(e, 8), dsz: u32_at(e, 12), at: u64_at(e, 16), len: u32_at(e, 24), codec: e[28], flags: e[29], shift: e[30] }
}

/// The pack's entries, read from its table as they are asked for.
pub struct Entries<'a, S: Source>(&'a Pack<S>);

impl<'a, S: Source> Entries<'a, S> {
    pub fn len(&self) -> usize {
        self.0.count
    }

    pub fn is_empty(&self) -> bool {
        self.0.count == 0
    }

    /// Row `i`; `None` past the end or when the table cannot be read.
    pub fn get(&self, i: usize) -> Option<Entry> {
        self.0.row(i).ok().flatten()
    }

    /// Every row in order (ends early if the table cannot be read).
    pub fn iter(&self) -> impl Iterator<Item = Entry> + 'a {
        let pack = self.0;
        (0..pack.count.div_ceil(PAGE_ROWS)).map_while(move |p| pack.page(p).ok()).flat_map(|rows| (0..rows.len()).map(move |k| rows[k]))
    }
}

/// Reads a table front to back in pieces of 64 KB or more.
struct Walk<'a, S: Source> {
    src: &'a S,
    at: u64,
    end: u64,
    buf: Vec<u8>,
    from: u64,
}

impl<S: Source> Walk<'_, S> {
    fn take(&mut self, n: usize) -> Result<&[u8], Error> {
        if self.at.checked_add(n as u64).is_none_or(|e| e > self.end) {
            return bad("a table runs past the end of the pack");
        }
        if self.at < self.from || self.at + n as u64 > self.from + self.buf.len() as u64 {
            let len = (self.end - self.at).min(n.max(1 << 16) as u64) as usize;
            self.buf.resize(len, 0);
            self.src.read_at(self.at, &mut self.buf)?;
            self.from = self.at;
        }
        let o = (self.at - self.from) as usize;
        self.at += n as u64;
        Ok(&self.buf[o..o + n])
    }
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
    if at_once(zlib, src, &mut out) == Some(want) {
        return Ok(out);
    }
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
    if let Some(n) = at_once(true, src, out) {
        return Ok(n);
    }
    let mut d = DecompressorOxide::new();
    let (status, _, written) = decompress(&mut d, src, out, 0, f::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF | f::TINFL_FLAG_PARSE_ZLIB_HEADER);
    if status != TINFLStatus::Done {
        return bad(format!("zlib stream: {status:?}"));
    }
    Ok(written)
}

/// `BAREMETAL_INFLATE_AT_ONCE`: the stream by the decoder that needs it whole, and the bytes written. `None`: the switch
/// is off, or that decoder refuses the stream, and the one used until now has the word.
pub(crate) fn at_once(zlib: bool, src: &[u8], out: &mut [u8]) -> Option<usize> {
    at_once_if(baremetal_core::switch_on!(baremetal_core::switches::INFLATE_AT_ONCE), zlib, src, out)
}

fn at_once_if(on: bool, zlib: bool, src: &[u8], out: &mut [u8]) -> Option<usize> {
    let decode = if zlib { baremetal_inflate::zlib } else { baremetal_inflate::raw };
    on.then(|| decode(src, out).ok())?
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
        let version = u32_at(&h, 4);
        if &h[..4] != b"GPK2" || !(2..=3).contains(&version) {
            return bad("not a GPK2 pack");
        }
        let original_size = u64_at(&h, 8);
        let (n, nb, et, bt, tt) = (u32_at(&h, 16) as usize, u32_at(&h, 20) as usize, u64_at(&h, 24), u64_at(&h, 32), u64_at(&h, 40));
        let size = src.size()?;
        // The entry table is walked once, a piece at a time: the rows must tile the original file, and every
        // PAGE_ROWS-th row's offset is noted. The table itself is not kept (module docs).
        let mut firsts = Vec::with_capacity(n.div_ceil(PAGE_ROWS));
        let mut walk = Walk { src: &src, at: et, end: size, buf: Vec::new(), from: 0 };
        let (mut pos, mut whole) = (0, true);
        for i in 0..n {
            let e = walk.take(32)?;
            let orig = u64_at(e, 0);
            if orig != pos {
                return bad(format!("entries do not tile the file at {pos:#x}"));
            }
            if i % PAGE_ROWS == 0 {
                firsts.push(orig);
            }
            whole &= e[28] != ABSENT;
            pos += u32_at(e, 8) as u64;
        }
        let mut walk = Walk { src: &src, at: bt, end: size, buf: Vec::new(), from: 0 };
        let mut blocks = Vec::with_capacity(nb);
        for _ in 0..nb {
            let e = walk.take(16)?;
            blocks.push((u64_at(e, 0), u32_at(e, 8), u32_at(e, 12)));
        }
        let (mut tex_rows, mut dropped, mut tex2) = (Vec::new(), Vec::new(), false);
        if tt != 0 {
            // The texture table runs to the end of the file. One walk notes where each row starts and which
            // streams it drops; the rows stay in the pack and are read when a level is rebuilt ([`Pack::texture`]).
            let mut walk = Walk { src: &src, at: tt, end: size, buf: Vec::new(), from: 0 };
            let head = walk.take(8)?;
            tex2 = match &head[..4] {
                b"TEX2" => true,
                b"TEX1" => false,
                _ => return bad("bad texture table"),
            };
            let count = u32_at(head, 4);
            let start = |at: u64| u32::try_from(at - tt).map_err(|_| Error::Format("texture table of 4 GiB or more".into()));
            for k in 0..count {
                tex_rows.push(start(walk.at)?);
                let row = walk.take(40)?;
                let (base, n1, n0) = (u32_at(row, 24), u32_at(row, 32) as usize, u32_at(row, 36) as usize);
                if n1 == 0 {
                    walk.take(16)?; // the half copy's place
                }
                walk.take(n1 * if tex2 { 20 } else { 12 })?;
                let streams = walk.take(n0 * 12)?;
                for s in streams.chunks_exact(12) {
                    dropped.push((u64_at(s, 0), k, u32_at(s, 8).checked_sub(base).unwrap_or(u32::MAX)));
                }
            }
            tex_rows.push(start(walk.at)?);
            // by offset; of two rows that name one stream the later one counts (as when this was a map)
            dropped.sort_by_key(|d| d.0);
            dropped.dedup_by(|later, kept| {
                let same = later.0 == kept.0;
                if same {
                    *kept = *later;
                }
                same
            });
            dropped.shrink_to_fit();
        }
        Ok(Pack { src, shared: shared::Shared::default(), id: next_pack_id(), version, original_size, table_at: et, count: n, firsts, pages: Mutex::new(Vec::new()), pages_kept: pages_kept(), blocks, tex_at: tt, tex2, tex_rows, dropped, whole, deflater: None, more: None, clips: clips::Clips::default(), unshown: unshown::Streams::default(), formats: formats::Formats::default() })
    }

    /// Page `p` of the entry table (rows `p * PAGE_ROWS..`), from the pages kept or from the pack.
    fn page(&self, p: usize) -> Result<Arc<Vec<Entry>>, Error> {
        {
            let mut pages = self.pages.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(k) = pages.iter().position(|(q, _)| *q == p) {
                let hit = pages.remove(k);
                let rows = hit.1.clone();
                pages.push(hit);
                return Ok(rows);
            }
        }
        let first = p * PAGE_ROWS;
        if first >= self.count {
            return bad("no such page of the entry table");
        }
        let raw = self.read(self.table_at + first as u64 * 32, (self.count - first).min(PAGE_ROWS) * 32)?;
        let rows: Vec<Entry> = raw.chunks_exact(32).map(parse_row).collect();
        if rows[0].orig != self.firsts[p] {
            return bad(format!("the entry table changed since the pack was opened (row {first})"));
        }
        let rows = Arc::new(rows);
        let mut pages = self.pages.lock().unwrap_or_else(|e| e.into_inner());
        pages.push((p, rows.clone()));
        if pages.len() > self.pages_kept {
            pages.remove(0);
        }
        Ok(rows)
    }

    /// Row `i` of the entry table; `None` past its end.
    fn row(&self, i: usize) -> Result<Option<Entry>, Error> {
        if i >= self.count {
            return Ok(None);
        }
        Ok(self.page(i / PAGE_ROWS)?.get(i % PAGE_ROWS).copied())
    }

    /// The last row that starts at or before `offset` (the entry `offset` is in, if it is inside the file).
    fn row_before(&self, offset: u64) -> Result<Option<(usize, Entry)>, Error> {
        let Some(p) = self.firsts.partition_point(|&f| f <= offset).checked_sub(1) else { return Ok(None) };
        let rows = self.page(p)?;
        let Some(k) = rows.partition_point(|e| e.orig <= offset).checked_sub(1) else { return Ok(None) };
        Ok(Some((p * PAGE_ROWS + k, rows[k])))
    }

    /// The entry that starts at `offset`.
    fn find(&self, offset: u64) -> Result<Option<(usize, Entry)>, Error> {
        Ok(self.row_before(offset)?.filter(|(_, e)| e.orig == offset))
    }

    /// What this pack keeps in memory for as long as it is open, in bytes: the entry table's index and parsed
    /// pages, the block table, the texture rows' places and the dropped streams. (Decoded data kept between reads
    /// is counted by [`cache_use`], for all packs together.)
    pub fn index_bytes(&self) -> usize {
        let pages: usize = self.pages.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(_, rows)| rows.len() * std::mem::size_of::<Entry>()).sum();
        self.firsts.capacity() * 8 + pages + self.blocks.capacity() * 16 + self.tex_rows.capacity() * 4 + self.dropped.capacity() * 16
            + self.more.as_ref().and_then(|m| m.views.get()).and_then(Option::as_ref).map_or(0, |v| v.index_bytes())
    }

    /// Texture `k` of the texture table, read from the pack.
    pub fn texture(&self, k: usize) -> Result<Texture, Error> {
        let (Some(&a), Some(&b)) = (self.tex_rows.get(k), self.tex_rows.get(k + 1)) else { return bad("no such texture") };
        let row = self.read(self.tex_at + a as u64, (b - a) as usize)?;
        let short = || Error::Format("short texture row".into());
        let w = |k: usize| row.get(4 * k..4 * k + 4).map(|b| u32_at(b, 0)).ok_or_else(short);
        let (n1, n0) = (w(8)? as usize, w(9)? as usize);
        let mut at = 40;
        let half = if n1 == 0 {
            let hb = row.get(at..at + 16).ok_or_else(short)?;
            at += 16;
            Some((u64_at(hb, 0), u32_at(hb, 8), u32_at(hb, 12)))
        } else {
            None
        };
        let l1 = if self.tex2 { 20 } else { 12 };
        let rest = row.get(at..at + n1 * l1 + n0 * 12).ok_or_else(short)?;
        let level1 = rest[..n1 * l1].chunks_exact(l1).map(|r| if self.tex2 { (u64_at(r, 0), u32_at(r, 8), u32_at(r, 12), u32_at(r, 16) as u8) } else { (u64_at(r, 0), u32_at(r, 8), 0, 8) }).collect();
        Ok(Texture { width: w(0)?, height: w(1)?, depth: w(2)?, mips: w(3)?, format: w(4)?, layout: w(5)?, base: w(6)?, run_pages: w(7)?, level1, half })
    }

    /// Ranges this pack does not hold (ABSENT entries of a sparse pack) are from now on looked for in the overlay
    /// file `more`, fetched from the [`MissSource`] when one is set, kept there and listed ([`set_miss_list`]).
    /// `archive` is the name the source is asked by. [`for_host_path`] does this for every pack it opens, with
    /// `<pack>.gpk.more`.
    pub fn keep_misses(mut self, archive: impl Into<String>, more: std::path::PathBuf) -> Self {
        self.more = Some(More::new(archive.into(), more));
        self
    }

    /// The compressor for plain reads of packed streams: zlib-wrapped libdeflate level 12 of the input (`None`
    /// on failure). The title's archives were written with it, so the result is the original stream.
    pub fn set_deflater(&mut self, f: impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static) {
        self.deflater = Some(Box::new(f));
    }

    /// For a pack of a whole archive (no ABSENT row): plain reads of its packed streams are answered by packing them
    /// again as the title's builder did ([`payload::deflate`]), and those of a stream whose bytes were given up by a
    /// stand-in ([`Pack::stand_in`]), so nothing the title can read is refused. A pack
    /// that holds a part of its archive does the same for that part when there is no source to ask for the
    /// original's bytes ([`use_local_overlays_only`]), and is left as it was when there is one.
    pub fn answer_every_read(self) -> Self {
        self.answer_every_read_of(offline())
    }

    fn answer_every_read_of(self, offline: bool) -> Self {
        if !self.whole && offline {
            tracing::info!(entries = self.count, "gpk: a pack that holds a part packs its streams again for plain reads");
        }
        if self.whole || offline { self.answer_what_it_holds() } else { self }
    }

    /// The same for a pack that holds a part (to check one on a PC): the ranges it lacks stay refused.
    pub fn answer_what_it_holds(mut self) -> Self {
        if self.deflater.is_none() {
            self.set_deflater(payload::deflate);
        }
        self
    }

    pub fn original_size(&self) -> u64 {
        self.original_size
    }

    /// The pack's entries (rows of its table, read as they are asked for).
    pub fn entries(&self) -> Entries<'_, S> {
        Entries(self)
    }

    /// Textures in the texture table (those with a dropped top level).
    pub fn texture_count(&self) -> usize {
        self.tex_rows.len().saturating_sub(1)
    }

    /// The entry that starts at `offset`: its row number and the row. `None` also when the table cannot be read:
    /// the read of the data that follows fails with the reason.
    pub fn entry_at(&self, offset: u64) -> Option<(usize, Entry)> {
        self.find(offset).ok().flatten()
    }

    fn read(&self, at: u64, len: usize) -> Result<Vec<u8>, Error> {
        let mut v = vec![0u8; len];
        self.src.read_at(at, &mut v)?;
        Ok(v)
    }

    fn block(&self, i: u32) -> Result<Arc<Vec<u8>>, Error> {
        let key = Key { pack: self.id, kind: Kind::Block, a: i as u64, b: 0 };
        if let Some(b) = cached(key) {
            return Ok(b);
        }
        let Some(&(at, len, dsz)) = self.blocks.get(i as usize) else { return bad("no such block") };
        if len == 0 {
            return Err(Error::Absent { offset: at });
        }
        self.shared.run(shared::Unit::Block(i), || {
            // Another reader may have finished between our cache miss and registration.
            if let Some(hit) = kept().items.get(&key).map(|(_, v)| v.clone()) {
                return Ok(hit);
            }
            // (a dictionary is a block too, one that needs none itself: this goes one step deep)
            let d = Arc::new(self.unpack(at, len, dsz)?);
            keep(key, &d);
            Ok(d)
        })
    }

    /// Row `k` of the block table as a dictionary other payloads name, ready for use. It is a frame of its own: zstd, or
    /// xz; it may not need a dictionary itself.
    fn dictionary(&self, k: u32) -> Result<Arc<baremetal_zstd::Dictionary>, Error> {
        packed::DICTIONARIES_KEPT.get(self.id, k, || {
            let Some(&(at, len, size)) = self.blocks.get(k as usize) else { return bad("no such dictionary") };
            if len == 0 {
                return Err(Error::Absent { offset: at });
            }
            payload::unpack(&self.read(at, len as usize)?, size as usize, None)
        })
    }

    /// A payload of `size` decoded bytes in any of its forms ([`payload`]).
    fn unpack(&self, at: u64, len: u32, size: u32) -> Result<Vec<u8>, Error> {
        self.unpack_read(&self.read(at, len as usize)?, size)
    }

    /// [`Pack::unpack`] with the payload already read.
    fn unpack_read(&self, raw: &[u8], size: u32) -> Result<Vec<u8>, Error> {
        let dictionary = payload::dictionary_of(raw).map(|k| self.dictionary(k)).transpose()?;
        payload::unpack(raw, size as usize, dictionary.as_deref())
    }

    /// An XZ/BLOCK/ZSTD entry's bytes as stored (PRDX not undone).
    fn stored(&self, e: Entry) -> Result<Vec<u8>, Error> {
        match e.codec {
            XZ => self.unpack(e.at, e.len, e.dsz),
            ZSTD if self.version >= 3 => packed::decode(&self.read(e.at, e.len as usize)?, e.dsz as usize, |k| self.dictionary(k)),
            BLOCK => {
                let b = self.block(e.at as u32)?;
                b.get(e.len as usize..e.len as usize + e.dsz as usize).map(<[u8]>::to_vec).ok_or_else(|| Error::Format("stream outside its block".into()))
            }
            _ => bad("not a stored stream"),
        }
    }

    /// An XZ/BLOCK entry's decoded bytes (PRDX undone; LOSSY entries: the pack's version).
    fn exact(&self, e: Entry) -> Result<Vec<u8>, Error> {
        Self::in_order(e, self.stored(e)?)
    }

    /// An entry's bytes as stored, with PRDX undone.
    fn in_order(e: Entry, mut d: Vec<u8>) -> Result<Vec<u8>, Error> {
        if e.flags & PRDX != 0 && !prdx_inverse(&mut d) {
            return bad(format!("PRDX entry at {:#x} does not parse", e.orig));
        }
        Ok(d)
    }

    /// A stream stored alone (XZ, ZSTD) for a request, kept if it is xz and small enough ([`stream_room`]).
    fn stream(&self, e: Entry) -> Result<Arc<Vec<u8>>, Error> {
        let key = Key { pack: self.id, kind: Kind::Stream, a: e.orig, b: 0 };
        let may_keep = e.codec == XZ && e.dsz as usize <= stream_room();
        if may_keep && let Some(d) = cached(key) {
            return Ok(d);
        }
        self.shared.run(shared::Unit::Stream(e.orig), || {
            if !may_keep {
                return self.exact(e).map(Arc::new);
            }
            // Another reader may have finished between our cache miss and registration.
            if let Some(hit) = kept().items.get(&key).map(|(_, v)| v.clone()) {
                return Ok(hit);
            }
            let raw = self.read(e.at, e.len as usize)?;
            let d = Arc::new(Self::in_order(e, self.unpack_read(&raw, e.dsz)?)?);
            if raw.starts_with(&xz::MAGIC) {
                keep(key, &d);
            }
            Ok(d)
        })
    }

    /// The decoded bytes of the stream that starts at `offset`: a stored stream (XZ, BLOCK) or a dropped texture
    /// level's stream (rebuilt). `None`: no such stream starts there (RAW/CHUNKED data: read it plain and decode).
    pub fn decoded(&self, offset: u64) -> Result<Option<Vec<u8>>, Error> {
        Ok(self.decoded_view(offset)?.map(Decoded::into_vec))
    }

    /// DirectStorage consumes the immutable result immediately. Keep the public owned API
    /// for callers that change the output or hold it for longer than a copy.
    pub(crate) fn decoded_view(&self, offset: u64) -> Result<Option<Decoded>, Error> {
        let Some((_, e)) = self.find(offset)? else { return Ok(None) };
        self.decode_entry(e)
    }

    /// Only a complete, matching zlib span identifies a stored stream. A different
    /// request must use its original source bytes. Dropped levels are rebuilt for
    /// either codec. Reuse the same lookup for eligibility and decoding.
    pub(crate) fn request_view(
        &self, offset: u64, source_size: u32, capacity: usize, zlib: bool,
    ) -> Result<Option<Decoded>, Error> {
        if let Some(answer) = self.unshown.answer(offset, source_size) {
            return Ok(Some(Decoded::Private(answer)));
        }
        // The file scheduler retries an unreadable index through ordinary source I/O.
        let Ok(Some((_, e))) = self.row_before(offset) else { return Ok(None) };
        if e.codec == ABSENT && zlib {
            return self.local_view(e, offset, source_size, capacity);
        }
        if e.orig != offset { return Ok(None); }
        self.request_entry(e, source_size, capacity, zlib)
    }

    fn request_entry(
        &self, e: Entry, source_size: u32, capacity: usize, zlib: bool,
    ) -> Result<Option<Decoded>, Error> {
        match e.codec {
            DROPPED => self.decode_entry(e),
            XZ | BLOCK | ZSTD if zlib == (e.flags & UNPACKED == 0) && e.osz == source_size => {
                if e.dsz as usize > capacity { return bad("zlib destination too small"); }
                self.decode_entry(e)
            }
            _ => Ok(None),
        }
    }

    fn decode_entry(&self, e: Entry) -> Result<Option<Decoded>, Error> {
        let offset = e.orig;
        match e.codec {
            // Reverse PRDX before publishing, never on another reader's buffer.
            XZ | ZSTD => self.stream(e).map(|bytes| Some(Decoded::Stream(bytes))),
            BLOCK if e.flags & PRDX == 0 => {
                let block = self.block(e.at as u32)?;
                let lo = e.len as usize;
                let hi = lo.checked_add(e.dsz as usize).filter(|&hi| hi <= block.len())
                    .ok_or_else(|| Error::Format("stream outside its block".into()))?;
                Ok(Some(Decoded::Block(block, lo..hi)))
            }
            BLOCK => self.exact(e).map(|bytes| Some(Decoded::Private(bytes))),
            DROPPED => self.rebuilt(offset, e).map(|bytes| Some(Decoded::Private(bytes))),
            // a range the pack does not hold: with an overlay it is read plain like RAW data (and may be fetched)
            ABSENT if self.more.is_none() => Err(Error::Absent { offset }),
            _ => Ok(None),
        }
    }

    /// A DirectStorage zlib request: the stream at `offset` (`source_size` compressed bytes) decoded into `out`.
    /// Returns the bytes written.
    pub fn zlib_request(&self, offset: u64, source_size: u32, out: &mut [u8]) -> Result<usize, Error> {
        if let Some((_, e)) = self.row_before(offset)? {
            let stored = if e.codec == ABSENT {
                if self.more.is_none() && e.orig == offset { return Err(Error::Absent { offset }); }
                self.local_view(e, offset, source_size, out.len())?
            } else if e.orig == offset {
                self.request_entry(e, source_size, out.len(), true)?
            } else {
                None
            };
            if let Some(d) = stored {
                let n = d.len().min(out.len());
                out[..n].copy_from_slice(&d[..n]);
                return Ok(n);
            }
        }
        let mut src = vec![0u8; source_size as usize];
        self.read_plain(offset, &mut src)?;
        inflate_into(&src, out)
    }

    /// A DirectStorage BCPack request (`codec` 1-7: the BC format): a dropped level is rebuilt, a stream stored
    /// UNPACKED is only decoded, anything else is read plain and unpacked.
    pub fn bcpack_request(&self, offset: u64, source_size: u32, codec: u8, out: &mut [u8]) -> Result<usize, Error> {
        let d = match self.find(offset)? {
            Some((_, e)) if e.codec == DROPPED => self.rebuilt(offset, e)?,
            Some((_, e)) if e.flags & UNPACKED != 0 && e.osz == source_size => self.stored(e)?,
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

    /// A dropped stream: its part of the texture's run, its level rebuilt from the finest one the pack has or the half
    /// copy.
    fn rebuilt(&self, offset: u64, e: Entry) -> Result<Vec<u8>, Error> {
        let Ok(i) = self.dropped.binary_search_by_key(&offset, |d| d.0) else { return bad(format!("dropped stream at {offset:#x} is not in the texture table")) };
        let (_, k, page) = self.dropped[i];
        if page == u32::MAX {
            return bad("dropped stream before its run");
        }
        let at = page as usize * 4096;
        let run = self.run(k as usize, at + e.dsz as usize)?;
        run.get(at..at + e.dsz as usize).map(<[u8]>::to_vec).ok_or_else(|| Error::Format("dropped stream outside its run".into()))
    }

    /// Texture `k`'s decoded run with its levels rebuilt up to the one byte `end` lies in (kept: a level is several
    /// streams). It ends there: finer levels lie behind.
    fn run(&self, k: usize, end: usize) -> Result<Arc<Vec<u8>>, Error> {
        let key = Key { pack: self.id, kind: Kind::Run, a: k as u64, b: 0 };
        if let Some(r) = cached(key).filter(|r| r.len() >= end) {
            return Ok(r);
        }
        let t = &self.texture(k)?;
        let tex = textures::Tex { width: t.width, height: t.height, depth: t.depth, mips: t.mips, format: t.format, layout: t.layout };
        let mut run = vec![0u8; t.run_pages as usize * 4096];
        if let Some((at, len, dlen)) = t.half {
            if len == 0 {
                return Err(Error::Absent { offset: at });
            }
            let half = self.unpack(at, len, dlen)?;
            textures::expand_half(&tex, &half, &mut run).map_err(Error::Format)?;
        } else {
            let mut kept = Vec::new();
            for &(off, page, dsize, codec) in &t.level1 {
                let Some((_, e)) = self.find(off)? else { return bad("level 1 stream is not an entry") };
                let d = if (1..=7).contains(&codec) && e.flags & UNPACKED == 0 {
                    // a BCPack stream, kept as the title's file has it
                    let raw = match e.codec {
                        RAW => self.read(e.at, e.len as usize)?,
                        ABSENT => return Err(Error::Absent { offset: off }),
                        _ => return bad("BCPack level 1 stream not stored raw"),
                    };
                    textures::unpack_stream(codec, &raw, dsize as usize).map_err(Error::Format)?
                } else {
                    match e.codec {
                        XZ | BLOCK | ZSTD => self.stored(e)?,
                        // (a stream kept as the title's file has it)
                        RAW => inflate(true, &self.read(e.at, e.len as usize)?, dsize as usize)?,
                        ABSENT => return Err(Error::Absent { offset: off }),
                        _ => return bad("level 1 stream not stored decoded"),
                    }
                };
                let at = (page.checked_sub(t.base).ok_or_else(|| Error::Format("level 1 before its run".into()))?) as usize * 4096;
                run.get_mut(at..at + d.len()).ok_or_else(|| Error::Format("level 1 outside the run".into()))?.copy_from_slice(&d);
                kept.push(at..at + d.len());
            }
            textures::rebuild(&tex, &mut run, &mut kept, end).map_err(Error::Format)?;
        }
        let run = Arc::new(run);
        keep(key, &run);
        Ok(run)
    }

    /// Entry `i`'s original zlib bytes: libdeflate 12 of its decoded bytes.
    fn original_zlib(&self, i: usize, e: Entry) -> Result<Arc<Vec<u8>>, Error> {
        let key = Key { pack: self.id, kind: Kind::Zlib, a: i as u64, b: 0 };
        if let Some(z) = cached(key) {
            return Ok(z);
        }
        if e.flags & (LOSSY | UNPACKED) != 0 {
            return Err(Error::NoOriginal { offset: e.orig });
        }
        let Some(deflate) = &self.deflater else { return Err(Error::NeedsDeflater { offset: e.orig }) };
        let started = std::time::Instant::now();
        let z = deflate(&self.exact(e)?).ok_or_else(|| Error::Format("the compressor failed".into()))?;
        say_rebuilt(z.len(), started.elapsed());
        if z.len() != e.osz as usize {
            return bad(format!("re-deflating the stream at {:#x} gives {} bytes, not {}", e.orig, z.len(), e.osz));
        }
        let z = Arc::new(z);
        keep(key, &z);
        Ok(z)
    }

    /// For a plain read of a stream whose original bytes were given up (LOSSY, DROPPED): a zlib stream exactly as long,
    /// that unpacks to what a zlib request for it gets. If that does not fit in the original's length, it
    /// unpacks to zeros.
    fn stand_in(&self, i: usize, e: Entry) -> Result<Arc<Vec<u8>>, Error> {
        let key = Key { pack: self.id, kind: Kind::Zlib, a: i as u64, b: 0 };
        if let Some(z) = cached(key) {
            return Ok(z);
        }
        let Some(deflate) = &self.deflater else { return Err(Error::NoOriginal { offset: e.orig }) };
        let decoded = if e.codec == DROPPED { self.rebuilt(e.orig, e)? } else { self.stored(e)? };
        let long = e.osz as usize;
        let z = match deflate(&decoded).filter(|z| z.len() <= long) {
            Some(z) => z,
            None => deflate(&vec![0; decoded.len()]).filter(|z| z.len() <= long).ok_or(Error::NoOriginal { offset: e.orig })?,
        };
        // empty stored blocks after the two bytes of header; what is left over (at most 4 bytes) follows the stream
        let spare = long - z.len();
        let mut all = Vec::with_capacity(long);
        all.extend_from_slice(&z[..2]);
        for _ in 0..spare / 5 {
            all.extend_from_slice(&[0, 0, 0, 0xFF, 0xFF]);
        }
        all.extend_from_slice(&z[2..]);
        all.resize(long, 0);
        let all = Arc::new(all);
        keep(key, &all);
        Ok(all)
    }

    fn chunk(&self, i: usize, e: Entry, k: usize) -> Result<Arc<Vec<u8>>, Error> {
        let key = Key { pack: self.id, kind: Kind::Chunk, a: i as u64, b: k as u64 };
        if let Some(c) = cached(key) {
            return Ok(c);
        }
        let size = 1usize << e.shift;
        let count = (e.dsz as usize).div_ceil(size);
        // A single compressed chunk has its length word immediately before its
        // data. Read both together, bounded by the usual 256 KiB chunk size.
        // Stored chunks still read straight into the vector retained by the cache.
        let joined = count == 1 && e.len <= 256 * 1024 + 4 && u64::from(e.len) < u64::from(e.dsz) + 4;
        let table = self.read(e.at, if joined { e.len as usize } else { 4 * (k + 1) })?;
        let word = |j: usize| u32_at(&table, 4 * j);
        let before: u64 = (0..k).map(|j| (word(j) & 0x3FFF_FFFF) as u64).sum();
        let (stored, method) = ((word(k) & 0x3FFF_FFFF) as usize, word(k) >> 30);
        let want = if k + 1 == count { e.dsz as usize - k * size } else { size };
        if 4 * count as u64 + before + stored as u64 > e.len as u64 {
            return bad("chunk outside its entry");
        }
        let (raw, start) = if joined {
            (table, 4)
        } else {
            (self.read(e.at + 4 * count as u64 + before, stored)?, 0)
        };
        let d = match method {
            0 if !joined => raw,
            1 => inflate(false, &raw[start..start + stored], want)?,
            2 => xz::decode(&raw[start..start + stored], want)?,
            3 => packed::frame(&raw[start..start + stored], want)?,
            _ => return bad("chunk method or length"),
        };
        if d.len() != want {
            return bad("chunk of another size");
        }
        let d = Arc::new(d);
        keep(key, &d);
        Ok(d)
    }

    /// The original file's bytes `[offset, offset + out.len())`. `Ok(true)`: exactly the original's; `Ok(false)`:
    /// part of the range is a replacement (a re-encoded file image and zeros; a movie's head, locator and zeros;
    /// a stand-in for a stream whose bytes were given up).
    pub fn read_plain(&self, offset: u64, out: &mut [u8]) -> Result<bool, Error> {
        let Some((mut i, _)) = self.row_before(offset)? else { return Err(Error::OutOfRange { offset }) };
        let (mut pos, end) = (offset, offset + out.len() as u64);
        let mut exact = true;
        // (the page of the table the walk is in: a read that crosses entries takes each page once)
        let mut rows: Option<(usize, Arc<Vec<Entry>>)> = None;
        while pos < end {
            if i >= self.count {
                return Err(Error::OutOfRange { offset: pos });
            }
            if rows.as_ref().is_none_or(|(p, _)| *p != i / PAGE_ROWS) {
                rows = Some((i / PAGE_ROWS, self.page(i / PAGE_ROWS)?));
            }
            let Some(&e) = rows.as_ref().and_then(|(_, r)| r.get(i % PAGE_ROWS)) else { return Err(Error::OutOfRange { offset: pos }) };
            let e_end = e.orig + e.osz as u64;
            if pos >= e_end {
                return Err(Error::OutOfRange { offset: pos });
            }
            let a = (pos - e.orig) as usize;
            let n = (end.min(e_end) - pos) as usize;
            let dst = &mut out[(pos - offset) as usize..][..n];
            match e.codec {
                RAW => self.src.read_at(e.at + a as u64, dst)?,
                // A stream rebuilt for a decoded request cannot reproduce its original compressed
                // bytes. A previous sparse build may already have the exact original range on disk.
                // Only accept a complete checked local range. Never send this case to a live source.
                DROPPED | XZ | BLOCK | ZSTD if (e.codec == DROPPED || e.flags & LOSSY != 0)
                    && self.more.as_ref().is_some_and(|m| m.local_only) => {
                    let more = self.more.as_ref().expect("local overlay");
                    match more.read(self.original_size, e.orig, e_end, pos, dst) {
                        Ok(()) => {}
                        Err(Error::Absent { .. }) if self.deflater.is_some() => {
                            exact = false;
                            dst.copy_from_slice(&self.stand_in(i, e)?[a..a + n]);
                        }
                        Err(Error::Absent { .. }) => return Err(Error::NoOriginal { offset: e.orig }),
                        Err(other) => return Err(other),
                    }
                }
                DROPPED | XZ | BLOCK | ZSTD if (e.codec == DROPPED || e.flags & LOSSY != 0) && self.deflater.is_some() => {
                    exact = false;
                    dst.copy_from_slice(&self.stand_in(i, e)?[a..a + n]);
                }
                // The stream's original bytes beside the pack cost one read; rebuilding them is a compression.
                XZ | BLOCK | ZSTD if self.deflater.is_some() && self.beside(pos, pos + n as u64)
                    && self.more.as_ref().is_some_and(|m| m.read(self.original_size, e.orig, e_end, pos, dst).is_ok()) => {}
                XZ | BLOCK | ZSTD => match (self.original_zlib(i, e), &self.more) {
                    (Ok(z), _) => dst.copy_from_slice(&z[a..a + n]),
                    // No compressor to rebuild the stream with: its original bytes are looked for where a range
                    // the pack does not hold is looked for (the overlays, then the source), cut to this stream.
                    // The title reads plain here what the recorded runs asked for as a zlib request, which no
                    // pack build can know. A lossy entry never uses this fetch path.
                    (Err(Error::NeedsDeflater { .. }), Some(more)) => more.read(self.original_size, e.orig, e_end, pos, dst).map_err(|error| match error {
                        Error::Absent { .. } => Error::NeedsDeflater { offset: e.orig },
                        other => other,
                    })?,
                    (Err(error), _) => return Err(error),
                },
                CHUNKED => {
                    // Check the row before shifting, reading its directory or filling any
                    // padding. Only a declared replacement can have a short image.
                    if !(1..32).contains(&e.shift) || e.dsz > e.osz
                        || (e.dsz != e.osz && e.flags & REPLACED == 0)
                        || 4 * u64::from(e.dsz).div_ceil(1 << e.shift) > u64::from(e.len)
                        || e.at.checked_add(u64::from(e.len)).is_none()
                    {
                        return bad("invalid chunk layout");
                    }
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
                // The sparse pack holds no data here. Only original bytes may fill the gap.
                ABSENT => match &self.more {
                    Some(more) => more.read(self.original_size, e.orig, e.orig + e.osz as u64, pos, dst)?,
                    None => return Err(Error::Absent { offset: pos }),
                },
                c => return bad(format!("codec {c}")),
            }
            pos += n as u64;
            i += 1;
        }
        Ok(exact)
    }

    /// The replaced clip a locator token names (the low 32 bits: the entry index), or the one at an offset.
    pub fn movie(&self, token: u64) -> Option<Movie> {
        let e = self.row(token as u32 as usize).ok()??;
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
/// Whether pack reads bypass the system's file cache: `BAREMETAL_THREAD_CLASSES=io`, the freeze test's I/O set
/// (`thread_class::io_of`). World entry reads about 10 GB of packs; through the cache those reads push out the
/// title's file-backed pool pages, which the GPU then waits to bring back in.
fn uncached_asked() -> bool {
    static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| {
        baremetal_core::switches::THREAD_CLASSES.names("io")
    })
}

/// Has `file`'s reads bypass the system's file cache (`F_NOCACHE`) when [`uncached_asked`]; whether they do.
///
/// A large read loses nothing: it is one I/O of its size either way. What is lost is the read-ahead and the
/// cache's copy, so reading the same bytes again goes to the flash. A pack keeps its last table pages parsed
/// ([`PAGES_KEPT`]) and decoded data in its own store, so those are the ones read again least.
///
/// A plain entry is read straight into the title's memory. If its place in the pack and its target were both
/// 4 KiB aligned, the kernel would hold the target's pages while it reads missing ones in, as the graphics driver
/// did in the freeze of 23 December 2026 (`baremetal_metal::wire_ready`). Of the 12,818 plain entries in three
/// of that day's packs one lies so: whoever aligns them has to read one byte of each target page first.
fn uncache(file: &std::fs::File) -> bool {
    if !uncached_asked() {
        return false;
    }
    #[cfg(target_vendor = "apple")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: sets a flag on a descriptor this function's caller owns.
        let done = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_NOCACHE, 1) } != -1;
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(done, "gpk: pack reads bypass the file cache (F_NOCACHE; BAREMETAL_THREAD_CLASSES=io)")
        });
        done
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        let _ = file;
        false
    }
}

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
                uncache(&f);
                // A boot pack's marker records the pack's size: a pack of another size is not the one the marker
                // was written for (cut short on the way, or one of the two is from another build).
                let (len, said) = (f.metadata().map_err(Error::Io)?.len(), std::fs::read(&done).ok().and_then(|m| marker_pack_size(&m)));
                match said {
                    Some(n) if n != len => bad(format!("the pack is {len} bytes and its marker says {n}: one of the two is stale, or the pack was cut short on the way")),
                    _ => Pack::open(f),
                }
            })
            .map(|mut p| {
                // what this pack does not hold is looked for in <pack>.gpk.more, fetched if a source is set, and listed
                let archive = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
                let mut more = pack.clone();
                more.push(".more");
                set_default_miss_list(dir.join("gpk-misses.txt"));
                p.unshown = unshown::of(dir, &archive).of_size(p.original_size);
                p.answer_every_read().keep_misses(archive, more.into())
            })
            .map(|p| {
                let p = Arc::new(p);
                open.push((pack, p.clone()));
                p
            }),
    )
}

/// Counts the streams packed again for plain reads, and says so at the 1st, 2nd, 4th, ...: each costs a level 12
/// compression, so an archive that shows up here often should keep those streams as they were (RAW).
fn say_rebuilt(bytes: usize, took: std::time::Duration) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static STREAMS: AtomicU64 = AtomicU64::new(0);
    static BYTES: AtomicU64 = AtomicU64::new(0);
    static MICROS: AtomicU64 = AtomicU64::new(0);
    let streams = STREAMS.fetch_add(1, Relaxed) + 1;
    let bytes = BYTES.fetch_add(bytes as u64, Relaxed) + bytes as u64;
    let micros = MICROS.fetch_add(took.as_micros() as u64, Relaxed) + took.as_micros() as u64;
    if streams.is_power_of_two() {
        tracing::info!(streams, bytes, ms = micros / 1000, "gpk: packed streams rebuilt for plain reads");
    }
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

/// How many texture levels the packs below `dir` leave out because the host never shows them (`"n never shown"` in
/// their markers, which `tools/gpk-pack/repack.py` writes). A request for one of those is answered with next to
/// nothing, so with such packs the host must not show them, whatever the settings say. The same goes for the streams
/// that are left unread by a list ([`unshown`]).
pub fn levels_left_out(dir: &std::path::Path) -> u64 {
    marked(dir, "\"n never shown\"") + unshown::total(dir)
}

/// The same for the levels of bump and mask maps above 256 texels (`"n data maps small"`): the host shows none of them
/// with `BAREMETAL_TEXTURE_DROP_TOP_MIP=3,retained`. A request for one is answered with the level below, blown up.
pub fn data_maps_left_out(dir: &std::path::Path) -> u64 {
    marked(dir, "\"n data maps small\"")
}

/// The sum of a number of the markers below `dir`.
fn marked(dir: &std::path::Path, key: &str) -> u64 {
    fn below(dir: &std::path::Path, key: &str, deep: u32) -> u64 {
        let Ok(files) = std::fs::read_dir(dir) else { return 0 };
        files.flatten().map(|f| {
            let path = f.path();
            match f.file_type() {
                Ok(t) if t.is_dir() && deep > 0 => below(&path, key, deep - 1),
                Ok(t) if t.is_file() && path.to_string_lossy().ends_with(".gpk.done") => {
                    std::fs::read(&path).ok().and_then(|m| marker_number(&m, key)).unwrap_or(0)
                }
                _ => 0,
            }
        }).sum()
    }
    below(dir, key, 8)
}

/// The number a marker has for `key` (with its quotes).
fn marker_number(marker: &[u8], key: &str) -> Option<u64> {
    let text = std::str::from_utf8(marker).ok()?;
    let rest = text[text.find(key)? + key.len()..].trim_start().strip_prefix(':')?.trim_start();
    rest[..rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len())].parse().ok()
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
    mod shared_tests {
        include!("gpk/shared_tests.rs");
    }
    mod view_tests {
        include!("gpk/view_tests.rs");
    }
    mod gap_tests {
        include!("gpk/gap_tests.rs");
    }
    mod clip_tests {
        include!("gpk/clip_tests.rs");
    }
    mod clip_edge_tests {
        include!("gpk/clip_edge_tests.rs");
    }
    mod payload_tests {
        include!("gpk/payload_tests.rs");
    }
    mod level_tests {
        include!("gpk/level_tests.rs");
    }

    #[test]
    fn levels_left_out_are_counted_from_the_markers() {
        let dir = std::env::temp_dir().join(format!("gpk-left-out-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("data/ttdb")).unwrap();
        let put = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
        put("levels.rpf.gpk.done", r#"{"pack": 5, "entries": 3}"#);
        put("b.rpf.gpk.done", "");
        assert_eq!(levels_left_out(&dir), 0);
        put("data/ttdb/a.ttpf.gpk.done", r#"{"original": 9, "n never shown": 5090, "n zstd": 3515}"#);
        put("data/ttdb/b.ttpf.gpk.done", r#"{"n never shown": 2}"#);
        put("data/ttdb/c.ttpf.gpk.done.prior-1", r#"{"n never shown": 100}"#);
        assert_eq!((levels_left_out(&dir), data_maps_left_out(&dir)), (5092, 0));
        put("data/ttdb/d.ttpf.gpk.done", r#"{"n never shown": 1, "n data maps small": 7}"#);
        assert_eq!((levels_left_out(&dir), data_maps_left_out(&dir)), (5093, 7));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(levels_left_out(&dir), 0);
    }

    #[test]
    fn a_stream_the_quick_decoder_refuses_is_left_to_the_other_one() {
        let data: Vec<u8> = (0..9_000u32).map(|i| (i * i >> 7) as u8).collect();
        let (z, d) = (miniz_oxide::deflate::compress_to_vec_zlib(&data, 6), miniz_oxide::deflate::compress_to_vec(&data, 6));
        let mut out = vec![0; data.len() + 5];
        for (zlib, stream) in [(true, &z), (false, &d)] {
            out.fill(0);
            assert_eq!(at_once_if(false, zlib, stream, &mut out), None);
            assert!(out.iter().all(|&b| b == 0), "off: untouched");
            assert_eq!(at_once_if(true, zlib, stream, &mut out), Some(data.len()));
            assert!(out[..data.len()] == data);
            assert_eq!(at_once_if(true, zlib, stream, &mut out[..100]), None, "no room");
            assert_eq!(at_once_if(true, !zlib, stream, &mut out), None, "the other kind");
        }
        let mut hurt = z.clone();
        let last = hurt.len() - 1;
        hurt[last] ^= 1;
        assert_eq!(at_once_if(true, true, &hurt, &mut out), None, "another checksum");
    }

    /// A page that is kept is not read again.
    #[test]
    fn pages_of_the_entry_table_are_kept_as_many_as_asked() {
        assert_eq!([None, Some("x"), Some("3"), Some(" 256 "), Some("99999")].map(pages_kept_of), [8, 8, 8, 256, 1024]);
        struct Counted(Vec<u8>, std::sync::atomic::AtomicUsize);
        impl Source for Counted {
            fn size(&self) -> std::io::Result<u64> {
                self.0.size()
            }
            fn read_at(&self, at: u64, out: &mut [u8]) -> std::io::Result<()> {
                self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.0.read_at(at, out)
            }
        }
        // 20 pages of rows of 1 byte each
        let n = 20 * PAGE_ROWS as u32;
        let mut f = Vec::new();
        f.extend(b"GPK2");
        f.extend(2u32.to_le_bytes());
        f.extend(u64::from(n).to_le_bytes());
        f.extend(n.to_le_bytes());
        f.extend(0u32.to_le_bytes());
        f.extend(48u64.to_le_bytes());
        f.extend((48 + 32 * u64::from(n)).to_le_bytes());
        f.extend(0u64.to_le_bytes());
        for i in 0..n {
            f.extend(u64::from(i).to_le_bytes());
            f.extend(1u32.to_le_bytes());
            f.extend(1u32.to_le_bytes());
            f.extend(48u64.to_le_bytes());
            f.extend(1u32.to_le_bytes());
            f.extend([RAW, 0, 0, 0]);
        }
        for (kept, reads) in [(8, 60), (19, 60), (20, 20)] {
            let mut p = Pack::open(Counted(f.clone(), 0.into())).unwrap();
            p.pages_kept = kept;
            let before = p.src.1.load(std::sync::atomic::Ordering::Relaxed);
            for at in (0..3).flat_map(|_| (0..20u64).map(|k| k * PAGE_ROWS as u64 + 5)) {
                assert_eq!(p.row_before(at).unwrap().unwrap().1.orig, at);
            }
            assert_eq!(p.src.1.load(std::sync::atomic::Ordering::Relaxed) - before, reads, "{kept} pages");
        }
    }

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

    /// One row of an entry table: (original size, decoded size, stored offset, stored size, codec, shift).
    type Row = (u32, u32, u64, u32, u8, u8);

    /// A pack in memory: `data` after the header (a row's stored offset counts from the pack's start, so the first
    /// byte of `data` is at 48), the rows, and a texture table if one is given.
    fn pack_of(data: &[u8], rows: &[Row], textures: Option<&[u8]>) -> Vec<u8> {
        let mut f = vec![0u8; 48];
        f.extend_from_slice(data);
        let et = f.len() as u64;
        let mut orig = 0u64;
        for &(osz, dsz, at, len, codec, shift) in rows {
            f.extend_from_slice(&orig.to_le_bytes());
            f.extend_from_slice(&osz.to_le_bytes());
            f.extend_from_slice(&dsz.to_le_bytes());
            f.extend_from_slice(&at.to_le_bytes());
            f.extend_from_slice(&len.to_le_bytes());
            f.extend_from_slice(&[codec, 0, shift, 0]);
            orig += osz as u64;
        }
        let bt = f.len() as u64;
        let tt = textures.map_or(0, |t| {
            f.extend_from_slice(t);
            bt
        });
        f[..4].copy_from_slice(b"GPK2");
        f[4..8].copy_from_slice(&2u32.to_le_bytes());
        f[8..16].copy_from_slice(&orig.to_le_bytes());
        f[16..20].copy_from_slice(&(rows.len() as u32).to_le_bytes());
        f[24..32].copy_from_slice(&et.to_le_bytes());
        f[32..40].copy_from_slice(&bt.to_le_bytes());
        f[40..48].copy_from_slice(&tt.to_le_bytes());
        f
    }

    /// The byte the test packs hold for an original offset.
    pub(super) fn byte_at(offset: u64) -> u8 {
        (offset.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56) as u8
    }

    fn step(seed: &mut u64) -> u64 {
        *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        *seed >> 33
    }

    /// Tests that set the budget of the shared store, one at a time.
    static BUDGET: Mutex<()> = Mutex::new(());

    fn kept_of(pack: u64) -> Vec<Key> {
        kept().items.keys().filter(|k| k.pack == pack).copied().collect()
    }

    /// The table is read a page at a time and only every 128th row's offset is in memory: every lookup and every
    /// read must give what the whole table gives, also across pages and at their edges.
    #[test]
    fn the_paged_table_answers_as_the_whole_table_does() {
        let mut seed = 7u64;
        let (mut rows, mut data, mut whole) = (Vec::<Row>::new(), Vec::new(), Vec::new());
        let mut orig = 0u64;
        for i in 0..1000usize {
            let size = 1 + (step(&mut seed) % 5000) as u32;
            let absent = i % 7 == 3;
            if absent {
                rows.push((size, 0, 0, 0, ABSENT, 0));
            } else {
                rows.push((size, 0, 48 + data.len() as u64, size, RAW, 0));
                data.extend((orig..orig + size as u64).map(byte_at));
            }
            whole.push((orig, size, absent));
            orig += size as u64;
        }
        let pack = Pack::open(pack_of(&data, &rows, None)).unwrap();
        assert_eq!(pack.original_size(), orig);
        assert_eq!(pack.entries().len(), 1000);
        assert_eq!(pack.firsts.len(), 8, "one offset in memory per {PAGE_ROWS} rows");
        let listed: Vec<(u64, u32)> = pack.entries().iter().map(|e| (e.orig, e.osz)).collect();
        assert_eq!(listed, whole.iter().map(|w| (w.0, w.1)).collect::<Vec<_>>());
        for (i, &(o, size, absent)) in whole.iter().enumerate() {
            let (k, e) = pack.entry_at(o).unwrap_or_else(|| panic!("row {i} not found at {o:#x}"));
            assert_eq!((k, e.orig, e.osz, e.codec), (i, o, size, if absent { ABSENT } else { RAW }));
            assert_eq!(pack.entries().get(i).map(|e| e.orig), Some(o));
            if size > 1 {
                assert!(pack.entry_at(o + 1).is_none(), "no entry starts inside row {i}");
            }
        }
        assert!(pack.entry_at(orig).is_none() && pack.entries().get(1000).is_none());
        // reads of every shape: inside a row, across rows, across pages of the table, up to the last byte
        for _ in 0..4000 {
            let at = step(&mut seed) % orig;
            let len = (1 + step(&mut seed) % 20_000).min(orig - at) as usize;
            let first = whole.partition_point(|w| w.0 <= at) - 1;
            let hole = whole[first..].iter().take_while(|w| w.0 < at + len as u64).find(|w| w.2).map(|w| w.0.max(at));
            let mut out = vec![0u8; len];
            match (pack.read_plain(at, &mut out), hole) {
                (Ok(true), None) => assert!(out.iter().enumerate().all(|(k, &b)| b == byte_at(at + k as u64)), "bytes at {at:#x} (+{len})"),
                (Err(Error::Absent { offset }), Some(h)) => assert_eq!(offset, h, "the first byte the pack does not hold, read at {at:#x} (+{len})"),
                (got, want) => panic!("read at {at:#x} (+{len}): {got:?}, absent at {want:?}"),
            }
        }
        assert!(matches!(pack.read_plain(orig, &mut [0u8; 1]), Err(Error::OutOfRange { .. })));
        assert!(matches!(pack.read_plain(orig - 1, &mut [0u8; 2]), Err(Error::OutOfRange { .. }) | Err(Error::Absent { .. })));
        // in memory: 8 offsets and at most PAGES_KEPT parsed pages, however many rows the table has
        assert!(pack.pages.lock().unwrap().len() <= PAGES_KEPT);
        assert!(pack.index_bytes() <= 8 * 8 + PAGES_KEPT * PAGE_ROWS * 32, "{} bytes", pack.index_bytes());
    }

    /// A table that does not tile the file is refused when the pack is opened, as before the table was paged.
    #[test]
    fn a_table_with_a_gap_is_refused() {
        let mut f = pack_of(&[0u8; 16], &(0..300).map(|_| (16, 0, 48, 16, RAW, 0)).collect::<Vec<Row>>(), None);
        let et = u64_at(&f, 24) as usize;
        f[et + 200 * 32..et + 200 * 32 + 8].copy_from_slice(&7u64.to_le_bytes());
        assert!(matches!(Pack::open(f), Err(Error::Format(m)) if m.contains("do not tile")));
        // and a table cut short of its rows is an error, not a panic
        let mut f = pack_of(&[0u8; 16], &(0..300).map(|_| (16, 0, 48, 16, RAW, 0)).collect::<Vec<Row>>(), None);
        f.truncate(et + 100 * 32);
        assert!(Pack::open(f).is_err());
    }

    /// The store of decoded data is one for all packs and bounded in bytes: reads give the same bytes with any
    /// budget, what is held never exceeds it, the least recently used chunk goes first, and a closed pack leaves
    /// nothing behind.
    #[test]
    fn malformed_chunk_geometry_cannot_shift_or_pad_plain_data() {
        let data = [1, 0, 0, 0, 42];
        for (decoded, at, length, shift) in [
            (1, 48, 5, 12), (5, 48, 5, 12), (4, 48, 5, 0), (4, 48, 5, 64),
            (4, 48, 3, 12), (4, 48, 5, 1), (4, u64::MAX, 5, 12),
        ] {
            let bytes = pack_of(&data, &[(4, decoded, at, length, CHUNKED, shift)], None);
            let p = Pack::open(bytes).unwrap();
            let mut target = [9u8; 4];
            assert!(matches!(p.read_plain(0, &mut target), Err(Error::Format(_))));
            assert_eq!(target, [9; 4]);
        }
        let mut bytes = pack_of(&data, &[(4, 1, 48, 5, CHUNKED, 12)], None);
        bytes[48 + data.len() + 29] = REPLACED;
        let p = Pack::open(bytes).unwrap();
        let mut target = [9u8; 4];
        assert!(!p.read_plain(0, &mut target).unwrap());
        assert_eq!(target, [42, 0, 0, 0]);
    }

    #[test]
    fn decoded_data_kept_stays_within_the_budget() {
        let _one = BUDGET.lock().unwrap_or_else(|e| e.into_inner());
        // six CHUNKED entries of ten 4 KB chunks each, stored uncompressed (method 0)
        const CHUNK: usize = 4096;
        let (mut rows, mut data) = (Vec::<Row>::new(), Vec::new());
        let mut orig = 0u64;
        for _ in 0..6 {
            let at = 48 + data.len() as u64;
            for _ in 0..10 {
                data.extend_from_slice(&(CHUNK as u32).to_le_bytes());
            }
            data.extend((orig..orig + 10 * CHUNK as u64).map(byte_at));
            rows.push((10 * CHUNK as u32, 10 * CHUNK as u32, at, (data.len() as u64 + 48 - at) as u32, CHUNKED, 12));
            orig += 10 * CHUNK as u64;
        }
        let pack = Pack::open(pack_of(&data, &rows, None)).unwrap();
        let read_all = |pack: &Pack<Vec<u8>>| {
            let mut seed = 99u64;
            for _ in 0..600 {
                let at = step(&mut seed) % orig;
                let len = (1 + step(&mut seed) % 9000).min(orig - at) as usize;
                let mut out = vec![0u8; len];
                assert!(pack.read_plain(at, &mut out).unwrap());
                assert!(out.iter().enumerate().all(|(k, &b)| b == byte_at(at + k as u64)), "bytes at {at:#x} (+{len})");
                let held = cache_use();
                assert!(held.bytes <= held.budget, "{held:?}");
            }
        };
        set_cache_budget(5 * CHUNK);
        read_all(&pack);
        let mine = kept_of(pack.id);
        assert!(!mine.is_empty() && mine.len() <= 5, "{} chunks kept with room for five", mine.len());
        // least recently used first: with room for two, A B A C leaves A and C
        set_cache_budget(0);
        set_cache_budget(2 * CHUNK);
        let chunk = |k: u64| Key { pack: pack.id, kind: Kind::Chunk, a: 0, b: k };
        for k in [0u64, 1, 0, 2] {
            pack.read_plain(k * CHUNK as u64, &mut [0u8; 1]).unwrap();
        }
        let mine = kept_of(pack.id);
        assert!(mine.contains(&chunk(0)) && mine.contains(&chunk(2)) && !mine.contains(&chunk(1)), "{mine:?}");
        // nothing kept at all: the same bytes, decoded every time
        set_cache_budget(0);
        read_all(&pack);
        assert!(kept_of(pack.id).is_empty());
        // a buffer larger than the whole budget is not kept, and does not push the others out
        set_cache_budget(CHUNK + CHUNK / 2);
        pack.read_plain(0, &mut [0u8; 1]).unwrap();
        keep(Key { pack: pack.id, kind: Kind::Run, a: 0, b: 0 }, &Arc::new(vec![0u8; 2 * CHUNK]));
        assert_eq!(kept_of(pack.id), vec![chunk(0)]);
        // a closed pack's buffers leave the store
        set_cache_budget(CACHE_DEFAULT);
        read_all(&pack);
        let id = pack.id;
        assert!(!kept_of(id).is_empty());
        drop(pack);
        assert!(kept_of(id).is_empty());
        // and the store's count is what it holds (other tests' packs use it at the same time)
        let k = kept();
        assert_eq!(k.bytes, k.items.values().map(|(_, v)| v.len()).sum::<usize>());
        assert_eq!(k.order.len(), k.items.len());
    }

    /// The texture table stays in the pack: the walk at opening keeps each row's place and the dropped streams
    /// (sorted, a stream's page counted from its texture's run), and a row reads back whole.
    #[test]
    fn the_texture_table_is_read_from_the_pack() {
        let u = |v: u32| v.to_le_bytes();
        let mut t = Vec::new();
        t.extend_from_slice(b"TEX2");
        t.extend(u(3));
        // texture 0: level 1 in two streams, top level dropped as three streams
        for v in [2048u32, 1024, 1, 12, 98, 0x105, 500, 700, 2, 3] {
            t.extend(u(v));
        }
        for (off, page, size, codec) in [(0x9000u64, 500u32, 0x4000u32, 8u32), (0xA000, 504, 0x2000, 5)] {
            t.extend(off.to_le_bytes());
            t.extend(u(page));
            t.extend(u(size));
            t.extend(u(codec));
        }
        for (off, page) in [(0x30000u64, 600u32), (0x10000, 520), (0x20000, 560)] {
            t.extend(off.to_le_bytes());
            t.extend(u(page));
        }
        // texture 1: a single level with a half copy, one dropped stream
        for v in [1024u32, 1024, 1, 1, 71, 0x10a, 2000, 128, 0, 1] {
            t.extend(u(v));
        }
        t.extend(0x1234u64.to_le_bytes());
        t.extend(u(777));
        t.extend(u(65536));
        t.extend(0x50000u64.to_le_bytes());
        t.extend(u(2000));
        // texture 2 names a stream texture 0 named too (the later row counts) and one before its own run
        for v in [512u32, 512, 1, 10, 77, 0x105, 3000, 64, 1, 2] {
            t.extend(u(v));
        }
        t.extend(0xB000u64.to_le_bytes());
        t.extend(u(3000));
        t.extend(u(0x1000));
        t.extend(u(8));
        for (off, page) in [(0x20000u64, 3010u32), (0x60000, 2999)] {
            t.extend(off.to_le_bytes());
            t.extend(u(page));
        }
        let pack = Pack::open(pack_of(&[0u8; 16], &[(0x70000, 0, 0, 0, ABSENT, 0)], Some(&t))).unwrap();
        assert_eq!(pack.texture_count(), 3);
        assert_eq!(pack.dropped, vec![(0x10000, 0, 20), (0x20000, 2, 10), (0x30000, 0, 100), (0x50000, 1, 0), (0x60000, 2, u32::MAX)]);
        let a = pack.texture(0).unwrap();
        assert_eq!((a.width, a.height, a.depth, a.mips, a.format, a.layout, a.base, a.run_pages), (2048, 1024, 1, 12, 98, 0x105, 500, 700));
        assert_eq!(a.level1, vec![(0x9000, 500, 0x4000, 8), (0xA000, 504, 0x2000, 5)]);
        assert!(a.half.is_none());
        let b = pack.texture(1).unwrap();
        assert_eq!((b.width, b.format, b.base, b.half, b.level1.len()), (1024, 71, 2000, Some((0x1234, 777, 65536)), 0));
        let c = pack.texture(2).unwrap();
        assert_eq!((c.width, c.base, c.level1.clone()), (512, 3000, vec![(0xB000, 3000, 0x1000, 8)]));
        assert!(pack.texture(3).is_err());
        // a table cut short is refused when the pack is opened
        let mut f = pack_of(&[0u8; 16], &[(0x70000, 0, 0, 0, ABSENT, 0)], Some(&t));
        f.truncate(f.len() - 5);
        assert!(matches!(Pack::open(f), Err(Error::Format(m)) if m.contains("past the end")));
    }

    /// The test's miss source: the original file of every archive is `byte_at` of the offset, unless an image
    /// was given for the archive. Counts what it was asked, and can be told to come up short or to be slow, to
    /// answer that it has no such bytes (`gone`), and to fail as a link does: every call (`fail`), the next few
    /// (`fail_next`), or those for bytes from an offset on (`fail_from`).
    struct Origin {
        asked: Mutex<Vec<(String, u64, u32)>>,
        images: Mutex<HashMap<String, Vec<u8>>>,
        fail: std::sync::atomic::AtomicBool,
        fail_next: std::sync::atomic::AtomicU64,
        fail_from: std::sync::atomic::AtomicU64,
        gone: std::sync::atomic::AtomicBool,
        short: std::sync::atomic::AtomicBool,
        slow_ms: std::sync::atomic::AtomicU64,
    }

    static ORIGIN: OnceLock<Origin> = OnceLock::new();

    fn origin() -> &'static Origin {
        ORIGIN.get_or_init(|| Origin { asked: Mutex::new(Vec::new()), images: Mutex::new(HashMap::new()), fail: false.into(), fail_next: 0.into(), fail_from: u64::MAX.into(), gone: false.into(), short: false.into(), slow_ms: 0.into() })
    }

    struct FromOrigin;

    impl MissSource for FromOrigin {
        fn fetch(&self, archive: &str, offset: u64, len: u32) -> std::io::Result<Vec<u8>> {
            use std::sync::atomic::Ordering::Relaxed;
            let o = origin();
            o.asked.lock().unwrap().push((archive.to_string(), offset, len));
            std::thread::sleep(std::time::Duration::from_millis(o.slow_ms.load(Relaxed)));
            if o.gone.load(Relaxed) {
                return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "the PC has no such file"));
            }
            if o.fail.load(Relaxed) || offset >= o.fail_from.load(Relaxed) || o.fail_next.fetch_update(Relaxed, Relaxed, |n| n.checked_sub(1)).is_ok() {
                return Err(std::io::Error::other("the link is down"));
            }
            let len = len as usize - o.short.load(Relaxed) as usize;
            Ok(match o.images.lock().unwrap().get(archive) {
                Some(image) => image[offset as usize..offset as usize + len].to_vec(),
                None => (offset..offset + len as u64).map(byte_at).collect(),
            })
        }
    }

    /// What the source was asked for `archive`, in order.
    fn asked(archive: &str) -> Vec<(u64, u32)> {
        origin().asked.lock().unwrap().iter().filter(|a| a.0 == archive).map(|a| (a.1, a.2)).collect()
    }

    /// Tests that set the miss source or the miss list, one at a time; each gets its own folder.
    pub(super) static MISSES: Mutex<()> = Mutex::new(());

    pub(super) fn scratch(name: &str) -> std::path::PathBuf {
        // of this thread's own: tests run side by side, and two that take the same name would clear each other's files
        let dir = std::env::temp_dir().join(format!("gpk-test-{}-{:?}-{name}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A sparse pack: RAW [0, 10000), ABSENT [10000, 110000), RAW [110000, 115000), ABSENT [115000, 165000), a
    /// DROPPED entry [165000, 166000) and a packed stream (XZ) [166000, 167000); what it holds is `byte_at`.
    pub(super) fn sparse() -> Vec<u8> {
        let data: Vec<u8> = (0..10_000u64).chain(110_000..115_000).map(byte_at).collect();
        pack_of(&data, &[(10_000, 0, 48, 10_000, RAW, 0), (100_000, 0, 0, 0, ABSENT, 0), (5_000, 0, 48 + 10_000, 5_000, RAW, 0), (50_000, 0, 0, 0, ABSENT, 0), (1_000, 4096, 0, 0, DROPPED, 0), (1_000, 4096, 48, 64, XZ, 0)], None)
    }

    fn reads_right(pack: &Pack<Vec<u8>>, at: u64, len: usize) {
        let mut out = vec![0u8; len];
        assert!(pack.read_plain(at, &mut out).unwrap_or_else(|e| panic!("read at {at} (+{len}): {e}")), "exact");
        assert!(out.iter().enumerate().all(|(k, &b)| b == byte_at(at + k as u64)), "bytes at {at} (+{len})");
    }

    /// A read of a range the sparse pack does not hold is fetched from the source (rounded out to pages, never
    /// past the absent entry), served, kept in the overlay and listed; the overlay answers afterwards, also in
    /// a later run and without a source.
    #[test]
    fn a_miss_is_fetched_kept_and_listed() {
        let _one = MISSES.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("fetch");
        let (more, list, name) = (dir.join("a.rpf.gpk.more"), dir.join("misses.txt"), "pack/fetch/a.rpf");
        set_miss_list(list.clone());
        clear_miss_source();
        let open = || Pack::open(sparse()).unwrap().keep_misses(name, more.clone());
        let pack = open();
        let before = miss_use();
        // no source: refused as before, and listed
        assert!(matches!(pack.read_plain(20_000, &mut [0u8; 100]), Err(Error::Absent { offset: 20_000 })));
        assert!(matches!(pack.zlib_request(20_000, 100, &mut [0u8; 400]), Err(Error::Absent { offset: 20_000 })));
        assert_eq!(miss_use().refused, before.refused + 2);
        set_miss_source(Box::new(FromOrigin));
        // the read's pages are asked for; the same bytes are never asked for twice
        reads_right(&pack, 20_000, 100);
        assert_eq!(asked(name), [(16_384, 4_096)]);
        reads_right(&pack, 20_000, 100);
        reads_right(&pack, 16_384, 4_096);
        assert_eq!(asked(name).len(), 1);
        // a 16-byte header at the start of the absent range, then the table behind it: the first fetch starts at
        // the range's start, not at the page below it (those bytes are the pack's)
        reads_right(&pack, 10_000, 16);
        assert_eq!(asked(name)[1..], [(10_000, 2_288)]);
        reads_right(&pack, 10_000, 2_288);
        assert_eq!(asked(name).len(), 2);
        reads_right(&pack, 10_000, 2_848);
        assert_eq!(asked(name)[2..], [(12_288, 4_096)]);
        // across the pack's own data and the overlay: nothing asked
        reads_right(&pack, 9_990, 40);
        assert_eq!(asked(name).len(), 3);
        // the end of the absent range: never past it
        reads_right(&pack, 109_990, 5_000);
        assert_eq!(asked(name)[3..], [(106_496, 3_504)]);
        // a read with part of it here already asks for the rest in one piece
        reads_right(&pack, 15_000, 15_000);
        assert_eq!(asked(name)[4..], [(20_480, 12_288)]);
        // the other absent range is its own
        reads_right(&pack, 115_000, 50_000);
        assert_eq!(asked(name)[5..], [(115_000, 50_000)]);
        let now = miss_use();
        assert_eq!((now.fetches - before.fetches, now.fetched_bytes - before.fetched_bytes, now.failures), (6, 4_096 + 2_288 + 4_096 + 3_504 + 12_288 + 50_000, before.failures));
        assert!(now.from_overlay > before.from_overlay);
        // without a source a plain read of a packed stream is refused as it always was
        clear_miss_source();
        assert!(matches!(pack.read_plain(166_000, &mut [0u8; 10]), Err(Error::NeedsDeflater { offset: 166_000 })));
        set_miss_source(Box::new(FromOrigin));
        // entries the pack holds in another form never reach the source or the overlay
        assert!(matches!(pack.read_plain(165_000, &mut [0u8; 10]), Err(Error::NoOriginal { .. })));
        assert!(matches!(pack.read_plain(164_990, &mut [0u8; 20]), Err(Error::NoOriginal { .. })));
        assert_eq!(asked(name).len(), 6);
        // a packed stream read plain, and no compressor: its original bytes are fetched, cut to the stream
        reads_right(&pack, 166_100, 50);
        assert_eq!(asked(name)[6..], [(166_000, 1_000)]);
        reads_right(&pack, 166_000, 1_000);
        assert_eq!(asked(name).len(), 7);
        // ... but not when the stream is LOSSY: there are no original bytes for it, and the source is not asked
        let mut lossy = sparse();
        let table = u64_at(&lossy, 24) as usize;
        lossy[table + 5 * 32 + 29] = LOSSY;
        let lossy = Pack::open(lossy).unwrap().keep_misses("pack/fetch/lossy.rpf", dir.join("lossy.rpf.gpk.more"));
        assert!(matches!(lossy.read_plain(166_100, &mut [0u8; 50]), Err(Error::NoOriginal { offset: 166_000 })));
        assert!(asked("pack/fetch/lossy.rpf").is_empty());
        drop(lossy);
        // a later run, and no source: what was fetched is served, what was not is refused
        drop(pack);
        clear_miss_source();
        let pack = open();
        reads_right(&pack, 20_000, 100);
        reads_right(&pack, 9_000, 23_000);
        reads_right(&pack, 114_000, 51_000);
        reads_right(&pack, 166_500, 500);
        assert!(matches!(pack.read_plain(40_000, &mut [0u8; 8]), Err(Error::Absent { offset: 40_000 })));
        assert_eq!(asked(name).len(), 7);
        // the list: the reads of absent ranges as the title asked them, each once a run per outcome
        flush_miss_list();
        // The list is the process's: a test running beside this one writes its misses there too.
        let lines: Vec<Vec<String>> = std::fs::read_to_string(&list).unwrap().lines().map(|l| l.split(' ').map(str::to_string).collect()).filter(|l: &Vec<String>| l[1].starts_with("pack/fetch/")).collect();
        let short: Vec<String> = lines.iter().map(|l| format!("{} {} {} {} {} {}", l[0], l[1], l[2], l[3], l[5], l[6])).collect();
        assert_eq!(
            short,
            [
                "M pack/fetch/a.rpf 20000 100 absent 0",
                "M pack/fetch/a.rpf 20000 100 fetched 4096",
                "M pack/fetch/a.rpf 20000 100 kept 0",
                "M pack/fetch/a.rpf 16384 4096 kept 0",
                "M pack/fetch/a.rpf 10000 16 fetched 2288",
                "M pack/fetch/a.rpf 10000 2288 kept 0",
                "M pack/fetch/a.rpf 10000 2848 fetched 4096",
                "M pack/fetch/a.rpf 10000 30 kept 0",
                "M pack/fetch/a.rpf 109990 10 fetched 3504",
                "M pack/fetch/a.rpf 15000 15000 fetched 12288",
                "M pack/fetch/a.rpf 115000 50000 fetched 50000",
                // (the packed stream read plain without a source: refused, and listed so that the next pack
                // build keeps the stream as the title's file has it)
                "M pack/fetch/a.rpf 166000 10 absent 0",
                "M pack/fetch/a.rpf 164990 10 kept 0",
                "M pack/fetch/a.rpf 166100 50 fetched 1000",
                "M pack/fetch/a.rpf 166000 1000 kept 0",
                // the later run lists what it read again (the list is the union the next pack is built from)
                "M pack/fetch/a.rpf 20000 100 kept 0",
                "M pack/fetch/a.rpf 10000 22000 kept 0",
                "M pack/fetch/a.rpf 115000 50000 kept 0",
                "M pack/fetch/a.rpf 166500 500 kept 0",
                "M pack/fetch/a.rpf 40000 8 absent 0",
            ]
        );
        assert!(lines.iter().all(|l| l.len() == 8 && l[4].parse::<u64>().is_ok() && l[7].parse::<u64>().is_ok()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn offline_supplement_preserves_both_earlier_sources() {
        let _one = MISSES.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("supplement");
        let path = dir.join("s.gpk.more");
        let add = path.with_extension("add");
        let extra = path.with_extension("extra");
        let open = |local| {
            let mut pack = Pack::open(sparse()).unwrap().keep_misses("supplement", path.clone());
            pack.more.as_mut().unwrap().local_only = local;
            pack
        };
        let data = |i| (i..i + 100).map(byte_at).collect::<Vec<_>>();
        let records = [(20_000, vec![77; 100]), (20_100, vec![88; 100]), (20_200, data(20_200))];
        let mut third = overlay_of(167_000, &records);
        std::fs::write(&extra, &third).unwrap();
        reads_right(&open(true), 20_200, 100);
        assert!(!path.exists());
        std::fs::write(&add, overlay_of(167_000, &[(20_000, data(20_000))])).unwrap();
        std::fs::write(&path, overlay_of(167_000, &[(20_100, data(20_100))])).unwrap();
        reads_right(&open(true), 20_000, 300);
        assert_eq!(std::fs::read(&extra).unwrap(), third);
        let online = open(false);
        let m = online.more.as_ref().unwrap();
        let mut st = m.state.lock().unwrap();
        m.load(&mut st, 167_000);
        assert!(st.extra.is_none());
        assert_eq!(st.pieces.len(), 2);
        drop(st);
        drop(online);
        *third.last_mut().unwrap() ^= 1;
        std::fs::write(&extra, &third).unwrap();
        assert!(matches!(open(true).read_plain(20_200, &mut [0; 1]), Err(Error::Absent { .. })));
        reads_right(&open(true), 20_000, 200);
        assert_eq!(std::fs::read(&extra).unwrap(), third);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn local_fetch_edges_require_checksum_and_agreement_with_every_earlier_piece() {
        let _one = MISSES.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("edges");
        let more = dir.join("local.gpk.more");
        let add = more.with_extension("add");
        let data = |a, n| (a..a + n).map(byte_at).collect::<Vec<_>>();
        let open = |local| {
            let mut p = Pack::open(sparse()).unwrap().keep_misses("edges", more.clone());
            p.more.as_mut().unwrap().local_only = local;
            p
        };
        let base = 20_000;
        let fetched = overlay_of(167_000, &[(base, data(base, 4096))]);
        let earlier = overlay_of(167_000, &[
            (base + 200, data(base + 200, 500)), (base + 3000, data(base + 3000, 1100)),
        ]);
        std::fs::write(&more, &fetched).unwrap();
        std::fs::write(&add, &earlier).unwrap();
        reads_right(&open(true), base, 4100);
        assert_eq!(std::fs::read(&more).unwrap(), fetched);
        assert_eq!(std::fs::read(&add).unwrap(), earlier);
        let online = open(false);
        let overlay = online.more.as_ref().unwrap();
        let mut st = overlay.state.lock().unwrap();
        overlay.load(&mut st, 167_000);
        assert!(st.pieces.iter().all(|p| p.source == OverlayFile::Add));
        drop(st);
        drop(online);

        let rejected = || {
            let p = open(true);
            assert!(matches!(p.read_plain(base, &mut [0; 10]), Err(Error::Absent { .. })));
            assert!(matches!(p.read_plain(base + 1000, &mut [0; 10]), Err(Error::Absent { .. })));
            reads_right(&p, base + 200, 500);
        };
        let mut different = data(base, 4096);
        different[3017] ^= 1;
        std::fs::write(&more, overlay_of(167_000, &[(base, different)])).unwrap();
        rejected(); // the second overlap disagrees despite valid checksums
        let mut bad_fetch = fetched.clone();
        *bad_fetch.last_mut().unwrap() ^= 1;
        std::fs::write(&more, bad_fetch).unwrap();
        rejected();
        let mut bad_add = earlier.clone();
        *bad_add.last_mut().unwrap() ^= 1;
        std::fs::write(&more, &fetched).unwrap();
        std::fs::write(&add, bad_add).unwrap();
        rejected(); // damaged outside the shared interval
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn local_edges_do_not_displace_a_supplement_and_recheck_on_first_read() {
        let _one = MISSES.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("edges-priority");
        let path = dir.join("local.gpk.more");
        let extra = path.with_extension("extra");
        let open = || {
            let mut p = Pack::open(sparse()).unwrap().keep_misses("edges", path.clone());
            p.more.as_mut().unwrap().local_only = true;
            p
        };
        let fetch = overlay_of(167_000, &[(20_000, (20_000..28_192).map(byte_at).collect())]);
        let add = overlay_of(167_000, &[(22_000, (22_000..25_000).map(byte_at).collect())]);
        std::fs::write(&path, &fetch).unwrap();
        std::fs::write(path.with_extension("add"), &add).unwrap();
        let p = open();
        reads_right(&p, 20_000, 5000);
        let mut changed = fetch.clone();
        *changed.last_mut().unwrap() ^= 1;
        std::fs::write(&path, changed).unwrap();
        assert!(matches!(p.read_plain(25_000, &mut [0; 1]), Err(Error::Absent { .. })));
        drop(p);
        std::fs::write(&path, &fetch).unwrap();
        let third = overlay_of(167_000, &[(25_000, vec![23; 3192])]);
        std::fs::write(&extra, &third).unwrap();
        let p = open();
        let mut data = [0; 4];
        assert!(p.read_plain(25_000, &mut data).unwrap());
        assert_eq!(data, [23; 4]);
        assert!(matches!(p.read_plain(20_000, &mut data), Err(Error::Absent { .. })));
        assert_eq!(std::fs::read(&extra).unwrap(), third);
        drop(p);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn offline_plain_reads_use_only_checked_original_bytes_of_rebuilt_streams() {
        let _one = MISSES.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("offline-original");
        let path = dir.join("s.gpk.more");
        let name = "offline-original";
        let open = |local| {
            let mut bytes = sparse();
            let table = u64_at(&bytes, 24) as usize;
            bytes[table + 5 * 32 + 29] |= LOSSY;
            let mut pack = Pack::open(bytes).unwrap().keep_misses(name, path.clone());
            pack.more.as_mut().unwrap().local_only = local;
            pack
        };
        let data: Vec<u8> = (165_900..166_100).map(byte_at).collect();
        let mut overlay = overlay_of(167_000, &[(165_900, data)]);
        std::fs::write(&path, &overlay).unwrap();
        set_miss_source(Box::new(FromOrigin));
        // A plain read crossing from DROPPED into lossy XZ. Neither can be recompressed.
        reads_right(&open(true), 165_900, 200);
        assert!(matches!(open(false).read_plain(165_900, &mut [0; 200]), Err(Error::NoOriginal { .. })));
        assert!(matches!(open(true).read_plain(165_899, &mut [0; 201]), Err(Error::NoOriginal { .. })));
        assert!(matches!(open(true).read_plain(166_100, &mut [0; 1]), Err(Error::NoOriginal { .. })));
        *overlay.last_mut().unwrap() ^= 1;
        std::fs::write(&path, &overlay).unwrap();
        assert!(matches!(open(true).read_plain(165_950, &mut [0; 1]), Err(Error::NoOriginal { .. })));
        assert!(asked(name).is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), overlay);
        clear_miss_source();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn offline_overlays_never_fetch_create_or_repair() {
        use std::io::Write;
        let _one = MISSES.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("local");
        let (more, name) = (dir.join("only.gpk.more"), "only.gpk");
        set_miss_list(dir.join("misses.txt"));
        // A source deliberately stays registered throughout this test.
        set_miss_source(Box::new(FromOrigin));
        let open = |local_only: bool| {
            let mut p = Pack::open(sparse()).unwrap().keep_misses(name, more.clone());
            p.more.as_mut().unwrap().local_only = local_only;
            p
        };
        let missing = |p: &Pack<Vec<u8>>| assert!(matches!(p.read_plain(70_000, &mut [0; 8]), Err(Error::Absent { offset: 70_000 })));
        missing(&open(true));
        assert!(!more.exists());
        reads_right(&open(false), 20_000, 100);
        std::fs::rename(&more, more.with_extension("add")).unwrap();
        reads_right(&open(true), 20_000, 100);
        assert!(!more.exists());
        reads_right(&open(false), 50_000, 100);
        std::fs::OpenOptions::new().append(true).open(&more).unwrap().write_all(b"torn").unwrap();
        let before = std::fs::read(&more).unwrap();
        let p = open(true);
        reads_right(&p, 20_000, 100);
        reads_right(&p, 50_000, 100);
        missing(&p);
        drop(p);
        assert_eq!(std::fs::read(&more).unwrap(), before);
        std::fs::write(&more, b"another archive").unwrap();
        missing(&open(true));
        assert_eq!(std::fs::read(&more).unwrap(), b"another archive");
        assert_eq!(asked(name), [(16_384, 4096), (49_152, 4096)]);
        clear_miss_source();
        flush_miss_list();
        let notes = std::fs::read_to_string(dir.join("misses.txt")).unwrap();
        assert!(notes.contains(" absent "));
        assert!(!notes.contains(" kept "));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The overlay survives what can happen to it: a torn last record is cut off, a record whose data went bad is
    /// fetched again, a record over data the pack holds is never read, a source that answers that it has no such
    /// bytes fails the read and leaves the overlay as it was, and an overlay of another archive is started over.
    #[test]
    fn the_overlay_is_not_trusted_blindly() {
        use std::io::Write;
        use std::sync::atomic::Ordering::Relaxed;
        let _one = MISSES.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("overlay");
        let (more, name) = (dir.join("b.rpf.gpk.more"), "b.rpf");
        set_miss_list(dir.join("misses.txt"));
        set_miss_source(Box::new(FromOrigin));
        let open = || Pack::open(sparse()).unwrap().keep_misses(name, more.clone());
        let pack = open();
        reads_right(&pack, 20_000, 100);
        reads_right(&pack, 50_000, 100);
        drop(pack);
        let whole = std::fs::metadata(&more).unwrap().len();
        assert_eq!(whole, 16 + 2 * (24 + 4_096));
        // a write that stopped half way: a head that promises 5,000 bytes and 100 of them
        let mut torn = Vec::new();
        torn.extend_from_slice(b"MORE");
        torn.extend_from_slice(&5_000u32.to_le_bytes());
        torn.extend_from_slice(&60_000u64.to_le_bytes());
        torn.extend_from_slice(&0u32.to_le_bytes());
        let head_crc = crc32(&torn);
        torn.extend_from_slice(&head_crc.to_le_bytes());
        torn.extend_from_slice(&[0xEE; 100]);
        std::fs::OpenOptions::new().append(true).open(&more).unwrap().write_all(&torn).unwrap();
        let pack = open();
        reads_right(&pack, 20_000, 100);
        reads_right(&pack, 50_000, 100);
        assert_eq!(asked(name).len(), 2, "the whole records are still served");
        assert_eq!(std::fs::metadata(&more).unwrap().len(), whole, "the torn record is cut off");
        reads_right(&pack, 60_000, 100);
        assert_eq!(asked(name)[2..], [(57_344, 4_096)], "and its range is fetched like any other");
        drop(pack);
        // a record whose data changed on the way: found by its check when first served, fetched again
        let mut bytes = std::fs::read(&more).unwrap();
        bytes[16 + 24 + 7] ^= 0x40;
        // and a record that is whole and well formed but lies over data the pack holds, with other bytes
        let mut over = Vec::new();
        over.extend_from_slice(b"MORE");
        over.extend_from_slice(&50u32.to_le_bytes());
        over.extend_from_slice(&100u64.to_le_bytes());
        over.extend_from_slice(&crc32(&[0xEE; 50]).to_le_bytes());
        let head_crc = crc32(&over);
        over.extend_from_slice(&head_crc.to_le_bytes());
        over.extend_from_slice(&[0xEE; 50]);
        bytes.extend_from_slice(&over);
        std::fs::write(&more, &bytes).unwrap();
        let pack = open();
        reads_right(&pack, 100, 50);
        reads_right(&pack, 50_000, 100);
        assert_eq!(asked(name).len(), 3);
        reads_right(&pack, 20_000, 100);
        assert_eq!(asked(name)[3..], [(16_384, 4_096)], "the damaged range is asked for again");
        reads_right(&pack, 20_000, 100);
        assert_eq!(asked(name).len(), 4);
        // a source that answers that it has no such bytes, or gives fewer bytes than asked: the read fails and
        // nothing is kept
        let size = std::fs::metadata(&more).unwrap().len();
        let failures = miss_use().failures;
        origin().gone.store(true, Relaxed);
        assert!(matches!(pack.read_plain(70_000, &mut [0u8; 10]), Err(Error::Fetch { offset: 69_632, why }) if why.contains("the PC has no such file")));
        origin().gone.store(false, Relaxed);
        origin().short.store(true, Relaxed);
        assert!(matches!(pack.read_plain(70_000, &mut [0u8; 10]), Err(Error::Fetch { why, .. }) if why.contains("4095 bytes came for the 4096 asked")));
        origin().short.store(false, Relaxed);
        assert_eq!((std::fs::metadata(&more).unwrap().len(), miss_use().failures), (size, failures + 2));
        reads_right(&pack, 70_000, 10);
        drop(pack);
        // the same file beside a pack of another archive (another original size): started over, nothing served from it
        let other = pack_of(&[], &[(100_000, 0, 0, 0, ABSENT, 0)], None);
        let pack = Pack::open(other).unwrap().keep_misses("c.rpf", more.clone());
        reads_right(&pack, 20_000, 100);
        assert_eq!(asked("c.rpf"), [(16_384, 4_096)]);
        assert_eq!(std::fs::metadata(&more).unwrap().len(), 16 + 24 + 4_096);
        clear_miss_source();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Threads that miss the same bytes at the same time fetch them once; a zlib request on a range the pack
    /// does not hold is the fetched stream, inflated.
    #[test]
    fn concurrent_misses_and_zlib_requests() {
        use std::sync::atomic::Ordering::Relaxed;
        let _one = MISSES.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("threads");
        set_miss_list(dir.join("misses.txt"));
        set_miss_source(Box::new(FromOrigin));
        let pack = Arc::new(Pack::open(sparse()).unwrap().keep_misses("d.rpf", dir.join("d.rpf.gpk.more")));
        origin().slow_ms.store(150, Relaxed);
        let threads: Vec<_> = (0..6u64)
            .map(|k| {
                let pack = pack.clone();
                // four threads on the same page, two on pages of their own
                std::thread::spawn(move || reads_right(&pack, if k < 4 { 30_000 + k * 100 } else { 60_000 + k * 8_192 }, 500))
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        origin().slow_ms.store(0, Relaxed);
        let mut got = asked("d.rpf");
        got.sort_unstable();
        assert_eq!(got, [(28_672, 4_096), (90_112, 4_096), (98_304, 4_096)]);
        // a stream the pack does not hold, asked for as a DirectStorage zlib request
        let plain: Vec<u8> = (0..5_000u32).map(|k| (k / 7) as u8).collect();
        let stream = miniz_oxide::deflate::compress_to_vec_zlib(&plain, 6);
        let mut image: Vec<u8> = (0..167_000u64).map(byte_at).collect();
        image[130_000..130_000 + stream.len()].copy_from_slice(&stream);
        origin().images.lock().unwrap().insert("e.rpf".into(), image);
        let pack = Pack::open(sparse()).unwrap().keep_misses("e.rpf", dir.join("e.rpf.gpk.more"));
        let mut out = vec![0u8; plain.len()];
        assert_eq!(pack.zlib_request(130_000, stream.len() as u32, &mut out).unwrap(), plain.len());
        assert_eq!(out, plain);
        // the same request at the first byte of the absent entry (where a stream of a pack's table would start)
        let at = 115_000;
        origin().images.lock().unwrap().get_mut("e.rpf").unwrap()[at..at + stream.len()].copy_from_slice(&stream);
        let pack = Pack::open(sparse()).unwrap().keep_misses("e.rpf", dir.join("e2.rpf.gpk.more"));
        out.fill(0);
        assert_eq!(pack.zlib_request(at as u64, stream.len() as u32, &mut out).unwrap(), plain.len());
        assert_eq!(out, plain);
        clear_miss_source();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Waits until `n` reads wait for the source (the tests' reads run on threads of their own).
    fn until_waiting(n: usize) {
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while waiting().map_or(0, |w| w.0) != n {
            assert!(std::time::Instant::now() < limit, "{n} reads should wait: {:?}", waiting());
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// A fetch that fails on the link never fails the read: it is asked again until it arrives, the read is
    /// counted as waiting meanwhile, and the bytes are right. Only the source's own answer that it has no such
    /// bytes fails a read, at once; and a source that is taken away ends the wait.
    #[test]
    fn a_read_waits_for_the_link_and_fails_only_on_the_sources_answer() {
        use std::sync::atomic::Ordering::Relaxed;
        let _one = MISSES.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("wait");
        let (list, name) = (dir.join("misses.txt"), "w.rpf");
        set_miss_list(list.clone());
        set_miss_source(Box::new(FromOrigin));
        let pack = Arc::new(Pack::open(sparse()).unwrap().keep_misses(name, dir.join("w.rpf.gpk.more")));
        let before = miss_use();
        // three calls fail on the link and the fourth answers: the read does not fail
        origin().fail_next.store(3, Relaxed);
        reads_right(&pack, 20_000, 100);
        assert_eq!(asked(name), [(16_384, 4_096); 4]);
        let now = miss_use();
        assert_eq!((now.retries - before.retries, now.fetches - before.fetches, now.failures), (3, 1, before.failures));
        assert_eq!((waiting(), waiting_line()), (None, None));
        // a link that stays down: the reads stay pending for as long as it does. Two of the three need the same
        // page: one fetches it and the other waits for that fetch, and all three are counted
        origin().fail.store(true, Relaxed);
        let readers: Vec<_> = [50_000u64, 50_100, 60_000]
            .into_iter()
            .map(|at| {
                let pack = pack.clone();
                std::thread::spawn(move || reads_right(&pack, at, 100))
            })
            .collect();
        until_waiting(3);
        let line = waiting_line().unwrap();
        assert!(line.starts_with("waiting for the PC: 3 reads, ") && line.ends_with(" s"), "{line}");
        std::thread::sleep(std::time::Duration::from_millis(700));
        assert!(readers.iter().all(|r| !r.is_finished()), "no read ends while the link is down");
        let asked_down = asked(name).len();
        assert!(asked_down >= 4 + 2 + 2, "the fetches were asked again: {asked_down}");
        assert!(asked(name)[4..].iter().all(|a| [(49_152, 4_096), (57_344, 4_096)].contains(a)), "and for nothing else");
        // the link is back: every read has its bytes (checked on its thread), and nobody waits
        origin().fail.store(false, Relaxed);
        for r in readers {
            r.join().unwrap();
        }
        assert_eq!((waiting(), waiting_line()), (None, None));
        // each page arrived once: the bytes are in the overlay and are not asked for again
        let n = asked(name).len();
        reads_right(&pack, 50_000, 200);
        reads_right(&pack, 60_000, 100);
        assert_eq!(asked(name).len(), n);
        let now = miss_use();
        assert_eq!((now.fetches - before.fetches, now.fetched_bytes - before.fetched_bytes, now.failures), (3, 3 * 4_096, before.failures));
        assert!(now.retries - before.retries >= 3 + 4);
        // the source's own answer that it has no such bytes: the read fails at once, asked once
        origin().gone.store(true, Relaxed);
        let started = std::time::Instant::now();
        assert!(matches!(pack.read_plain(80_000, &mut [0u8; 10]), Err(Error::Fetch { offset: 77_824, why }) if why.contains("the PC has no such file")));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        origin().gone.store(false, Relaxed);
        assert_eq!((asked(name).len(), miss_use().failures, waiting()), (n + 1, before.failures + 1, None));
        // a read that waits ends when the source is taken away (a host that shuts down), with an error
        origin().fail.store(true, Relaxed);
        let reader = {
            let pack = pack.clone();
            std::thread::spawn(move || pack.read_plain(90_000, &mut [0u8; 10]))
        };
        until_waiting(1);
        clear_miss_source();
        assert!(matches!(reader.join().unwrap(), Err(Error::Fetch { why, .. }) if why.contains("taken away")));
        origin().fail.store(false, Relaxed);
        assert_eq!(waiting(), None);
        // the list: the reads that waited are listed as fetched (or kept, for the one that waited for another's
        // fetch of its page), and never as failed; the refused one is
        flush_miss_list();
        let lines: Vec<Vec<String>> = std::fs::read_to_string(&list).unwrap().lines().map(|l| l.split(' ').map(str::to_string).collect()).collect();
        let of = |offset: &str, len: &str| -> Vec<String> { lines.iter().filter(|l| l[1] == name && l[2] == offset && l[3] == len).map(|l| l[5].clone()).collect() };
        assert_eq!(of("20000", "100"), ["fetched"]);
        let mut same_page = [of("50000", "100"), of("50100", "100")].concat();
        same_page.sort_unstable();
        assert_eq!(same_page, ["fetched", "kept"]);
        assert_eq!(of("60000", "100"), ["fetched", "kept"]);
        assert_eq!(of("80000", "10"), ["failed"]);
        assert_eq!(of("90000", "10"), ["failed"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A range larger than a step is asked for in steps, and each step is kept when it arrives: when the link
    /// drops in the middle, the fetch goes on from the step that failed, in this run and in the next one.
    #[test]
    fn a_large_read_arrives_in_steps_and_what_arrived_is_kept() {
        use std::sync::atomic::Ordering::Relaxed;
        let _one = MISSES.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("steps");
        set_miss_list(dir.join("misses.txt"));
        set_miss_source(Box::new(FromOrigin));
        let big = || pack_of(&[], &[(3_500_000, 0, 0, 0, ABSENT, 0)], None);
        let (first, second, last) = ((0, MISS_STEP as u32), (MISS_STEP, MISS_STEP as u32), (2 * MISS_STEP, 405_504));
        // the link drops after the first step: the read waits, and the first step is in the overlay already
        let more = dir.join("big.rpf.gpk.more");
        let pack = Arc::new(Pack::open(big()).unwrap().keep_misses("big.rpf", more.clone()));
        origin().fail_from.store(MISS_STEP, Relaxed);
        let reader = {
            let pack = pack.clone();
            std::thread::spawn(move || reads_right(&pack, 100, 2_500_000))
        };
        until_waiting(1);
        assert_eq!(std::fs::metadata(&more).unwrap().len(), 16 + 24 + MISS_STEP);
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!reader.is_finished());
        // the link is back: the read goes on with the step that failed, and its bytes are right
        origin().fail_from.store(u64::MAX, Relaxed);
        reader.join().unwrap();
        let got = asked("big.rpf");
        assert_eq!((got[0], got[got.len() - 1]), (first, last));
        assert!(got.len() >= 4 && got[1..got.len() - 1].iter().all(|a| *a == second), "{got:?}");
        assert_eq!(std::fs::metadata(&more).unwrap().len(), 16 + 3 * 24 + 2 * MISS_STEP + 405_504);
        assert_eq!(waiting(), None);
        reads_right(&pack, 0, 2_502_656);
        assert_eq!(asked("big.rpf").len(), got.len());
        // the same, and the run ends while the read waits: the next run asks only for what had not arrived
        let more = dir.join("big2.rpf.gpk.more");
        let pack = Arc::new(Pack::open(big()).unwrap().keep_misses("big2.rpf", more.clone()));
        origin().fail_from.store(MISS_STEP, Relaxed);
        let reader = {
            let pack = pack.clone();
            std::thread::spawn(move || pack.read_plain(100, &mut vec![0u8; 2_500_000]).map(|_| ()))
        };
        until_waiting(1);
        clear_miss_source();
        assert!(matches!(reader.join().unwrap(), Err(Error::Fetch { offset, .. }) if offset == MISS_STEP));
        drop(pack);
        let before = asked("big2.rpf").len();
        origin().fail_from.store(u64::MAX, Relaxed);
        set_miss_source(Box::new(FromOrigin));
        let pack = Pack::open(big()).unwrap().keep_misses("big2.rpf", more.clone());
        reads_right(&pack, 100, 2_500_000);
        assert_eq!(asked("big2.rpf")[before..], [second, last]);
        clear_miss_source();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An overlay file as the PC makes it: the header and one record per range.
    fn overlay_of(original_size: u64, ranges: &[(u64, Vec<u8>)]) -> Vec<u8> {
        let mut f = Vec::new();
        f.extend_from_slice(MORE_MAGIC);
        f.extend_from_slice(&original_size.to_le_bytes());
        for (offset, data) in ranges {
            let mut head = Vec::new();
            head.extend_from_slice(b"MORE");
            head.extend_from_slice(&(data.len() as u32).to_le_bytes());
            head.extend_from_slice(&offset.to_le_bytes());
            head.extend_from_slice(&crc32(data).to_le_bytes());
            let crc = crc32(&head);
            f.extend_from_slice(&head);
            f.extend_from_slice(&crc.to_le_bytes());
            f.extend_from_slice(data);
        }
        f
    }

    #[test]
    fn extra_merge_agrees_with_first_wins_in_file_order() {
        let dir = scratch("merge");
        let path = dir.join("a.gpk.extra");
        for case in 0..48 {
            let mut more = More::new(String::new(), dir.join("a.gpk.more"));
            let st = more.state.get_mut().unwrap();
            let mut covered = [false; 256];
            for i in 0..16 {
                let offset = 16 * i + 4;
                let source = if i % 2 == 0 { OverlayFile::Add } else { OverlayFile::More };
                st.pieces.push(Piece { offset, len: 4, at: i, crc: 17, checked: i % 3 == 0, source });
                covered[offset as usize..offset as usize + 4].fill(true);
            }
            let mut rows: Vec<_> = (0..12).map(|i| (16 * i, vec![i as u8; 4])).collect();
            if case % 3 != 0 {
                // Duplicates, coverage split across earlier pieces, invalid
                // ranges and a late record preceding an already accepted one.
                rows.extend([(4, vec![9; 4]), (0, vec![1; 8]), (18, vec![2; 13]),
                             (u64::MAX, vec![0]), (3, vec![]), (9, vec![5; 2])]);
            }
            if case % 3 == 2 {
                let n = rows.len();
                for i in 0..n {
                    rows.swap(i, (i * 7 + case) % n);
                }
            }
            // Independent oracle. A partial conflict rejects the entire row.
            let mut expected = st.pieces.clone();
            let mut uncertain = false;
            let mut end = MORE_HEAD;
            for &(offset, ref bytes) in &rows {
                let at = end + MORE_RECORD as u64;
                end = at + bytes.len() as u64;
                if bytes.is_empty() || offset.saturating_add(bytes.len() as u64) > 256 {
                    uncertain = true;
                    continue;
                }
                let span = &mut covered[offset as usize..][..bytes.len()];
                if span.contains(&true) {
                    uncertain |= span.contains(&false);
                } else {
                    span.fill(true);
                    expected.push(Piece { offset, len: bytes.len() as u32, at, crc: crc32(bytes),
                        checked: false, source: OverlayFile::Extra });
                }
            }
            expected.sort_unstable_by_key(|p| p.offset);
            let mut file = overlay_of(256, &rows);
            let tail = overlay_of(256, &[(240, vec![11; 4]), (128, vec![3; 4])]);
            match case % 4 {
                1 => file.extend(&tail[16..24]),
                2 => file.extend(&tail[16..42]),
                3 => { file.extend(&tail[16..]); file[end as usize + 20] ^= 1; }
                _ => {}
            }
            std::fs::write(&path, &file).unwrap();
            let actual = More::walk(&std::fs::File::open(&path).unwrap(), file.len() as u64,
                                    256, st, OverlayFile::Extra, None);
            assert_eq!(actual, end);
            assert_eq!(st.uncertain, uncertain || file.len() as u64 != end);
            assert_eq!(st.pieces, expected, "case {case}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// `<pack>.gpk.add`, made on the PC, is read like the overlay and before it, without a source, and is never
    /// written: not when it ends torn, not when a piece of it is bad (that piece is fetched into `.gpk.more`),
    /// not when it is another archive's.
    #[test]
    fn the_added_overlay_is_read_and_never_written() {
        let _one = MISSES.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("added");
        let (more, add, name) = (dir.join("f.rpf.gpk.more"), dir.join("f.rpf.gpk.add"), "f.rpf");
        set_miss_list(dir.join("misses.txt"));
        clear_miss_source();
        let bytes = |a: u64, n: u64| (a..a + n).map(byte_at).collect::<Vec<u8>>();
        let made = overlay_of(167_000, &[(20_000, bytes(20_000, 4_096)), (60_000, bytes(60_000, 100))]);
        std::fs::write(&add, &made).unwrap();
        let open = || Pack::open(sparse()).unwrap().keep_misses(name, more.clone());
        // no source: what the PC added is served, the rest is refused
        let pack = open();
        let before = miss_use();
        reads_right(&pack, 20_000, 100);
        reads_right(&pack, 60_000, 100);
        reads_right(&pack, 9_000, 1_000);
        assert!(matches!(pack.read_plain(40_000, &mut [0u8; 8]), Err(Error::Absent { offset: 40_000 })));
        assert!(matches!(pack.read_plain(24_000, &mut [0u8; 200]), Err(Error::Absent { offset: 24_096 })));
        assert_eq!(miss_use().from_overlay, before.from_overlay + 2);
        // with a source: only what neither holds is asked for, and it goes to the overlay of fetched ranges
        set_miss_source(Box::new(FromOrigin));
        reads_right(&pack, 23_000, 2_000);
        assert_eq!(asked(name), [(24_096, 4_576)]);
        drop(pack);
        assert_eq!(std::fs::read(&add).unwrap(), made, "the added overlay is as the PC made it");
        assert_eq!(std::fs::metadata(&more).unwrap().len(), 16 + 24 + 4_576);
        // cut short on the way (a torn tail): its whole records serve, and the file is left alone
        let mut torn = made.clone();
        torn.extend_from_slice(&overlay_of(167_000, &[(70_000, bytes(70_000, 5_000))])[16..16 + 24 + 300]);
        std::fs::write(&add, &torn).unwrap();
        let pack = open();
        reads_right(&pack, 20_000, 8_000);
        reads_right(&pack, 60_000, 100);
        assert_eq!(asked(name).len(), 1);
        reads_right(&pack, 70_000, 100);
        assert_eq!(asked(name)[1..], [(69_632, 4_096)], "the torn record's range is fetched");
        drop(pack);
        assert_eq!(std::fs::read(&add).unwrap(), torn);
        // a piece whose data is bad: found by its check, fetched instead, the file left alone
        let mut damaged = made.clone();
        damaged[16 + 24 + 100] ^= 1;
        std::fs::write(&add, &damaged).unwrap();
        let pack = open();
        reads_right(&pack, 60_000, 100);
        reads_right(&pack, 20_000, 100);
        assert_eq!(asked(name)[2..], [(16_384, 4_096)], "the read's pages are asked for");
        reads_right(&pack, 22_000, 100);
        assert_eq!(asked(name)[3..], [(20_480, 3_616)], "and the rest of the damaged piece when it is read, up to what was fetched before");
        drop(pack);
        assert_eq!(std::fs::read(&add).unwrap(), damaged);
        // another archive's: not used, not touched
        clear_miss_source();
        let foreign = overlay_of(999, &[(20_000, bytes(20_000, 4_096))]);
        let (more2, add2) = (dir.join("g.rpf.gpk.more"), dir.join("g.rpf.gpk.add"));
        std::fs::write(&add2, &foreign).unwrap();
        let pack = Pack::open(sparse()).unwrap().keep_misses("g.rpf", more2);
        assert!(matches!(pack.read_plain(20_000, &mut [0u8; 8]), Err(Error::Absent { .. })));
        assert_eq!(std::fs::read(&add2).unwrap(), foreign);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn crc32_is_the_zlib_one() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    /// Several threads read one archive's overlay at once, the state unlocked while they read and check: each gets
    /// its bytes; every piece served is checked once it has been read whole; a damaged piece is forgotten (and is
    /// refused with no source) whichever thread finds it, and the others go on.
    #[test]
    fn threads_read_one_overlay_at_once_and_its_pieces_are_checked_once_read() {
        let _one = MISSES.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("together");
        let (more, add, name) = (dir.join("t.rpf.gpk.more"), dir.join("t.rpf.gpk.add"), "t.rpf");
        set_miss_list(dir.join("misses.txt"));
        clear_miss_source();
        let bytes = |a: u64, n: u64| (a..a + n).map(byte_at).collect::<Vec<u8>>();
        let ranges: Vec<(u64, Vec<u8>)> = (0..8).map(|k| (20_000 + k * 2_000, bytes(20_000 + k * 2_000, 2_000))).collect();
        let mut made = overlay_of(167_000, &ranges);
        // the sixth piece's data is damaged
        made[16 + 5 * (24 + 2_000) + 24 + 7] ^= 0x40;
        std::fs::write(&add, &made).unwrap();
        let pack = Pack::open(sparse()).unwrap().keep_misses(name, more.clone());
        std::thread::scope(|s| {
            for t in 0..8u64 {
                let pack = &pack;
                s.spawn(move || {
                    for round in 0..20u64 {
                        let k = (t + round) % 8;
                        // inside one piece: a read reaching the damaged one from its neighbour would be refused too
                        let off = (round * 37) % 1_000;
                        let (at, n) = (20_000 + k * 2_000 + off, 200 + (round * 53) % (1_800 - off));
                        let mut out = vec![0u8; n as usize];
                        match pack.read_plain(at, &mut out) {
                            Ok(true) => assert_eq!(out, bytes(at, n), "{at}+{n}"),
                            Err(Error::Absent { .. }) => assert_eq!(k, 5, "only the damaged piece is refused"),
                            other => panic!("{at}+{n}: {other:?}"),
                        }
                    }
                });
            }
        });
        let checked: Vec<(u64, bool)> = pack.more.as_ref().unwrap().state.lock().unwrap().pieces.iter().map(|p| (p.offset, p.checked)).collect();
        assert_eq!(checked, (0..8).filter(|&k| k != 5).map(|k| (20_000 + k * 2_000, true)).collect::<Vec<_>>());
        drop(pack);
        assert_eq!(std::fs::read(&add).unwrap(), made, "the added overlay is not written");
        let _ = std::fs::remove_dir_all(dir);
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
