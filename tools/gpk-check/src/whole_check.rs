//! `whole_check`: is a folder of packs and layers the whole game? Every archive of the original is
//! opened with the app's own reader and asked for everything, in each shape the title uses:
//!
//! | shape | what is asked | what must come back |
//! |---|---|---|
//! | zlib request | every zlib stream | what the original's stream decodes to, or its packed bytes |
//! | BCPack request | every BCPack record of a `.ttpf` | the original's packed bytes |
//! | plain read | every byte, in windows that cross every entry border | the original's bytes |
//!
//! An answer that is not the original's passes only as a named reduction given with `--allow`. The
//! last line starts with `COMPLETE`, `NOT COMPLETE` or `NOT FINISHED`; there is one line per archive
//! before it, and `<state>/<archive>.missing.txt` has the exact list. See README.md for the options.
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

#[path = "../../../crates/baremetal-hle/src/modules"]
mod modules {
    pub mod gpk;
}
mod said;

use modules::gpk::{self, Error, Pack};

/// Part of every journal's key: raise it when a check changes.
const VERSION: u32 = 5;
/// Windows of plain reads: not a power of two, and one byte shared with the next, so that every entry
/// border lies inside a window.
const WINDOW: u64 = (1 << 20) - 15;
/// Original bytes per piece of work.
const GROUP: u64 = 64 << 20;

const KINDS: usize = 6;
/// Numbers in a tally as text.
const TALLY: usize = 4 + 2 * KINDS;
/// The reductions a set may be allowed to have.
const REDUCTIONS: [(&str, &str); KINDS] = [
    (
        "texture-top",
        "a dropped top texture level, rebuilt from the next one",
    ),
    ("texture-blocks", "texture data packed again with loss"),
    (
        "bvh-zero",
        "ray tracing data the host builds itself, stored as zeros",
    ),
    ("sound", "sound files encoded again, smaller"),
    (
        "film",
        "films encoded again: the reader gives a head, a locator and zeros",
    ),
    (
        "texture-unseen",
        "texture levels the app never shows, answered empty",
    ),
];

type Deflate = Box<dyn Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync>;

/// A stream the title asks for as one request.
#[derive(Clone, Copy, Debug)]
struct Stream {
    at: u64,
    packed: u32,
    /// Decoded size; 0 when only the stream itself tells.
    decoded: u32,
    /// 8 zlib, 1 to 7 BCPack of that format.
    codec: u8,
}

/// What one shape gave.
#[derive(Clone, Default, Debug, PartialEq)]
struct Tally {
    same: u64,
    same_bytes: u64,
    missing: u64,
    missing_bytes: u64,
    /// By reduction, in the order of [`REDUCTIONS`].
    reduced: [u64; KINDS],
    reduced_bytes: [u64; KINDS],
}

impl Tally {
    fn add(&mut self, o: &Tally) {
        self.same += o.same;
        self.same_bytes += o.same_bytes;
        self.missing += o.missing;
        self.missing_bytes += o.missing_bytes;
        for k in 0..KINDS {
            self.reduced[k] += o.reduced[k];
            self.reduced_bytes[k] += o.reduced_bytes[k];
        }
    }

    fn text(&self) -> String {
        let mut s = format!(
            "{} {} {} {}",
            self.same, self.same_bytes, self.missing, self.missing_bytes
        );
        for k in 0..KINDS {
            let _ = write!(s, " {} {}", self.reduced[k], self.reduced_bytes[k]);
        }
        s
    }

    fn parse(w: &[&str]) -> Option<Tally> {
        let n: Vec<u64> = w.iter().map(|x| x.parse().ok()).collect::<Option<_>>()?;
        let mut t = Tally {
            same: *n.first()?,
            same_bytes: *n.get(1)?,
            missing: *n.get(2)?,
            missing_bytes: *n.get(3)?,
            ..Tally::default()
        };
        for k in 0..KINDS {
            t.reduced[k] = *n.get(4 + 2 * k)?;
            t.reduced_bytes[k] = *n.get(5 + 2 * k)?;
        }
        Some(t)
    }
}

/// zlib requests, BCPack requests, plain reads.
type Tallies = [Tally; 3];
const SHAPES: [&str; 3] = ["zlib", "bcpack", "plain"];

struct Options {
    packs: Vec<PathBuf>,
    layers: Option<PathBuf>,
    game: PathBuf,
    index: PathBuf,
    state: PathBuf,
    /// By archive.
    sound: BTreeMap<String, PathBuf>,
    unseen: Option<PathBuf>,
    only: Vec<String>,
    allow: BTreeSet<String>,
    threads: usize,
    seconds: u64,
    deflate: Option<PathBuf>,
}

