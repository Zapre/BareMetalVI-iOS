//! Packs the graphics programs as the converter leaves them, a file for each, into the two files the app reads. The
//! same as `tools/ios/pack_graphics.py`: 81,000 small files are too many for a cable and for a check at every start.
//!
//! `entries.bmc` begins with `BMCACHE1`, the number of rows and the CRC-32 of the rows. The rows follow in the order
//! of their keys: key (32 bytes), place (8), size here (4), size unpacked (4). Then come the entries, each by itself:
//! zlib, or as it is where that is not smaller. Entries that are the same are there once.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, PoisonError};

use baremetal_json::object;

use crate::look::is_key;
use crate::sha::{Digest, from_hex, sha256};
use crate::trouble::{CHANGE, Halt, Kind, Trouble};
use crate::work::Control;
use crate::{files, lock};

const NAME: &str = "entries.bmc";
/// What the app's reader takes (`crates/baremetal-metal/src/packed_cache.rs`).
const MOST_ROWS: usize = 200_000;
const MOST_BYTES: u64 = 16 << 20;
/// What the app makes ready before the first start.
const LISTS: [&str; 3] = ["created-pipelines.bin", "created-shaders.bin", "limits"];
/// So many files are read and squeezed at once.
const GROUP: usize = 64;
/// What stays free on the drive the pack is written to.
const SPARE: u64 = 1_000_000_000;
/// Beside a pack: what it was made from.
const FROM: &str = "made-from.json";

/// Graphics programs that are not packed yet.
#[derive(Clone, Debug, PartialEq)]
pub struct Loose {
    /// The folder with `PREBUILT` and a file for each program.
    pub folder: PathBuf,
    /// The same shaders in their first form, if they lie beside it. They save the iPhone work.
    pub translations: Option<PathBuf>,
    pub count: usize,
    /// With the translations.
    pub bytes: u64,
    /// When the last of them was written.
    pub newest: u64,
}

struct One {
    key: String,
    path: PathBuf,
    bytes: u64,
    changed: u64,
}

impl Loose {
    pub fn read(folder: &Path) -> Option<Loose> {
        if !folder.join("PREBUILT").is_file() {
            return None;
        }
        let programs = one_for_each(folder, "");
        if programs.is_empty() {
            return None;
        }
        let translations = translations_beside(folder);
        let more = translations.as_deref().map(shards).unwrap_or_default();
        let all = || programs.iter().chain(&more);
        Some(Loose {
            folder: folder.to_owned(),
            count: programs.len(),
            bytes: all().map(|e| e.bytes).sum(),
            newest: all().map(|e| e.changed).max().unwrap_or(0),
            translations,
        })
    }

    /// About how large the pack will be: 6.4 GB became 4.2 GB (measured on 23 December 2026).
    pub fn packed_bytes(&self) -> u64 {
        self.bytes / 3 * 2
    }

    /// Whether `to` holds the pack of exactly these.
    pub fn is_packed_in(&self, to: &Path) -> bool {
        let text = std::fs::read_to_string(to.join(FROM)).unwrap_or_default();
        text == self.note() && crate::pieces::graphics_in(to).is_some()
    }

    fn note(&self) -> String {
        object([
            ("folder", self.folder.display().to_string().into()),
            ("count", self.count.into()),
            ("bytes", self.bytes.into()),
            ("newest", self.newest.to_string().into()),
        ])
        .to_string()
    }

    /// Writes the pack into `to`, which belongs to this program.
    pub fn pack(
        &self,
        to: &Path,
        threads: usize,
        control: &Control,
        free: &(dyn Fn() -> Option<u64> + Sync),
    ) -> Result<(), Halt> {
        let place = |e: std::io::Error| Trouble::place(to, &e);
        _ = std::fs::remove_file(to.join(FROM));
        let home = to.join("library-cache");
        let mut work = vec![(one_for_each(&self.folder, ""), home.clone())];
        if let Some(folder) = &self.translations {
            let name = folder.file_name().unwrap_or_default();
            work.push((shards(folder), to.join("translations").join(name)));
        }
        for (entries, folder) in work.iter().filter(|(entries, _)| !entries.is_empty()) {
            if entries.len() > MOST_ROWS {
                return Err(odd(
                    &self.folder,
                    format!("{} files, the app reads {MOST_ROWS}", entries.len()),
                )
                .into());
            }
            std::fs::create_dir_all(folder).map_err(place)?;
            write(entries, &folder.join(NAME), threads, control, free)?;
        }
        let copy = |name: &str| -> Result<(), Halt> {
            let (from, to) = (self.folder.join(name), home.join(name));
            let bytes = std::fs::read(&from).map_err(|e| Trouble::source(&from, &e))?;
            if let Some(folder) = to.parent() {
                std::fs::create_dir_all(folder).map_err(place)?;
            }
            Ok(std::fs::write(&to, bytes).map_err(place)?)
        };
        copy("PREBUILT")?;
        for name in LISTS {
            let name = format!("compile-once/{name}");
            if self.folder.join(&name).is_file() {
                copy(&name)?;
            }
        }
        files::write_whole(&to.join(FROM), &self.note()).map_err(place)?;
        Ok(())
    }
}

