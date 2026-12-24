//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content and by what the
//! translation depends on ([`build`]), so a changed translator never serves
//! an old translation, while rebuilding the rest of baremetal keeps them.
//! Each translator's entries are in a folder of their own, named by the
//! start of that key: older translators' folders can be deleted whole.
//! Entries go through `baremetal-pipeline`'s content-addressed cache, which
//! writes them atomically. Each entry starts with the blake3 sum of the rest,
//! as in `baremetal_metal::disk`: an entry that is damaged, cut short or does
//! not read back is translated again and rewritten. A container that does not translate is kept too, with the reason,
//! so it is not tried again on every run.
//!
//! `baremetal translate --cache` fills the same cache ahead of a run, through
//! [`host_shader`].
//!
//! The entry is our own encoding of [`HostShader`] (`native_entry`); that file's text is part of
//! the key, so changing the encoding invalidates every entry. This file is not: how the cache is
//! found and kept changes no translation.
//!
//! The translation map: the PC makes the native host's entries ahead, byte for byte, with the
//! phone's own code and settings (`examples/translation_map.rs`, through [`map_entry`]), into a
//! folder per translator named as the phone's build folder ([`build_folder`]). The phone reads that
//! folder (`Documents/translations/<build>` on iOS, `BAREMETAL_TRANSLATION_MAP` elsewhere) before
//! it translates anything. On iOS a valid mapped entry stays in the map. Only its key is
//! recorded under the build's cache, so the next launch can avoid repeating prewarm work.

mod map_use;
use map_use::MapUse;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use baremetal_metal::packed_cache::{Counts, PackedCache, Served, Source};
use baremetal_pipeline::{Cache, Converter};
use baremetal_shader::emit::HostShader;

// The entries themselves: their key and their encoding, in a file of their own that the PC's
// translation map tool builds too.
pub use crate::native_entry::{build_folder, map_entry, map_name};
use crate::native_entry::{build, decode, encode, native_key, seal, unseal};

static CACHE: OnceLock<Cache> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
/// This translator's folder of the translation map (module docs), if there is a map.
struct TranslationMap {
    root: PathBuf,
    packed: Option<PackedCache>,
    used: Option<MapUse>,
    /// Where the look-ups ended.
    served: Served,
}

impl TranslationMap {
    fn open(root: PathBuf, direct: Option<&Path>) -> Self {
        let packed = PackedCache::in_dir(&root);
        Self { root, packed, used: direct.map(MapUse::new), served: Served::new() }
    }

    fn served(&self) -> Counts {
        self.served.now(self.packed.as_ref().map(PackedCache::entries))
    }

    fn present(&self, key: &baremetal_pipeline::CacheKey, include_unused: bool) -> bool {
        if !include_unused && self.used.is_none() {
            return false;
        }
        let hex = key.to_hex();
        (include_unused || self.used.as_ref().is_some_and(|u| u.contains(&hex)))
            && (self.packed.as_ref().is_some_and(|p| p.contains(&hex)) || self.root.join(&hex[..2]).join(&hex[2..]).is_file())
    }
}

static MAP: OnceLock<TranslationMap> = OnceLock::new();
/// Valid translations read from a map since the start, including refusals.
static MAP_HITS: AtomicU64 = AtomicU64::new(0);

/// Keeps translated shaders in a folder of `dir` from now on: the folder
/// of this translator, `None` if it cannot be opened.
pub fn use_shader_cache(dir: PathBuf) -> Option<PathBuf> {
    let dir = dir.join(&blake3::Hash::from(*build()).to_hex()[..16]);
    match Cache::open(&dir) {
        Ok(cache) => {
            tracing::info!(dir = %dir.display(), "shader cache");
            let _ = CACHE.set(cache);
            Some(dir)
        }
        Err(e) => {
            tracing::warn!(error = %e, "no shader cache");
            None
        }
    }
}

/// The native host's translations: a folder of their own ([`use_native_cache`]).
static NATIVE: OnceLock<Cache> = OnceLock::new();

/// Paths under the native shader cache root `parent` for translator key `build`: the build's own
/// folder (for [`LAST_USED`] and pruning), its `translated` store, and the shared `metal` folder.
///
/// `metal` sits beside the build folders (with [`FIRST_BINDS_FILE`] and `containers`), not inside
/// `build`: `baremetal_metal::disk` keys libraries by DXIL, root layout and converter, and crash
/// markers by OS build and stage DXIL, and `MTLBinaryArchive` keys compiled pipelines from those
/// converted libraries. Sharing `metal` keeps every pipeline whose translated DXIL is
/// byte-identical warm across a translator change (#19).
pub(crate) fn native_cache_paths(
    parent: &std::path::Path,
    build: &[u8; 32],
) -> (PathBuf, PathBuf, PathBuf) {
    let dir = parent.join(&blake3::Hash::from(*build).to_hex()[..16]);
    let translated = dir.join("translated");
    let metal = parent.join("metal");
    (dir, translated, metal)
}

/// Keeps the native host's translations in a folder of `dir` from now on (one per translator,
/// like [`use_shader_cache`]), and the Metal libraries and binary pipeline archive in `<dir>/metal`
/// beside the build folders so unchanged DXIL stays warm across translator changes. Does nothing
/// with `BAREMETAL_NO_SHADER_CACHE` set. `None` if it is off or the folder cannot be opened.
pub fn use_native_cache(dir: PathBuf) -> Option<PathBuf> {
    if std::env::var_os("BAREMETAL_NO_SHADER_CACHE").is_some_and(|v| !v.is_empty() && v != "0") {
        tracing::info!("native shader cache off (BAREMETAL_NO_SHADER_CACHE)");
        return None;
    }
    let parent = dir;
    let (dir, translated, metal) = native_cache_paths(&parent, build());
    #[cfg(not(target_vendor = "apple"))]
    let _ = &metal;
    match Cache::open(translated) {
        Ok(cache) => {
            tracing::info!(dir = %dir.display(), "native shader cache");
            let _ = NATIVE.set(cache);
            let _ = FIRST_BINDS.set(boot_lists(&parent).join(FIRST_BINDS_FILE));
            let map_root = map_root();
            if let Some(root) = &map_root {
                let map = root.join(build_folder());
                tracing::info!(dir = %map.display(), there = map.is_dir(), "translations made on the PC, read before translating (the translation map)");
                MAP.get_or_init(|| TranslationMap::open(map, cfg!(target_os = "ios").then_some(dir.as_path())));
            }
            let _ = std::fs::write(dir.join(LAST_USED), TREE);
            #[cfg(target_vendor = "apple")]
            baremetal_metal::disk::use_dir(metal.clone());
            // Deleting a build's ~20,000 entries takes a while: not on the start-up path.
            let (keep, current) = (parent.clone(), dir.clone());
            let _ = std::thread::Builder::new()
                .name("shader-cache-prune".into())
                .spawn(move || {
                    prune(&keep, &current, KEEP_BUILDS);
                    if let Some(root) = &map_root {
                        prune_map(root, &build_folder());
                    }
                    #[cfg(target_vendor = "apple")]
                    baremetal_metal::disk::prune(&metal);
                });
            Some(dir)
        }
        Err(e) => {
            tracing::warn!(error = %e, "no native shader cache");
            None
        }
    }
}

