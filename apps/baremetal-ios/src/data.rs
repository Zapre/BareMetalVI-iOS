//! Where things are on the phone, what the app sets before the runtime reads its switches, data
//! shipped inside the bundle, and the report zip.
//!
//! | Folder | What |
//! |---|---|
//! | `Documents/logs` | the log, the previous log, live keys, runtime seeds |
//! | `Documents/game` | the title's loose files (executable, DLLs, manifest) |
//! | `Documents/bootpack` | packed title data (GPK2) |
//! | `Documents/library-cache` | Metal libraries converted on a PC; `missing/` inside it is written here |
//! | `Documents/baremetal.env`, `baremetal.toml` | switches and config the owner may edit |
//! | `Documents/offline` | file or folder present at launch disables all PC transfers |
//! | `<bundle>/Frameworks` | lifted code (signed with the app) |
//! | `<bundle>/data/<name>` | data shipped in the app; copied to `Documents/<name>` at first launch |

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::logln;

/// `Documents` in the sandbox container: the data root.
pub fn documents() -> PathBuf {
    baremetal_core::sandbox::documents().unwrap_or_else(|| PathBuf::from("/tmp"))
}

/// The app bundle (read-only).
pub fn bundle() -> PathBuf {
    baremetal_core::sandbox::executable_dir().unwrap_or_default()
}

/// Lifted dylibs: `librt.dylib` and `lib<stem>.dylib`, flat.
pub fn frameworks() -> PathBuf {
    bundle().join("Frameworks")
}

pub fn library_cache() -> PathBuf {
    documents().join("library-cache")
}

pub fn game_dir() -> PathBuf {
    documents().join("game")
}

pub fn bootpack_dir() -> PathBuf {
    documents().join("bootpack")
}

/// Sets `name` unless the owner's switch file or the environment already did.
fn default_env(name: &str, value: &str, set: &mut Vec<String>) {
    if std::env::var_os(name).is_none() {
        // SAFETY: called from `main` before any other thread exists, or between stages while no
        // title runs (see `reapply_environment`).
        unsafe { std::env::set_var(name, value) };
        set.push(format!("{name}={value}"));
    }
}

/// `BAREMETAL_*` names that were in the environment before the app set anything: those are never
/// touched when the settings are read again.
static ORIGINAL: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

