//! Metal libraries kept on disk: the converter's output (a metallib and its shader stage) for a
//! DXIL container, its root layout and the converter itself, so a later run skips the conversion.
//! Shared across translator builds under `<native-shaders>/metal`: entries are content-addressed by
//! the translated DXIL and layout, so a translator change only re-converts shaders whose DXIL
//! changed. One file per key, written to a temporary name and renamed (a reader sees all of it or
//! none); a file that is damaged, or made by another format, reads as a miss. The folder is the
//! user's cache folder (`baremetal_gpu::shader_cache::use_native_cache`), never the repo.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use crate::packed_cache::{PackedCache, Served, Source};

/// Names the file format: part of every key, and the start of every file.
const MAGIC: &[u8; 4] = b"VML1";

/// Converted library files kept when [`prune`] runs: a world run caches ~2,730 libraries and a
/// full two-set warm-up of 40,644 kept containers converts 25,246 distinct libraries (#19, #86;
/// ~58 KB a library, so ~1.4 GB for a full warm-up and at most ~3.7 GB at the cap), keeping a full
/// warm-up plus draw-variant translations across recent translator changes while bounding disk use.
const KEEP_LIBRARIES: usize = 65_536;

/// Entries modified within this window are never deleted by [`prune`], and [`read`] restamps an
/// older entry at most once per window so active libraries stay ahead of abandoned ones without
/// touching metadata on every hit.
const IN_USE: Duration = Duration::from_secs(60 * 60);

static DIR: OnceLock<PathBuf> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

/// Keeps converted libraries in `dir` from now on. When `dir` is `<parent>/metal` and does not
/// exist yet, seeds it once from the newest non-empty `<translator>/metal` build folder so a cache
/// created before `metal/` was shared across builds stays warm on upgrade.
pub fn use_dir(dir: PathBuf) {
    if dir.file_name().is_some_and(|n| n == "metal")
        && let Some(parent) = dir.parent()
    {
        prune_stale_seed_dirs(parent, SystemTime::now());
    }
    seed_shared_dir(&dir);
    match std::fs::create_dir_all(&dir) {
        Ok(()) => {
            let _ = DIR.set(dir);
        }
        Err(e) => eprintln!("metal: no library cache at {}: {e}", dir.display()),
    }
}

/// Runs `clean`, which deletes what earlier runs left, on a thread of its own at low priority, and
/// does not wait for it. The first start of a build that is the first to look into a folder has
/// gigabytes in thousands of files to delete there (2 GB in 9,087 on an iPhone), and the first
/// pipeline waited for all of them.
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub(crate) fn beside(name: &str, clean: impl FnOnce() + Send + 'static) {
    let spawned = std::thread::Builder::new().name(name.into()).spawn(move || {
        #[cfg(target_vendor = "apple")]
        baremetal_platform::thread::lower_priority();
        clean();
    });
    if let Err(e) = spawned {
        eprintln!("metal: nothing earlier runs left is deleted now: no thread for it ({e})");
    }
}

/// Deletes those of `folders` that were last changed over `kept` before `now`, and says how many.
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub(crate) fn delete_older(folders: &[PathBuf], kept: Duration, now: SystemTime) -> usize {
    let old = |p: &&PathBuf| std::fs::metadata(p).and_then(|m| m.modified()).is_ok_and(|t| now.duration_since(t).is_ok_and(|age| age > kept));
    folders.iter().filter(old).filter(|p| std::fs::remove_dir_all(p).is_ok()).count()
}

/// Atomically seeds `<parent>/metal` from the newest non-empty `<16-hex>/metal` build folder when
/// `<parent>/metal` does not exist yet. Entries are hard-linked (falling back to copy) into a
/// sibling staging folder and renamed into place so another process sees either all of the seed or
/// none, and later writes or archive saves replace entries via rename without mutating the source.
fn seed_shared_dir(dir: &Path) {
    if dir.exists() || dir.file_name().is_none_or(|n| n != "metal") {
        return;
    }
    let Some(parent) = dir.parent() else { return };
    let Some(old_metal) = newest_build_metal(parent) else { return };
    let Ok(entries) = std::fs::read_dir(&old_metal) else { return };
    static SEED_COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = SEED_COUNTER.fetch_add(1, Ordering::Relaxed);
    let staging = parent.join(format!("metal.seed-{}-{seq}.tmp", std::process::id()));
    if std::fs::create_dir_all(&staging).is_err() {
        return;
    }
    let mut seeded = 0usize;
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        if !is_seedable_entry(s) {
            continue;
        }
        let src = entry.path();
        let dst = staging.join(&name);
        if std::fs::hard_link(&src, &dst)
            .or_else(|_| std::fs::copy(&src, &dst).map(|_| ()))
            .is_ok()
        {
            seeded += 1;
        }
    }
    if std::fs::rename(&staging, dir).is_ok() {
        if seeded > 0 {
            eprintln!(
                "metal: seeded {seeded} cached entries into {} from {}",
                dir.display(),
                old_metal.display(),
            );
        }
    } else {
        let _ = std::fs::remove_dir_all(&staging);
    }
}