/// Where the translation map's folders are: `BAREMETAL_TRANSLATION_MAP`, else `Documents/translations`
/// on iOS; none elsewhere.
fn map_root() -> Option<PathBuf> {
    if let Ok(dir) = baremetal_core::switches::TRANSLATION_MAP.var() {
        return Some(PathBuf::from(dir));
    }
    if cfg!(target_os = "ios") {
        return baremetal_core::sandbox::documents().map(|d| d.join("translations"));
    }
    None
}

/// Deletes the map folders under `root` of other translators than `current`: they cannot be read.
fn prune_map(root: &std::path::Path, current: &str) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for p in entries.flatten().map(|e| e.path()) {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
        if p.is_dir() && name != current && name.len() == 16 && name.bytes().all(|b| b.is_ascii_hexdigit()) {
            tracing::info!(dir = %p.display(), "deleting another translator's translation map");
            let _ = std::fs::remove_dir_all(&p);
        }
    }
}

/// The entry of `key` under the map folder `map`: named as the cache names its own.
fn map_path_in(map: &std::path::Path, key: &baremetal_pipeline::CacheKey) -> PathBuf {
    let hex = key.to_hex();
    map.join(&hex[..2]).join(&hex[2..])
}

fn map_hit() {
    let n = MAP_HITS.fetch_add(1, Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        tracing::info!(taken = n, "translations read from the translation map so far");
    }
}

fn from_map_in(map: &std::path::Path, key: &baremetal_pipeline::CacheKey) -> Option<Vec<u8>> {
    let bytes = std::fs::read(map_path_in(map, key)).ok()?;
    unseal(&bytes)?;
    Some(bytes)
}

/// Entries taken from the translation map since the start.
pub fn map_hits() -> u64 {
    MAP_HITS.load(Ordering::Relaxed)
}

/// Where the look-ups of translations ended since the start; `None` without a map. One that is not found is
/// translated on the phone.
pub fn served() -> Option<Counts> {
    MAP.get().map(TranslationMap::served)
}

/// The containers the native host bound, by their short hash, one per line, in the order of
/// their first bind (`pipeline::prewarm` reads it to translate those first). Beside the build
/// folders: it names containers, not translations, so it outlives a changed translator.
static FIRST_BINDS: OnceLock<PathBuf> = OnceLock::new();
const FIRST_BINDS_FILE: &str = "first-binds.txt";

/// What the next launch prepares before the title from, beside the list of first binds: the containers it names
/// (`prewarm::kept_dir`), the pairs that were linked (`prewarm::pairs_dir`) and the links (`linked_cache`).
const BOOT_LISTS: [&str; 4] = [FIRST_BINDS_FILE, "containers", "linked-pairs", "linked"];

/// The folder of [`BOOT_LISTS`] for the cache folder `parent`: on iOS one in `Documents`, since the system may empty
/// `Library/Caches` when storage runs low, and the launch after that prepares nothing (`BAREMETAL_BOOT_LISTS`).
fn boot_lists(parent: &std::path::Path) -> PathBuf {
    let Some(documents) = baremetal_core::sandbox::documents() else { return parent.to_path_buf() };
    let kept = documents.join("library-cache").join("boot");
    let in_cache = baremetal_core::switches::BOOT_LISTS.var().is_ok_and(|v| v.trim() == "cache");
    let (from, to) = if in_cache { (kept.as_path(), parent) } else { (parent, kept.as_path()) };
    let place = move_lists(from, to);
    tracing::info!(dir = %place.display(), "lists of what is prepared before the title (BAREMETAL_BOOT_LISTS)");
    place
}

/// Moves what is in `from` of [`BOOT_LISTS`] and not in `to`: an older build may have made some there since the last
/// move. Returns `to`, or `from` when nothing can be kept there or the list of first binds, which the rest hangs on,
/// is only there. What else cannot be moved stays, and is noted anew.
fn move_lists(from: &std::path::Path, to: &std::path::Path) -> PathBuf {
    if let Err(e) = std::fs::create_dir_all(to) {
        tracing::warn!("{}: {e}: the lists of what is prepared before the title stay in {}", to.display(), from.display());
        return from.to_path_buf();
    }
    if let Err(e) = join_first_binds(&from.join(FIRST_BINDS_FILE), &to.join(FIRST_BINDS_FILE)) {
        tracing::warn!("{FIRST_BINDS_FILE} was not moved to {}: {e}: the lists stay in {}", to.display(), from.display());
        return from.to_path_buf();
    }
    for name in &BOOT_LISTS[1..] {
        let (old, new) = (from.join(name), to.join(name));
        if !old.exists() {
            continue;
        }
        let moved = if new.exists() { move_missing(&old, &new) } else { std::fs::rename(&old, &new) };
        if let Err(e) = moved {
            tracing::warn!("{} was not all moved to {}: {e}", old.display(), new.display());
        }
    }
    to.to_path_buf()
}

/// The lines of the list of first binds in `file` that name a container; none where there is no file.
fn first_bind_lines(file: &std::path::Path) -> Vec<String> {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let named = |l: &&str| l.len() == 16 && l.bytes().all(|b| b.is_ascii_hexdigit());
    text.lines().map(str::trim).filter(named).map(str::to_owned).collect()
}

/// Makes the list of first binds `new` hold what `old` holds too, after its own, and removes `old`. An error only
/// where `new` holds nothing then and `old` does.
fn join_first_binds(old: &std::path::Path, new: &std::path::Path) -> std::io::Result<()> {
    let (more, mut lines) = (first_bind_lines(old), first_bind_lines(new));
    if more.is_empty() {
        return Ok(());
    }
    if lines.is_empty() {
        if new.exists() {
            std::fs::remove_file(new)?;
        }
        return std::fs::rename(old, new);
    }
    let known: std::collections::HashSet<String> = lines.iter().cloned().collect();
    lines.extend(more.into_iter().filter(|l| !known.contains(l)));
    let joined = new.with_extension("joined.tmp");
    let done = std::fs::write(&joined, lines.join("\n") + "\n").and_then(|()| std::fs::rename(&joined, new)).and_then(|()| std::fs::remove_file(old));
    if let Err(e) = done {
        tracing::warn!("{} was not joined to {}: {e}", old.display(), new.display());
        let _ = std::fs::remove_file(&joined);
    }
    Ok(())
}

/// Moves the files of folder `old` that folder `new` has none of the name of, removes those it has with as many
/// bytes, and `old` once it is empty.
fn move_missing(old: &std::path::Path, new: &std::path::Path) -> std::io::Result<()> {
    for file in std::fs::read_dir(old)?.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_file())) {
        let (from, to) = (file.path(), new.join(file.file_name()));
        match std::fs::metadata(&to) {
            Err(_) => std::fs::rename(&from, &to)?,
            Ok(there) if file.metadata().is_ok_and(|m| m.len() == there.len()) => std::fs::remove_file(&from)?,
            Ok(_) => {}
        }
    }
    // Not empty: what is left differs from what is there.
    let _ = std::fs::remove_dir(old);
    Ok(())
}