/// The settings file (`Documents/baremetal.env`), then the phone defaults for what it leaves unset.
/// Call first in `main`, before any thread starts: the runtime reads its switches from the
/// environment. Returns lines for the log.
///
/// Everything here is data the PC can replace over the link without a new build: the settings
/// file, and `Documents/phone-defaults.txt`, which stands in for the copy compiled into the app.
pub fn apply_environment() -> Vec<String> {
    ORIGINAL.get_or_init(|| {
        std::env::vars_os()
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .filter(|k| k.starts_with("BAREMETAL_"))
            .collect()
    });
    let docs = documents();
    // SAFETY: called from `main` before any other thread exists (or as `reapply_environment` says).
    let mut set = unsafe { baremetal_hle::launch::read_settings(&docs) };
    // The GPU side's defaults, with the cache folder agreed in IOS_PORT.md.
    let fetched = std::fs::read_to_string(docs.join("phone-defaults.txt")).ok();
    if fetched.is_some() {
        set.push("settings: phone defaults from Documents/phone-defaults.txt".to_owned());
    }
    let defaults = fetched.as_deref().unwrap_or(include_str!(
        "../../../crates/baremetal-metal/ios/phone-defaults.txt"
    ));
    let (pairs, _) = baremetal_core::sandbox::parse_env_file(defaults);
    for (name, value) in pairs {
        if name == "BAREMETAL_MSC_PREBUILT" {
            default_env(&name, &library_cache().to_string_lossy(), &mut set);
        } else {
            default_env(&name, &value, &mut set);
        }
    }
    // Packed title data, when a pack folder is on the phone or about to be copied there.
    if bootpack_dir().is_dir() || bundle().join("data").join("bootpack").is_dir() {
        default_env(
            "BAREMETAL_GPK_DIR",
            &bootpack_dir().to_string_lossy(),
            &mut set,
        );
        default_env(
            "BAREMETAL_GPK_GAME",
            &game_dir().to_string_lossy(),
            &mut set,
        );
    }
    // Input: a game controller (`pad.rs`) and the on-screen keys, which go through the live key
    // file. No scripted presses by default: Enter every 2 s, as upstream's launcher does, walks the
    // title out of its first screens by itself. `BAREMETAL_KEYS` in the settings file brings them
    // back for an unattended run.
    default_env(
        "BAREMETAL_KEYS_FILE",
        &docs.join("logs").join("keys.txt").to_string_lossy(),
        &mut set,
    );
    // A default that must be off, where "off" is "not set at all" (a switch that is on whenever
    // its name exists): `NAME=unset` in the settings file. The name is taken out again here, after
    // the defaults, so nothing puts it back.
    let unset: Vec<String> = std::env::vars_os()
        .filter(|(k, v)| {
            k.to_string_lossy().starts_with("BAREMETAL_") && v.eq_ignore_ascii_case("unset")
        })
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect();
    for name in unset {
        // SAFETY: as for `default_env`.
        unsafe { std::env::remove_var(&name) };
        set.push(format!(
            "settings: {name} left unset (the settings file says `unset`)"
        ));
    }
    if crate::offline::quiet(mode(), docs.join("offline-profile").is_file()) {
        // SAFETY: the same single-threaded startup window as default_env above.
        unsafe {
            for name in crate::offline::CAPTURES {
                std::env::remove_var(name);
            }
            std::env::set_var("BAREMETAL_THREAD_LOAD", "0");
        }
        set.push(String::from(
            "Offline play skips pool, pass, frame and thread profiling. Add Documents/offline-profile before launch to retain the configured diagnostics.",
        ));
    }
    set
}

/// Reads the settings again after the link brought new ones: every `BAREMETAL_*` name the app set
/// itself is removed and set afresh. Only between stages and before a title has started (the
/// runtime reads each switch once, at its first use, and other threads must not be reading the
/// environment meanwhile: the app's own threads are idle then).
pub fn reapply_environment() -> Vec<String> {
    let original = ORIGINAL.get().cloned().unwrap_or_default();
    let ours: Vec<String> = std::env::vars_os()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .filter(|k| k.starts_with("BAREMETAL_") && !original.contains(k))
        .collect();
    for name in ours {
        // SAFETY: as the function's comment says.
        unsafe { std::env::remove_var(&name) };
    }
    apply_environment()
}

// ---- the link to the PC ----

/// Read once from the actual container, before startup work. Never infer the network policy
/// from the temporary fallback used for logging when the container can't be found.
pub fn mode() -> crate::offline::Mode {
    static MODE: std::sync::OnceLock<crate::offline::Mode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        if option_env!("BAREMETAL_IOS_LOCAL_ONLY") == Some("1") {
            crate::offline::Mode::Local
        } else {
            crate::offline::Mode::at_launch(baremetal_core::sandbox::documents().as_deref())
        }
    })
}

pub fn offline() -> bool {
    mode() != crate::offline::Mode::Normal
}

/// The PC link is unavailable for an offline launch, even in a build with a key.
pub fn link_key() -> Option<[u8; 32]> {
    mode().link_key(option_env!("BAREMETAL_IOS_TRANSFER_KEY"))
}

/// The server's address as the owner set it (`Documents/server.txt`), else the build's default.
pub fn server_setting() -> String {
    std::fs::read_to_string(documents().join("server.txt"))
        .ok()
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| {
            option_env!("BAREMETAL_IOS_SERVER")
                .unwrap_or("port-pc")
                .to_owned()
        })
}

pub fn set_server_setting(text: &str) {
    let _ = std::fs::write(documents().join("server.txt"), format!("{}\n", text.trim()));
}