/// Takes away what [`Loose::pack`] wrote into `to`, and nothing else.
pub fn remove(to: &Path) {
    let home = to.join("library-cache");
    let lists = home.join("compile-once");
    let translations = to.join("translations");
    let inner = std::fs::read_dir(&translations)
        .into_iter()
        .flatten()
        .flatten();
    let inner: Vec<PathBuf> = inner.map(|e| e.path()).collect();
    let mut ours = vec![to.join(FROM), home.join(NAME), home.join("PREBUILT")];
    ours.extend(LISTS.iter().map(|name| lists.join(name)));
    ours.extend(inner.iter().map(|folder| folder.join(NAME)));
    for file in ours {
        _ = std::fs::remove_file(file);
    }
    // Only empty ones go.
    for folder in inner.iter().chain([&lists, &home, &translations]) {
        _ = std::fs::remove_dir(folder);
    }
    _ = std::fs::remove_dir(to);
}

fn odd(folder: &Path, detail: impl std::fmt::Display) -> Trouble {
    Trouble::new(
        Kind::Source,
        "Files damaged",
        format!(
            "The graphics programs in {} cannot be used.",
            folder.display()
        ),
        &format!("Press {CHANGE} and take another folder with graphics programs."),
        detail,
    )
}

/// The files in `folder` whose names are keys, if `before` stands in front of them; in the order of their keys.
fn one_for_each(folder: &Path, before: &str) -> Vec<One> {
    let found = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let mut out: Vec<One> = found
        .filter_map(|entry| {
            let key = format!("{before}{}", entry.file_name().to_string_lossy());
            let meta = entry
                .metadata()
                .ok()
                .filter(|m| is_key(&key) && m.is_file())?;
            Some(One {
                key,
                path: entry.path(),
                bytes: meta.len(),
                changed: files::changed(&meta),
            })
        })
        .collect();
    out.sort_by(|a, b| a.key.cmp(&b.key));
    out
}

/// The files of `folder`/ab/cdef...
fn shards(folder: &Path) -> Vec<One> {
    let found = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let mut names: Vec<String> = found
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name.len() == 2)
        .collect();
    names.sort();
    let inner = names
        .iter()
        .map(|name| one_for_each(&folder.join(name), name));
    inner.flatten().collect()
}

/// `translations/<translator>` beside the programs. Of several the one that was written last.
fn translations_beside(folder: &Path) -> Option<PathBuf> {
    let found = std::fs::read_dir(folder.parent()?.join("translations")).ok()?;
    let translators = found.flatten().filter(|e| {
        let name = e.file_name();
        crate::pieces::is_translator(&name.to_string_lossy()) && e.path().is_dir()
    });
    let when = |e: &std::fs::DirEntry| e.metadata().ok().map(|m| files::changed(&m));
    translators.max_by_key(when).map(|e| e.path())
}

struct Packed {
    bytes: usize,
    digest: Digest,
    data: Vec<u8>,
}

fn squeeze(one: &One) -> Result<Packed, Halt> {
    let data = std::fs::read(&one.path).map_err(|e| Trouble::source(&one.path, &e))?;
    if data.is_empty() || data.len() as u64 > MOST_BYTES {
        return Err(odd(&one.path, format!("{} bytes", data.len())).into());
    }
    let mut small = vec![0; zlib_rs::compress_bound(data.len())];
    let how = zlib_rs::DeflateConfig::new(9);
    let (small, code) = zlib_rs::compress_slice(&mut small, &data, how);
    let smaller = code == zlib_rs::ReturnCode::Ok && small.len() < data.len();
    let small = smaller.then(|| small.to_vec());
    Ok(Packed {
        bytes: data.len(),
        digest: sha256(&data),
        data: small.unwrap_or(data),
    })
}