fn options() -> Result<Options, String> {
    let mut o = Options {
        packs: vec![],
        layers: None,
        game: PathBuf::new(),
        index: PathBuf::new(),
        state: PathBuf::new(),
        sound: BTreeMap::new(),
        unseen: None,
        only: vec![],
        allow: BTreeSet::new(),
        threads: 2,
        seconds: u64::MAX,
        deflate: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(name) = args.next() {
        let value = args.next().ok_or_else(|| format!("{name} needs a value"))?;
        let number = || {
            value
                .parse::<u64>()
                .map_err(|_| format!("{name}: not a number: {value}"))
        };
        match name.as_str() {
            "--packs" => o.packs.push(value.into()),
            "--layers" => o.layers = Some(value.into()),
            "--game" => o.game = value.into(),
            "--index" => o.index = value.into(),
            "--state" => o.state = value.into(),
            "--sound" => {
                let (archive, dir) = value
                    .split_once('=')
                    .ok_or("--sound needs <archive>=<folder>")?;
                o.sound.insert(archive.to_owned(), dir.into());
            }
            "--unseen" => o.unseen = Some(value.into()),
            "--only" => o.only.push(value),
            "--deflate" => o.deflate = Some(value.into()),
            "--threads" => o.threads = number()?.clamp(1, 64) as usize,
            "--seconds" => o.seconds = number()?,
            "--allow" => {
                for word in value.split(',').filter(|w| !w.is_empty()) {
                    if !REDUCTIONS.iter().any(|r| r.0 == word) {
                        return Err(format!(
                            "no reduction is called {word}; there are {:?}",
                            REDUCTIONS.map(|r| r.0)
                        ));
                    }
                    o.allow.insert(word.to_owned());
                }
            }
            _ => return Err(format!("unknown option {name}")),
        }
    }
    for (what, path) in [
        ("--game", &o.game),
        ("--index", &o.index),
        ("--state", &o.state),
    ] {
        if path.as_os_str().is_empty() {
            return Err(format!("{what} is needed"));
        }
    }
    if o.packs.is_empty() {
        return Err("--packs is needed".into());
    }
    Ok(o)
}

/// The archives of the original: every `.rpf` and `.ttpf` below `dir`, with forward slashes.
fn archives(dir: &Path) -> Result<Vec<(String, u64)>, String> {
    let (mut found, mut dirs) = (vec![], vec![dir.to_owned()]);
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).map_err(|e| format!("{}: {e}", d.display()))? {
            let e = e.map_err(|e| e.to_string())?;
            let (path, meta) = (e.path(), e.metadata().map_err(|e| e.to_string())?);
            if meta.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|x| x == "rpf" || x == "ttpf") {
                let name = path
                    .strip_prefix(dir)
                    .map_err(|e| e.to_string())?
                    .to_string_lossy()
                    .replace('\\', "/");
                found.push((name, meta.len()));
            }
        }
    }
    found.sort();
    Ok(found)
}

/// `path` with `end` after its whole name.
fn with(path: &Path, end: &str) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(end);
    p.into()
}

/// The pack size a marker names, read as the app's `marker_pack_size` reads it.
fn marker_size(text: &str) -> Option<u64> {
    let rest = text[text.find("\"pack\"")? + 6..]
        .trim_start()
        .strip_prefix(':')?
        .trim_start();
    rest[..rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len())]
        .parse()
        .ok()
}

/// The pack of `archive` in the set, by the app's rules: a pack without its marker is not there, and
/// a marker that names another size refuses the pack.
fn find_pack(o: &Options, archive: &str) -> Result<PathBuf, String> {
    for dir in &o.packs {
        let pack = with(&dir.join(archive), ".gpk");
        if !pack.exists() {
            continue;
        }
        let done = std::fs::read(with(&pack, ".done"))
            .map_err(|_| "the pack has no .done marker: the app does not use it")?;
        let len = std::fs::metadata(&pack).map_err(|e| e.to_string())?.len();
        return match std::str::from_utf8(&done).ok().and_then(marker_size) {
            Some(n) if n != len => Err(format!(
                "the pack is {len} bytes and its marker says {n}: the app refuses it"
            )),
            _ => Ok(pack),
        };
    }
    Err("no pack in the set".into())
}

/// The streams of a `.ttpf`, from the original's own record table: RDS5, u32 count, two more words,
/// then one u64 per record: position / 256 (26 bits), codec (4), decoded 4 KB page (22), padding (12).
/// The last record is the end of the file.
fn records(file: &mut File, size: u64) -> Result<Vec<Stream>, String> {
    let head = original(file, 0, 16)?;
    if &head[..4] != b"RDS5" {
        return Err("the original is not an RDS5 file".into());
    }
    let n = u32::from_le_bytes(head[4..8].try_into().expect("4 bytes")) as usize;
    let table = original(file, 16, 8 * n)?;
    let rows: Vec<(u64, u64)> = table
        .chunks_exact(8)
        .map(|b| u64::from_le_bytes(b.try_into().expect("8 bytes")))
        .map(|v| ((v & 0x3FF_FFFF) * 256, v))
        .collect();
    if rows.last().map(|r| r.0) != Some(size) {
        return Err("the original's record table does not end at the file's end".into());
    }
    let mut out = Vec::new();
    for w in rows.windows(2) {
        let (at, v) = w[0];
        let packed = w[1]
            .0
            .checked_sub(at + (v >> 52))
            .ok_or("the original's record table does not ascend")?;
        let codec = (v >> 26) as u8 & 15;
        if codec != 0 && packed != 0 {
            // whole 4 KB pages: exact for BCPack, an upper bound for zlib
            let pages = ((w[1].1 >> 30) & 0x3F_FFFF).saturating_sub((v >> 30) & 0x3F_FFFF);
            let decoded = if codec == 8 {
                0
            } else {
                u32::try_from(pages * 4096).map_err(|_| "a record is too large")?
            };
            out.push(Stream {
                at,
                packed: packed as u32,
                decoded,
                codec,
            });
        }
    }
    Ok(out)
}

/// The original's bytes at `at`; a range outside the file is an error, never a short read.
fn original(file: &mut File, at: u64, n: usize) -> Result<Vec<u8>, String> {
    let mut data = vec![0; n];
    file.seek(SeekFrom::Start(at))
        .and_then(|_| file.read_exact(&mut data))
        .map_err(|e| format!("the original at {at}: {e}"))?;
    Ok(data)
}