/// A link to the PC, or `None` offline or in a build without a key. The build's fallback address (the PC's
/// numeric tailnet address) is tried after the name.
pub fn link() -> Option<crate::sync::Link> {
    let key = link_key()?;
    let fallback = option_env!("BAREMETAL_IOS_SERVER_FALLBACK").unwrap_or("");
    Some(crate::sync::Link::new(&key, &server_setting(), &[fallback]))
}

/// The name of the lift in this bundle: `lift.txt`, which `tools/ios/build_ipa.py --variant
/// NAME=DIR` writes (two builds from one compile differ only in their lifted code and this name).
/// "unnamed" in a build made without a variant.
pub fn lift_name() -> &'static str {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        let name: String = std::fs::read_to_string(bundle().join("lift.txt"))
            .unwrap_or_default()
            .trim()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            .take(24)
            .collect();
        if name.is_empty() {
            "unnamed".to_owned()
        } else {
            name
        }
    })
}

/// This build's id, as the PC files uploads under it: the compile's id, and the lift's name
/// when the bundle has one (so the two variants of one compile upload to two folders).
pub fn build_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        let build = option_env!("BAREMETAL_IOS_BUILD").unwrap_or("dev");
        match lift_name() {
            "unnamed" => build.to_owned(),
            lift => format!("{build}-{lift}"),
        }
    })
}

/// One live key press for the running title (`BAREMETAL_KEYS_FILE`).
pub fn press_key(name: &str) {
    let path = documents().join("logs").join("keys.txt");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{name}");
    }
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // Never follow a link into a different tree during a cleanup inventory.
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            walk(&path, out);
        } else if kind.is_file() {
            out.push(path);
        }
    }
}

/// Files and bytes under `dir`.
pub fn folder_size(dir: &Path) -> (usize, u64) {
    let mut files = Vec::new();
    walk(dir, &mut files);
    let bytes = files
        .iter()
        .filter_map(|f| std::fs::metadata(f).ok())
        .map(|m| m.len())
        .sum();
    (files.len(), bytes)
}

/// Copies `<bundle>/data/<name>` to `Documents/<name>` for every file that is not there yet. A
/// file already in Documents is left alone whatever its size: the link to the PC is the source of
/// newer versions, and what it brought must not be put back to the bundle's. Never deletes. On the
/// phone's file system a copy is a clone, so it takes no time and no extra space.
pub fn install_bundle_data() {
    let source = bundle().join("data");
    if !source.is_dir() {
        return;
    }
    let started = std::time::Instant::now();
    let mut files = Vec::new();
    walk(&source, &mut files);
    let (mut copied, mut bytes, mut failed) = (0usize, 0u64, 0usize);
    for file in &files {
        let Ok(relative) = file.strip_prefix(&source) else {
            continue;
        };
        let target = documents().join(relative);
        let size = std::fs::metadata(file).map_or(0, |m| m.len());
        if target.exists() {
            continue;
        }
        if let Some(parent) = target.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match std::fs::copy(file, &target) {
            Ok(_) => {
                copied += 1;
                bytes += size;
            }
            Err(e) => {
                failed += 1;
                if failed <= 3 {
                    logln!("data: cannot copy {}: {e}", relative.display());
                }
            }
        }
    }
    logln!(
        "data: {} files in the bundle, {copied} copied to Documents ({} MB) in {:.1} s, {failed} failed",
        files.len(),
        bytes >> 20,
        started.elapsed().as_secs_f64()
    );
}

/// What is on the phone, for the log.
pub fn inventory() {
    for (label, dir) in [
        ("Documents/game", game_dir()),
        ("Documents/bootpack", bootpack_dir()),
        ("Documents/library-cache", library_cache()),
        (
            "Documents/library-cache/missing",
            library_cache().join("missing"),
        ),
        ("bundle Frameworks", frameworks()),
    ] {
        if dir.is_dir() {
            let (files, bytes) = folder_size(&dir);
            logln!("data: {label}: {files} files, {} MB", bytes >> 20);
        } else {
            logln!("data: {label}: absent");
        }
    }
    if let Some(free) = free_bytes() {
        logln!("data: {} GB free on the phone", free >> 30);
    }
}