/// Groups that are squeezed and wait for their turn to be written.
#[derive(Default)]
struct Ready {
    groups: BTreeMap<usize, Result<Vec<Packed>, Halt>>,
    written: usize,
}

fn write(
    entries: &[One],
    target: &Path,
    threads: usize,
    control: &Control,
    free: &(dyn Fn() -> Option<u64> + Sync),
) -> Result<(), Halt> {
    let (next, over) = (AtomicUsize::new(0), AtomicBool::new(false));
    let (ready, turned) = (Mutex::new(Ready::default()), Condvar::new());
    let groups: Vec<&[One]> = entries.chunks(GROUP).collect();
    let wait = |held| turned.wait(held).unwrap_or_else(PoisonError::into_inner);
    let squeezing = || {
        while !over.load(Relaxed) {
            let at = next.fetch_add(1, Relaxed);
            let Some(group) = groups.get(at) else { return };
            {
                // Not further ahead of the writing than what fits into memory.
                let mut held = lock(&ready);
                while at > held.written + 4 * threads && !over.load(Relaxed) {
                    held = wait(held);
                }
            }
            let packed = control
                .go()
                .and_then(|()| group.iter().map(squeeze).collect());
            lock(&ready).groups.insert(at, packed);
            turned.notify_all();
        }
    };
    std::thread::scope(|scope| {
        for _ in 0..threads.max(1) {
            scope.spawn(squeezing);
        }
        let take = |at: usize| {
            let mut held = lock(&ready);
            loop {
                if let Some(group) = held.groups.remove(&at) {
                    held.written = at + 1;
                    turned.notify_all();
                    return group;
                }
                held = wait(held);
            }
        };
        let end = write_all(&groups, target, &take, control, free);
        over.store(true, Relaxed);
        // Whoever is about to wait has looked at `over` before this lock or will see it after.
        drop(lock(&ready));
        turned.notify_all();
        end
    })
}

