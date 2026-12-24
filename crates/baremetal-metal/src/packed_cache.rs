//! Read-only, independently compressed entries of a generated shader cache.
//! Only the sorted index is kept in memory. An entry is the original sealed file,
//! including its digest. Callers apply the same validation as for a loose entry.
//! The PC writer keeps aliases as separate keys sharing one extent.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub const NAME: &str = "entries.bmc";
const HEADER: usize = 16;
const ROW: usize = 48;
const MAX_ROWS: usize = 200_000;
const MAX_ENTRY: usize = 16 << 20;

pub struct PackedCache {
    index: Vec<u8>,
    file: File,
    #[cfg(not(unix))]
    seek: std::sync::Mutex<()>,
}

/// Where a look-up in a cache ended that is kept packed, as single files, or both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Packed,
    /// The phone's own copy, made on the phone.
    Own,
    Loose,
    Nowhere,
}

/// Where the look-ups ended since the start.
#[derive(Debug, Default)]
pub struct Served {
    ended: [AtomicU64; 4],
    unusable: AtomicU64,
}

impl Served {
    pub const fn new() -> Served {
        Served { ended: [const { AtomicU64::new(0) }; 4], unusable: AtomicU64::new(0) }
    }

    pub fn count(&self, source: Source) {
        self.ended[source as usize].fetch_add(1, Relaxed);
    }

    /// The pack has the entry, but it cannot be used. The look-up goes on to the single files without a word; once
    /// those are deleted, that is a shader less.
    pub fn count_unusable(&self) {
        self.unusable.fetch_add(1, Relaxed);
    }

    /// The counts now. `entries`: how many the pack has, if one is open.
    pub fn now(&self, entries: Option<usize>) -> Counts {
        Counts { ended: std::array::from_fn(|i| self.ended[i].load(Relaxed)), unusable: self.unusable.load(Relaxed), entries }
    }
}

/// [`Served`] at one moment, or between two.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    ended: [u64; 4],
    pub unusable: u64,
    pub entries: Option<usize>,
}

impl Counts {
    pub fn of(&self, source: Source) -> u64 {
        self.ended[source as usize]
    }

    /// What came to it after `earlier`.
    pub fn since(&self, earlier: &Counts) -> Counts {
        Counts {
            ended: std::array::from_fn(|i| self.ended[i].saturating_sub(earlier.ended[i])),
            unusable: self.unusable.saturating_sub(earlier.unusable),
            entries: self.entries,
        }
    }
}

impl std::fmt::Display for Counts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [packed, own, loose, missing] = self.ended;
        match self.entries {
            Some(entries) => write!(f, "{packed} packed (pack of {entries}, {} unusable)", self.unusable)?,
            None => write!(f, "{packed} packed (no pack)")?,
        }
        write!(f, ", {own} made here, {loose} loose, {missing} not found")
    }
}

/// The app's line of its shader files. Loose files are deleted by what it says, and the PC's tool for that reads it, so
/// its words stay as they are. `translations`: `None` where nothing counts them (no cache could be opened); that must
/// not read like a start that needed no loose file.
pub fn line(when: &str, libraries: &Counts, translations: Option<&Counts>) -> String {
    let translations = translations.map_or_else(|| "not counted, there is no cache".to_owned(), Counts::to_string);
    format!("shader files {when}: libraries {libraries}; translations {translations}")
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("fixed-width field"))
}

fn extent(row: &[u8]) -> (u64, usize, usize) {
    let offset = u64::from_le_bytes(row[32..40].try_into().expect("fixed-width field"));
    (offset, u32_at(row, 40) as usize, u32_at(row, 44) as usize)
}

impl PackedCache {
    /// The sidecar is optional. A missing or damaged sidecar leaves loose caches usable.
    pub fn in_dir(dir: &Path) -> Option<Self> {
        match Self::open(&dir.join(NAME)) {
            Ok(cache) => Some(cache),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => {
                tracing::warn!(error = %e, "ignoring unusable compressed shader cache");
                None
            }
        }
    }