/// Bytes free on the phone for the app's files: what iOS offers a download it is asked for
/// (`volumeAvailableCapacityForImportantUsage`, which counts the purgeable space iOS frees for it), or
/// the file system's own figure when that cannot be read. The file system's alone said 22.0 GB on
/// 2026-12-19 while iOS Settings showed 89.25 GB free: it leaves the purgeable space out.
pub fn free_bytes() -> Option<u64> {
    important_free().or_else(file_system_free)
}

/// Both free-space figures, for the compile-once stage (which guards on the first and logs both).
pub fn free_both() -> baremetal_gpu::native::compile_once::Free {
    baremetal_gpu::native::compile_once::Free {
        important: important_free(),
        file_system: file_system_free(),
    }
}

/// `NSURL`'s `NSURLVolumeAvailableCapacityForImportantUsageKey` of the Documents folder.
fn important_free() -> Option<u64> {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    let path = objc2_foundation::NSString::from_str(&documents().to_string_lossy());
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: the key is Foundation's exported `NSString *const`, read where dlsym finds it;
        // the messages are NSURL's and NSNumber's, with out-pointers to locals that live through
        // the call; what they return is autoreleased into this pool.
        unsafe {
            let symbol = c"NSURLVolumeAvailableCapacityForImportantUsageKey";
            let key = libc::dlsym(libc::RTLD_DEFAULT, symbol.as_ptr()).cast::<*mut AnyObject>();
            if key.is_null() || (*key).is_null() {
                return None;
            }
            let url: *mut AnyObject = msg_send![objc2::class!(NSURL), fileURLWithPath: &*path];
            if url.is_null() {
                return None;
            }
            let mut value: *mut AnyObject = std::ptr::null_mut();
            let mut error: *mut AnyObject = std::ptr::null_mut();
            let read: bool = msg_send![url, getResourceValue: &raw mut value, forKey: *key, error: &raw mut error];
            if !read || value.is_null() {
                return None;
            }
            let bytes: i64 = msg_send![value, longLongValue];
            u64::try_from(bytes).ok()
        }
    })
}

/// The file system's free blocks for the Documents folder (`statfs`): purgeable space not counted.
fn file_system_free() -> Option<u64> {
    let path = std::ffi::CString::new(documents().to_string_lossy().as_bytes()).ok()?;
    let mut buf = [0u8; 4096];
    // SAFETY: `statfs` fills the buffer it is given; 4 KiB is larger than the structure.
    if unsafe { libc::statfs(path.as_ptr(), buf.as_mut_ptr().cast()) } != 0 {
        return None;
    }
    let block = u32::from_ne_bytes(buf[0..4].try_into().unwrap_or_default()) as u64;
    let free = u64::from_ne_bytes(buf[24..32].try_into().unwrap_or_default());
    Some(block * free)
}

/// The folders the storage report and 'Clean' look at, each with the name its files go by in
/// `storage.rs`: `Documents`, all of `Library/Caches`, and the temporary folder.
fn storage_roots() -> Vec<(&'static str, PathBuf)> {
    let mut roots = vec![("Documents", documents())];
    if let Some(caches) = baremetal_core::sandbox::caches() {
        roots.push(("Caches", caches));
    }
    roots.push(("tmp", std::env::temp_dir()));
    roots
}

/// Every file under [`storage_roots`], for `storage::report` and `storage::plan`.
pub fn storage_entries() -> Vec<crate::storage::Entry> {
    let mut out = Vec::new();
    for (name, root) in storage_roots() {
        let mut files = Vec::new();
        walk(&root, &mut files);
        for file in files {
            let (Ok(relative), Ok(meta)) = (file.strip_prefix(&root), std::fs::metadata(&file))
            else {
                continue;
            };
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            out.push(crate::storage::Entry {
                path: format!("{name}/{}", relative.to_string_lossy()),
                bytes: meta.len(),
                modified,
            });
        }
    }
    out
}