fn newest_build_metal(parent: &Path) -> Option<PathBuf> {
    std::fs::read_dir(parent)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.len() == 16 && n.bytes().all(|b| b.is_ascii_hexdigit()))
                && has_seedable_entry(&p.join("metal"))
        })
        .max_by_key(|p| {
            std::fs::metadata(p.join("last-used"))
                .or_else(|_| std::fs::metadata(p))
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH)
        })
        .map(|p| p.join("metal"))
}

fn has_seedable_entry(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|mut entries| {
        entries.any(|e| {
            let Ok(e) = e else { return false };
            e.file_type().is_ok_and(|t| t.is_file())
                && e.file_name().to_str().is_some_and(is_seedable_entry)
        })
    })
}

fn is_seedable_entry(name: &str) -> bool {
    is_library_name(name)
        || (name.starts_with("crash-") && !name.ends_with(".tmp"))
        || (name.starts_with("pipelines-") && name.ends_with(".metalarchive"))
}

/// The folder a host without a converter reads its libraries from ([`use_prebuilt`]).
static PREBUILT: OnceLock<PathBuf> = OnceLock::new();
static PACKED: OnceLock<Option<PackedCache>> = OnceLock::new();

/// Libraries are read from `dir` from now on, whatever [`use_dir`] named before or names later:
/// a host without a converter ([`crate::msc::Msc::prebuilt`]) has them nowhere else. The native
/// host names its own cache folder at start-up, before the backend is made; were that one kept,
/// a phone would find no library at all and drop every draw.
pub fn use_prebuilt(dir: PathBuf) {
    let path = PREBUILT.get_or_init(|| dir);
    PACKED.get_or_init(|| PackedCache::in_dir(path));
}

/// The folder, if libraries are kept.
pub fn dir() -> Option<&'static Path> {
    chosen(PREBUILT.get(), DIR.get()).map(PathBuf::as_path)
}

/// The prebuilt folder where there is one, else the cache folder.
fn chosen<'a>(prebuilt: Option<&'a PathBuf>, cache: Option<&'a PathBuf>) -> Option<&'a PathBuf> {
    prebuilt.or(cache)
}

#[cfg(test)]
#[test]
fn a_prebuilt_folder_is_the_one_read_whatever_cache_folder_was_named() {
    let (prebuilt, cache) = (PathBuf::from("prebuilt"), PathBuf::from("cache"));
    assert_eq!(chosen(Some(&prebuilt), Some(&cache)), Some(&prebuilt));
    assert_eq!(chosen(Some(&prebuilt), None), Some(&prebuilt));
    assert_eq!(chosen(None, Some(&cache)), Some(&cache));
    assert_eq!(chosen(None, None), None);
}

/// The key of a conversion: every part that its output depends on.
pub fn key(parts: &[&[u8]]) -> String {
    let mut h = blake3::Hasher::new();
    h.update(MAGIC);
    for p in parts {
        h.update(&(p.len() as u64).to_le_bytes());
        h.update(p);
    }
    h.finalize().to_hex().to_string()
}

/// The payload stored under `key` in `dir`; `None` if there is none or it is damaged. Counted
/// in [`counts`].
pub fn read(dir: &Path, key: &str) -> Option<Vec<u8>> {
    let pack = PREBUILT.get().filter(|p| *p == dir).and_then(|_| packed());
    read_from(pack, dir, key, &SERVED)
}

fn packed() -> Option<&'static PackedCache> {
    PACKED.get().and_then(Option::as_ref)
}

/// Where the look-ups of libraries ended: packed, loose or nowhere.
static SERVED: Served = Served::new();

/// Where the look-ups of converted libraries ended since the start; crash markers and what else lies in the folder
/// are not in it, as they are in [`counts`].
pub fn served() -> crate::packed_cache::Counts {
    SERVED.now(packed().map(PackedCache::entries))
}