/// The decoder the app's requests go through (`dstorage.rs`, `inflate`).
fn inflate(source: &[u8], room: usize) -> Result<Vec<u8>, String> {
    let mut out = vec![0; room];
    let (done, status) =
        zlib_rs::decompress_slice(&mut out, source, zlib_rs::InflateConfig::default());
    if status != zlib_rs::ReturnCode::Ok {
        return Err(format!("zlib: {status:?}"));
    }
    let n = done.len();
    out.truncate(n);
    Ok(out)
}

/// Whether `have` is `want` with the ray tracing data at 0x100 as zeros: u64 end at 0x20, u64 size at 0x28.
fn is_bvh_zeroed(want: &[u8], have: &[u8]) -> bool {
    if want.len() != have.len() || want.len() < 0x100 {
        return false;
    }
    let word = |i: usize| u64::from_le_bytes(want[i..i + 8].try_into().expect("8 bytes")) as usize;
    let (end, size) = (word(0x20), word(0x28));
    size != 0
        && end.checked_sub(size) == Some(0x100)
        && end <= want.len()
        && want[..0x100] == have[..0x100]
        && want[end..] == have[end..]
        && have[0x100..end].iter().all(|&b| b == 0)
}

/// Why a read failed, in one word.
fn reason(e: &Error) -> &'static str {
    match e {
        Error::Absent { .. } | Error::Fetch { .. } => "absent",
        Error::NoOriginal { .. } => "no-original",
        Error::NeedsDeflater { .. } => "needs-compressor",
        Error::OutOfRange { .. } => "outside",
        Error::Io(_) => "io",
        Error::Format(_) => "damaged",
    }
}

struct Archive<'a> {
    name: &'a str,
    size: u64,
    pack: Pack<File>,
    streams: Vec<Stream>,
    /// Borders of the index and of the pack under test: where a failed window is cut.
    borders: Vec<u64>,
    groups: Vec<(u64, u64)>,
    /// The encoder's files by original offset, when the caller has them.
    sound: Option<HashMap<u64, PathBuf>>,
    /// Streams that serve only texture levels the app never shows.
    unseen: BTreeSet<u64>,
}

enum Verdict {
    Same,
    Reduced(usize),
    Missing(String),
}

fn note(t: &mut Tally, list: &mut Vec<String>, shape: usize, at: u64, n: u64, v: Verdict) {
    match v {
        Verdict::Same => {
            t.same += 1;
            t.same_bytes += n;
        }
        Verdict::Reduced(k) => {
            t.reduced[k] += 1;
            t.reduced_bytes[k] += n;
        }
        Verdict::Missing(why) => {
            t.missing += 1;
            t.missing_bytes += n;
            list.push(format!("{} {at} {n} {why}", SHAPES[shape]));
        }
    }
}