/// Where the native host keeps its list of first binds, if the cache is on.
pub fn first_binds_file() -> Option<&'static std::path::Path> {
    FIRST_BINDS.get().map(PathBuf::as_path)
}

/// Written into a build folder each time a run opens it: its time orders the folders for [`prune`],
/// and it holds [`TREE`].
const LAST_USED: &str = "last-used";
/// The source tree this binary was built from. Several trees share the cache folder. With only
/// the newest builds kept, a run from one tree deleted another tree's translations an hour after
/// they were last used, a folder warmed ahead of a queued run (`baremetal translate --cache`)
/// among them, so that run translated everything again.
const TREE: &str = env!("CARGO_MANIFEST_DIR");
/// A tree's newest build folder used within this is kept, whatever the other trees build.
const TREE_KEPT: std::time::Duration = std::time::Duration::from_secs(24 * 3600);
/// Build folders kept: this build's and the newest others.
const KEEP_BUILDS: usize = 3;

/// A folder stamped this recently is never deleted: another run (the other `game-run.sh` slot
/// shares the cache folder) may still be using it.
const IN_USE: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// Deletes the build folders of `parent` (named by 16 hex digits) but the `keep` used last,
/// `current` always among them, any stamped within [`IN_USE`], and each tree's newest stamped
/// within [`TREE_KEPT`]. A folder never stamped counts by its own time.
fn prune(parent: &std::path::Path, current: &std::path::Path, keep: usize) {
    prune_at(parent, current, keep, std::time::SystemTime::now());
}

fn prune_at(parent: &std::path::Path, current: &std::path::Path, keep: usize, now: std::time::SystemTime) {
    let Ok(entries) = std::fs::read_dir(parent) else { return };
    let mut builds: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.len() == 16 && n.bytes().all(|b| b.is_ascii_hexdigit()))
        })
        .map(|p| {
            let used = std::fs::metadata(p.join(LAST_USED)).or_else(|_| std::fs::metadata(&p)).and_then(|m| m.modified());
            (used.unwrap_or(std::time::UNIX_EPOCH), p)
        })
        .collect();
    builds.sort_by_key(|b| std::cmp::Reverse(b.0));
    let mut kept = usize::from(builds.iter().any(|(_, p)| p == current));
    let mut trees = std::collections::HashSet::new();
    for (used, p) in builds {
        let tree = std::fs::read_to_string(p.join(LAST_USED)).unwrap_or_default();
        let newest_of_tree = !tree.is_empty() && trees.insert(tree);
        if p == current
            || now.duration_since(used).is_ok_and(|age| age < IN_USE)
            || (newest_of_tree && now.duration_since(used).is_ok_and(|age| age < TREE_KEPT))
        {
            continue;
        }
        if kept < keep {
            kept += 1;
            continue;
        }
        tracing::info!(dir = %p.display(), "deleting an old build's shader cache");
        let _ = std::fs::remove_dir_all(&p);
    }
}

/// A translation for the native host, from the cache when there is one. `settings` is whatever
/// else the translation depends on besides the container (its options); the closure translates.
pub fn native_shader(
    container: &[u8],
    settings: &str,
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    let Some(cache) = NATIVE.get() else {
        return translate(container);
    };
    let started = std::time::Instant::now();
    let (made, hit) = native_cached(cache, MAP.get(), container, settings, translate);
    let ms = started.elapsed().as_millis();
    if ms >= 20 {
        let (hash, stage) = translation_names(container, &made);
        tracing::info!(ms, hit, size = container.len(), hash = %hash, stage = %stage, "native shader translation");
    }
    made
}

/// Retain the packed, local, loose, translate priority. Validate mapped
/// entries before recording a use. A decoded refusal is also a cache hit.
fn native_cached(
    cache: &Cache,
    map: Option<&TranslationMap>,
    container: &[u8],
    settings: &str,
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> (Result<HostShader, String>, bool) {
    let Some(map) = map else {
        return cached_importing(cache, &native_key(settings), container, translate, None);
    };
    if map.packed.is_some() || map.used.is_some() {
        let key = lookup_key(container, settings);
        let packed = map.packed.as_ref().and_then(|p| {
            let bytes = p.read(&key.to_hex())?;
            decode(unseal(&bytes)?)
        });
        if packed.is_none() && map.packed.as_ref().is_some_and(|p| p.contains(&key.to_hex())) {
            map.served.count_unusable();
        }
        if packed.is_none() && map.used.is_some()
            && let Some(shader) = std::fs::read(cache.path_for(&key)).ok().and_then(|b| decode(unseal(&b)?))
        {
            HITS.fetch_add(1, Ordering::Relaxed);
            map.served.count(Source::Own);
            return (shader, true);
        }
        let source = if packed.is_some() { Source::Packed } else { Source::Loose };
        let mapped = packed.or_else(|| {
            map.used.as_ref()?;
            let bytes = std::fs::read(map_path_in(&map.root, &key)).ok()?;
            decode(unseal(&bytes)?)
        });
        if let Some(shader) = mapped {
            if let Some(used) = &map.used {
                used.record(&key.to_hex());
            }
            map_hit();
            HITS.fetch_add(1, Ordering::Relaxed);
            map.served.count(source);
            return (shader, true);
        }
    }
    // The direct path already tried the map. A malformed entry must
    // never get copied through the converter during a repair attempt.
    let import = map.used.is_none().then_some(map.root.as_path());
    let made = cached_importing(cache, &native_key(settings), container, translate, import);
    map.served.count(if made.1 { Source::Own } else { Source::Nowhere });
    made
}

/// What the slow-translation line names a translation by: the container's short hash (as the
/// pipeline lines print it, `Shader::hash`) and the stage it was translated as, or `refused`.
pub(crate) fn translation_names(container: &[u8], made: &Result<HostShader, String>) -> (String, String) {
    let stage = made.as_ref().map_or_else(|_| "refused".to_string(), |s| format!("{:?}", s.stage));
    (blake3::hash(container).to_hex()[..16].to_string(), stage)
}

/// Whether the native host's cache or the translation map holds the translation of `container`
/// with `settings` (as [`native_shader`] would key it), without reading or translating it.
pub fn native_present(container: &[u8], settings: &str) -> bool {
    native_present_in(container, settings, true)
}

/// Whether this phone has used the translation before and still has a local source.
/// A previous map use is only a prewarm hint. A real lookup always validates the entry.
pub fn native_present_here(container: &[u8], settings: &str) -> bool {
    native_present_in(container, settings, false)
}

fn lookup_key(container: &[u8], settings: &str) -> baremetal_pipeline::CacheKey {
    let converter = Translate { import: None, translate: |_: &[u8]| Err::<HostShader, String>(String::new()), ran: AtomicBool::new(false) };
    let input = [&native_key(settings)[..], container].concat();
    baremetal_pipeline::CacheKey::new(&converter, &input)
}

fn native_present_in(container: &[u8], settings: &str, map: bool) -> bool {
    let Some(cache) = NATIVE.get() else { return false };
    let key = lookup_key(container, settings);
    has_source(cache, MAP.get(), &key, map)
}

fn has_source(cache: &Cache, map: Option<&TranslationMap>, key: &baremetal_pipeline::CacheKey, include_unused: bool) -> bool {
    let local = || cache.path_for(key).is_file();
    let mapped = || map.is_some_and(|source| source.present(key, include_unused));
    // For already used map entries, check the known source before asking
    // the filesystem for a second copy that iOS no longer makes.
    if include_unused { local() || mapped() } else { mapped() || local() }
}

/// Shaders found in the cache and translated since the start (both hosts). The slow-translation
/// log line shows only translations of 20 ms or more, which a hit never is.
pub fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// Whether translations put 64-bit image atomics under locks: under Wine,
/// whose D3DMetal claims the atomics and leaves the texels untouched.
/// `BAREMETAL_ATOMIC_LOCKS=0` or `1` overrides.
fn atomic_locks() -> bool {
    static LOCKS: OnceLock<bool> = OnceLock::new();
    *LOCKS.get_or_init(|| match std::env::var("BAREMETAL_ATOMIC_LOCKS").as_deref() {
        Ok("0") => false,
        Ok("1") => true,
        _ => under_wine(),
    })
}

/// Whether compute shaders' biased samples run as scaled gradient samples:
/// under Wine, whose D3DMetal ignores the bias there (#30).
/// `BAREMETAL_BIAS_AS_GRADIENTS=0` or `1` overrides.
fn bias_as_gradients() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| match std::env::var("BAREMETAL_BIAS_AS_GRADIENTS").as_deref() {
        Ok("0") => false,
        Ok("1") => true,
        _ => under_wine(),
    })
}