    fn open(path: &Path) -> io::Result<Self> {
        let mut file = File::open(path)?;
        let size = file.metadata()?.len();
        let mut header = [0u8; HEADER];
        file.read_exact(&mut header)?;
        let count = u32_at(&header, 8) as usize;
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "invalid shader cache index");
        if &header[..8] != b"BMCACHE1" || count == 0 || count > MAX_ROWS {
            return Err(bad());
        }
        let start = (HEADER + ROW * count) as u64;
        if size < start {
            return Err(bad());
        }
        let mut index = vec![0; ROW * count];
        file.read_exact(&mut index)?;
        if crc32fast::hash(&index) != u32_at(&header, 12) {
            return Err(bad());
        }
        let mut previous = None;
        for row in index.chunks_exact(ROW) {
            let (offset, stored, raw) = extent(row);
            if previous.is_some_and(|key| key >= &row[..32])
                || raw > MAX_ENTRY
                || stored == 0
                || stored > raw
                || offset < start
                || offset > size
                || stored as u64 > size - offset
            {
                return Err(bad());
            }
            previous = Some(&row[..32]);
        }
        Ok(Self {
            index,
            file,
            #[cfg(not(unix))]
            seek: std::sync::Mutex::new(()),
        })
    }

    fn find(&self, hex: &str) -> Option<&[u8]> {
        let key = blake3::Hash::from_hex(hex).ok()?;
        let (mut lo, mut hi) = (0, self.index.len() / ROW);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let row = &self.index[mid * ROW..(mid + 1) * ROW];
            match row[..32].cmp(key.as_bytes()) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(row),
            }
        }
        None
    }

    pub fn entries(&self) -> usize {
        self.index.len() / ROW
    }

    pub fn contains(&self, key: &str) -> bool {
        self.find(key).is_some()
    }

    /// iOS reads each entry by offset, without a shared seek position or a lock
    /// across workers. The portable fallback only serializes the file access.
    pub fn read(&self, key: &str) -> Option<Vec<u8>> {
        let (offset, stored, raw) = extent(self.find(key)?);
        let mut data = vec![0; stored];
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            self.file.read_exact_at(&mut data, offset).ok()?;
        }
        #[cfg(not(unix))]
        {
            use std::io::{Seek, SeekFrom};
            let _guard = self.seek.lock().ok()?;
            let mut f = &self.file;
            f.seek(SeekFrom::Start(offset)).ok()?;
            f.read_exact(&mut data).ok()?;
        }
        if raw == stored {
            return Some(data);
        }
        let mut bytes = vec![0; raw];
        let n = miniz_oxide::inflate::decompress_slice_iter_to_slice(
            &mut bytes,
            std::iter::once(data.as_slice()),
            true,
            false,
        )
        .ok()?;
        (n == raw).then_some(bytes)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A pack of `entries` in `dir`, kept as they are.
    pub(crate) fn write(dir: &Path, entries: &[(&str, &[u8])]) {
        let mut entries: Vec<_> = entries.iter().map(|(key, bytes)| (*blake3::Hash::from_hex(key).unwrap().as_bytes(), *bytes)).collect();
        entries.sort_unstable();
        let mut at = (HEADER + ROW * entries.len()) as u64;
        let (mut index, mut data) = (Vec::new(), Vec::new());
        for (key, bytes) in &entries {
            index.extend(key);
            index.extend(at.to_le_bytes());
            index.extend([(bytes.len() as u32).to_le_bytes(); 2].concat());
            data.extend(*bytes);
            at += bytes.len() as u64;
        }
        let head = [(entries.len() as u32).to_le_bytes(), crc32fast::hash(&index).to_le_bytes()].concat();
        std::fs::write(dir.join(NAME), [b"BMCACHE1".as_slice(), &head, &index, &data].concat()).unwrap();
    }

    fn file() -> Vec<u8> {
        let z = miniz_oxide::deflate::compress_to_vec_zlib(&[42; 2048], 6);
        let mut index = Vec::new();
        let first = (HEADER + 3 * ROW) as u64;
        let stored = z.len() as u32;
        for (k, off, len, raw) in [
            (1, first, stored, 2048u32),
            (2, first + stored as u64, 3, 3),
            (3, first, stored, 2048),
        ] {
            index.extend_from_slice(&[k; 32]);
            index.extend_from_slice(&off.to_le_bytes());
            index.extend_from_slice(&len.to_le_bytes());
            index.extend_from_slice(&raw.to_le_bytes());
        }
        let mut result = b"BMCACHE1".to_vec();
        result.extend_from_slice(&3u32.to_le_bytes());
        result.extend_from_slice(&crc32fast::hash(&index).to_le_bytes());
        result.extend(index);
        result.extend(z);
        result.extend(b"raw");
        result
    }

    #[test]
    fn the_line_keeps_its_words_and_does_not_give_noughts_for_what_nobody_counted() {
        let (libraries, translations) = (Served::new(), Served::new());
        for (served, packed) in [(&libraries, 193), (&translations, 4096)] {
            (0..packed).for_each(|_| served.count(Source::Packed));
        }
        translations.count(Source::Own);
        translations.count(Source::Loose);
        translations.count_unusable();
        let (libraries, translations) = (libraries.now(Some(62_059)), translations.now(Some(25_745)));
        assert_eq!(
            line("60 s after the start", &libraries, Some(&translations)),
            "shader files 60 s after the start: libraries 193 packed (pack of 62059, 0 unusable), 0 made here, 0 loose, 0 not found; \
             translations 4096 packed (pack of 25745, 1 unusable), 1 made here, 1 loose, 0 not found"
        );
        let uncounted = line("60 s after the start", &libraries, None);
        assert!(uncounted.ends_with("0 not found; translations not counted, there is no cache"), "{uncounted}");
    }

    #[test]
    fn entries_are_independent_aliases_and_safe_for_parallel_reads() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(NAME), file()).unwrap();
        let cache = PackedCache::in_dir(dir.path()).unwrap();
        std::thread::scope(|scope| {
            for i in 0..6 {
                let c = &cache;
                scope.spawn(move || {
                    for _ in 0..24 {
                        let key = format!("{:02x}", 1 + i % 3).repeat(32);
                        let expected = if i % 3 == 1 {
                            b"raw".to_vec()
                        } else {
                            vec![42; 2048]
                        };
                        assert_eq!(c.read(&key).unwrap(), expected);
                    }
                });
            }
        });
        assert!(!cache.contains("invalid"));
        assert!(cache.read(&"04".repeat(32)).is_none());
    }

    #[test]
    fn reject_bad_lengths_order_checksum_and_corrupt_compression() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(NAME);
        let open = |data: &[u8]| {
            std::fs::write(&path, data).unwrap();
            PackedCache::in_dir(dir.path())
        };
        let good = file();
        for length in [0, HEADER - 1, HEADER + 2 * ROW, good.len() - 1] {
            assert!(open(&good[..length]).is_none());
        }
        for at in [0, 10, 12, HEADER + ROW] {
            let mut bad = good.clone();
            bad[at] ^= 255;
            assert!(open(&bad).is_none());
        }
        for (field, value) in [(ROW, 0), (32, 0), (39, 255), (40, 255), (47, 2)] {
            let mut bad = good.clone();
            bad[HEADER + field] = value;
            let crc = crc32fast::hash(&bad[HEADER..HEADER + 3 * ROW]);
            bad[12..16].copy_from_slice(&crc.to_le_bytes());
            assert!(open(&bad).is_none());
        }
        let mut damaged = good;
        damaged[HEADER + 3 * ROW] ^= 255;
        let cache = open(&damaged).unwrap();
        assert!(cache.read(&"01".repeat(32)).is_none());
        assert_eq!(cache.read(&"02".repeat(32)).unwrap(), b"raw");
    }
}