impl Archive<'_> {
    /// The reduction a stream's row stands for.
    fn stream_reduction(&self, e: &gpk::Entry) -> Option<usize> {
        let texture = self.name.ends_with(".ttpf");
        match e.codec {
            // less than one page: an empty answer, not a rebuilt level
            gpk::DROPPED if texture && e.dsz < 4096 => self.unseen.contains(&e.orig).then_some(5),
            gpk::DROPPED if texture => Some(0),
            _ if e.flags & gpk::LOSSY != 0 && texture => Some(1),
            _ if e.flags & gpk::LOSSY != 0 && self.name.ends_with("_bvh4.rpf") => Some(2),
            _ => None,
        }
    }

    /// One request, as `dstorage.rs` executes it.
    fn request(&self, s: &Stream, packed: &[u8]) -> Verdict {
        let zlib = s.codec == 8;
        let row = self.pack.entry_at(s.at).map(|r| r.1);
        let mut decoded = None;
        let room = if zlib {
            if s.decoded != 0 {
                s.decoded as usize
            } else {
                match miniz_oxide::inflate::decompress_to_vec_zlib(packed) {
                    Ok(d) => decoded.insert(d).len(),
                    Err(e) => {
                        return Verdict::Missing(format!(
                            "the-original-does-not-inflate {:?}",
                            e.status
                        ));
                    }
                }
            }
        } else {
            s.decoded as usize
        };
        match self.pack.request_view(s.at, s.packed, room, zlib) {
            Err(e) => Verdict::Missing(reason(&e).into()),
            Ok(Some(have)) => {
                if zlib {
                    let want = match decoded.map_or_else(|| inflate(packed, room), Ok) {
                        Ok(w) => w,
                        Err(e) => {
                            return Verdict::Missing(format!("the-original-does-not-inflate {e}"));
                        }
                    };
                    if have[..] == want[..] {
                        return Verdict::Same;
                    }
                    match row.as_ref().and_then(|e| self.stream_reduction(e)) {
                        Some(5) => Verdict::Reduced(5),
                        Some(2) if is_bvh_zeroed(&want, &have) => Verdict::Reduced(2),
                        Some(k @ (0 | 1)) if have.len() == want.len() => Verdict::Reduced(k),
                        _ => Verdict::Missing("differs".into()),
                    }
                } else {
                    match row.as_ref().and_then(|e| self.stream_reduction(e)) {
                        Some(5) => Verdict::Reduced(5),
                        Some(k) if !have.is_empty() && have.len() == room => Verdict::Reduced(k),
                        _ => Verdict::Missing("differs".into()),
                    }
                }
            }
            Ok(None) => {
                let mut have = vec![0; packed.len()];
                match self.pack.read_plain(s.at, &mut have) {
                    Err(e) => Verdict::Missing(reason(&e).into()),
                    Ok(_) if have == packed => Verdict::Same,
                    Ok(_) => Verdict::Missing("differs".into()),
                }
            }
        }
    }

    /// A plain read that a window could not settle, inside one row.
    fn plain(&self, at: u64, want: &[u8]) -> Verdict {
        let mut have = vec![0; want.len()];
        let row = self.pack.entries().get(self.row_of(at));
        match self.pack.read_plain(at, &mut have) {
            Ok(_) if have == want => Verdict::Same,
            Ok(true) => Verdict::Missing("differs".into()),
            Ok(false) => match row {
                Some(e) if e.codec == gpk::MOVIE => Verdict::Reduced(4),
                Some(e) if e.codec == gpk::CHUNKED && e.flags & gpk::REPLACED != 0 => {
                    self.sound(&e, at, &have)
                }
                // the reader says itself that these are not the original's: a stream in place of one given up
                e => match e.as_ref().and_then(|e| self.stream_reduction(e)) {
                    Some(k) => Verdict::Reduced(k),
                    None => Verdict::Missing("differs".into()),
                },
            },
            Err(e @ Error::NoOriginal { .. }) => {
                match row.as_ref().and_then(|e| self.stream_reduction(e)) {
                    Some(k) => Verdict::Reduced(k),
                    None => Verdict::Missing(reason(&e).into()),
                }
            }
            Err(e) => Verdict::Missing(reason(&e).into()),
        }
    }

    /// A replaced sound file: its image, then zeros. With `--sound` the image must be the encoder's file.
    fn sound(&self, e: &gpk::Entry, at: u64, have: &[u8]) -> Verdict {
        let a = (at - e.orig) as usize;
        let image = match self.sound.as_ref().map(|s| s.get(&e.orig)) {
            Some(Some(path)) => match std::fs::read(path) {
                Ok(b) => b,
                Err(_) => return Verdict::Missing("sound-file-unreadable".into()),
            },
            None => {
                let mut head = [0; 4];
                let ok = self.pack.read_plain(e.orig, &mut head).is_ok() && &head == b"ADAT";
                return if ok {
                    Verdict::Reduced(3)
                } else {
                    Verdict::Missing("replaced-and-not-a-sound-file".into())
                };
            }
            Some(None) => return Verdict::Missing("replaced-without-an-encoded-file".into()),
        };
        let ok = image.len() == e.dsz as usize
            && have
                .iter()
                .enumerate()
                .all(|(i, &b)| b == image.get(a + i).copied().unwrap_or(0));
        if ok {
            Verdict::Reduced(3)
        } else {
            Verdict::Missing("not-the-encoded-sound-file".into())
        }
    }

    /// The pack's row that holds `at`.
    fn row_of(&self, at: u64) -> usize {
        let rows = self.pack.entries();
        let (mut lo, mut hi) = (0, rows.len());
        while lo + 1 < hi {
            let mid = (lo + hi) / 2;
            match rows.get(mid) {
                Some(e) if e.orig <= at => lo = mid,
                _ => hi = mid,
            }
        }
        lo
    }

    fn group(
        &self,
        file: &mut File,
        (lo, hi): (u64, u64),
    ) -> Result<(Tallies, Vec<String>), String> {
        let (mut t, mut list) = (Tallies::default(), vec![]);
        // windows reach into the next group, so that the border between two groups is crossed too
        let end = (hi + WINDOW).min(self.size);
        let data = original(file, lo, (end - lo) as usize)?;
        let part = |a: u64, b: u64| &data[(a - lo) as usize..(b - lo) as usize];
        let first = self.streams.partition_point(|s| s.at < lo);
        for s in self.streams[first..].iter().take_while(|s| s.at < hi) {
            let to = s.at + u64::from(s.packed);
            let own;
            let packed = if to <= end {
                part(s.at, to)
            } else {
                own = original(file, s.at, s.packed as usize)?;
                &own
            };
            let k = usize::from(s.codec != 8);
            note(
                &mut t[k],
                &mut list,
                k,
                s.at,
                u64::from(s.packed),
                self.request(s, packed),
            );
        }
        let (mut at, mut have, mut bad) = (lo, vec![0; WINDOW as usize], Vec::<(u64, u64)>::new());
        while at < hi {
            let to = (at + WINDOW).min(end);
            let have = &mut have[..(to - at) as usize];
            if self.pack.read_plain(at, have).is_ok() && have == part(at, to) {
                t[2].same += 1;
                t[2].same_bytes += to.min(hi).min(at + WINDOW - 1) - at;
            } else {
                // each window answers for the bytes up to the next one's start; the last for the rest
                bad.push((at, to.min(hi).min(at + WINDOW - 1)));
            }
            if to == end && to <= hi {
                break;
            }
            at += WINDOW - 1;
        }
        for (a, b) in bad {
            let mut cuts = vec![a];
            let i = self.borders.partition_point(|&x| x <= a);
            cuts.extend(self.borders[i..].iter().copied().take_while(|&x| x < b));
            cuts.push(b);
            let mut answered = vec![];
            for w in cuts.windows(2) {
                let v = self.plain(w[0], part(w[0], w[1]));
                answered.push(matches!(v, Verdict::Same));
                note(&mut t[2], &mut list, 2, w[0], w[1] - w[0], v);
            }
            // two neighbours that answer alone must answer together
            for (i, w) in cuts.windows(3).enumerate() {
                if answered[i] && answered[i + 1] {
                    let mut have = vec![0; (w[2] - w[0]) as usize];
                    if self.pack.read_plain(w[0], &mut have).is_err() || have != part(w[0], w[2]) {
                        note(
                            &mut t[2],
                            &mut list,
                            2,
                            w[0],
                            w[2] - w[0],
                            Verdict::Missing("only-in-one-read".into()),
                        );
                    }
                }
            }
        }
        Ok((t, list))
    }
}