/// The packed entry, or the single file where there is none or it cannot be used.
fn read_from(pack: Option<&PackedCache>, dir: &Path, key: &str, served: &Served) -> Option<Vec<u8>> {
    let count = |source| if is_library_name(key) { served.count(source) };
    if let Some(pack) = pack {
        if let Some(bytes) = pack.read(key)
            && let Some(payload) = checked_payload(&bytes)
        {
            HITS.fetch_add(1, Ordering::Relaxed);
            count(Source::Packed);
            return Some(payload.to_vec());
        }
        if pack.contains(key) {
            served.count_unusable();
        }
    }
    let found = read_at(dir, key, SystemTime::now());
    count(if found.is_some() { Source::Loose } else { Source::Nowhere });
    found
}

/// A pack written over the single files must not hide that some of them are still needed, nor a damaged one that the
/// single files stand in for it: with those deleted the game lacks what the line did not say.
#[cfg(test)]
#[test]
fn a_look_up_is_counted_where_it_ended_and_an_unusable_packed_entry_by_itself() {
    use crate::packed_cache::tests::write;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let [packed, both, damaged, lost, loose, nowhere] = [1u8, 2, 3, 4, 5, 6].map(|n| blake3::hash(&[n]).to_hex().to_string());
    let sealed = |payload: &[u8]| [MAGIC.as_slice(), blake3::hash(payload).as_bytes(), payload].concat();
    write(dir, &[(&packed, &sealed(b"in the pack")), (&both, &sealed(b"in the pack")), (&damaged, b"cut"), (&lost, b"cut")]);
    for key in [&both, &damaged, &loose] {
        std::fs::write(dir.join(key), sealed(b"loose")).unwrap();
    }
    let (pack, served) = (PackedCache::in_dir(dir).expect("the pack opens"), Served::new());
    let read = |key: &str| read_from(Some(&pack), dir, key, &served);
    assert_eq!(read(&packed).as_deref(), Some(&b"in the pack"[..]));
    assert_eq!(read(&both).as_deref(), Some(&b"in the pack"[..]));
    assert_eq!(read(&damaged).as_deref(), Some(&b"loose"[..]));
    assert_eq!(read(&loose).as_deref(), Some(&b"loose"[..]));
    assert_eq!(read(&lost), None);
    assert_eq!(read(&nowhere), None);
    assert_eq!(read("crash-0123456789abcdef"), None, "a marker is no library: not counted as one");
    let now = served.now(Some(pack.entries()));
    assert_eq!([Source::Packed, Source::Own, Source::Loose, Source::Nowhere].map(|s| now.of(s)), [2, 0, 2, 2]);
    assert_eq!((now.unusable, now.entries), (2, Some(4)));
    // Without a pack every library that is there is loose.
    let bare = Served::new();
    assert_eq!(read_from(None, dir, &both, &bare).as_deref(), Some(&b"loose"[..]));
    assert_eq!(bare.now(None).to_string(), "0 packed (no pack), 0 made here, 1 loose, 0 not found");
}

fn checked_payload(bytes: &[u8]) -> Option<&[u8]> {
    let (sum, payload) = bytes.strip_prefix(MAGIC.as_slice())?.split_at_checked(32)?;
    (blake3::hash(payload).as_bytes() == sum).then_some(payload)
}

fn read_at(dir: &Path, key: &str, now: SystemTime) -> Option<Vec<u8>> {
    let path = dir.join(key);
    let mut file = std::fs::File::open(&path).ok();
    let found = file.as_mut().and_then(|f| {
        let mut bytes = Vec::new();
        f.read_to_end(&mut bytes).ok()?;
        checked_payload(&bytes).map(<[u8]>::to_vec)
    });
    if found.is_some()
        && is_library_name(key)
        && file
            .and_then(|f| f.metadata().ok())
            .and_then(|m| m.modified().ok())
            .is_some_and(|used| now.duration_since(used).is_ok_and(|age| age >= IN_USE))
        && let Ok(w) = std::fs::OpenOptions::new().write(true).open(&path)
    {
        let _ = w.set_modified(now);
    }
    (if found.is_some() { &HITS } else { &MISSES }).fetch_add(1, Ordering::Relaxed);
    found
}

/// Lookups since the start that found their entry, and those that did not: the slow-conversion
/// log line shows only conversions of 20 ms or more, which a hit never is.
pub fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// Stores `payload` under `key` in `dir`, atomically. Failures are not fatal: the next run converts again.
pub fn write(dir: &Path, key: &str, payload: &[u8]) {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!("{key}.{}-{n}.tmp", std::process::id()));
    let bytes = [MAGIC.as_slice(), blake3::hash(payload).as_bytes(), payload].concat();
    if std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, dir.join(key))).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Stores `file`, a cache file as [`write`] makes it and another host made it, under `key` if
