//! Pipelines earlier runs made, kept across runs and made again early in the next one.
//!
//! A phone's run spends long stretches of its first cutscene making pipelines (some 1,400 new
//! render pipelines there, each 20 ms or more even from the pipeline archive), one frame at a
//! time. The GPU crates know what a pipeline's description holds and how to make one; this module
//! only keeps descriptions, as bytes:
//!
//! * the GPU side calls [`record`] when it first makes a pipeline, with a kind of its own and the
//!   description's bytes (its own format, versioned inside the bytes);
//! * [`Store`] appends the descriptions recorded since the last flush to a file and reads them
//!   back in the next run, in the order they were first recorded (boot, menus, the cutscene...);
//! * the GPU side calls [`set_maker`] once it can make pipelines (its device is up), and a warm-up
//!   ([`warm`], run on threads of the host's) hands it every stored description in that order.
//!
//! The file: [`MAGIC`], then records of a kind (`u32`), a length (`u32`), the key (`u64`,
//! [`key`]), a CRC-32 of the bytes (`u32`) and the bytes, all little-endian. A record that does
//! not check out ends the file: a run that ended in the middle of a write leaves a torn tail,
//! which the next open cuts off.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// The file's first bytes; another value means another layout, and the file starts again.
pub const MAGIC: &[u8; 8] = b"BMWARM1\n";
/// The longest description kept.
pub const MAX_DESCRIPTION: usize = 1 << 20;
const HEADER: usize = 4 + 4 + 8 + 4;

/// What a GPU side calls a kind of description (render, mesh, compute: its own numbers).
pub type Kind = u32;

/// A description recorded or stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub kind: Kind,
    pub key: u64,
    pub bytes: Vec<u8>,
}

impl Entry {
    pub fn new(kind: Kind, bytes: Vec<u8>) -> Entry {
        Entry { kind, key: key(kind, &bytes), bytes }
    }
}

/// What making one description came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Made {
    /// The pipeline was made (or found in the archive) and is kept for the frame that needs it.
    Made,
    /// The pipeline was there already.
    Known,
    /// The description cannot be made in this run (another version of the format, a shader this
    /// build does not have): it is left for good, with why.
    Skipped(String),
    /// Making it failed this time.
    Failed(String),
}

/// How the GPU side makes one description: called on a warm-up thread, one description at a time
/// per thread.
pub type Maker = fn(kind: Kind, bytes: &[u8]) -> Made;

/// A stable 64-bit name of a description: FNV-1a over the kind and the bytes. It is written to the
/// file, so it never changes between builds.
pub fn key(kind: Kind, bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    kind.to_le_bytes()
        .iter()
        .chain(bytes)
        .fold(OFFSET, |h, &b| (h ^ u64::from(b)).wrapping_mul(PRIME))
}

/// CRC-32 (IEEE, reflected), as zlib computes it.
pub fn crc32(bytes: &[u8]) -> u32 {
    static TABLE: OnceLock<[u32; 256]> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, entry) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            *entry = c;
        }
        t
    });
    !bytes.iter().fold(!0u32, |c, &b| table[((c ^ u32::from(b)) & 0xff) as usize] ^ (c >> 8))
}

// What this run records.

#[derive(Default)]
struct Recorder {
    seen: HashSet<u64>,
    fresh: Vec<Entry>,
    /// Bytes of `fresh`, so that a run that records without a store does not grow without end.
    fresh_bytes: usize,
}

/// Most bytes held for the next flush; more are dropped (a run with no store, or a store full).
const MAX_FRESH_BYTES: usize = 32 << 20;

static RECORDER: Mutex<Option<Recorder>> = Mutex::new(None);
static MAKER: OnceLock<Maker> = OnceLock::new();

fn with_recorder<T>(f: impl FnOnce(&mut Recorder) -> T) -> T {
    let mut guard = RECORDER.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(guard.get_or_insert_with(Recorder::default))
}

