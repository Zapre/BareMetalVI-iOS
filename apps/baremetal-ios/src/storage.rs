//! What the app keeps on the phone, by kind, and what of it is stale: lists of files in, report
//! lines and a list of removals out, so both are tested on the PC. The app walks the folders
//! (`data::storage_entries`) and removes what [`plan`] names when the owner taps 'Clean'.
//!
//! A path here starts with the folder it is under: `Documents/`, `Caches/` (the app's
//! `Library/Caches`: ours is `Caches/baremetal`, the rest is the system's) or `tmp/`, with forward
//! slashes.
//!
//! What 'Clean' may remove is only data that is ours and stale:
//! - translation folders of other builds than this app's (the runtime cannot read them), and in
//!   this build's folder loose files absent from the PC's loose list. Its packed map stays;
//! - shader libraries the PC's list does not name, but only when that list names most of the
//!   libraries here: a PC that serves a part of its cache lists few, and the rest are still read;
//! - traces and dumps in `logs/` that are on the PC and verified there by their hash, and MetricKit
//!   reports that went to the PC, but for the newest few;
//! - traces and dumps more than two days old that never got to the PC whole (an upload cut short
//!   that nothing finished): the space is worth more than an old part of a trace. Listed on a
//!   line of their own, since these are the only removals of something the PC does not have;
//! - the title's temp drive (`Documents/baremetal/data/<title>/temp`, where its crash reporter
//!   writes a log and, from some builds on, a dump of tens of megabytes per crash) but for the
//!   newest crash log. The crash logs (some kilobytes each) go to the PC with the run's log, and an
//!   older one is removed only after that; the dump is never sent: the app's own fault report says
//!   what is needed, and tens of megabytes a crash are not worth the link;
//! - leftovers: partial downloads nothing will finish, temporary files, the report zip, and what
//!   a process that is gone left in `tmp/` (`baremetal-pool-<pid>-<n>.bin`, `baremetal-tmp-<pid>-<n>`,
//!   `baremetal-metal-<pid>-<n>.metallib`: each is unlinked or removed by its process, so one is
//!   there only if that process died in between).
//!
//! What a walk cannot see: while a title runs with `BAREMETAL_POOL_BACKING=file`, its page pools
//! are unlinked files in `tmp/` that hold up to some 7.7 GB of the phone's space under no name.
//! The report is taken at launch and after 'Clean', when no title runs, so it is not in the figures
//! and not in the free space either; a figure read in the phone's Settings while the app is open
//! (or suspended) does include it.
//!
//! Never: the packs and their overlays (`.gpk.add`, `.gpk.more`, the miss list), the title's saves
//! (everything under `Documents/baremetal` but that temp folder),
//! all caches except an older translator's hashed entries in our own native-shaders folder, the logs
//! themselves, the settings and the sync's records. [`never`] says so for every path and [`plan`]
//! checks each removal against it.

use std::collections::{BTreeMap, HashMap, HashSet};

/// A file on the phone.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// `Documents/...`, `Caches/...` or `tmp/...`.
    pub path: String,
    pub bytes: u64,
    /// Last modified, seconds since 1970.
    pub modified: u64,
}

/// What [`plan`] goes by.
pub struct Context<'a> {
    /// This app's translation folder (`baremetal_gpu::shader_cache::build_folder`).
    pub build: &'a str,
    /// The files on the PC's list as last fetched, relative to `Documents` (`sync::kept_paths`);
    /// `None` without a list.
    pub listed: Option<&'a HashSet<String>>,
    /// Large files of `logs/` the PC has whole and checked by hash: name relative to `Documents`,
    /// and the length that was checked (`sync::verified_uploads`).
    pub verified: &'a HashMap<String, u64>,
    /// Files sent to the PC once, as `<name relative to Documents> <length>` (`sync::pushed_once`).
    pub pushed: &'a HashSet<String>,
    /// Now, seconds since 1970.
    pub now: u64,
    /// MetricKit reports kept whatever their state: the newest this many.
    pub keep_reports: usize,
    /// This process: its own temporary files stay.
    pub pid: u32,
}

/// A file 'Clean' removes, and why (the reasons group the listing).
#[derive(Debug, Clone, PartialEq)]
pub struct Removal {
    pub path: String,
    pub bytes: u64,
    pub why: &'static str,
}

pub const WHY_NATIVE_BUILD: &str = "on-device translations for other shader builds";
pub const WHY_OTHER_BUILD: &str = "translations of other builds";
pub const WHY_OLD_SET: &str = "translations the PC no longer lists for this build";
pub const WHY_LIBRARY: &str = "shader libraries the PC no longer lists";
pub const WHY_TRACE: &str = "traces and dumps already on the PC (verified)";
pub const WHY_REPORT: &str = "MetricKit reports already on the PC";
pub const WHY_PARTIAL: &str = "partial downloads nothing will finish";
pub const WHY_TEMP: &str = "temporary files";
pub const WHY_ZIP: &str = "the report zip";
pub const WHY_DEAD: &str = "temporary files an earlier run left";
pub const WHY_UNSENT: &str = "traces and dumps NOT on the PC, more than two days old";
pub const WHY_TITLE_TEMP: &str = "the title's old crash logs and dumps";

/// The PC's list must name at least this share of the libraries here for the others to count as
/// stale (percent).
const LIBRARY_LIST_SHARE: u64 = 80;
/// A temporary file this old is nobody's any more; a partial download this old is given up.
const TEMP_AGE: u64 = 3600;
const PARTIAL_AGE: u64 = 3 * 86400;
/// A trace or dump is left alone this long after its last write.
const TRACE_AGE: u64 = 120;
/// A trace or dump that is not on the PC whole is kept this long: its upload may still finish.
const UNSENT_AGE: u64 = 2 * 86400;