/// What a journal is good for: the same files, the same tool, the same question.
fn key(o: &Options, archive: &str, pack: &Path, layer: &Path) -> String {
    let mut s = format!("whole_check {VERSION} | {archive}");
    let mut files = vec![
        o.game.join(archive),
        with(&o.index.join(archive), ".gpk"),
        pack.to_owned(),
    ];
    files.extend(o.unseen.as_ref().map(|d| unseen_list(d, archive)));
    files.extend(
        [".done", ".add", ".more", ".extra"]
            .map(|e| with(if e == ".done" { pack } else { layer }, e)),
    );
    for f in files {
        let m = std::fs::metadata(&f).ok().map(|m| {
            let t = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            (m.len(), t)
        });
        let _ = write!(s, " | {} {m:?}", f.display());
    }
    let _ = write!(
        s,
        " | compressor {:?} | sound {:?}",
        o.deflate,
        o.sound.get(archive)
    );
    s
}

/// Where `--unseen` has the streams of `archive`: one original offset per line.
fn unseen_list(dir: &Path, archive: &str) -> PathBuf {
    dir.join(archive.replace('/', "_") + ".txt")
}

/// The encoder's sound files in `dir`, `awc_<original offset in hex>.awc`.
fn sound_files(dir: &Path) -> Result<HashMap<u64, PathBuf>, String> {
    let files = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .flatten();
    Ok(files
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let at = name.strip_prefix("awc_")?.strip_suffix(".awc")?;
            Some((u64::from_str_radix(at, 16).ok()?, e.path()))
        })
        .collect())
}

/// Finished groups of an earlier run with the same key, and the list lines they wrote.
fn journal(path: &Path, key: &str) -> Option<(BTreeMap<usize, Tallies>, u64)> {
    let mut f = BufReader::new(File::open(path).ok()?);
    let (mut line, mut good, mut done) = (String::new(), 0, BTreeMap::new());
    f.read_line(&mut line).ok()?;
    if line.trim_end() != key {
        return None;
    }
    good += line.len() as u64;
    let mut at = good;
    loop {
        line.clear();
        let n = f.read_line(&mut line).ok()?;
        // a torn last line, and list lines without their group's line, are cut off
        if n == 0 || !line.ends_with('\n') {
            break;
        }
        at += n as u64;
        let w: Vec<&str> = line.split_ascii_whitespace().collect();
        if w.first() == Some(&"group") && w.len() == 2 + 3 * TALLY {
            let t = [
                Tally::parse(&w[2..2 + TALLY])?,
                Tally::parse(&w[2 + TALLY..2 + 2 * TALLY])?,
                Tally::parse(&w[2 + 2 * TALLY..])?,
            ];
            done.insert(w[1].parse().ok()?, t);
            good = at;
        }
    }
    Some((done, good))
}

struct Outcome {
    line: String,
    complete: bool,
    finished: bool,
    tallies: Tallies,
}