/// Notes a description the GPU side has just made a pipeline from. Returns whether it is new to
/// this run and the stored ones: only new ones are written at the next flush. Cheap enough for
/// each new pipeline (a hash and a set lookup).
pub fn record(kind: Kind, bytes: &[u8]) -> bool {
    if bytes.len() > MAX_DESCRIPTION {
        return false;
    }
    let key = key(kind, bytes);
    with_recorder(|r| {
        if !r.seen.insert(key) {
            return false;
        }
        if r.fresh_bytes + bytes.len() <= MAX_FRESH_BYTES {
            r.fresh_bytes += bytes.len();
            r.fresh.push(Entry { kind, key, bytes: bytes.to_vec() });
        }
        true
    })
}

/// Marks descriptions as already stored, so that making them again does not record them twice.
pub fn known(entries: &[Entry]) {
    with_recorder(|r| r.seen.extend(entries.iter().map(|e| e.key)));
}

/// The descriptions recorded since the last call, in the order they were recorded.
pub fn take_recorded() -> Vec<Entry> {
    with_recorder(|r| {
        r.fresh_bytes = 0;
        std::mem::take(&mut r.fresh)
    })
}

/// The GPU side says how it makes a description, once it can. Later calls are ignored.
pub fn set_maker(make: Maker) {
    let _ = MAKER.set(make);
}

/// The maker, once the GPU side has set one.
pub fn maker() -> Option<Maker> {
    MAKER.get().copied()
}

// The file.

/// The file of stored descriptions, open for appending.
pub struct Store {
    path: PathBuf,
    file: File,
    len: u64,
    max: u64,
}

impl Store {
    /// Opens (or makes) the store at `path` and reads what it holds: each description once, in
    /// the order first stored. A torn or damaged tail is cut off, and a file of another layout
    /// starts again. `max` is the most bytes the file may grow to.
    pub fn open(path: &Path, max: u64) -> io::Result<(Store, Vec<Entry>)> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
        let mut data = Vec::new();
        file.read_to_end(&mut data)?;
        let (entries, good) = if data.starts_with(MAGIC) {
            parse(&data)
        } else {
            (Vec::new(), 0)
        };
        if good == 0 {
            file.set_len(0)?;
            file.seek(SeekFrom::Start(0))?;
            file.write_all(MAGIC)?;
        } else if good < data.len() {
            file.set_len(good as u64)?;
        }
        let len = (good.max(MAGIC.len())) as u64;
        file.seek(SeekFrom::Start(len))?;
        let mut seen = HashSet::new();
        let entries = entries.into_iter().filter(|e| seen.insert(e.key)).collect();
        Ok((Store { path: path.to_owned(), file, len, max }, entries))
    }

    /// Appends `entries` while the file stays within its most bytes, and returns how many went in.
    pub fn append(&mut self, entries: &[Entry]) -> io::Result<usize> {
        let mut out = Vec::new();
        let mut n = 0;
        for e in entries {
            if e.bytes.len() > MAX_DESCRIPTION {
                continue;
            }
            let size = (HEADER + e.bytes.len()) as u64;
            if self.len + out.len() as u64 + size > self.max {
                break;
            }
            out.extend(e.kind.to_le_bytes());
            out.extend((e.bytes.len() as u32).to_le_bytes());
            out.extend(e.key.to_le_bytes());
            out.extend(crc32(&e.bytes).to_le_bytes());
            out.extend(&e.bytes);
            n += 1;
        }
        if !out.is_empty() {
            self.file.write_all(&out)?;
            self.file.flush()?;
            self.len += out.len() as u64;
        }
        Ok(n)
    }

    /// The file's size.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether the file holds no description.
    pub fn is_empty(&self) -> bool {
        self.len <= MAGIC.len() as u64
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// The records of a file that starts with [`MAGIC`], and the length of its good part.
fn parse(data: &[u8]) -> (Vec<Entry>, usize) {
    let mut at = MAGIC.len();
    let mut entries = Vec::new();
    while data.len() >= at + HEADER {
        let word = |o: usize| u32::from_le_bytes(data[at + o..at + o + 4].try_into().unwrap());
        let (kind, len) = (word(0), word(4) as usize);
        let key_ = u64::from_le_bytes(data[at + 8..at + 16].try_into().unwrap());
        let crc = word(16);
        if len > MAX_DESCRIPTION || data.len() < at + HEADER + len {
            break;
        }
        let bytes = &data[at + HEADER..at + HEADER + len];
        if crc32(bytes) != crc || key(kind, bytes) != key_ {
            break;
        }
        entries.push(Entry { kind, key: key_, bytes: bytes.to_vec() });
        at += HEADER + len;
    }
    (entries, at)
}

// The warm-up.

/// What a warm-up came to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Warmed {
    pub made: usize,
    pub known: usize,
    pub skipped: usize,
    pub failed: usize,
    /// Descriptions not reached (stopped).
    pub left: usize,
    /// The first reason a description was skipped or failed, for the log.
    pub first_problem: Option<String>,
}