/// Whether translations take wave64 programs to run in 32-lane host waves:
/// under Wine, whose D3DMetal reports 32 lanes and ignores `WaveSize(64)`.
/// `BAREMETAL_NARROW_WAVES=0` or `1` overrides.
fn narrow_waves() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| match std::env::var("BAREMETAL_NARROW_WAVES").as_deref() {
        Ok("0") => false,
        Ok("1") => true,
        _ => under_wine(),
    })
}

pub(crate) fn under_wine() -> bool {
    false
}

/// [`build`] for translations with host workarounds (atomic locks, bias
/// as gradients, narrow waves): their own cache entries, one per
/// combination.
fn options_build(locks: bool, bias: bool, narrow: bool) -> &'static [u8; 32] {
    static BUILDS: [OnceLock<[u8; 32]>; 8] = [const { OnceLock::new() }; 8];
    let n = usize::from(locks) | usize::from(bias) << 1 | usize::from(narrow) << 2;
    BUILDS[n].get_or_init(|| {
        let mut h = blake3::Hasher::new();
        h.update(build());
        if locks {
            h.update(b"atomic locks");
        }
        if bias {
            h.update(b"bias as gradients");
        }
        if narrow {
            h.update(b"narrow waves");
        }
        *h.finalize().as_bytes()
    })
}

/// The translation of a console shader container, from the cache when
/// there is one, and whether it came from there.
pub fn host_shader(container: &[u8]) -> (Result<HostShader, String>, bool) {
    // Writes through views mark their pages: copy-backs compare only those
    // (`crate::shadow::copy_back_marks`).
    // Under Wine (D3DMetal), 64-bit image atomics run under locks: its own
    // leave the texels untouched (`emit`, "Atomic locks").
    let options = baremetal_shader::emit::Options {
        volume_uav_range: false,
        frame_seconds_at: None,
        view_marks: true,
        atomic_locks: atomic_locks(),
        bias_as_gradients: bias_as_gradients(),
        narrow_waves: narrow_waves(),
        // The host's waves are the console's size.
        wave32_host: false,
        // The paired form is for 32-lane hosts.
        paired_waves: false,
        // The D3D12 host copies title memory: it needs the pages marked.
        zero_copy_memory: false,
        rect_list: false,
        copy_params: [0; 32],
        bvh_no_hit: false,
        builder_fenced: false,
        shadow_occlusion: false,
        particle_local_waves: false,
        // Multi-wave lowerings are for a 32-lane host only.
        no_if_convert: false,
        no_sync_loops: false,
        no_comm_waves: false,
        // An A/B of the native host's barrier forms (#323).
        barrier_fence: baremetal_shader::emit::BarrierFence::Translator,
        lds_bounds: false,
        lds_first_init: false,
        wide_loop_exits: false,
        water_tile_lighting: false,
        quad_sample_mask: false,
        // Native 16-bit multiply-adds are measured on the Metal host only (#708).
        native_f16: false,
        // For hosts where an index past a mesh shader's vertices is undefined (Metal).
        mesh_index_bounds: false,
        // Measured on the native host only (the phone's mesh draws).
        mesh_counts: false,
        // The view-kind words are the native host's (Metal leaves null texture reads undefined).
        heap_kind_guard: false,
        // Page marks are the native host's (its zero-copy page table).
        memory_uses: false,
        extra_params: 0,
        // `DispatchX` runs thread counts as group counts here (`list::dispatch_x`).
        thread_counts: false,
        // shortcut: this key has no options; integer targets are made on the native host only.
        integer_targets: 0,
        pixel_reads: None,
    };
    let translate =
        |c: &[u8]| baremetal_shader::emit::translate_with(c, options).map_err(|e| e.to_string());
    let build = if options.atomic_locks || options.bias_as_gradients || options.narrow_waves {
        options_build(
            options.atomic_locks,
            options.bias_as_gradients,
            options.narrow_waves,
        )
    } else {
        build()
    };
    match CACHE.get() {
        Some(cache) => cached(cache, build, container, translate),
        None => (translate(container), false),
    }
}

/// The cache entry's converter: the build and the container in, the
/// encoded translation (or refusal) out. `ran` tells a miss from a hit.
struct Translate<'a, F> {
    import: Option<&'a Path>,
    translate: F,
    ran: AtomicBool,
}

impl<F: Fn(&[u8]) -> Result<HostShader, String> + Send + Sync> Converter for Translate<'_, F> {
    fn id(&self) -> &'static str {
        crate::native_entry::ID
    }
    fn version(&self) -> u32 {
        crate::native_entry::VERSION
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        // The translation map's entry, taken into the cache as it is: a hit, not a translation.
        if let Some(root) = self.import
            && let Some(entry) = from_map_in(root, &baremetal_pipeline::CacheKey::new(self, input))
        {
            map_hit();
            return Ok(entry);
        }
        self.ran.store(true, Ordering::Relaxed);
        Ok(seal(encode(&(self.translate)(&input[32..]))))
    }
}