/// it is whole (the magic and the sum of its payload) and `key` is a library's name. `false`
/// if it is not, or could not be written.
pub fn store_file(dir: &Path, key: &str, file: &[u8]) -> bool {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let whole = file
        .strip_prefix(MAGIC.as_slice())
        .and_then(|rest| rest.split_at_checked(32))
        .is_some_and(|(sum, payload)| blake3::hash(payload).as_bytes() == sum);
    if !whole || !is_library_name(key) {
        return false;
    }
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!("{key}.{}-f{n}.tmp", std::process::id()));
    let stored = std::fs::write(&tmp, file).and_then(|()| std::fs::rename(&tmp, dir.join(key))).is_ok();
    if !stored {
        let _ = std::fs::remove_file(&tmp);
    }
    stored
}

#[cfg(test)]
#[test]
fn a_file_from_another_host_is_stored_only_if_it_is_whole() {
    let dir = std::env::temp_dir().join(format!("baremetal-store-file-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let key = "ab".repeat(32);
    write(&dir, &key, b"a library");
    let file = std::fs::read(dir.join(&key)).unwrap();
    let other = "cd".repeat(32);
    assert!(store_file(&dir, &other, &file));
    assert_eq!(read(&dir, &other).as_deref(), Some(&b"a library"[..]));
    // Cut short, changed, or under a name that is no library's: nothing is written.
    let third = "ef".repeat(32);
    assert!(!store_file(&dir, &third, &file[..file.len() - 1]));
    let mut changed = file.clone();
    *changed.last_mut().unwrap() ^= 1;
    assert!(!store_file(&dir, &third, &changed));
    assert!(!store_file(&dir, "../outside", &file));
    assert!(!dir.join(&third).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

fn is_library_name(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The converted libraries that lie in `dir` as single files, by name, in order. Whoever looks through the folder
/// takes these and no other name: [`read`] takes a file whole before it looks at its first bytes, and the packed file
/// beside them has 3.5 GB (3.3 GiB of the app's memory at the first launch of every build on a phone).
pub fn library_names(dir: &Path) -> std::io::Result<Vec<String>> {
    let names = std::fs::read_dir(dir)?.flatten().filter_map(|e| e.file_name().into_string().ok());
    let mut names: Vec<String> = names.filter(|n| is_library_name(n)).collect();
    names.sort();
    Ok(names)
}

#[cfg(test)]
#[test]
fn a_look_through_the_folder_takes_libraries_only() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let [one, two] = ["0a".repeat(32), "ff".repeat(32)];
    let archive = "pipelines-0a1b2c3d-1-2-3.metalarchive";
    let pending = format!("{}.pending-{}", crate::packed_cache::NAME, "0".repeat(32));
    for name in [&two, &one, crate::packed_cache::NAME, &pending, archive, "PREBUILT", "crash-0a", &one[1..]] {
        std::fs::write(dir.join(name), b"x").unwrap();
    }
    std::fs::create_dir(dir.join("missing")).unwrap();
    assert_eq!(library_names(dir).unwrap(), [one, two]);
    assert!(library_names(&dir.join("nowhere")).is_err());
}

/// Deletes converted library files in `dir` beyond the [`KEEP_LIBRARIES`] used most recently,
/// keeping any modified within [`IN_USE`] so another running slot is never disturbed. Pipeline
/// archives and crash markers are left alone.
pub fn prune(dir: &Path) {
    prune_at(dir, KEEP_LIBRARIES, SystemTime::now());
}

fn prune_at(dir: &Path, keep: usize, now: SystemTime) {
    if dir.file_name().is_some_and(|n| n == "metal")
        && let Some(parent) = dir.parent()
    {
        prune_stale_seed_dirs(parent, now);
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut libs: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(is_library_name)
        })
        .map(|p| {
            let used = std::fs::metadata(&p)
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            (used, p)
        })
        .collect();
    libs.sort_by_key(|b| std::cmp::Reverse(b.0));
    let mut kept = 0usize;
    for (used, p) in libs {
        if now.duration_since(used).is_ok_and(|age| age < IN_USE) {
            kept += 1;
            continue;
        }
        if kept < keep {
            kept += 1;
            continue;
        }
        let _ = std::fs::remove_file(&p);
    }
}

/// Removes leftover `metal.seed-<pid>-<n>.tmp` staging folders left behind by an interrupted
/// start-up seed (when the seeding `<pid>` is gone or the folder is older than [`IN_USE`]) without
/// disturbing any live concurrent start-up's staging folder.
fn prune_stale_seed_dirs(parent: &Path, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(parent) else { return };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        let Some(rest) = s.strip_prefix("metal.seed-").and_then(|r| r.strip_suffix(".tmp")) else {
            continue;
        };
        let path = entry.path();
        let modified = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let expired = now.duration_since(modified).is_ok_and(|age| age >= IN_USE);
        if expired || seed_owner_exited(rest) {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

fn seed_owner_exited(seed_stem: &str) -> bool {
    #[cfg(target_vendor = "apple")]
    {
        let Some((pid_str, _)) = seed_stem.split_once('-') else {
            return false;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            return false;
        };
        if pid == std::process::id() {
            return false;
        }
        let Ok(pid) = i32::try_from(pid).ok().filter(|&p| p > 0).ok_or(()) else {
            return false;
        };
        // SAFETY: signal 0 performs existence/permission checks without signalling `pid`.
        let rc = unsafe { libc::kill(pid, 0) };
        rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        let _ = seed_stem;
        false
    }
}

/// Whether compiling the pipeline `key` names crashed Metal's compiler service on an earlier run
/// on this OS build ([`remember_crash`]).
pub fn crashed(key: &[u8]) -> bool {
    dir().is_some_and(|d| crashed_in(d, key))
}

/// The iOS app owns its cache. Its directory is installed once and the
/// in-process refusal list only grows. Take the stamp BEFORE the worker's
/// normal disk check. A new refusal or late directory setup requires a
/// fresh check. Never apply this shortcut to an untested pipeline.
#[cfg(any(target_vendor = "apple", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CrashStamp(bool, usize);

#[cfg(any(target_vendor = "apple", test))]
impl CrashStamp {
    pub fn capture() -> Self {
        Self(dir().is_some(), CRASHED_NOW.lock().unwrap_or_else(|e| e.into_inner()).len())
    }

    pub fn recheck(self, read: impl FnOnce() -> bool) -> bool {
        (self != Self::capture() || cfg!(target_os = "macos")) && read()
    }
}

/// Runs in which Metal's compiler service must have gone away under a pipeline before later
/// runs refuse it. One on a Mac, where the service going away is the pipeline's doing and
/// costs about 30 s of retries each time. Two on a phone: there the system also ends the
/// service when memory is short or the app is closed, under whatever was compiling, and a
/// run that ended so left six compute shaders refused that had compiled before; each refused
/// shader is work dropped in every later run.
const STRIKES: usize = if cfg!(target_os = "ios") { 2 } else { 1 };

/// The pipelines (by the name of their record) whose compile crashed in this process: refused
/// for the rest of the run whatever [`STRIKES`] says.
static CRASHED_NOW: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// What tells this run from others in a record: the time the first crash of the run was seen
/// and the process.
fn run_stamp() -> [u8; 8] {
    static STAMP: OnceLock<[u8; 8]> = OnceLock::new();
    *STAMP.get_or_init(|| {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
        (now ^ u64::from(std::process::id()).rotate_left(40)).to_le_bytes()
    })
}

/// The runs a record in `dir` names: none for a record of the kind made before runs were
/// counted, which is empty.
fn strikes(dir: &Path, name: &str) -> usize {
    read(dir, name).map_or(0, |runs| runs.len() / 8)
}

/// Adds the run `stamp` to the record `name` in `dir`, once. Returns how many runs it names.
fn strike(dir: &Path, name: &str, stamp: [u8; 8]) -> usize {
    let mut runs = read(dir, name).unwrap_or_default();
    if !runs.chunks_exact(8).any(|run| run == stamp) {
        runs.extend(stamp);
    }
    write(dir, name, &runs);
    runs.len() / 8
}

/// Whether compiling the pipeline `key` names is recorded as crashed in `dir`: in this run, or
/// in as many earlier runs as [`STRIKES`] asks for.
pub fn crashed_in(dir: &Path, key: &[u8]) -> bool {
    let name = crash_name(key);
    if CRASHED_NOW.lock().unwrap_or_else(|e| e.into_inner()).contains(&name) {
        return true;
    }
    if STRIKES <= 1 { dir.join(&name).exists() } else { strikes(dir, &name) >= STRIKES }
}

/// Remembers that compiling the pipeline `key` names crashed Metal's compiler service
/// (`XPC_ERROR_CONNECTION_INTERRUPTED`), so later runs refuse it at once instead of waiting through
/// Metal's retries again (about 30 s a pipeline on macOS 15). An OS update forgets it.
pub fn remember_crash(key: &[u8]) {
    if let Some(d) = dir() {
        remember_crash_in(d, key);
    }
}

/// Records in `dir` that compiling the pipeline `key` names crashed Metal's compiler service.
pub fn remember_crash_in(dir: &Path, key: &[u8]) {
    let name = crash_name(key);
    let runs = strike(dir, &name, run_stamp());
    let mut now = CRASHED_NOW.lock().unwrap_or_else(|e| e.into_inner());
    if !now.contains(&name) {
        tracing::warn!(
            record = %name,
            runs,
            needed = STRIKES,
            "Metal's compiler went away under a pipeline's compile: refused for the rest of this run, and in later runs once as many runs as needed have seen it (delete the record in the library cache folder to forget it)"
        );
        now.push(name);
    }
}

fn crash_name(k: &[u8]) -> String {
    format!("crash-{}", &key(&[b"compiler crash", os_build().as_bytes(), k])[..32])
}

/// The OS build (`kern.osversion`), empty if it cannot be read.
#[cfg(not(target_vendor = "apple"))]
fn os_build() -> String {
    String::new()
}

/// The OS build (`kern.osversion`), empty if it cannot be read.
#[cfg(target_vendor = "apple")]
fn os_build() -> String {
    let mut buf = [0u8; 64];
    let mut len = buf.len();
    // SAFETY: the name is NUL-terminated and `buf` holds `len` bytes.
    let ok = unsafe {
        libc::sysctlbyname(c"kern.osversion".as_ptr(), buf.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0)
    } == 0;
    let s = if ok { &buf[..len.min(buf.len())] } else { &[][..] };
    String::from_utf8_lossy(s).trim_end_matches('\0').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A record names the runs that saw the compiler go away, each once; a record of the old
    /// kind names none, so what a phone was told to refuse before runs were counted is tried
    /// again.
    #[test]
    fn a_crash_record_counts_the_runs_that_saw_it() {
        let d = tempfile::tempdir().unwrap();
        let name = crash_name(b"a pipeline");
        assert_eq!(strikes(d.path(), &name), 0);
        write(d.path(), &name, b"");
        assert_eq!(strikes(d.path(), &name), 0, "a record from before runs were counted");
        assert_eq!(strike(d.path(), &name, [1; 8]), 1);
        assert_eq!(strike(d.path(), &name, [1; 8]), 1, "the same run again");
        assert_eq!(strike(d.path(), &name, [2; 8]), 2);
        assert_eq!(strikes(d.path(), &name), 2);
        assert_eq!(strikes(d.path(), &crash_name(b"another")), 0);
    }

    #[test]
    fn a_compiler_crash_is_remembered_for_its_pipeline_only() {
        let d = tempfile::tempdir().unwrap();
        // The folder is set once per process; this test is the only one that sets it.
        use_dir(d.path().to_path_buf());
        assert!(cfg!(not(target_vendor = "apple")) || !os_build().is_empty());
        assert!(!crashed(b"pipeline a"));
        let warm = CrashStamp::capture();
        assert!(!warm.recheck(|| crashed(b"pipeline a")));
        remember_crash(b"pipeline a");
        assert_ne!(warm, CrashStamp::capture());
        assert!(warm.recheck(|| crashed(b"pipeline a")));
        assert!(!warm.recheck(|| crashed(b"pipeline b")));
        assert!(crashed(b"pipeline a"));
        assert!(!crashed(b"pipeline b"));
    }

    /// What earlier runs left is deleted beside the caller, which made the first pipeline wait.
    #[test]
    fn old_folders_are_deleted_while_the_caller_goes_on() {
        use std::sync::mpsc::channel;
        let d = tempfile::tempdir().unwrap();
        let folders: Vec<PathBuf> = ["old", "new"].map(|n| d.path().join(n)).into();
        for f in &folders {
            std::fs::create_dir(f).unwrap();
            std::fs::write(f.join("a file"), b"x").unwrap();
        }
        let kept = Duration::from_secs(3600);
        let made = std::fs::metadata(&folders[0]).unwrap().modified().unwrap();
        // None is over an hour old, and what is gone already is not counted.
        assert_eq!(delete_older(&folders, kept, made + kept), 0);
        assert_eq!(delete_older(&[d.path().join("gone")], kept, made + kept * 2), 0);

        let (go, may) = channel::<()>();
        let (done, ended) = channel();
        let old = folders[..1].to_vec();
        beside("test", move || {
            // As long as the caller takes: it is here only while the caller goes on.
            let went_on = may.recv_timeout(Duration::from_secs(20)).is_ok();
            done.send((went_on, delete_older(&old, kept, made + kept * 2))).unwrap();
        });
        assert!(folders[0].exists() && ended.try_recv().is_err(), "the caller waited for it");
        go.send(()).unwrap();
        assert_eq!(ended.recv_timeout(Duration::from_secs(20)), Ok((true, 1)));
        assert!(!folders[0].exists() && folders[1].join("a file").exists());
    }

    #[test]
    fn payloads_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let k = key(&[b"dxil", b"layout"]);
        assert_eq!(read(d.path(), &k), None);
        write(d.path(), &k, b"metallib bytes");
        assert_eq!(read(d.path(), &k).as_deref(), Some(&b"metallib bytes"[..]));
        // No temporary file is left behind.
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
    }

    #[test]
    fn lookups_are_counted() {
        let d = tempfile::tempdir().unwrap();
        let k = key(&[b"counted"]);
        let (hits, misses) = counts();
        assert_eq!(read(d.path(), &k), None);
        write(d.path(), &k, b"payload");
        assert!(read(d.path(), &k).is_some());
        // Other tests read too, at the same time: at least these two.
        let (h, m) = counts();
        assert!(h > hits && m > misses);
    }

    #[test]
    fn another_version_or_input_misses() {
        // Every part is in the key, and where one ends and the next starts counts.
        assert_ne!(key(&[b"ab", b"c"]), key(&[b"a", b"bc"]));
        assert_ne!(key(&[b"a", b"converter 1"]), key(&[b"a", b"converter 2"]));
        // A file of another format under the right name is a miss.
        let d = tempfile::tempdir().unwrap();
        let k = key(&[b"x"]);
        write(d.path(), &k, b"payload");
        let mut bytes = std::fs::read(d.path().join(&k)).unwrap();
        bytes[3] = b'0';
        std::fs::write(d.path().join(&k), bytes).unwrap();
        assert_eq!(read(d.path(), &k), None);
    }

    #[test]
    fn damaged_files_miss() {
        let d = tempfile::tempdir().unwrap();
        let k = key(&[b"x"]);
        write(d.path(), &k, b"payload");
        let good = std::fs::read(d.path().join(&k)).unwrap();
        for bad in [&good[..good.len() - 1], &good[..10], &[][..], b"VML1"] {
            std::fs::write(d.path().join(&k), bad).unwrap();
            assert_eq!(read(d.path(), &k), None);
        }
        let mut flipped = good.clone();
        *flipped.last_mut().unwrap() ^= 1;
        std::fs::write(d.path().join(&k), flipped).unwrap();
        assert_eq!(read(d.path(), &k), None);
    }

    #[test]
    fn old_unused_libraries_are_pruned_while_recent_and_non_library_files_stay() {
        let d = tempfile::tempdir().unwrap();
        let t = |s: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + s);
        let keys: Vec<String> = (0..5u8).map(|n| key(&[&[n]])).collect();
        for (n, k) in keys.iter().enumerate() {
            write(d.path(), k, &[n as u8]);
            std::fs::OpenOptions::new()
                .write(true)
                .open(d.path().join(k))
                .unwrap()
                .set_modified(t(n as u64))
                .unwrap();
        }
        let archive = d.path().join("pipelines-deadbeef.metalarchive");
        std::fs::write(&archive, b"archive").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&archive)
            .unwrap()
            .set_modified(t(0))
            .unwrap();
        remember_crash_in(d.path(), b"bad-pso");
        let crash = d.path().join(crash_name(b"bad-pso"));
        std::fs::OpenOptions::new()
            .write(true)
            .open(&crash)
            .unwrap()
            .set_modified(t(0))
            .unwrap();

        // Within the hour of their modification, nothing is pruned.
        prune_at(d.path(), 3, t(10));
        assert!(keys.iter().all(|k| d.path().join(k).exists()));

        // A later build whose DXIL is unchanged reads keys[0] after IN_USE: its timestamp refreshes.
        assert_eq!(read_at(d.path(), &keys[0], t(2 * 3600)).as_deref(), Some(&[0u8][..]));

        // Two hours after that read, the three most recently used libraries (keys[0], keys[3], keys[4])
        // stay, unused keys[1] and keys[2] go, and the archive and crash marker are untouched.
        prune_at(d.path(), 3, t(4 * 3600));
        let left: Vec<bool> = keys.iter().map(|k| d.path().join(k).exists()).collect();
        assert_eq!(left, [true, false, false, true, true]);
        assert!(archive.exists());
        assert!(crashed_in(d.path(), b"bad-pso"));
    }

    #[test]
    fn shared_metal_folder_seeds_once_from_the_newest_nonempty_build_folder() {
        let parent = tempfile::tempdir().unwrap();
        let t = |s: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + s);
        let stamp = |build: &Path, when: SystemTime| {
            let marker = build.join("last-used");
            std::fs::write(&marker, b"").unwrap();
            std::fs::OpenOptions::new()
                .write(true)
                .open(&marker)
                .unwrap()
                .set_modified(when)
                .unwrap();
        };

        let older = parent.path().join("1111111111111111");
        let older_metal = older.join("metal");
        std::fs::create_dir_all(&older_metal).unwrap();
        let k_old = key(&[b"old"]);
        write(&older_metal, &k_old, b"old-lib");
        stamp(&older, t(10));

        let warm = parent.path().join("2222222222222222");
        let warm_metal = warm.join("metal");
        std::fs::create_dir_all(&warm_metal).unwrap();
        let k_warm = key(&[b"warm"]);
        write(&warm_metal, &k_warm, b"warm-lib");
        std::fs::write(warm_metal.join("pipelines-12345678.metalarchive"), b"archive-bytes")
            .unwrap();
        remember_crash_in(&warm_metal, b"bad-pso");
        std::fs::write(warm_metal.join(format!("{k_warm}.99-0.tmp")), b"partial").unwrap();
        std::fs::write(warm_metal.join("pipelines-12345678.99.tmp"), b"partial-archive").unwrap();
        std::fs::write(warm_metal.join("notes.txt"), b"ignore").unwrap();
        stamp(&warm, t(20));

        // A newer build folder whose metal/ has no entries does not shadow the warm one.
        let empty = parent.path().join("3333333333333333");
        std::fs::create_dir_all(empty.join("metal")).unwrap();
        stamp(&empty, t(30));

        let shared = parent.path().join("metal");
        seed_shared_dir(&shared);
        assert!(shared.is_dir());
        assert_eq!(read(&shared, &k_warm).as_deref(), Some(&b"warm-lib"[..]));
        assert_eq!(
            std::fs::read(shared.join("pipelines-12345678.metalarchive")).unwrap(),
            b"archive-bytes"
        );
        assert!(crashed_in(&shared, b"bad-pso"));
        assert_eq!(read(&shared, &k_old), None);
        assert_eq!(std::fs::read_dir(&shared).unwrap().count(), 3);

        // Replacing a seeded entry goes through rename without mutating the source folder's link.
        write(&shared, &k_warm, b"updated-lib");
        assert_eq!(read(&shared, &k_warm).as_deref(), Some(&b"updated-lib"[..]));
        assert_eq!(read(&warm_metal, &k_warm).as_deref(), Some(&b"warm-lib"[..]));

        // Once shared metal/ exists, later calls do not re-seed over it.
        let later = parent.path().join("4444444444444444");
        let later_metal = later.join("metal");
        std::fs::create_dir_all(&later_metal).unwrap();
        let k_later = key(&[b"later"]);
        write(&later_metal, &k_later, b"later-lib");
        stamp(&later, t(40));
        seed_shared_dir(&shared);
        assert_eq!(read(&shared, &k_later), None);

        // Live-PID staging folders stay until `IN_USE`, while crashed-PID or aged staging folders
        // are swept at start-up / prune.
        let live_tmp = parent.path().join(format!("metal.seed-{}-99.tmp", std::process::id()));
        std::fs::create_dir_all(&live_tmp).unwrap();
        std::fs::write(live_tmp.join("partial"), b"x").unwrap();
        let now = SystemTime::now();
        prune_at(&shared, KEEP_LIBRARIES, now + Duration::from_secs(60));
        assert!(live_tmp.exists(), "live concurrent staging folder must stay");
        prune_at(&shared, KEEP_LIBRARIES, now + IN_USE + Duration::from_secs(60));
        assert!(!live_tmp.exists(), "aged staging folder must be swept");

        #[cfg(target_vendor = "apple")]
        {
            let dead_tmp = parent.path().join("metal.seed-2147483646-0.tmp");
            std::fs::create_dir_all(&dead_tmp).unwrap();
            std::fs::write(dead_tmp.join("partial"), b"x").unwrap();
            prune_stale_seed_dirs(parent.path(), SystemTime::now());
            assert!(!dead_tmp.exists(), "dead-PID staging folder must be swept immediately");
        }
    }
}