/// Makes `entries` in order with `make`, until `stop` says to stop (checked before each one).
/// Several threads share one warm-up by sharing `next`, the index of the next description to take.
pub fn warm(
    entries: &[Entry],
    next: &std::sync::atomic::AtomicUsize,
    make: &dyn Fn(Kind, &[u8]) -> Made,
    stop: &dyn Fn() -> bool,
) -> Warmed {
    use std::sync::atomic::Ordering;
    let mut w = Warmed::default();
    loop {
        if stop() {
            let i = next.load(Ordering::Relaxed).min(entries.len());
            w.left = entries.len() - i;
            break;
        }
        let i = next.fetch_add(1, Ordering::Relaxed);
        let Some(e) = entries.get(i) else {
            break;
        };
        match make(e.kind, &e.bytes) {
            Made::Made => w.made += 1,
            Made::Known => w.known += 1,
            Made::Skipped(why) => {
                w.skipped += 1;
                w.first_problem.get_or_insert(why);
            }
            Made::Failed(why) => {
                w.failed += 1;
                w.first_problem.get_or_insert(why);
            }
        }
    }
    w
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn entry(kind: Kind, text: &str) -> Entry {
        Entry::new(kind, text.as_bytes().to_vec())
    }

    #[test]
    fn the_key_and_crc_are_stable() {
        // FNV-1a of the kind's four bytes and the bytes, and zlib's CRC-32 check value: both are
        // written to files, so neither may change.
        assert_eq!(key(0, b""), 0x4d25_767f_9dce_13f5);
        assert_eq!(key(7, b"abc"), 0x19cd_ef75_27e4_10e6);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_ne!(key(1, b"abc"), key(2, b"abc"));
        assert_ne!(key(1, b"abc"), key(1, b"abd"));
        assert_eq!(key(7, b"abc"), key(7, b"abc"));
    }

    #[test]
    fn a_store_keeps_what_was_appended_in_order_across_opens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p/recorded.bin");
        let (mut store, got) = Store::open(&path, 1 << 20).unwrap();
        assert!(got.is_empty() && store.is_empty());
        let a = [entry(1, "first"), entry(2, "second"), entry(1, "third")];
        assert_eq!(store.append(&a).unwrap(), 3);
        drop(store);
        let (mut store, got) = Store::open(&path, 1 << 20).unwrap();
        assert_eq!(got, a);
        // Appending again after an open goes after what was there; a repeat is read once.
        assert_eq!(store.append(&[entry(3, "fourth"), entry(1, "first")]).unwrap(), 2);
        drop(store);
        let (_, got) = Store::open(&path, 1 << 20).unwrap();
        let names: Vec<_> = got.iter().map(|e| String::from_utf8(e.bytes.clone()).unwrap()).collect();
        assert_eq!(names, ["first", "second", "third", "fourth"]);
    }

    #[test]
    fn a_torn_tail_is_cut_off_and_later_appends_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recorded.bin");
        let (mut store, _) = Store::open(&path, 1 << 20).unwrap();
        store.append(&[entry(1, "kept"), entry(1, "torn")]).unwrap();
        drop(store);
        let full = std::fs::metadata(&path).unwrap().len();
        // A run that ended in the middle of its last record.
        OpenOptions::new().write(true).open(&path).unwrap().set_len(full - 2).unwrap();
        let (mut store, got) = Store::open(&path, 1 << 20).unwrap();
        assert_eq!(got, [entry(1, "kept")]);
        store.append(&[entry(2, "after")]).unwrap();
        drop(store);
        let (_, got) = Store::open(&path, 1 << 20).unwrap();
        assert_eq!(got, [entry(1, "kept"), entry(2, "after")]);
    }

    #[test]
    fn a_damaged_record_ends_the_file_and_another_layout_starts_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recorded.bin");
        let (mut store, _) = Store::open(&path, 1 << 20).unwrap();
        store.append(&[entry(1, "one"), entry(1, "two")]).unwrap();
        drop(store);
        let mut data = std::fs::read(&path).unwrap();
        let last = data.len() - 1;
        data[last] ^= 0xff; // the second record's last byte
        std::fs::write(&path, &data).unwrap();
        let (_, got) = Store::open(&path, 1 << 20).unwrap();
        assert_eq!(got, [entry(1, "one")]);
        std::fs::write(&path, b"BMWARM0\nanything").unwrap();
        let (store, got) = Store::open(&path, 1 << 20).unwrap();
        assert!(got.is_empty() && store.is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), MAGIC);
    }

    #[test]
    fn a_full_store_takes_no_more() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recorded.bin");
        let one = (HEADER + 5) as u64;
        let (mut store, _) = Store::open(&path, MAGIC.len() as u64 + 2 * one).unwrap();
        let got = store.append(&[entry(1, "aaaaa"), entry(1, "bbbbb"), entry(1, "ccccc")]).unwrap();
        assert_eq!(got, 2);
        assert_eq!(store.append(&[entry(1, "ddddd")]).unwrap(), 0);
        assert_eq!(store.len(), MAGIC.len() as u64 + 2 * one);
    }

    #[test]
    fn a_warm_up_makes_each_in_order_and_counts_what_came_of_it() {
        let entries = [entry(1, "a"), entry(1, "b"), entry(2, "c"), entry(1, "d")];
        let seen = Mutex::new(Vec::new());
        let make = |kind: Kind, bytes: &[u8]| {
            seen.lock().unwrap().push(String::from_utf8(bytes.to_vec()).unwrap());
            match (kind, bytes) {
                (2, _) => Made::Skipped("another version".into()),
                (_, b"b") => Made::Known,
                (_, b"d") => Made::Failed("no shader".into()),
                _ => Made::Made,
            }
        };
        let w = warm(&entries, &AtomicUsize::new(0), &make, &|| false);
        assert_eq!(*seen.lock().unwrap(), ["a", "b", "c", "d"]);
        assert_eq!((w.made, w.known, w.skipped, w.failed, w.left), (1, 1, 1, 1, 0));
        assert_eq!(w.first_problem.as_deref(), Some("another version"));
    }

    #[test]
    fn a_warm_up_stops_when_told_and_threads_share_one() {
        let entries: Vec<_> = (0..100).map(|i| entry(1, &i.to_string())).collect();
        let made = AtomicUsize::new(0);
        let make = |_: Kind, _: &[u8]| {
            made.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Made::Made
        };
        let next = AtomicUsize::new(0);
        let w = warm(&entries, &next, &make, &|| made.load(std::sync::atomic::Ordering::SeqCst) >= 10);
        assert_eq!((w.made, w.left), (10, 90));
        // Two threads finish the rest between them, each description once.
        let rest: Vec<Warmed> = std::thread::scope(|s| {
            let t: Vec<_> = (0..2).map(|_| s.spawn(|| warm(&entries, &next, &make, &|| false))).collect();
            t.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert_eq!(rest.iter().map(|w| w.made).sum::<usize>(), 90);
        assert_eq!(made.load(std::sync::atomic::Ordering::SeqCst), 100);
    }

    #[test]
    fn recording_notes_each_description_once_and_skips_stored_ones() {
        // The recorder is process-wide: use kinds no other test uses.
        known(&[entry(901, "stored")]);
        assert!(!record(901, b"stored"));
        assert!(record(901, b"new"));
        assert!(!record(901, b"new"));
        assert!(record(902, b"new"));
        let got: Vec<_> = take_recorded().into_iter().filter(|e| e.kind >= 901).collect();
        assert_eq!(got, [entry(901, "new"), entry(902, "new")]);
        assert!(take_recorded().iter().all(|e| e.kind < 901));
        assert!(!record(901, &vec![0; MAX_DESCRIPTION + 1]));
    }
}