fn cached(
    cache: &Cache,
    build: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> (Result<HostShader, String>, bool) {
    cached_importing(cache, build, container, translate, MAP.get().map(|m| m.root.as_path()))
}

fn cached_importing(
    cache: &Cache,
    build: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
    import: Option<&Path>,
) -> (Result<HostShader, String>, bool) {
    let input = [&build[..], container].concat();
    let converter = Translate {
        import,
        translate,
        ran: AtomicBool::new(false),
    };
    for _ in 0..2 {
        let path = match cache.get_or_convert(&converter, &input) {
            Ok(path) => path,
            Err(e) => {
                tracing::warn!(error = format!("{e:#}"), "shader cache entry not written");
                break;
            }
        };
        if let Some(shader) = std::fs::read(&path).ok().and_then(|b| decode(unseal(&b)?)) {
            let hit = !converter.ran.load(Ordering::Relaxed);
            let (counter, what) = if hit {
                (&HITS, "from the cache")
            } else {
                (&MISSES, "translated and cached")
            };
            counter.fetch_add(1, Ordering::Relaxed);
            tracing::debug!(path = %path.display(), "shader {what}");
            return (shader, hit);
        }
        tracing::debug!(path = %path.display(), "unreadable shader cache entry; translating again");
        let _ = std::fs::remove_file(&path);
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    ((converter.translate)(container), false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use baremetal_shader::emit::{StaticSampler, UserData};
    use baremetal_shader::{HwStage, RootType};

    /// The lists move to where the system does not delete them, and back when the switch says so. What an older build
    /// made at the old place since then is joined to them.
    #[test]
    fn the_boot_lists_move_and_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let (cache, kept) = (dir.path().join("cache"), dir.path().join("Documents/library-cache/boot"));
        std::fs::create_dir_all(cache.join("containers")).unwrap();
        std::fs::create_dir_all(cache.join("metal")).unwrap();
        std::fs::write(cache.join("containers/a"), "a").unwrap();
        let (one, two, three) = ("00000000000000a1", "00000000000000a2", "00000000000000a3");
        std::fs::write(cache.join(FIRST_BINDS_FILE), format!("{one}\n{two}\n")).unwrap();
        assert_eq!(move_lists(&cache, &kept), kept);
        assert_eq!(std::fs::read(kept.join("containers/a")).unwrap(), b"a");
        assert!(!cache.join("containers").exists() && cache.join("metal").exists());
        // An older build ran since then: what it made is joined to what is kept, which goes first.
        std::fs::create_dir_all(cache.join("containers")).unwrap();
        std::fs::write(cache.join("containers/a"), "b").unwrap();
        std::fs::write(cache.join("containers/c"), "c").unwrap();
        std::fs::write(cache.join(FIRST_BINDS_FILE), format!("{three}\n{one}\n")).unwrap();
        assert_eq!(move_lists(&cache, &kept), kept);
        assert_eq!(first_bind_lines(&kept.join(FIRST_BINDS_FILE)), [one, two, three]);
        assert_eq!((std::fs::read(kept.join("containers/a")).unwrap(), std::fs::read(kept.join("containers/c")).unwrap()), (b"a".to_vec(), b"c".to_vec()));
        assert!(!cache.join("containers").exists() && !cache.join(FIRST_BINDS_FILE).exists(), "nothing is left behind");
        // And back, over a list that names nothing.
        std::fs::write(cache.join(FIRST_BINDS_FILE), "\n").unwrap();
        assert_eq!(move_lists(&kept, &cache), cache);
        assert_eq!(first_bind_lines(&cache.join(FIRST_BINDS_FILE)), [one, two, three]);
        assert!(cache.join("containers/a").exists() && !kept.join("containers").exists());
        // No folder can be made there: they stay where they are.
        assert_eq!(move_lists(&cache, &cache.join(FIRST_BINDS_FILE).join("x")), cache);
        // The list of first binds cannot be moved there: the run goes on with the old folder, and nothing is torn apart.
        std::fs::create_dir_all(kept.join(FIRST_BINDS_FILE).join("in the way")).unwrap();
        assert_eq!(move_lists(&cache, &kept), cache);
        assert!(cache.join("containers/a").exists() && cache.join(FIRST_BINDS_FILE).exists());
    }

    /// The PC names a map entry ([`map_entry`]) as the cache names the same entry itself, and the
    /// cache takes a sound one from the map as it is; a damaged one is not taken.
    #[test]
    fn the_maps_entries_are_named_and_read_as_the_caches_own() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path().join("translated")).unwrap();
        let settings = "the run's options";
        let (name, entry) = map_entry(b"container", settings, |_| Ok(shader()));
        let converter = Translate { import: None, translate: |_: &[u8]| Ok(shader()), ran: AtomicBool::new(false) };
        let key = baremetal_pipeline::CacheKey::new(&converter, &[&native_key(settings)[..], b"container"].concat());
        let own = cache.path_for(&key);
        assert_eq!(own.strip_prefix(dir.path().join("translated")).unwrap(), std::path::Path::new(&name));
        let map = dir.path().join("map");
        assert_eq!(from_map_in(&map, &key), None, "nothing there yet");
        std::fs::create_dir_all(map.join(&name[..2])).unwrap();
        std::fs::write(map.join(&name), &entry).unwrap();
        let taken = from_map_in(&map, &key).expect("a sound entry is taken");
        assert_eq!(decode(unseal(&taken).unwrap()), Some(Ok(shader())));
        std::fs::write(map.join(&name), &entry[..entry.len() - 1]).unwrap();
        assert_eq!(from_map_in(&map, &key), None, "a cut-short entry is not");
    }

    /// Run alone because the process-wide cache and map are set once at startup.
    #[test]
    #[ignore]
    fn first_local_map_hit_does_not_copy_the_translation() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("cache");
        let map = temp.path().join("map");
        let cache = Cache::open(dir.join("translated")).unwrap();
        let (name, bytes) = map_entry(b"input", "options", |_| Ok(shader()));
        let path = map.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        assert!(NATIVE.set(cache).is_ok());
        assert!(MAP.set(TranslationMap::open(map, Some(&dir))).is_ok());
        assert!(native_present(b"input", "options"));
        assert!(!native_present_here(b"input", "options"));
        assert_eq!(native_shader(b"input", "options", |_| panic!("unnecessary translation")), Ok(shader()));
        assert!(native_present_here(b"input", "options"));
        assert!(walk(&dir.join("translated")).is_empty(), "a map hit wrote a second translation");
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }

    #[test]
    #[ignore = "changes process-wide cache state, run in isolation"]
    fn prewarm_reserves_on_corrupt_map_repair_only() {
        use crate::native::shaders::{translate_guarded, translation_options};
        use std::sync::atomic::AtomicUsize;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("cache");
        let map = root.path().join("map");
        let cache = Cache::open(dir.join("translated")).unwrap();
        let input = b"generated invalid container";
        let settings = translation_options(input).1;
        let (name, bytes) = map_entry(input, &settings, |_| Ok(shader()));
        let file = map.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, &bytes).unwrap();
        assert!(NATIVE.set(cache).is_ok());
        assert!(MAP.set(TranslationMap::open(map, Some(&dir))).is_ok());
        let calls = AtomicUsize::new(0);
        let reserve = || calls.fetch_add(1, Ordering::Relaxed);
        assert_eq!(translate_guarded(input, reserve), (Ok(shader()), true));
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        std::fs::write(&file, &bytes[..9]).unwrap();
        assert!(native_present(input, &settings));
        let (error, hit) = translate_guarded(input, reserve);
        assert!(error.is_err() && !hit);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(translate_guarded(input, reserve), (error, true));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    fn write_packed(root: &Path, key: &baremetal_pipeline::CacheKey, value: &[u8]) {
        let mut row = blake3::Hash::from_hex(key.to_hex()).unwrap().as_bytes().to_vec();
        row.extend(64u64.to_le_bytes());
        row.extend((value.len() as u32).to_le_bytes());
        row.extend((value.len() as u32).to_le_bytes());
        let mut bytes = b"BMCACHE1".to_vec();
        bytes.extend(1u32.to_le_bytes());
        bytes.extend(baremetal_core::warm::crc32(&row).to_le_bytes());
        bytes.extend(row);
        bytes.extend(value);
        std::fs::write(root.join(baremetal_metal::packed_cache::NAME), bytes).unwrap();
    }

    #[test]
    fn local_map_use_survives_restart_but_never_supplies_a_missing_translation() {
        for packed in [false, true] {
            for refused in [false, true] {
                let temp = tempfile::tempdir().unwrap();
                let dir = temp.path().join("build");
                let root = temp.path().join("map");
                let cache = Cache::open(dir.join("translated")).unwrap();
                let key = lookup_key(b"input", "settings");
                let value = if refused { Err("cached refusal".into()) } else { Ok(shader()) };
                let bytes = seal(encode(&value));
                let file = map_path_in(&root, &key);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                if packed {
                    write_packed(&root, &key, &bytes);
                } else {
                    std::fs::write(&file, &bytes).unwrap();
                }
                let open = || TranslationMap::open(root.clone(), Some(&dir));
                {
                    let map = open();
                    assert!(map.present(&key, true));
                    assert!(!map.present(&key, false), "first use still participates in compute warmup");
                    for _ in 0..3 {
                        assert_eq!(native_cached(&cache, Some(&map), b"input", "settings", |_| panic!("translated a hit")),
                            (value.clone(), true));
                    }
                    assert!(walk(&dir.join("translated")).is_empty());
                }
                {
                    let map = open();
                    assert!(map.present(&key, false));
                    assert!(!map.present(&lookup_key(b"input", "other"), false));
                    let other = TranslationMap::open(root.clone(), Some(&temp.path().join("other")));
                    assert!(other.present(&key, true));
                    assert!(!other.present(&key, false));
                }
                assert_eq!(std::fs::metadata(dir.join("map-used-v1")).unwrap().len(), 65);
                std::fs::remove_file(if packed { root.join(baremetal_metal::packed_cache::NAME) } else { file }).unwrap();
                let missing = open();
                assert!(!missing.present(&key, false));
                assert!(!missing.present(&key, true));
                assert_eq!(native_cached(&cache, Some(&missing), b"input", "settings", |_| Ok(shader())),
                    (Ok(shader()), false));
                assert_eq!(decode(unseal(&std::fs::read(cache.path_for(&key)).unwrap()).unwrap()), Some(Ok(shader())));
            }
        }
    }

    #[test]
    fn map_priority_and_damaged_entries_fall_back_without_importing_a_bad_record() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("build");
        let root = temp.path().join("map");
        let cache = Cache::open(dir.join("translated")).unwrap();
        let key = lookup_key(b"input", "settings");
        let native = cache.path_for(&key);
        let loose = map_path_in(&root, &key);
        for file in [&native, &loose] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        }
        let sealed = |source: &str| seal(encode(&Err(source.to_owned())));
        std::fs::write(&native, sealed("native")).unwrap();
        std::fs::write(&loose, sealed("loose")).unwrap();
        let read = || native_cached(&cache, Some(&TranslationMap::open(root.clone(), Some(&dir))),
            b"input", "settings", |_| Ok(shader()));
        write_packed(&root, &key, &sealed("packed"));
        assert_eq!(read(), (Err("packed".into()), true));
        write_packed(&root, &key, b"cut");
        assert_eq!(read(), (Err("native".into()), true));
        std::fs::write(&native, b"broken").unwrap();
        assert_eq!(read(), (Err("loose".into()), true));
        assert_eq!(std::fs::read(&native).unwrap(), b"broken");
        std::fs::remove_file(&native).unwrap();
        // Even a correct outer seal does not establish a decodable translation.
        let bad = seal(b"unknown format".to_vec());
        std::fs::write(&loose, &bad).unwrap();
        assert_eq!(read(), (Ok(shader()), false));
        assert_eq!(std::fs::read(&loose).unwrap(), bad);
        assert_eq!(read(), (Ok(shader()), true));
        assert_eq!(decode(unseal(&std::fs::read(&native).unwrap()).unwrap()), Some(Ok(shader())));
    }

    /// The same order, as the app's line of the shader files counts it: one that falls back from a damaged pack must
    /// not look like one that never needed it.
    #[test]
    fn a_translation_is_counted_where_it_was_found() {
        let temp = tempfile::tempdir().unwrap();
        let (dir, root) = (temp.path().join("build"), temp.path().join("map"));
        let cache = Cache::open(dir.join("translated")).unwrap();
        let key = lookup_key(b"input", "settings");
        let (native, loose) = (cache.path_for(&key), map_path_in(&root, &key));
        for file in [&native, &loose] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        }
        let sealed = seal(encode(&Ok(shader())));
        // What one look-up of `map` counts: packed, made here, loose, not found, unusable in the pack.
        let read = |map: &TranslationMap| {
            let before = map.served();
            assert_eq!(native_cached(&cache, Some(map), b"input", "settings", |_| Ok(shader())).0, Ok(shader()));
            let came = map.served().since(&before);
            let [packed, own, away, missing] = [Source::Packed, Source::Own, Source::Loose, Source::Nowhere].map(|s| came.of(s));
            [packed, own, away, missing, came.unusable]
        };
        let open = || TranslationMap::open(root.clone(), Some(&dir));
        std::fs::write(&loose, &sealed).unwrap();
        assert_eq!(read(&open()), [0, 0, 1, 0, 0]);
        write_packed(&root, &key, &sealed);
        let map = open();
        assert_eq!((read(&map), read(&map)), ([1, 0, 0, 0, 0], [1, 0, 0, 0, 0]));
        assert_eq!(map.served().to_string(), "2 packed (pack of 1, 0 unusable), 0 made here, 0 loose, 0 not found");
        write_packed(&root, &key, b"cut");
        assert_eq!(read(&open()), [0, 0, 1, 0, 1]);
        std::fs::remove_file(&loose).unwrap();
        assert_eq!(read(&open()), [0, 0, 0, 1, 1], "translated on the phone");
        assert_eq!(read(&open()), [0, 1, 0, 0, 1], "and found there the next time");
    }

    #[test]
    fn legacy_loose_import_and_direct_map_both_reject_a_truncated_entry() {
        for direct in [true, false] {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path().join("build");
            let root = temp.path().join("map");
            let cache = Cache::open(dir.join("translated")).unwrap();
            let map = TranslationMap::open(root.clone(), direct.then_some(dir.as_path()));
            for (input, good) in [(b"provided".as_slice(), true), (b"damaged".as_slice(), false)] {
                let key = lookup_key(input, "settings");
                let path = map_path_in(&root, &key);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                let (_, mut bytes) = map_entry(input, "settings", |_| Ok(shader()));
                if !good { bytes.pop(); }
                std::fs::write(&path, bytes).unwrap();
                let (got, hit) = native_cached(&cache, Some(&map), input, "settings", |_| Err("fallback".into()));
                assert_eq!(hit, good);
                assert_eq!(got, if good { Ok(shader()) } else { Err("fallback".into()) });
                assert_eq!(cache.path_for(&key).is_file(), !good || !direct);
                assert_eq!(map.present(&key, false), good && direct);
            }
        }
    }

    /// Compare the loose map import and iOS direct paths with identical synthetic
    /// translations. A fresh native directory for each pass measures first use.
    #[test]
    #[ignore]
    fn generated_map_storage_benchmark() {
        use std::time::Instant;
        const N: u32 = 256;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("map");
        let settings = "synthetic";
        let make = |i: u32| {
            let mut h = shader();
            h.dxil = vec![i as u8; 65536];
            h
        };
        for i in 0..N {
            let (name, bytes) = map_entry(&i.to_le_bytes(), settings, |_| Ok(make(i)));
            let file = root.join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, bytes).unwrap();
        }
        for round in 0..10 {
            for direct in [round % 2 == 1, round % 2 == 0] {
                let local = tempfile::tempdir_in(tmp.path()).unwrap();
                let dir = local.path();
                let cache = Cache::open(dir.join("translated")).unwrap();
                let open = || TranslationMap::open(root.clone(), direct.then_some(dir));
                let map = open();
                let start = Instant::now();
                for i in 0..N {
                    let (v, hit) = native_cached(&cache, Some(&map), &i.to_le_bytes(), settings, |_| panic!("miss"));
                    assert!(hit);
                    assert_eq!(v.unwrap(), make(i));
                }
                let elapsed = start.elapsed();
                drop(map);
                let start = Instant::now();
                let reopened = open();
                for i in 0..N {
                    let k = lookup_key(&i.to_le_bytes(), settings);
                    assert!(has_source(&cache, Some(&reopened), &k, false));
                }
                let restart = start.elapsed();
                let files = walk(dir);
                let bytes: u64 = files.iter().map(|f| std::fs::metadata(f).unwrap().len()).sum();
                if direct { assert_eq!((bytes, files.len()), (65 * u64::from(N), 1)); }
                else { assert_eq!(files.len(), N as usize); }
                println!("round={round} direct={direct} us={} prewarm_us={} bytes={bytes} files={}",
                    elapsed.as_micros(), restart.as_micros(), files.len());
            }
        }
    }

    fn shader() -> HostShader {
        HostShader {
            splits: vec![(3, 9), (4, 10)],
            table_entries: vec![(1, 7), (5, 130)],
            stage: HwStage::Ps,
            dxil: b"DXBC and the rest".to_vec(),
            user_data: vec![UserData {
                index: 8,
                slot: 1,
                root: RootType::Table,
                dword: 0,
            }],
            samplers: vec![[0x400, 0xc0_0000, 0x18f0_0000, 0]],
            static_samplers: vec![StaticSampler::from_words([
                0x400,
                0xc0_0000,
                0x18f0_0000,
                0,
            ])],
            root_cbvs: vec![2],
            root_srvs: vec![0, 3],
            root_uavs: vec![4],
            memory: true,
            memory_writes: true,
            view_addresses: true,
            heap: true,
            heap_writes: true,
            view_marks: true,
        }
    }

    #[test]
    fn slow_translations_name_their_hash_and_stage() {
        let container = b"a console container".as_slice();
        let (hash, stage) = translation_names(container, &Ok(shader()));
        assert_eq!(stage, "Ps");
        assert!(hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()), "{hash}");
        let (again, refused) = translation_names(container, &Err("code at 0x10: a thing".into()));
        assert_eq!((again, refused.as_str()), (hash, "refused"));
    }

    #[test]
    fn translations_come_back_from_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        let build = [7u8; 32];
        let container = b"a console container".as_slice();
        let runs = AtomicU64::new(0);
        let translate = |_: &[u8]| {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(shader())
        };
        assert_eq!(
            cached(&cache, &build, container, translate),
            (Ok(shader()), false)
        );
        assert_eq!(
            cached(&cache, &build, container, translate),
            (Ok(shader()), true)
        );
        assert_eq!(runs.load(Ordering::Relaxed), 1, "the second came from disk");

        // Another build translates again.
        assert_eq!(
            cached(&cache, &[8; 32], container, translate).0,
            Ok(shader())
        );
        assert_eq!(runs.load(Ordering::Relaxed), 2);

        // A damaged entry is a miss, translated and stored again.
        for e in walk(dir.path()) {
            std::fs::write(e, b"VSH2 broken").unwrap();
        }
        assert_eq!(
            cached(&cache, &build, container, translate),
            (Ok(shader()), false)
        );
        assert_eq!(runs.load(Ordering::Relaxed), 3);
        assert_eq!(
            cached(&cache, &build, container, translate),
            (Ok(shader()), true)
        );
        assert_eq!(runs.load(Ordering::Relaxed), 3);

        // Refusals are stored with their reason, and not tried again.
        let fails = AtomicU64::new(0);
        let fail = |_: &[u8]| {
            fails.fetch_add(1, Ordering::Relaxed);
            Err::<HostShader, _>("unsupported".to_owned())
        };
        let refused = (Err("unsupported".to_owned()), false);
        assert_eq!(cached(&cache, &build, b"other", fail), refused);
        assert_eq!(cached(&cache, &build, b"other", fail), (refused.0.clone(), true));
        assert_eq!(fails.load(Ordering::Relaxed), 1);

        // A cut-short refusal still decodes (to a shorter reason); the sum
        // makes it a miss, translated and rewritten.
        for e in walk(dir.path()) {
            let bytes = std::fs::read(&e).unwrap();
            std::fs::write(&e, &bytes[..bytes.len() - 1]).unwrap();
        }
        assert_eq!(cached(&cache, &build, b"other", fail), refused);
        assert_eq!(fails.load(Ordering::Relaxed), 2);
        assert_eq!(cached(&cache, &build, b"other", fail), (refused.0, true));
        assert_eq!(fails.load(Ordering::Relaxed), 2);
    }

    /// Two runs of one build: each makes the key afresh and opens the folder anew, and the second
    /// finds what the first translated. Settings that change the output change the key.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn a_second_run_reads_the_first_runs_translations() {
        let dir = tempfile::tempdir().unwrap();
        let settings = || format!("{:?}", crate::native::shaders::options());
        let runs = AtomicU64::new(0);
        let translate = |_: &[u8]| {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(shader())
        };
        let first = Cache::open(dir.path()).unwrap();
        let input = [&native_key(&settings())[..], b"container"].concat();
        let probe = Translate { import: None, translate: |_: &[u8]| Err::<HostShader, String>(String::new()), ran: AtomicBool::new(false) };
        let path = first.path_for(&baremetal_pipeline::CacheKey::new(&probe, &input));
        assert!(!path.is_file());
        assert_eq!(cached(&first, &native_key(&settings()), b"container", translate).1, false);
        // Where `native_present` looks: the entry `cached` wrote.
        assert!(path.is_file());
        drop(first);
        let second = Cache::open(dir.path()).unwrap();
        assert_eq!(cached(&second, &native_key(&settings()), b"container", translate).1, true);
        assert_eq!(runs.load(Ordering::Relaxed), 1);
        let rect = format!("{:?}", baremetal_shader::emit::Options { rect_list: true, ..crate::native::shaders::options() });
        assert_ne!(native_key(&settings()), native_key(&rect));
        // A pixel shader's integer-target variants are entries of their own.
        let int = |n| format!("{:?}", baremetal_shader::emit::Options { integer_targets: n, ..crate::native::shaders::options() });
        assert_eq!(int(0), format!("{:?}", crate::native::shaders::options()));
        assert_ne!(native_key(&int(0b10)), native_key(&int(0)));
        assert_ne!(native_key(&int(0b10)), native_key(&int(0b11)));
    }

    /// The current build and the two used last stay; older ones, by their stamp, go. Other
    /// folders and files are left alone.
    #[test]
    fn old_build_folders_are_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let t = |s: u64| std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000 + s);
        let builds: Vec<PathBuf> = (0..5).map(|n| dir.path().join(format!("{n:016x}"))).collect();
        for (n, b) in builds.iter().enumerate() {
            std::fs::create_dir_all(b.join("translated")).unwrap();
            let f = std::fs::File::create(b.join(LAST_USED)).unwrap();
            f.set_modified(t(n as u64)).unwrap();
        }
        std::fs::create_dir(dir.path().join("not-a-build")).unwrap();
        std::fs::write(dir.path().join(FIRST_BINDS_FILE), b"x").unwrap();
        // The oldest is the one in use. Stamps are from 1970; a run within the hour keeps all.
        prune_at(dir.path(), &builds[0], 3, t(10));
        assert!(builds.iter().all(|b| b.exists()), "used within the hour");
        prune_at(dir.path(), &builds[0], 3, t(4 + 2 * 3600));
        let left: Vec<bool> = builds.iter().map(|b| b.exists()).collect();
        assert_eq!(left, [true, false, false, true, true]);
        assert!(dir.path().join("not-a-build").exists() && dir.path().join(FIRST_BINDS_FILE).exists());
    }

    /// Each tree's newest build stays for a day, whatever other trees build; its older builds and
    /// unstamped ones go as before.
    #[test]
    fn each_trees_newest_build_outlives_other_trees_runs() {
        let dir = tempfile::tempdir().unwrap();
        let t = |s: u64| std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000 + s);
        let builds: Vec<PathBuf> = (0..6).map(|n| dir.path().join(format!("{n:016x}"))).collect();
        // Oldest first: tree a's old build, tree a's new one, tree b's, three unstamped.
        for (n, (b, tree)) in builds.iter().zip(["a", "a", "b", "", "", ""]).enumerate() {
            std::fs::create_dir_all(b.join("translated")).unwrap();
            std::fs::write(b.join(LAST_USED), tree).unwrap();
            std::fs::File::options().write(true).open(b.join(LAST_USED)).unwrap().set_modified(t(n as u64)).unwrap();
        }
        // Two hours on, the newest unstamped build runs and keeps two others: before this, trees
        // a and b lost theirs.
        prune_at(dir.path(), &builds[5], 3, t(5 + 2 * 3600));
        let left: Vec<bool> = builds.iter().map(|b| b.exists()).collect();
        assert_eq!(left, [false, true, true, true, true, true]);
        // A day on, only the build in use and the two used last are left.
        prune_at(dir.path(), &builds[5], 3, t(5 + 25 * 3600));
        let left: Vec<bool> = builds.iter().map(|b| b.exists()).collect();
        assert_eq!(left, [false, false, false, true, true, true]);
    }

    /// Changing the translator moves `translated` to a fresh build folder so old `HostShader`
    /// outputs are never served, while `metal` stays shared beside the build folders and survives
    /// [`prune_at`].
    #[test]
    fn native_cache_separates_translations_by_build_and_shares_metal_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (build_a, build_b) = ([1u8; 32], [2u8; 32]);
        let (dir_a, trans_a, metal_a) = native_cache_paths(dir.path(), &build_a);
        let (dir_b, trans_b, metal_b) = native_cache_paths(dir.path(), &build_b);
        assert_ne!(dir_a, dir_b);
        assert_ne!(trans_a, trans_b);
        assert_eq!(metal_a, dir.path().join("metal"));
        assert_eq!(metal_a, metal_b);

        let cache_a = Cache::open(&trans_a).unwrap();
        let cache_b = Cache::open(&trans_b).unwrap();
        let runs = AtomicU64::new(0);
        let translate = |_: &[u8]| {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(shader())
        };
        assert!(!cached(&cache_a, &build_a, b"container", translate).1);
        assert!(cached(&cache_a, &build_a, b"container", translate).1);
        // Build B has its own `translated` store: it re-translates rather than reading build A's.
        assert!(!cached(&cache_b, &build_b, b"container", translate).1);
        assert_eq!(runs.load(Ordering::Relaxed), 2);

        std::fs::create_dir_all(&metal_a).unwrap();
        std::fs::write(metal_a.join("pipelines-deadbeef.metalarchive"), b"kept").unwrap();
        let t = |s: u64| std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000 + s);
        for (n, b) in (0..5).map(|n| dir.path().join(format!("{n:016x}"))).enumerate() {
            std::fs::create_dir_all(b.join("translated")).unwrap();
            std::fs::File::create(b.join(LAST_USED))
                .unwrap()
                .set_modified(t(n as u64))
                .unwrap();
        }
        prune_at(dir.path(), &dir_b, KEEP_BUILDS, t(4 + 2 * 3600));
        assert_eq!(
            std::fs::read(metal_b.join("pipelines-deadbeef.metalarchive")).unwrap(),
            b"kept"
        );
    }

    fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.path().is_dir() {
                files.extend(walk(&e.path()));
            } else {
                files.push(e.path());
            }
        }
        files
    }

    #[test]
    fn entries_round_trip_and_reject_damage() {
        let bytes = encode(&Ok(shader()));
        assert_eq!(decode(&bytes), Some(Ok(shader())));
        assert_eq!(decode(&bytes[..bytes.len() - 1]), None);
        assert_eq!(decode(&[bytes.as_slice(), &[0]].concat()), None);
        assert_eq!(decode(b"VSH1"), None);
        let refusal = Err("GFX10 code at 0x10: x is not supported".to_owned());
        assert_eq!(decode(&encode(&refusal)), Some(refusal));
        assert_eq!(decode(&[b"VSHE".as_slice(), &[0xff]].concat()), None);
    }
}