fn is_build_folder(name: &str) -> bool {
    name.len() == 16 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_library_name(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The process a temporary file of the runtime is of: `tmp/baremetal-pool-<pid>-<n>.bin` (a page
/// pool's backing file), `tmp/baremetal-tmp-<pid>-<n>` (the title's `tmpfile()`),
/// `tmp/baremetal-metal-<pid>-<n>.metallib` (a library on its way into Metal).
fn temp_owner(path: &str) -> Option<u32> {
    let file = path.strip_prefix("tmp/")?;
    if file.contains('/') {
        return None;
    }
    let rest = ["baremetal-pool-", "baremetal-tmp-", "baremetal-metal-"]
        .iter()
        .find_map(|prefix| file.strip_prefix(prefix))?;
    let (pid, n) = rest.split_once('-')?;
    if n.is_empty() {
        return None;
    }
    pid.parse().ok()
}

/// Whether `path` is a file of a title's temp drive: `Documents/baremetal/data/<title>/temp/...`,
/// and no other folder that happens to be called `temp` (none under its `storage`).
fn in_title_temp(path: &str) -> bool {
    let Some(inner) = path.strip_prefix("Documents/baremetal/data/") else {
        return false;
    };
    let mut parts = inner.split('/');
    parts.next().is_some_and(|title| !title.is_empty())
        && parts.next() == Some("temp")
        && parts.next().is_some()
}

/// The files of the titles' temp drives but for each drive's newest crash log (`*.crash.log`) and
/// the title's own cache (`telemetrycache.dat`, 2 MiB, there after every run and made again if it
/// is gone: removing it at each launch would gain nothing): what 'Clean' removes there, and what
/// the app removes at launch. That is the older crash logs (one of some kilobytes a crash) and the
/// title's crash dump (one file of a fixed name, tens of megabytes, written over at each crash).
///
/// An older crash log goes only once it went to the PC (`pushed`, as [`Context::pushed`]: the
/// uploader sends each once, with the run's log). The dump is never sent and goes at once.
pub fn title_temp_over_cap(entries: &[Entry], pushed: &HashSet<String>) -> Vec<String> {
    let drive = |path: &str| {
        path["Documents/baremetal/data/".len()..]
            .split('/')
            .next()
            .unwrap_or("")
            .to_owned()
    };
    let mut newest: HashMap<String, &Entry> = HashMap::new();
    for e in entries
        .iter()
        .filter(|e| in_title_temp(&e.path) && e.path.ends_with(".crash.log"))
    {
        let slot = newest.entry(drive(&e.path)).or_insert(e);
        if (e.modified, &e.path) > (slot.modified, &slot.path) {
            *slot = e;
        }
    }
    entries
        .iter()
        .filter(|e| {
            in_title_temp(&e.path)
                && file_name(&e.path) != "telemetrycache.dat"
                && (!e.path.ends_with(".crash.log")
                    || pushed.contains(&format!("{} {}", &e.path["Documents/".len()..], e.bytes)))
                && newest.get(&drive(&e.path)).is_none_or(|n| n.path != e.path)
        })
        .map(|e| e.path.clone())
        .collect()
}

/// A pool trace or a present dump, by its name in `logs/`.
pub fn is_trace_or_dump(name: &str) -> bool {
    let file = file_name(name);
    (file.starts_with("pool-") && file.ends_with(".bmpt"))
        || (file.starts_with("present_") && (file.ends_with(".ppm") || file.ends_with(".pgm")))
}

fn is_report(path: &str) -> bool {
    let file = file_name(path);
    path.starts_with("Documents/logs/") && file.starts_with("metrickit-") && file.ends_with(".json")
}

/// Only our translation cache's exact build/translated/xx/yyyy... paths. The active build
/// always stays, as do the shared metal/, linked/, pipeline archives, and unknown files.
fn old_native_entry(path: &str, active: &str) -> bool {
    let Some(tail) = path.strip_prefix("Caches/baremetal/cache/native-shaders/") else {
        return false;
    };
    let mut parts = tail.split('/');
    let (Some(build), Some("translated"), Some(shard), Some(key), None) =
        (parts.next(), parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    is_build_folder(active)
        && is_build_folder(build)
        && !build.eq_ignore_ascii_case(active)
        && shard.len() == 2
        && key.len() == 62
        && shard.bytes().chain(key.bytes()).all(|b| b.is_ascii_hexdigit())
}

/// Check again at removal. The automatic title-temp pass only uses the stricter never().
pub fn allowed_in_clean(path: &str, build: &str) -> bool {
    // A PC serving loose translations need not know about the phone's packed map.
    // Retire entries.bmc only when it belongs to a known different translator.
    if let Some((folder, name)) = path
        .strip_prefix("Documents/translations/")
        .and_then(|tail| tail.split_once('/'))
        && name.eq_ignore_ascii_case("entries.bmc")
    {
        return is_build_folder(build)
            && is_build_folder(folder)
            && !folder.eq_ignore_ascii_case(build);
    }
    old_native_entry(path, build) || !never(path)
}

/// Default protection for the automatic cleanup and every ordinary Clean candidate.
pub fn never(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("Documents/") else {
        // Caches: the pipeline archive and the phone's own translations. tmp: only the zip and
        // the runtime's own temporary files (`plan` leaves this process's alone).
        return !(path == "tmp/baremetal-report.zip" || temp_owner(path).is_some());
    };
    let file = file_name(rest);
    // The packs, their overlays and the miss list: only the sync's own partial downloads go.
    if rest.starts_with("bootpack/") {
        return !(file.ends_with(".part") || file.ends_with(".part.chunks"));
    }
    // The title's saves and the title's loose files. Its temp drive is not its saves.
    if rest.starts_with("baremetal/") || rest.starts_with("game/") {
        return !in_title_temp(path);
    }
    // The logs themselves, and the small records beside them.
    if rest.starts_with("logs/") {
        return !(is_trace_or_dump(rest) || is_report(path) || file.ends_with(".tmp"));
    }
    // Settings and the sync's records, at the top of Documents.
    if !rest.contains('/') {
        return !file.ends_with(".tmp");
    }
    // The shader miss notes, the test fixtures and the library manifest: not libraries.
    if let Some(inner) = rest.strip_prefix("library-cache/") {
        return !(is_library_name(inner)
            || (!inner.contains('/') && inner.ends_with(".tmp"))
            || inner.ends_with(".part")
            || inner.ends_with(".part.chunks"));
    }
    false
}

/// What 'Clean' would remove, and lines that say what it left alone and why.
pub fn plan(entries: &[Entry], ctx: &Context) -> (Vec<Removal>, Vec<String>) {
    let mut out = Vec::new();
    let mut notes = Vec::new();
    let age = |e: &Entry| ctx.now.saturating_sub(e.modified);
    let documents = |e: &'_ Entry| e.path.strip_prefix("Documents/").map(str::to_owned);

    // The libraries: is the PC's list a whole one?
    let libraries: Vec<&Entry> = entries
        .iter()
        .filter(|e| {
            e.path
                .strip_prefix("Documents/library-cache/")
                .is_some_and(is_library_name)
        })
        .collect();
    let libraries_listed = ctx.listed.map_or(0, |l| {
        libraries
            .iter()
            .filter(|e| l.contains(&e.path["Documents/".len()..]))
            .count() as u64
    });
    let library_list_whole = ctx.listed.is_some()
        && !libraries.is_empty()
        && libraries_listed * 100 >= libraries.len() as u64 * LIBRARY_LIST_SHARE;
    if !libraries.is_empty() && !library_list_whole {
        notes.push(match ctx.listed {
            None => "clean: the shader library cache is left alone: no list from the PC is kept here yet (Sync first)".to_owned(),
            Some(_) => format!(
                "clean: the shader library cache is left alone: the PC's list names {libraries_listed} of the {} libraries here, so it is a part of the PC's cache and the others may still be read",
                libraries.len()
            ),
        });
    }
    // Loose translations live under a shard directory. A list with only entries.bmc
    // says nothing about individual keys or whether the phone has that map yet.
    let current = format!("translations/{}/", ctx.build);
    let loose_listed = ctx.listed.is_some_and(|l| {
        l.iter().any(|p| {
            p.strip_prefix(&current)
                .is_some_and(|name| name.contains('/'))
        })
    });
    if !loose_listed
        && entries
            .iter()
            .any(|e| e.path.starts_with(&format!("Documents/{current}")))
    {
        notes.push(format!(
            "clean: keeping translations/{} because the PC lists no loose translations for this build",
            ctx.build
        ));
    }
    // MetricKit reports that went to the PC, newest first: the first few stay.
    let mut reports: Vec<&Entry> = entries.iter().filter(|e| is_report(&e.path)).collect();
    reports.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.path.cmp(&b.path)));
    let old_reports: HashSet<&str> = reports
        .iter()
        .skip(ctx.keep_reports)
        .filter(|e| {
            ctx.pushed
                .contains(&format!("{} {}", &e.path["Documents/".len()..], e.bytes))
        })
        .map(|e| e.path.as_str())
        .collect();

    let title_temp: HashSet<String> = title_temp_over_cap(entries, ctx.pushed)
        .into_iter()
        .collect();

    for e in entries {
        let why = if old_native_entry(&e.path, ctx.build) {
            (e.modified != 0 && age(e) >= TEMP_AGE).then_some(WHY_NATIVE_BUILD)
        } else if title_temp.contains(&e.path) {
            Some(WHY_TITLE_TEMP)
        } else if e.path == "tmp/baremetal-report.zip" {
            Some(WHY_ZIP)
        } else if let Some(owner) = temp_owner(&e.path) {
            // Its process unlinks or removes it: one that is here and not ours was left by a
            // process that died in between.
            (owner != ctx.pid).then_some(WHY_DEAD)
        } else if let Some(rest) = documents(e) {
            let file = file_name(&rest);
            if file.ends_with(".part") || file.ends_with(".part.chunks") {
                // The sync's partial download of `<target>`: it goes on only if the PC still lists it.
                let target = rest
                    .strip_suffix(".part.chunks")
                    .or_else(|| rest.strip_suffix(".part"))
                    .unwrap_or(&rest);
                let wanted = ctx.listed.is_some_and(|l| l.contains(target));
                ((ctx.listed.is_some() && !wanted) || age(e) >= PARTIAL_AGE).then_some(WHY_PARTIAL)
            } else if file.ends_with(".tmp") {
                (age(e) >= TEMP_AGE).then_some(WHY_TEMP)
            } else if let Some(inner) = rest.strip_prefix("translations/") {
                let folder = inner.split('/').next().unwrap_or("");
                if !inner.contains('/') || !is_build_folder(folder) {
                    None
                } else if folder != ctx.build {
                    Some(WHY_OTHER_BUILD)
                } else {
                    (loose_listed && ctx.listed.is_some_and(|l| !l.contains(&rest)))
                        .then_some(WHY_OLD_SET)
                }
            } else if rest
                .strip_prefix("library-cache/")
                .is_some_and(is_library_name)
            {
                (library_list_whole && ctx.listed.is_some_and(|l| !l.contains(&rest)))
                    .then_some(WHY_LIBRARY)
            } else if rest.starts_with("logs/") && is_trace_or_dump(&rest) {
                if ctx.verified.get(&rest) == Some(&e.bytes) && e.bytes > 0 {
                    (age(e) >= TRACE_AGE).then_some(WHY_TRACE)
                } else {
                    // Not on the PC whole. Its upload goes on at each launch; after two days
                    // nothing is waiting for it.
                    (age(e) >= UNSENT_AGE).then_some(WHY_UNSENT)
                }
            } else if old_reports.contains(e.path.as_str()) {
                Some(WHY_REPORT)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(why) = why {
            // The rules above name nothing of these; were one changed, this still holds.
            if allowed_in_clean(&e.path, ctx.build) {
                out.push(Removal {
                    path: e.path.clone(),
                    bytes: e.bytes,
                    why,
                });
            }
        }
    }
    (out, notes)
}

fn mb(bytes: u64) -> String {
    if bytes >= 10 << 20 || bytes == 0 {
        format!("{} MB", bytes >> 20)
    } else {
        format!("{:.1} MB", bytes as f64 / 1048576.0)
    }
}

/// The listing of a plan: one line a reason, with files and size, then the sum.
pub fn plan_lines(removals: &[Removal]) -> Vec<String> {
    let mut by: BTreeMap<&str, (usize, u64)> = BTreeMap::new();
    for r in removals {
        let slot = by.entry(r.why).or_default();
        slot.0 += 1;
        slot.1 += r.bytes;
    }
    let mut lines: Vec<(u64, String)> = by
        .into_iter()
        .map(|(why, (files, bytes))| {
            (
                bytes,
                format!("clean:   {why}: {files} files, {}", mb(bytes)),
            )
        })
        .collect();
    lines.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let total: u64 = removals.iter().map(|r| r.bytes).sum();
    let mut out: Vec<String> = lines.into_iter().map(|(_, l)| l).collect();
    out.push(format!(
        "clean: {} files, {} in all",
        removals.len(),
        mb(total)
    ));
    out
}

/// The kind a file is counted under in the storage report: an order and a label.
fn kind(path: &str) -> (u8, String) {
    if let Some(rest) = path.strip_prefix("Caches/") {
        let Some(ours) = rest.strip_prefix("baremetal/") else {
            // The system's: its own compiled Metal shaders for the app, among others.
            return (
                43,
                format!(
                    "Caches: the system's: {}",
                    rest.split('/').next().unwrap_or("")
                ),
            );
        };
        // `cache/native-shaders/`: `metal/` (libraries and the pipeline archive, shared by the
        // builds), `<build16>/translated`, `linked/<build>`, containers.
        let parts: Vec<&str> = ours.split('/').collect();
        let folders = &parts[..parts.len().saturating_sub(1)];
        return if folders.contains(&"metal") {
            (
                40,
                "Caches: Metal libraries and the pipeline archive".into(),
            )
        } else if let Some(b) = folders.iter().find(|f| is_build_folder(f)) {
            (
                41,
                format!("Caches: this phone's own translations, build {b}"),
            )
        } else {
            (42, "Caches: other of ours".into())
        };
    }
    if path.starts_with("tmp/") {
        return (50, "tmp (the report zip and what a run left)".into());
    }
    let rest = path.strip_prefix("Documents/").unwrap_or(path);
    let file = file_name(rest);
    if rest.starts_with("bootpack/") {
        return if file.ends_with(".gpk.add") {
            (11, "packs: additions made on the PC (.gpk.add)".into())
        } else if file.ends_with(".gpk.more") || file == "gpk-misses.txt" {
            (
                12,
                "packs: ranges fetched live and the miss list (.gpk.more)".into(),
            )
        } else if file.ends_with(".part") || file.ends_with(".part.chunks") {
            (13, "packs: partial downloads".into())
        } else {
            (10, "packs (bootpack)".into())
        };
    }
    if rest.starts_with("game/") {
        return (14, "the title's loose files (game)".into());
    }
    if let Some(inner) = rest.strip_prefix("library-cache/") {
        return if inner.starts_with("missing/") {
            (21, "shader miss notes (library-cache/missing)".into())
        } else {
            (20, "shader library cache".into())
        };
    }
    if let Some(inner) = rest.strip_prefix("translations/") {
        let folder = inner.split('/').next().unwrap_or("");
        return (22, format!("translations, build {folder}"));
    }
    if rest.starts_with("logs/") {
        return if file.starts_with("pool-") && file.ends_with(".bmpt") {
            (30, "logs: traces (pool-*.bmpt)".into())
        } else if is_trace_or_dump(rest) {
            (31, "logs: dumps (present_*)".into())
        } else if is_report(path) {
            (32, "logs: MetricKit reports".into())
        } else {
            (33, "logs: the logs and the rest".into())
        };
    }
    if let Some(inner) = rest.strip_prefix("baremetal/") {
        // `data/<title id>/temp`: the title's T: drive, where its crash reporter writes.
        return if inner.split('/').nth(2) == Some("temp") && inner.starts_with("data/") {
            (
                16,
                "the title's temp drive (its crash logs and dumps)".into(),
            )
        } else {
            (15, "the title's saves and data (baremetal)".into())
        };
    }
    let known = rest.starts_with(".sync-")
        || rest.starts_with(".checked-")
        || matches!(
            rest,
            "baremetal.env"
                | "baremetal.toml"
                | "phone-defaults.txt"
                | "server.txt"
                | "autoboot"
                | "offline"
                | "runtime-seeds.txt"
        );
    if !rest.contains('/') && known {
        return (60, "settings and the sync's records".into());
    }
    // Not ours by name: a folder or a file somebody put there (a zip carried over, say).
    (
        61,
        format!("other: Documents/{}", rest.split('/').next().unwrap_or("")),
    )
}

/// The storage report: a line a kind, largest kinds of each group in the order above, then the
/// sums and the free space of the device.
pub fn report(entries: &[Entry], free: Option<u64>) -> Vec<String> {
    let mut by: BTreeMap<(u8, String), (usize, u64)> = BTreeMap::new();
    for e in entries {
        let slot = by.entry(kind(&e.path)).or_default();
        slot.0 += 1;
        slot.1 += e.bytes;
    }
    let mut out = Vec::new();
    for ((_, label), (files, bytes)) in &by {
        out.push(format!("storage: {label}: {} in {files} files", mb(*bytes)));
    }
    let sum = |prefix: &str| -> u64 {
        entries
            .iter()
            .filter(|e| e.path.starts_with(prefix))
            .map(|e| e.bytes)
            .sum()
    };
    out.push(format!(
        "storage: in all: Documents {}, Caches {}, tmp {}{}",
        mb(sum("Documents/")),
        mb(sum("Caches/")),
        mb(sum("tmp/")),
        match free {
            // Counted as the start counts it (`room`): with 7.13 GB this said 6.6, less than the start asks for.
            Some(free) => format!("; {} really empty on the phone", crate::room::gb(free)),
            None => String::new(),
        }
    ));
    out
}

/// MetricKit reports to remove at a launch so the folder does not grow: those that went to the PC,
/// but for the newest `keep` of all. Paths as in `entries`.
pub fn reports_over_cap(entries: &[Entry], pushed: &HashSet<String>, keep: usize) -> Vec<String> {
    let mut reports: Vec<&Entry> = entries.iter().filter(|e| is_report(&e.path)).collect();
    reports.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.path.cmp(&b.path)));
    reports
        .iter()
        .skip(keep)
        .filter(|e| pushed.contains(&format!("{} {}", &e.path["Documents/".len()..], e.bytes)))
        .map(|e| e.path.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_797_500_000;
    const BUILD: &str = "040ac20800ec8c04";
    const OLD_BUILD: &str = "0e0d561e4850ceba";

    fn e(path: &str, bytes: u64, age: u64) -> Entry {
        Entry {
            path: path.to_owned(),
            bytes,
            modified: NOW - age,
        }
    }

    fn lib(n: u32) -> String {
        format!("library-cache/{n:064x}")
    }

    struct Set {
        listed: Option<HashSet<String>>,
        verified: HashMap<String, u64>,
        pushed: HashSet<String>,
    }

    impl Set {
        fn plan(&self, entries: &[Entry]) -> (Vec<Removal>, Vec<String>) {
            plan(
                entries,
                &Context {
                    build: BUILD,
                    listed: self.listed.as_ref(),
                    verified: &self.verified,
                    pushed: &self.pushed,
                    now: NOW,
                    keep_reports: 2,
                    pid: 4242,
                },
            )
        }
    }

    fn set(listed: &[String]) -> Set {
        Set {
            listed: Some(listed.iter().cloned().collect()),
            verified: HashMap::new(),
            pushed: HashSet::new(),
        }
    }

    fn removed(plan: &(Vec<Removal>, Vec<String>)) -> Vec<(&str, &str)> {
        let mut v: Vec<(&str, &str)> = plan.0.iter().map(|r| (r.path.as_str(), r.why)).collect();
        v.sort();
        v
    }

    #[test]
    fn native_cleanup_is_limited_to_inactive_builds_and_known_cache_keys() {
        let root = "Caches/baremetal/cache/native-shaders";
        let key = "9".repeat(62);
        let old = format!("{root}/{OLD_BUILD}/translated/0b/{key}");
        let recent = format!("{root}/{OLD_BUILD}/translated/01/{key}");
        let active = format!("{root}/{BUILD}/translated/0b/{key}");
        let mut entries = vec![e(&old, 42, TEMP_AGE), e(&recent, 21, TEMP_AGE - 1)];
        assert!(never(&old));
        assert!(!allowed_in_clean(&old, ""));
        assert!(!allowed_in_clean(&old, &OLD_BUILD.to_uppercase()));
        assert!(allowed_in_clean(&old, BUILD));
        for path in [
            active,
            format!("{root}/metal/translated/0b/{key}"),
            format!("{root}/{OLD_BUILD}/linked/0b/{key}"),
            format!("{root}/{OLD_BUILD}/translated/../{key}"),
            format!("{root}/{OLD_BUILD}/translated/0b/{key}.tmp"),
            format!("{root}/{OLD_BUILD}/translated/0b/{key}/another"),
            format!("{root}/{OLD_BUILD}/translated/0b/{}", "x".repeat(62)),
            format!("Caches/system/{OLD_BUILD}/translated/0b/{key}"),
        ] {
            assert!(!allowed_in_clean(&path, BUILD));
            entries.push(e(&path, 1, TEMP_AGE));
        }
        assert_eq!(removed(&set(&[]).plan(&entries)), vec![(old.as_str(), WHY_NATIVE_BUILD)]);
    }

    #[test]
    fn other_builds_translations_go_and_this_builds_old_set_goes_when_the_pc_lists_the_folder() {
        let listed = vec![
            format!("translations/{BUILD}/00/aa"),
            format!("translations/{BUILD}/00/bb"),
        ];
        let entries = [
            e(&format!("Documents/translations/{BUILD}/00/aa"), 100, 9000),
            e(&format!("Documents/translations/{BUILD}/00/bb"), 100, 9000),
            e(&format!("Documents/translations/{BUILD}/00/cc"), 300, 9000),
            e(
                &format!("Documents/translations/{OLD_BUILD}/00/aa"),
                500,
                9000,
            ),
            e("Documents/translations/not-a-build/x", 7, 9000),
        ];
        let p = set(&listed).plan(&entries);
        assert_eq!(
            removed(&p),
            [
                (
                    format!("Documents/translations/{BUILD}/00/cc").as_str(),
                    WHY_OLD_SET
                ),
                (
                    format!("Documents/translations/{OLD_BUILD}/00/aa").as_str(),
                    WHY_OTHER_BUILD
                ),
            ]
        );
        // The PC's list names nothing of this build's folder (another map is served, or none):
        // its files stay, and the listing says so. The other build's still go.
        let p = set(&[lib(1)]).plan(&entries);
        assert_eq!(
            removed(&p),
            [(
                format!("Documents/translations/{OLD_BUILD}/00/aa").as_str(),
                WHY_OTHER_BUILD
            )]
        );
        assert!(
            p.1.iter()
                .any(|n| n.contains("the PC lists no loose translations for this build")),
            "{:#?}",
            p.1
        );
    }

    #[test]
    fn reconnect_cannot_retire_the_active_packed_map() {
        let packed = format!("translations/{BUILD}/entries.bmc");
        let active = format!("Documents/{packed}");
        let old = format!("Documents/translations/{OLD_BUILD}/entries.bmc");
        let loose = format!("translations/{BUILD}/ab/{}", "0".repeat(62));
        let entries = [e(&active, 123, TEMP_AGE), e(&old, 456, TEMP_AGE)];
        for listed in [
            None,
            Some(vec![]),
            Some(vec![loose.clone()]),
            Some(vec![packed.clone()]),
            Some(vec![loose, packed]),
        ] {
            let mut s = set(&[]);
            s.listed = listed.map(|names| names.into_iter().collect());
            assert_eq!(
                removed(&s.plan(&entries)),
                [(old.as_str(), WHY_OTHER_BUILD)]
            );
        }
        // Check the removal guard again with each build active, including after an upgrade.
        assert!(!allowed_in_clean(&active, BUILD));
        assert!(!allowed_in_clean(&active, &BUILD.to_ascii_uppercase()));
        assert!(!allowed_in_clean(&active, ""));
        assert!(allowed_in_clean(&old, BUILD));
        assert!(!allowed_in_clean(&old, OLD_BUILD));
        assert!(allowed_in_clean(&active, OLD_BUILD));
        assert!(!allowed_in_clean(
            "Documents/library-cache/entries.bmc",
            BUILD
        ));
    }

    #[test]
    fn a_packed_only_manifest_does_not_list_the_loose_fallback_keys() {
        let packed = format!("translations/{BUILD}/entries.bmc");
        let loose = format!("Documents/translations/{BUILD}/ab/{}", "1".repeat(62));
        let entries = [
            e(&loose, 100, TEMP_AGE),
            e(&format!("Documents/{packed}"), 200, TEMP_AGE),
        ];
        let s = set(&[packed]);
        assert!(s.plan(&entries).0.is_empty());
        // The PC's manifest may be newer than the files on the phone.
        assert!(s.plan(&entries[..1]).0.is_empty());
    }

    #[test]
    fn libraries_go_only_when_the_pcs_list_names_most_of_those_here() {
        // 10 libraries here; the PC lists 9 of them (and one the phone lacks): a whole list.
        let entries: Vec<Entry> = (0..10)
            .map(|n| e(&format!("Documents/{}", lib(n)), 1000, 9000))
            .collect();
        let mut listed: Vec<String> = (0..9).map(lib).collect();
        listed.push(lib(77));
        let p = set(&listed).plan(&entries);
        assert_eq!(
            removed(&p),
            [(format!("Documents/{}", lib(9)).as_str(), WHY_LIBRARY)]
        );
        assert!(p.1.is_empty(), "{:#?}", p.1);
        // The PC serves a part of its cache (as it did on 2026-12-17: 24,459 of 50,414): the list
        // names 5 of the 10 here, and nothing goes.
        let p = set(&(0..5).map(lib).collect::<Vec<_>>()).plan(&entries);
        assert!(p.0.is_empty(), "{:#?}", p.0);
        assert!(
            p.1.iter()
                .any(|n| n.contains("names 5 of the 10 libraries here")),
            "{:#?}",
            p.1
        );
        // No list kept at all: nothing goes.
        let none = Set {
            listed: None,
            verified: HashMap::new(),
            pushed: HashSet::new(),
        };
        let p = none.plan(&entries);
        assert!(
            p.0.is_empty() && p.1.iter().any(|n| n.contains("no list from the PC")),
            "{:#?}",
            p
        );
        // Not libraries: the notes of misses, the fixtures, the manifest.
        let other = [
            e("Documents/library-cache/missing/abc.dxil", 5, 9000),
            e("Documents/library-cache/PREBUILT", 5, 9000),
            e("Documents/library-cache/test-fixtures/a.bin", 5, 9000),
        ];
        assert!(set(&listed).plan(&other).0.is_empty());
    }

    #[test]
    fn traces_and_dumps_go_once_the_pc_verified_them_and_reports_but_for_the_newest() {
        let entries = [
            e("Documents/logs/pool-1.bmpt", 5000, 9000),
            e("Documents/logs/pool-2.bmpt", 6000, 9000), // sent, not verified
            e("Documents/logs/pool-3.bmpt", 7000, 9000), // verified at another length (it grew)
            e("Documents/logs/pool-4.bmpt", 8000, 10),   // verified, written a moment ago
            e("Documents/logs/pool-5.bmpt", 9000, 3 * 86400), // never whole on the PC, three days old
            e("Documents/logs/present_900.ppm", 2500, 49 * 3600), // the same, a dump
            e("Documents/logs/present_901.ppm", 2500, 47 * 3600), // under two days: it may still go
            e("Documents/logs/pool-6.bmpt", 9500, 5 * 86400), // verified at another length, old
            e("Documents/logs/present_1200.ppm", 2000, 9000),
            e("Documents/logs/present_1620_plane1_alpha.pgm", 3000, 9000),
            e("Documents/logs/baremetal.log", 4000, 5),
            e("Documents/logs/baremetal-previous.log", 4000, 9000),
            e("Documents/logs/alive.txt", 160, 1),
            e("Documents/logs/metrickit-diagnostics-a.json", 10, 50),
            e("Documents/logs/metrickit-diagnostics-b.json", 11, 40),
            e("Documents/logs/metrickit-diagnostics-c.json", 12, 30),
            e("Documents/logs/metrickit-metrics-d.json", 13, 20),
            e("Documents/logs/metrickit-metrics-e.json", 14, 60), // the oldest, not sent yet
        ];
        let mut s = set(&[]);
        for (name, len) in [
            ("logs/pool-1.bmpt", 5000),
            ("logs/pool-3.bmpt", 6999),
            ("logs/pool-4.bmpt", 8000),
            ("logs/pool-6.bmpt", 100),
            ("logs/present_1200.ppm", 2000),
            ("logs/present_1620_plane1_alpha.pgm", 3000),
        ] {
            s.verified.insert(name.into(), len);
        }
        for key in [
            "logs/metrickit-diagnostics-a.json 10",
            "logs/metrickit-diagnostics-b.json 11",
            "logs/metrickit-diagnostics-c.json 12",
            "logs/metrickit-metrics-d.json 13",
        ] {
            s.pushed.insert(key.into());
        }
        // The newest two reports (d, c) stay; a and b went to the PC and go; e is older but not sent.
        assert_eq!(
            removed(&s.plan(&entries)),
            [
                ("Documents/logs/metrickit-diagnostics-a.json", WHY_REPORT),
                ("Documents/logs/metrickit-diagnostics-b.json", WHY_REPORT),
                ("Documents/logs/pool-1.bmpt", WHY_TRACE),
                ("Documents/logs/pool-5.bmpt", WHY_UNSENT),
                ("Documents/logs/pool-6.bmpt", WHY_UNSENT),
                ("Documents/logs/present_1200.ppm", WHY_TRACE),
                ("Documents/logs/present_1620_plane1_alpha.pgm", WHY_TRACE),
                ("Documents/logs/present_900.ppm", WHY_UNSENT),
            ]
        );
        assert_eq!(
            reports_over_cap(&entries, &s.pushed, 2),
            [
                "Documents/logs/metrickit-diagnostics-b.json",
                "Documents/logs/metrickit-diagnostics-a.json"
            ]
        );
    }

    #[test]
    fn leftovers_go_and_a_download_that_can_go_on_stays() {
        let listed = vec!["bootpack/levels.rpf.gpk".to_owned(), lib(1)];
        let entries = [
            e("Documents/bootpack/levels.rpf.gpk.part", 900, 600), // the PC lists it: it goes on
            e("Documents/bootpack/levels.rpf.gpk.part.chunks", 9, 600),
            e("Documents/bootpack/old.rpf.gpk.part", 800, 600), // no longer listed
            e("Documents/bootpack/old.rpf.gpk.part.chunks", 8, 600),
            e("Documents/library-cache/0000.1234-5.tmp", 70, 7200), // an hour old
            e("Documents/library-cache/0001.1234-6.tmp", 70, 60),   // being written
            e("Documents/.sync-manifest.123.tmp", 60, 7200),
            e("tmp/baremetal-report.zip", 5000, 10),
            e("tmp/pool-backing-1", 9000, 99999),
            // What processes that are gone left, and this process's own (4242).
            e("tmp/baremetal-pool-311-0.bin", 0, 99999),
            e("tmp/baremetal-tmp-311-4", 100, 99999),
            e("tmp/baremetal-metal-977-12.metallib", 30000, 99999),
            e("tmp/baremetal-pool-4242-0.bin", 0, 5),
            e("tmp/baremetal-metal-4242-3.metallib", 30000, 1),
            e("tmp/baremetal-pool-x-0.bin", 1, 99999),
            e("tmp/sub/baremetal-tmp-311-4", 1, 99999),
        ];
        assert_eq!(
            removed(&set(&listed).plan(&entries)),
            [
                ("Documents/.sync-manifest.123.tmp", WHY_TEMP),
                ("Documents/bootpack/old.rpf.gpk.part", WHY_PARTIAL),
                ("Documents/bootpack/old.rpf.gpk.part.chunks", WHY_PARTIAL),
                ("Documents/library-cache/0000.1234-5.tmp", WHY_TEMP),
                ("tmp/baremetal-metal-977-12.metallib", WHY_DEAD),
                ("tmp/baremetal-pool-311-0.bin", WHY_DEAD),
                ("tmp/baremetal-report.zip", WHY_ZIP),
                ("tmp/baremetal-tmp-311-4", WHY_DEAD),
            ]
        );
        // Without a list a partial download goes only when it is days old.
        let none = Set {
            listed: None,
            verified: HashMap::new(),
            pushed: HashSet::new(),
        };
        let old = [
            e("Documents/bootpack/a.gpk.part", 1, 4 * 86400),
            e("Documents/bootpack/b.gpk.part", 1, 600),
        ];
        assert_eq!(
            removed(&none.plan(&old)),
            [("Documents/bootpack/a.gpk.part", WHY_PARTIAL)]
        );
    }

    #[test]
    fn the_packs_the_overlays_the_saves_the_archive_and_the_logs_never_go() {
        let kept = [
            "Documents/bootpack/levels.rpf.gpk",
            "Documents/bootpack/levels.rpf.gpk.add",
            "Documents/bootpack/levels.rpf.gpk.more",
            "Documents/bootpack/gpk-misses.txt",
            "Documents/bootpack/pack/story000/story000.rpf.gpk.more",
            "Documents/bootpack/x.tmp",
            "Documents/baremetal/data/7952987A/storage/save.bin",
            "Documents/baremetal/data/x.tmp",
            "Documents/game/game.exe",
            "Documents/logs/baremetal.log",
            "Documents/logs/baremetal-previous.log",
            "Documents/logs/alive.txt",
            "Documents/logs/keys.txt",
            "Documents/baremetal.env",
            "Documents/phone-defaults.txt",
            "Documents/server.txt",
            "Documents/.sync-index",
            "Documents/.sync-manifest",
            "Documents/.sync-uploads",
            "Documents/autoboot",
            "Documents/offline",
            "Documents/library-cache/PREBUILT",
            "Documents/library-cache/missing/a.dxil",
            "Caches/baremetal/cache/native-shaders/metal/pipelines.archive",
            "Caches/baremetal/cache/native-shaders/metal/x.tmp",
            &format!("Caches/baremetal/cache/native-shaders/{BUILD}/translated/aa"),
            &format!("Caches/baremetal/cache/native-shaders/{OLD_BUILD}/translated/aa"),
            "Documents/baremetal/data/7952987A/storage/temp/kept.bin",
            "Documents/baremetal/data/temp/x",
            "Documents/baremetal/temp/x",
            "Caches/com.example.app/com.apple.metal/functions.data",
            "tmp/anything-else",
        ];
        for path in kept {
            assert!(never(path), "{path}");
        }
        // And through the rules, with everything said to be stale, old, verified and unlisted.
        let entries: Vec<Entry> = kept.iter().map(|p| e(p, 10, 30 * 86400)).collect();
        let mut s = set(&[lib(1)]);
        for p in kept {
            if let Some(rest) = p.strip_prefix("Documents/") {
                s.verified.insert(rest.to_owned(), 10);
                s.pushed.insert(format!("{rest} 10"));
            }
        }
        let p = s.plan(&entries);
        assert!(p.0.is_empty(), "{:#?}", p.0);
        // What may go is not held back.
        for path in [
            "Documents/logs/pool-1.bmpt",
            "Documents/logs/present_1.ppm",
            "Documents/logs/metrickit-metrics-a.json",
            "tmp/baremetal-report.zip",
            &format!("Documents/translations/{OLD_BUILD}/00/aa"),
            &format!("Documents/{}", lib(3)),
            "Documents/bootpack/a.gpk.part",
        ] {
            assert!(!never(path), "{path}");
        }
    }

    #[test]
    fn the_listing_sums_by_reason_and_the_report_by_kind() {
        let removals = [
            Removal {
                path: "a".into(),
                bytes: 1200 << 20,
                why: WHY_OLD_SET,
            },
            Removal {
                path: "b".into(),
                bytes: 300 << 20,
                why: WHY_TRACE,
            },
            Removal {
                path: "c".into(),
                bytes: 653 << 20,
                why: WHY_TRACE,
            },
            Removal {
                path: "d".into(),
                bytes: 3 << 20,
                why: WHY_ZIP,
            },
        ];
        assert_eq!(
            plan_lines(&removals),
            [
                "clean:   translations the PC no longer lists for this build: 1 files, 1200 MB",
                "clean:   traces and dumps already on the PC (verified): 2 files, 953 MB",
                "clean:   the report zip: 1 files, 3.0 MB",
                "clean: 4 files, 2156 MB in all",
            ]
        );
        let entries = [
            e("Documents/bootpack/levels.rpf.gpk", 3000 << 20, 1),
            e("Documents/bootpack/levels.rpf.gpk.add", 1300 << 20, 1),
            e("Documents/bootpack/levels.rpf.gpk.more", 40 << 20, 1),
            e("Documents/bootpack/gpk-misses.txt", 30 << 20, 1),
            e(&format!("Documents/{}", lib(1)), 90 << 10, 1),
            e("Documents/library-cache/missing/a.dxil", 20 << 10, 1),
            e(
                &format!("Documents/translations/{BUILD}/00/aa"),
                1198 << 20,
                1,
            ),
            e(
                &format!("Documents/translations/{OLD_BUILD}/00/aa"),
                2365 << 20,
                1,
            ),
            e("Documents/logs/pool-1.bmpt", 512 << 20, 1),
            e("Documents/logs/present_1200.ppm", 2764816, 1),
            e("Documents/logs/metrickit-metrics-a.json", 5170, 1),
            e("Documents/logs/baremetal.log", 4 << 20, 1),
            e("Documents/baremetal/data/save", 1 << 20, 1),
            e("Documents/baremetal.env", 18030, 1),
            e("Documents/storypack.zip", 16500 << 20, 1),
            e("Documents/stuff/a", 5 << 20, 1),
            e(
                "Caches/baremetal/cache/native-shaders/metal/archive",
                700 << 20,
                1,
            ),
            e(
                "Caches/baremetal/cache/native-shaders/first-binds.txt",
                40 << 20,
                1,
            ),
            e(
                "Documents/baremetal/data/7952987A/temp/crash.dmp",
                60 << 20,
                1,
            ),
            e(
                "Documents/baremetal/data/7952987A/storage/save.bin",
                2 << 20,
                1,
            ),
            e(
                &format!("Caches/baremetal/cache/native-shaders/{BUILD}/translated/aa"),
                200 << 20,
                1,
            ),
            e(
                "Caches/com.example.app/com.apple.metal/functions.data",
                300 << 20,
                1,
            ),
            e("tmp/baremetal-report.zip", 642 << 20, 1),
        ];
        let lines = report(&entries, Some(7_130_000_000));
        let has = |text: &str| assert!(lines.iter().any(|l| l == text), "{text}\n{lines:#?}");
        has("storage: packs (bootpack): 3000 MB in 1 files");
        has("storage: packs: additions made on the PC (.gpk.add): 1300 MB in 1 files");
        has("storage: packs: ranges fetched live and the miss list (.gpk.more): 70 MB in 2 files");
        has("storage: shader library cache: 0.1 MB in 1 files");
        has(&format!(
            "storage: translations, build {BUILD}: 1198 MB in 1 files"
        ));
        has(&format!(
            "storage: translations, build {OLD_BUILD}: 2365 MB in 1 files"
        ));
        has("storage: logs: traces (pool-*.bmpt): 512 MB in 1 files");
        has("storage: logs: dumps (present_*): 2.6 MB in 1 files");
        has("storage: Caches: Metal libraries and the pipeline archive: 700 MB in 1 files");
        has(&format!(
            "storage: Caches: this phone's own translations, build {BUILD}: 200 MB in 1 files"
        ));
        has("storage: Caches: the system's: com.example.app: 300 MB in 1 files");
        has("storage: Caches: other of ours: 40 MB in 1 files");
        has("storage: the title's temp drive (its crash logs and dumps): 60 MB in 1 files");
        has("storage: the title's saves and data (baremetal): 3.0 MB in 2 files");
        has("storage: settings and the sync's records: 0.0 MB in 1 files");
        has("storage: other: Documents/storypack.zip: 16500 MB in 1 files");
        has("storage: other: Documents/stuff: 5.0 MB in 1 files");
        assert!(
            lines
                .last()
                .unwrap()
                .ends_with("tmp 642 MB; 7.13 GB really empty on the phone"),
            "{lines:#?}"
        );
    }

    #[test]
    fn the_titles_temp_drive_keeps_its_newest_crash_log_and_its_saves_are_not_it() {
        let t = "Documents/baremetal/data/7952987A/temp";
        let entries = [
            e(
                &format!("{t}/game-20261216-224537-742.crash.log"),
                2659,
                9000,
            ),
            e(
                &format!("{t}/game-20261217-094501-118.crash.log"),
                2700,
                600,
            ), // the newest
            e(
                &format!("{t}/00000000-0000-0000-0000-000000000000.dmp"),
                69 << 20,
                600,
            ),
            e(&format!("{t}/sub/other.bin"), 10, 5),
            e(&format!("{t}/telemetrycache.dat"), 2 << 20, 600), // the title's own cache: stays
            e(
                "Documents/baremetal/data/7952987A/storage/save.bin",
                500,
                9000,
            ),
            e(
                "Documents/baremetal/data/7952987A/storage/temp/kept.bin",
                500,
                9000,
            ),
            // Another title's drive: a dump and no crash log.
            e("Documents/baremetal/data/00000001/temp/a.dmp", 100, 9000),
        ];
        let expected = [
            "Documents/baremetal/data/00000001/temp/a.dmp".to_owned(),
            format!("{t}/00000000-0000-0000-0000-000000000000.dmp"),
            format!("{t}/game-20261216-224537-742.crash.log"),
            format!("{t}/sub/other.bin"),
        ];
        // The older crash log went to the PC: it goes. The newest stays whatever its state.
        let mut s = set(&[]);
        s.pushed
            .insert("baremetal/data/7952987A/temp/game-20261216-224537-742.crash.log 2659".into());
        s.pushed
            .insert("baremetal/data/7952987A/temp/game-20261217-094501-118.crash.log 2700".into());
        let mut over = title_temp_over_cap(&entries, &s.pushed);
        over.sort();
        assert_eq!(over, expected);
        // Not sent yet (or sent at another length): the older crash log waits; the dump does not.
        let mut unsent = title_temp_over_cap(&entries, &HashSet::new());
        unsent.sort();
        assert_eq!(
            unsent,
            [
                expected[0].clone(),
                expected[1].clone(),
                expected[3].clone()
            ]
        );
        let p = s.plan(&entries);
        assert_eq!(
            removed(&p),
            expected
                .iter()
                .map(|p| (p.as_str(), WHY_TITLE_TEMP))
                .collect::<Vec<_>>()
        );
        assert!(never("Documents/baremetal/data/7952987A/storage/save.bin"));
        assert!(!never(&format!("{t}/a.dmp")));
    }
}