/// The file a path of [`storage_entries`] names.
pub fn storage_path(entry: &str) -> Option<PathBuf> {
    let (name, rest) = entry.split_once('/')?;
    if rest.split('/').any(|part| part.is_empty() || part == "..") {
        return None;
    }
    storage_roots()
        .into_iter()
        .find(|(root, _)| *root == name)
        .map(|(_, dir)| dir.join(rest))
}

// ---- the report zip: logs and shader misses, for when no cable is at hand ----

fn crc32(bytes: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, slot) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            *slot = c;
        }
        t
    });
    !bytes.iter().fold(!0u32, |c, &b| {
        table[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8)
    })
}

/// Writes `Documents/logs`, `library-cache/missing` and the two settings files into one stored zip
/// in the temporary folder and returns its path with the number of files and bytes in it.
pub fn report_zip() -> io::Result<(PathBuf, usize, u64)> {
    const MAX_FILE: u64 = 256 << 20;
    const MAX_TOTAL: u64 = 2 << 30;
    let docs = documents();
    let mut files = Vec::new();
    walk(&docs.join("logs"), &mut files);
    walk(&library_cache().join("missing"), &mut files);
    for name in [
        baremetal_core::sandbox::ENV_FILE,
        baremetal_core::sandbox::CONFIG_FILE,
    ] {
        let p = docs.join(name);
        if p.is_file() {
            files.push(p);
        }
    }
    files.sort();
    let tmp = std::env::temp_dir();
    let _ = std::fs::create_dir_all(&tmp);
    let out_path = tmp.join("baremetal-report.zip");
    let mut out = io::BufWriter::new(std::fs::File::create(&out_path)?);
    let mut central = Vec::new();
    let (mut offset, mut count, mut total) = (0u64, 0usize, 0u64);
    for file in files {
        let Ok(relative) = file.strip_prefix(&docs) else {
            continue;
        };
        let name = relative.to_string_lossy().replace('\\', "/");
        let size = std::fs::metadata(&file).map_or(u64::MAX, |m| m.len());
        if size > MAX_FILE || total + size > MAX_TOTAL || count >= 60_000 || name.len() > 1024 {
            continue;
        }
        let Ok(bytes) = std::fs::read(&file) else {
            continue;
        };
        let (crc, len) = (crc32(&bytes), bytes.len() as u32);
        let mut header = Vec::with_capacity(30 + name.len());
        header.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        // version 20, no flags, stored, time 0, date 2026-01-01
        for field in [20u16, 0, 0, 0, (46 << 9) | (1 << 5) | 1] {
            header.extend_from_slice(&field.to_le_bytes());
        }
        for field in [crc, len, len] {
            header.extend_from_slice(&field.to_le_bytes());
        }
        header.extend_from_slice(&(name.len() as u16).to_le_bytes());
        header.extend_from_slice(&0u16.to_le_bytes());
        header.extend_from_slice(name.as_bytes());
        out.write_all(&header)?;
        out.write_all(&bytes)?;
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        for field in [(3u16 << 8) | 20, 20, 0, 0, 0, (46 << 9) | (1 << 5) | 1] {
            central.extend_from_slice(&field.to_le_bytes());
        }
        for field in [crc, len, len] {
            central.extend_from_slice(&field.to_le_bytes());
        }
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        for field in [0u16, 0, 0, 0] {
            central.extend_from_slice(&field.to_le_bytes());
        }
        central.extend_from_slice(&(0o100_644u32 << 16).to_le_bytes());
        central.extend_from_slice(&(offset as u32).to_le_bytes());
        central.extend_from_slice(name.as_bytes());
        offset += header.len() as u64 + u64::from(len);
        count += 1;
        total += u64::from(len);
    }
    out.write_all(&central)?;
    out.write_all(&0x0605_4b50u32.to_le_bytes())?;
    for field in [0u16, 0, count as u16, count as u16] {
        out.write_all(&field.to_le_bytes())?;
    }
    out.write_all(&(central.len() as u32).to_le_bytes())?;
    out.write_all(&(offset as u32).to_le_bytes())?;
    out.write_all(&0u16.to_le_bytes())?;
    out.flush()?;
    Ok((out_path, count, total))
}