fn check(o: &Options, name: &str, size: u64, stop: Instant) -> Result<Outcome, String> {
    let none = |why: String| Outcome {
        line: format!("NOT COMPLETE {name}: nothing of it can be read, {size} bytes: {why}"),
        complete: false,
        finished: true,
        tallies: Tallies::default(),
    };
    let path = match find_pack(o, name) {
        Ok(p) => p,
        Err(why) => return Ok(none(why)),
    };
    let layer = o
        .layers
        .as_ref()
        .map_or_else(|| path.clone(), |d| with(&d.join(name), ".gpk"));
    let opened = File::open(&path)
        .map_err(|e| e.to_string())
        .and_then(|f| Pack::open(f).map_err(|e| e.to_string()));
    let mut pack = match opened {
        // (as the app opens it)
        Ok(p) => p.answer_every_read().keep_misses(name, with(&layer, ".more")),
        Err(why) => return Ok(none(why)),
    };
    if pack.original_size() != size {
        return Ok(none(format!(
            "the pack stands for {} bytes",
            pack.original_size()
        )));
    }
    if let Some(dll) = &o.deflate {
        pack.set_deflater(compressor(dll)?);
    }
    let index_path = with(&o.index.join(name), ".gpk");
    let index =
        Pack::open(File::open(&index_path).map_err(|e| format!("{}: {e}", index_path.display()))?)
            .map_err(|e| format!("{}: {e}", index_path.display()))?;
    if index.original_size() != size {
        return Err(format!("the index of {name} is for another file"));
    }
    let mut file = File::open(o.game.join(name)).map_err(|e| format!("{name}: {e}"))?;
    let (mut streams, mut borders) = (vec![], vec![]);
    for e in index.entries().iter() {
        borders.push(e.orig);
        if !name.ends_with(".ttpf") && matches!(e.codec, gpk::XZ | gpk::BLOCK | gpk::ZSTD | gpk::DROPPED) {
            streams.push(Stream {
                at: e.orig,
                packed: e.osz,
                decoded: e.dsz,
                codec: 8,
            });
        }
    }
    drop(index);
    if name.ends_with(".ttpf") {
        streams = records(&mut file, size)?;
    }
    streams.sort_by_key(|s| s.at);
    // what the pack under test answers decoded is asked for too, also where the index knows no stream
    let known = streams.len();
    for e in pack.entries().iter() {
        if matches!(e.codec, gpk::XZ | gpk::BLOCK | gpk::ZSTD | gpk::DROPPED)
            && streams[..known]
                .binary_search_by_key(&e.orig, |s| s.at)
                .is_err()
        {
            streams.push(Stream {
                at: e.orig,
                packed: e.osz,
                decoded: 0,
                codec: 8,
            });
        }
    }
    streams.sort_by_key(|s| s.at);
    streams.sort_by_key(|s| s.at);
    borders.extend(pack.entries().iter().map(|e| e.orig));
    borders.extend(
        streams
            .iter()
            .flat_map(|s| [s.at, s.at + u64::from(s.packed)]),
    );
    borders.sort_unstable();
    borders.dedup();
    let mut groups = vec![];
    let mut lo = 0;
    while lo < size {
        // cut at a border where there is one near, so that a stream is decoded by one worker
        let want = lo + GROUP;
        let i = borders.partition_point(|&b| b < want);
        let hi = borders
            .get(i)
            .copied()
            .filter(|&b| b < want + GROUP)
            .unwrap_or(want)
            .min(size);
        groups.push((lo, hi));
        lo = hi;
    }
    let base = o.state.join(name.replace('/', "_"));
    let (journal_path, key) = (with(&base, ".journal"), key(o, name, &path, &layer));
    let (done, keep) = journal(&journal_path, &key).unwrap_or_default();
    let mut log = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&journal_path)
        .map_err(|e| format!("{}: {e}", journal_path.display()))?;
    log.set_len(keep)
        .and_then(|()| log.seek(SeekFrom::End(0)))
        .map_err(|e| e.to_string())?;
    if keep == 0 {
        writeln!(log, "{key}").map_err(|e| e.to_string())?;
    }
    let mut unseen = BTreeSet::new();
    if let Some(list) = o
        .unseen
        .as_ref()
        .and_then(|d| std::fs::read_to_string(unseen_list(d, name)).ok())
    {
        for l in list.lines() {
            unseen.insert(
                l.trim().parse().map_err(|_| {
                    format!("the list of unseen streams of {name} has a line `{l}`")
                })?,
            );
        }
    }
    let sound = o.sound.get(name).map(|d| sound_files(d)).transpose()?;
    let a = Archive {
        name,
        size,
        pack,
        streams,
        borders,
        groups,
        sound,
        unseen,
    };
    let (log, done, next) = (Mutex::new(log), Mutex::new(done), AtomicUsize::new(0));
    let (failed, late) = (Mutex::new(None), AtomicBool::new(false));
    std::thread::scope(|s| {
        for _ in 0..o.threads.min(a.groups.len()) {
            s.spawn(|| {
                let mut file = match File::open(o.game.join(name)) {
                    Ok(f) => f,
                    Err(e) => return *failed.lock().expect("lock") = Some(e.to_string()),
                };
                loop {
                    let i = next.fetch_add(1, Relaxed);
                    if i >= a.groups.len() || failed.lock().expect("lock").is_some() {
                        return;
                    }
                    if done.lock().expect("lock").contains_key(&i) {
                        continue;
                    }
                    if Instant::now() >= stop {
                        late.store(true, Relaxed);
                        return;
                    }
                    let text = a.group(&mut file, a.groups[i]).and_then(|(t, list)| {
                        let mut text = String::new();
                        for l in list {
                            let _ = writeln!(text, "miss {l}");
                        }
                        let _ = writeln!(
                            text,
                            "group {i} {} {} {}",
                            t[0].text(),
                            t[1].text(),
                            t[2].text()
                        );
                        log.lock()
                            .expect("lock")
                            .write_all(text.as_bytes())
                            .map_err(|e| e.to_string())?;
                        done.lock().expect("lock").insert(i, t);
                        Ok(())
                    });
                    if let Err(e) = text {
                        *failed.lock().expect("lock") = Some(e);
                        return;
                    }
                }
            });
        }
    });
    if let Some(e) = failed.into_inner().expect("lock") {
        return Err(format!("{name}: {e}"));
    }
    let done = done.into_inner().expect("lock");
    let mut t = Tallies::default();
    for g in done.values() {
        for k in 0..3 {
            t[k].add(&g[k]);
        }
    }
    let finished = done.len() == a.groups.len();
    let mut refused = vec![];
    for (k, r) in REDUCTIONS.iter().enumerate() {
        if !o.allow.contains(r.0) && t.iter().any(|t| t.reduced[k] != 0) {
            refused.push(r.0);
        }
    }
    let missing: u64 = t.iter().map(|t| t.missing).sum();
    let list = with(&base, ".missing.txt");
    if missing != 0 {
        let from = BufReader::new(File::open(&journal_path).map_err(|e| e.to_string())?);
        let mut to = std::io::BufWriter::new(File::create(&list).map_err(|e| e.to_string())?);
        for l in from
            .lines()
            .map_while(Result::ok)
            .filter(|l| l.starts_with("miss "))
        {
            writeln!(to, "{}", &l[5..]).map_err(|e| e.to_string())?;
        }
        to.flush().map_err(|e| e.to_string())?;
    } else if list.exists() {
        File::create(&list).map_err(|e| e.to_string())?;
    }
    let complete = finished && missing == 0 && refused.is_empty();
    let word = if !finished && missing == 0 && refused.is_empty() {
        "NOT FINISHED"
    } else if complete {
        "complete"
    } else {
        "NOT COMPLETE"
    };
    let mut line = format!("{word} {name}:");
    for k in 0..3 {
        let _ = write!(line, " {} {} the original's", SHAPES[k], t[k].same);
        if t[k].missing != 0 {
            let _ = write!(
                line,
                ", {} MISSING ({} bytes)",
                t[k].missing, t[k].missing_bytes
            );
        }
        for (r, n) in REDUCTIONS.iter().zip(t[k].reduced).filter(|x| x.1 != 0) {
            let _ = write!(line, ", {n} {}", r.0);
        }
        line.push(';');
    }
    if !refused.is_empty() {
        let _ = write!(line, " not allowed: {};", refused.join(", "));
    }
    if missing != 0 {
        let _ = write!(line, " list: {};", list.display());
    }
    if !finished {
        let _ = write!(line, " {} of {} parts done", done.len(), a.groups.len());
    }
    Ok(Outcome {
        line,
        complete,
        finished,
        tallies: t,
    })
}