fn write_all(
    groups: &[&[One]],
    target: &Path,
    take: &dyn Fn(usize) -> Result<Vec<Packed>, Halt>,
    control: &Control,
    free: &(dyn Fn() -> Option<u64> + Sync),
) -> Result<(), Halt> {
    let place = |e: std::io::Error| Trouble::place(target, &e);
    let new = files::with_ending(target, ".new");
    let out = File::create(&new).map_err(place)?;
    let count: usize = groups.iter().map(|g| g.len()).sum();
    let mut at = 16 + 48 * count as u64;
    let mut rows = Vec::with_capacity(48 * count);
    let mut places: HashMap<Digest, (u64, u32)> = HashMap::new();
    let mut asked = 0;
    for (i, group) in groups.iter().enumerate() {
        if at >= asked {
            if let Some(have) = free().filter(|have| *have < SPARE) {
                return Err(Trouble::full(target, SPARE, have).into());
            }
            asked = at + (256 << 20);
        }
        for (one, packed) in group.iter().zip(take(i)?) {
            let (from, stored) = match places.get(&packed.digest) {
                Some(there) => *there,
                None => {
                    let there = (at, packed.data.len() as u32);
                    files::write_at(&out, &packed.data, at).map_err(place)?;
                    at += packed.data.len() as u64;
                    places.insert(packed.digest, there);
                    there
                }
            };
            rows.extend(from_hex(&one.key).unwrap_or_default());
            rows.extend(from.to_le_bytes());
            rows.extend(stored.to_le_bytes());
            rows.extend((packed.bytes as u32).to_le_bytes());
            control.moved(one.bytes);
        }
    }
    let mut head = b"BMCACHE1".to_vec();
    head.extend((count as u32).to_le_bytes());
    head.extend(zlib_rs::crc32::crc32(0, &rows).to_le_bytes());
    head.extend(rows);
    files::write_at(&out, &head, 0).map_err(place)?;
    out.sync_all().map_err(place)?;
    drop(out);
    std::fs::rename(&new, target).map_err(place)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{noise, put};

    /// Reads a pack as the app does.
    fn read(path: &Path) -> BTreeMap<String, Vec<u8>> {
        let data = std::fs::read(path).unwrap();
        assert_eq!(&data[..8], b"BMCACHE1");
        let word = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
        let rows = &data[16..16 + 48 * word(8)];
        assert_eq!(zlib_rs::crc32::crc32(0, rows), word(12) as u32);
        let mut out = BTreeMap::new();
        for row in rows.as_chunks::<48>().0 {
            let from = u64::from_le_bytes(row[32..40].try_into().unwrap()) as usize;
            let size = |at: usize| u32::from_le_bytes(row[at..at + 4].try_into().unwrap()) as usize;
            let (stored, unpacked) = (size(40), size(44));
            let there = &data[from..from + stored];
            let mut plain = vec![0; unpacked];
            let plain = match stored == unpacked {
                true => there.to_vec(),
                false => {
                    let how = zlib_rs::InflateConfig::default();
                    let (plain, code) = zlib_rs::decompress_slice(&mut plain, there, how);
                    assert_eq!(code, zlib_rs::ReturnCode::Ok);
                    plain.to_vec()
                }
            };
            out.insert(baremetal_setup::hex(&row[..32]), plain);
        }
        out
    }

    fn library(at: &Path) -> BTreeMap<String, Vec<u8>> {
        let mut all = BTreeMap::new();
        for i in 0..200u64 {
            // Some can be made smaller, some cannot, and some are the same.
            let bytes = match i % 4 {
                0 => vec![i as u8; 3000],
                1 => noise(i, 900),
                2 => b"the same for all".repeat(40),
                _ => noise(i, 50).repeat(30),
            };
            let key = baremetal_setup::hex(&sha256(&i.to_le_bytes()));
            put(&at.join("metal-cache").join(&key), &bytes);
            all.insert(key, bytes);
        }
        put(&at.join("metal-cache/PREBUILT"), b"v1\n");
        put(&at.join("metal-cache/not-a-key"), b"x");
        put(
            &at.join("metal-cache/compile-once/created-shaders.bin"),
            b"list",
        );
        put(
            &at.join("translations/040ac20800ec8c04/ab")
                .join("0".repeat(62)),
            b"a shader",
        );
        put(&at.join("translations/readme/x"), b"x");
        all
    }

    #[test]
    fn loose_programs_become_two_files_and_come_back_unchanged() {
        let at = tempfile::tempdir().unwrap();
        let all = library(at.path());
        let loose = Loose::read(&at.path().join("metal-cache")).unwrap();
        let bytes: usize = all.values().map(Vec::len).sum();
        assert_eq!((loose.count, loose.bytes), (200, bytes as u64 + 8));
        let to = at.path().join("own");
        assert!(!loose.is_packed_in(&to));
        loose.pack(&to, 3, &Control::default(), &|| None).unwrap();
        assert!(loose.is_packed_in(&to));
        let packed = to.join("library-cache/entries.bmc");
        assert_eq!(read(&packed), all);
        assert!(files::size(&packed).unwrap() < bytes as u64 / 2 + 16 + 48 * 200);
        let shaders = read(&to.join("translations/040ac20800ec8c04/entries.bmc"));
        assert_eq!(shaders[&format!("ab{}", "0".repeat(62))], b"a shader");
        // The set takes it as it takes one of pack_graphics.py.
        assert_eq!(crate::pieces::graphics_in(&to), Some(to.clone()));
        assert!(
            to.join("library-cache/compile-once/created-shaders.bin")
                .is_file()
        );
        // A new program: the pack is not the right one any more.
        put(&at.path().join("metal-cache").join("f".repeat(64)), b"new");
        let loose = Loose::read(&at.path().join("metal-cache")).unwrap();
        assert!(!loose.is_packed_in(&to));
    }

    #[test]
    fn packing_can_be_stopped_and_stops_before_the_drive_is_full() {
        let at = tempfile::tempdir().unwrap();
        library(at.path());
        let loose = Loose::read(&at.path().join("metal-cache")).unwrap();
        let to = at.path().join("own");
        let control = Control::default();
        control.stop();
        assert_eq!(loose.pack(&to, 3, &control, &|| None), Err(Halt::Stopped));
        let full = loose.pack(&to, 3, &Control::default(), &|| Some(5));
        let Err(Halt::Trouble(trouble)) = full else {
            panic!("{full:?}");
        };
        assert_eq!(trouble.kind, Kind::Full);
        assert!(!loose.is_packed_in(&to));
    }

    #[test]
    fn a_damaged_program_is_named() {
        let at = tempfile::tempdir().unwrap();
        library(at.path());
        put(&at.path().join("metal-cache").join("e".repeat(64)), b"");
        let loose = Loose::read(&at.path().join("metal-cache")).unwrap();
        let end = loose.pack(&at.path().join("own"), 2, &Control::default(), &|| None);
        let Err(Halt::Trouble(trouble)) = end else {
            panic!("{end:?}");
        };
        assert_eq!(trouble.kind, Kind::Source);
        assert!(trouble.text.contains(&"e".repeat(64)), "{trouble}");
    }
}