/// libdeflate's level 12, from its DLL: what the title's archives were packed with. The app has no such
/// compressor unless it calls `set_deflater`; without this option the tool is as strict as the app.
#[cfg(windows)]
fn compressor(dll: &Path) -> Result<Deflate, String> {
    use std::ffi::{CStr, c_void};
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const i8) -> *mut c_void;
    }
    type Alloc = unsafe extern "C" fn(i32) -> *mut c_void;
    type Compress = unsafe extern "C" fn(*mut c_void, *const u8, usize, *mut u8, usize) -> usize;
    struct Kept(*mut c_void);
    // SAFETY: a libdeflate compressor may be used by any one thread at a time; each is in a thread local.
    unsafe impl Send for Kept {}
    let wide: Vec<u16> = dll.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: the path ends in a zero; the DLL is the caller's own libdeflate build.
    let module = unsafe { LoadLibraryW(wide.as_ptr()) };
    if module.is_null() {
        return Err(format!("{} does not load", dll.display()));
    }
    let get = |name: &CStr| {
        // SAFETY: a loaded module and a name that ends in a zero.
        let p = unsafe { GetProcAddress(module, name.as_ptr().cast()) };
        if p.is_null() {
            Err(format!("{} has no {name:?}", dll.display()))
        } else {
            Ok(p)
        }
    };
    // SAFETY: libdeflate's documented signatures.
    let alloc: Alloc = unsafe { std::mem::transmute(get(c"libdeflate_alloc_compressor")?) };
    // SAFETY: as above.
    let run: Compress = unsafe { std::mem::transmute(get(c"libdeflate_zlib_compress")?) };
    Ok(Box::new(move |data| {
        thread_local!(static OWN: std::cell::RefCell<Option<Kept>> = const { std::cell::RefCell::new(None) });
        OWN.with_borrow_mut(|own| {
            // SAFETY: level 12 exists in libdeflate; null is checked below.
            let c = own.get_or_insert_with(|| Kept(unsafe { alloc(12) })).0;
            if c.is_null() {
                return None;
            }
            let mut out = vec![0; data.len() + data.len() / 1000 * 5 + 512];
            // SAFETY: both buffers are ours, with their lengths.
            let n = unsafe { run(c, data.as_ptr(), data.len(), out.as_mut_ptr(), out.len()) };
            out.truncate(n);
            (n != 0).then_some(out)
        })
    }))
}

#[cfg(not(windows))]
fn compressor(_: &Path) -> Result<Deflate, String> {
    Err("--deflate loads a DLL: Windows only".into())
}

fn all() -> Result<bool, String> {
    let o = options()?;
    let begun = Instant::now();
    let stop = begun
        .checked_add(Duration::from_secs(o.seconds))
        .unwrap_or_else(|| begun + Duration::from_secs(86_400 * 365));
    std::fs::create_dir_all(&o.state).map_err(|e| e.to_string())?;
    gpk::use_local_overlays_only();
    gpk::set_cache_budget(o.threads.max(2) * (96 << 20));
    let every = archives(&o.game)?;
    let of = every.len();
    let chosen: Vec<_> = every
        .into_iter()
        .filter(|(n, _)| o.only.is_empty() || o.only.iter().any(|w| n.contains(w.as_str())))
        .collect();
    let (mut whole, mut open, mut sum, mut bytes, mut lines) =
        (0, 0, Tallies::default(), 0, vec![]);
    for (name, size) in &chosen {
        let t = Instant::now();
        let r = check(&o, name, *size, stop)?;
        println!("{} [{:.0} s]", r.line, t.elapsed().as_secs_f64());
        lines.push(r.line);
        whole += usize::from(r.complete);
        open += usize::from(!r.finished);
        bytes += size;
        for k in 0..3 {
            sum[k].add(&r.tallies[k]);
        }
    }
    let missing: u64 = sum.iter().map(|t| t.missing).sum();
    let word = if whole == chosen.len() {
        "COMPLETE"
    } else if whole + open == chosen.len() {
        "NOT FINISHED"
    } else {
        "NOT COMPLETE"
    };
    let scope = if chosen.len() == of {
        "the game".to_owned()
    } else {
        format!("a part of the game ({} of {of} archives)", chosen.len())
    };
    let mut last = format!(
        "{word}: {scope}: {whole} of {} archives whole, {bytes} bytes of the original, {missing} answers missing",
        chosen.len()
    );
    for (k, r) in REDUCTIONS.iter().enumerate() {
        let n: u64 = sum[..2].iter().map(|t| t.reduced[k]).sum::<u64>()
            + if k == 3 || k == 4 {
                sum[2].reduced[k]
            } else {
                0
            };
        if n != 0 {
            let _ = write!(last, "; {n} x {} ({})", r.0, r.1);
        }
    }
    // a missing range is in the list already; what else the reader said must not pass unseen
    for l in said::take()
        .iter()
        .filter(|l| !l.contains("required range is missing"))
        .take(40)
    {
        println!("reader: {l}");
    }
    println!(
        "{last}; {:.0} s on {} threads",
        begun.elapsed().as_secs_f64(),
        o.threads
    );
    lines.push(last);
    std::fs::write(o.state.join("verdict.txt"), lines.join("\n") + "\n")
        .map_err(|e| e.to_string())?;
    Ok(word == "COMPLETE")
}

fn main() {
    said::listen();
    match all() {
        Ok(true) => {}
        Ok(false) => std::process::exit(1),
        Err(e) => {
            println!("STOPPED: {e}");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pack of `rows`: (original size, decoded size, codec, stored bytes).
    fn pack(rows: &[(u32, u32, u8, &[u8])]) -> Vec<u8> {
        let (table, data) = (48, 48 + 32 * rows.len());
        let (mut head, mut body, mut at) = (vec![], Vec::<u8>::new(), 0u64);
        for &(osz, dsz, codec, stored) in rows {
            head.extend(at.to_le_bytes());
            head.extend(osz.to_le_bytes());
            head.extend(dsz.to_le_bytes());
            head.extend(((data + body.len()) as u64).to_le_bytes());
            head.extend((stored.len() as u32).to_le_bytes());
            head.extend([codec, 0, 0, 0]);
            body.extend(stored);
            at += u64::from(osz);
        }
        let mut out = b"GPK2".to_vec();
        out.extend(2u32.to_le_bytes());
        out.extend(at.to_le_bytes());
        out.extend((rows.len() as u32).to_le_bytes());
        out.extend(0u32.to_le_bytes());
        out.extend(
            [table as u64, data as u64, 0]
                .iter()
                .flat_map(|v| v.to_le_bytes()),
        );
        out.extend(head);
        out.extend(body);
        out
    }

    /// An archive of a head, a zlib stream and a tail; the whole pack passes, and one row taken out, one
    /// byte changed or the marker gone is found and named.
    #[test]
    fn finds_what_is_taken_out() {
        gpk::use_local_overlays_only();
        let dir = tempfile::tempdir().expect("folder");
        let sub = |n: &str| {
            let d = dir.path().join(n);
            std::fs::create_dir_all(&d).expect("folder");
            d
        };
        let (game, index, set, state) = (sub("game"), sub("index"), sub("set"), sub("state"));
        let head: Vec<u8> = (0..5000u32).map(|i| (i * 7) as u8).collect();
        let text = b"a stream the title asks for ".repeat(400);
        let stream = miniz_oxide::deflate::compress_to_vec_zlib(&text, 6);
        let tail = vec![9u8; 3000];
        let whole = [&head[..], &stream, &tail].concat();
        std::fs::write(game.join("a.rpf"), &whole).expect("game");
        let (h, z, t) = (head.len() as u32, stream.len() as u32, tail.len() as u32);
        std::fs::write(
            index.join("a.rpf.gpk"),
            pack(&[
                (h, 0, gpk::RAW, b""),
                (z, text.len() as u32, gpk::XZ, b""),
                (t, 0, gpk::RAW, b""),
            ]),
        )
        .expect("index");
        let mut o = Options {
            packs: vec![set.clone()],
            layers: None,
            game,
            index,
            state,
            sound: BTreeMap::new(),
            unseen: None,
            only: vec![],
            allow: BTreeSet::new(),
            threads: 2,
            seconds: 60,
            deflate: None,
        };
        let run = |o: &Options| {
            let r = check(
                o,
                "a.rpf",
                whole.len() as u64,
                Instant::now() + Duration::from_secs(60),
            )
            .expect("check");
            let list =
                std::fs::read_to_string(o.state.join("a.rpf.missing.txt")).unwrap_or_default();
            (r.complete, r.line, list)
        };
        let good = pack(&[
            (h, h, gpk::RAW, &head),
            (z, z, gpk::RAW, &stream),
            (t, t, gpk::RAW, &tail),
        ]);
        assert!(run(&o).1.contains("no pack in the set"));
        std::fs::write(set.join("a.rpf.gpk"), &good).expect("pack");
        assert!(run(&o).1.contains("no .done marker"));
        std::fs::write(set.join("a.rpf.gpk.done"), "{}").expect("marker");
        let (complete, line, list) = run(&o);
        assert!(complete && list.is_empty(), "{line} {list}");

        let gap = pack(&[
            (h, h, gpk::RAW, &head),
            (z, 0, gpk::ABSENT, b""),
            (t, t, gpk::RAW, &tail),
        ]);
        std::fs::write(set.join("a.rpf.gpk"), gap).expect("pack");
        let (complete, line, list) = run(&o);
        assert!(!complete, "{line}");
        assert_eq!(list, format!("zlib {h} {z} absent\nplain {h} {z} absent\n"));
        // the journal answers a second run
        assert_eq!(run(&o).2, list);

        let mut torn = good.clone();
        *torn.last_mut().expect("bytes") ^= 1;
        std::fs::write(set.join("a.rpf.gpk"), torn).expect("pack");
        o.state = sub("state2");
        let (complete, _, list) = run(&o);
        assert!(!complete);
        assert_eq!(list, format!("plain {} {t} differs\n", h + z));
    }
}
