//! What became of the previous run: a crash, an `exit()`, or a kill by iOS (for memory or not).
//! This module keeps the records and reads them; the verdict itself is `verdict.rs` (tested on the PC).
//!
//! iOS gives an app no direct answer to "why did I end last time" without a Mac, so this module
//! puts three sources together at the next launch:
//!
//! - the last words in the log (`crash.rs`): `FATAL:` lines for a signal, an `EXIT:` line for
//!   `exit()`, a `CLOSED:` line when iOS told the app it was being closed;
//! - a heartbeat, `Documents/logs/alive.txt`, rewritten every second with the footprint, the
//!   memory left before the limit, the count and time of memory warnings and whether the app was in
//!   front. A run that ends with no last words, little memory left and warnings just before was
//!   killed for memory; one that ends with plenty left was not. It also says for how many seconds the
//!   game had stood at one frame (`standing.rs`): a frozen game ends with somebody closing it;
//! - MetricKit, which hands the app the system's own diagnostics (a crash report with its signal
//!   and termination reason, usually at the next launch) and exit counts by cause (memory limit,
//!   memory pressure, watchdog, bad access: about once a day). Each payload is saved as JSON
//!   beside the log and goes to the PC with it.

use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use objc2::runtime::{AnyClass, AnyObject, ClassBuilder, Sel};
use objc2::{msg_send, sel};

use crate::logln;

static WARNINGS: AtomicU32 = AtomicU32::new(0);
static LAST_WARNING: AtomicU64 = AtomicU64::new(0);
static FOREGROUND: AtomicBool = AtomicBool::new(true);
static INTERRUPTED: AtomicBool = AtomicBool::new(false);
static FPS_TENTHS: AtomicU64 = AtomicU64::new(u64::MAX);

pub fn fps() -> Option<f64> {
    let n = FPS_TENTHS.load(Ordering::Relaxed);
    (n != u64::MAX).then_some(n as f64 / 10.0)
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn alive_path() -> PathBuf {
    crate::log::dir().join("alive.txt")
}

/// iOS sent a memory warning.
pub fn note_memory_warning() {
    WARNINGS.fetch_add(1, Ordering::Relaxed);
    LAST_WARNING.store(now(), Ordering::Relaxed);
}

/// The app came to the front or left it.
pub fn set_foreground(front: bool) {
    if !front {
        INTERRUPTED.store(true, Ordering::Relaxed);
        FPS_TENTHS.store(u64::MAX, Ordering::Relaxed);
    }
    FOREGROUND.store(front, Ordering::Relaxed);
}

/// Starts the heartbeat. Call after `read_previous`, which needs the previous run's record.
pub fn start_heartbeat() {
    let spawned = std::thread::Builder::new().name("heartbeat".into()).spawn(|| {
        let Ok(file) = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(alive_path())
        else {
            return;
        };
        let mut stop_noted = false;
        let mut meter = crate::display_rate::Meter::default();
        let mut standing = crate::standing::Standing::default();
        loop {
            // A GPU stop, once: the next launch's verdict names it (`read_previous`).
            if !stop_noted && let Some(line) = baremetal_metal::revoked::stopped_line() {
                stop_noted = true;
                let _ = std::fs::write(stopped_path(), format!("{line}\n"));
            }
            let footprint = baremetal_platform::mem::footprint() as u64 >> 20;
            let available = baremetal_platform::mem::available().map_or(0, |b| b as u64 >> 20);
            // One record of fixed length at the start of the file: a kill between two writes
            // leaves the one before whole.
            let front = FOREGROUND.load(Ordering::Relaxed);
            let display = baremetal_metal::display_stats::totals();
            let uninterrupted = !INTERRUPTED.swap(false, Ordering::Relaxed) && front;
            if let Some((count, elapsed)) = meter.sample(std::time::Instant::now(), display.shown, uninterrupted) {
                let rate = count as f64 / elapsed.as_secs_f64();
                FPS_TENTHS.store((rate * 10.0).round() as u64, Ordering::Relaxed);
                let io = baremetal_hle::modules::gpk::miss_use();
                logln!(
                    "display_window unix={} count={count} elapsed_ms={} fps={rate:.2} shown={} discarded={} gaps50={} gaps100={} local_hits={} refused={} fetched={} shader_fetches={} offline={}",
                    now(), elapsed.as_millis(), display.shown, display.discarded, display.over_50_ms,
                    display.over_100_ms, io.from_overlay, io.refused, io.fetches, crate::miss::libraries(), crate::data::offline()
                );
            }
            let stood = standing.look(baremetal_hle::stall::title_frame(), uninterrupted);
            if stood == crate::standing::FROZEN_S {
                logln!("frozen: the game has stood at one frame for {stood} s");
            }
            let record = format!(
                "unix={} footprint_mb={footprint} available_mb={available} warnings={} last_warning={} foreground={} stood={stood}",
                now(),
                WARNINGS.load(Ordering::Relaxed),
                LAST_WARNING.load(Ordering::Relaxed),
                u8::from(FOREGROUND.load(Ordering::Relaxed)),
            );
            let _ = file.write_all_at(format!("{record:<159}\n").as_bytes(), 0);
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    });
    if spawned.is_err() {
        logln!("heartbeat: the thread could not be started");
    }
}

pub use crate::verdict::Previous;

/// The note of a GPU stop: the stop's line, written once by the heartbeat when the host stops the
/// GPU, read (and removed) by the next launch. The line is in the log too, but a run can stand for
/// minutes after a stop and write megabytes of waits before it is closed.
fn stopped_path() -> PathBuf {
    crate::log::dir().join("gpu-stopped.txt")
}

/// Reads the previous run's last words (the end of the log), its last heartbeat and its note of a
/// GPU stop.
pub fn read_previous() -> Previous {
    let mut tail = String::new();
    // The file by its name: `log::path()` is empty until the log is opened, which comes after
    // this (so until 2026-12-17 no last words were ever read, and a title's crash was put down
    // to memory or a close).
    if let Ok(mut file) = std::fs::File::open(crate::log::dir().join("baremetal.log")) {
        let size = file.metadata().map_or(0, |m| m.len());
        let _ = file.seek(SeekFrom::Start(size.saturating_sub(256 << 10)));
        let mut bytes = Vec::new();
        let _ = file.read_to_end(&mut bytes);
        tail = String::from_utf8_lossy(&bytes).into_owned();
    }
    let stopped = std::fs::read_to_string(stopped_path()).ok();
    if stopped.is_some() {
        let _ = std::fs::remove_file(stopped_path());
    }
    Previous::read(&tail, std::fs::read_to_string(alive_path()).ok(), stopped)
}

/// FNV-1a, to name a payload by its content (the same payload is offered again by `pastPayloads`).
fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}

/// The text of `json` from `key` on, cut to `len` characters: enough to read a cause off a line.
fn excerpt(json: &str, key: &str, len: usize) -> Option<String> {
    let at = json.find(key)?;
    let text: String = json[at..]
        .chars()
        .take(len)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    Some(text.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Saves each payload of `payloads` (an `NSArray` of MetricKit payloads) and logs what it says.
unsafe fn take_payloads(kind: &str, payloads: *mut AnyObject) {
    if payloads.is_null() {
        return;
    }
    // SAFETY: an NSArray of payload objects, each of which has `JSONRepresentation` (NSData).
    unsafe {
        let count: usize = msg_send![payloads, count];
        for i in 0..count {
            let payload: *mut AnyObject = msg_send![payloads, objectAtIndex: i];
            if payload.is_null() {
                continue;
            }
            let data: *mut AnyObject = msg_send![payload, JSONRepresentation];
            if data.is_null() {
                continue;
            }
            let (bytes, length): (*const u8, usize) =
                (msg_send![data, bytes], msg_send![data, length]);
            if bytes.is_null() || length == 0 {
                continue;
            }
            let bytes = std::slice::from_raw_parts(bytes, length);
            let name = format!("metrickit-{kind}-{:016x}.json", fnv(bytes));
            let path = crate::log::dir().join(&name);
            // Offered again at every launch (`pastPayloads`): not saved again once it has been,
            // also after its file went (the cap below, 'Clean').
            if path.exists() || seen_reports().contains(&name) {
                continue;
            }
            let saved = std::fs::write(&path, bytes).is_ok();
            if saved {
                note_report(&name);
            }
            logln!(
                "metrickit: {kind} payload, {length} bytes, {} logs/{name}",
                if saved { "saved as" } else { "NOT saved as" }
            );
            let json = String::from_utf8_lossy(bytes);
            for key in [
                "\"crashDiagnostics\"",
                "\"hangDiagnostics\"",
                "\"applicationExitMetrics\"",
            ] {
                if let Some(text) = excerpt(&json, key, 700) {
                    logln!("metrickit:   {text}");
                }
            }
        }
    }
}

extern "C-unwind" fn metric_payloads(_this: &AnyObject, _cmd: Sel, payloads: *mut AnyObject) {
    // SAFETY: MetricKit passes an NSArray of MXMetricPayload.
    unsafe { take_payloads("metrics", payloads) }
}

extern "C-unwind" fn diagnostic_payloads(_this: &AnyObject, _cmd: Sel, payloads: *mut AnyObject) {
    // SAFETY: MetricKit passes an NSArray of MXDiagnosticPayload.
    unsafe { take_payloads("diagnostics", payloads) }
}

/// Subscribes to MetricKit and takes what it kept from earlier runs. Main thread, once.
pub fn start_metrics() {
    let path = c"/System/Library/Frameworks/MetricKit.framework/MetricKit";
    // SAFETY: loading a system framework by its fixed path.
    let loaded =
        !unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) }.is_null();
    let (Some(manager_class), Some(object)) = (
        AnyClass::get(c"MXMetricManager"),
        AnyClass::get(c"NSObject"),
    ) else {
        logln!("metrickit: not available (framework loaded: {loaded})");
        return;
    };
    let Some(mut builder) = ClassBuilder::new(c"BMMetricsSubscriber", object) else {
        return;
    };
    // SAFETY: the two methods have the signatures MXMetricManagerSubscriber gives them; the
    // subscriber is never released; the getters are documented MXMetricManager properties.
    unsafe {
        builder.add_method(
            sel!(didReceiveMetricPayloads:),
            metric_payloads as extern "C-unwind" fn(_, _, _),
        );
        builder.add_method(
            sel!(didReceiveDiagnosticPayloads:),
            diagnostic_payloads as extern "C-unwind" fn(_, _, _),
        );
        if let Some(protocol) = objc2::runtime::AnyProtocol::get(c"MXMetricManagerSubscriber") {
            builder.add_protocol(protocol);
        }
        let class = builder.register();
        let subscriber: *mut AnyObject = msg_send![class, new];
        let manager: *mut AnyObject = msg_send![manager_class, sharedManager];
        if subscriber.is_null() || manager.is_null() {
            logln!("metrickit: no manager");
            return;
        }
        let _: () = msg_send![manager, addSubscriber: subscriber];
        logln!(
            "metrickit: subscribed (the system's crash and exit reports for this app, when it has any)"
        );
        take_payloads("diagnostics", msg_send![manager, pastDiagnosticPayloads]);
        take_payloads("metrics", msg_send![manager, pastPayloads]);
    }
    // Previous sync receipts can still exist on an offline installation.
    // Leave local diagnostics intact until the user asks for cleanup.
    if !crate::data::offline() {
        cap_reports();
    }
}

/// The names of the MetricKit reports saved so far (`Documents/.metrickit-seen`, a name a line).
fn seen_path() -> PathBuf {
    crate::data::documents().join(".metrickit-seen")
}

fn seen_reports() -> std::collections::HashSet<String> {
    std::fs::read_to_string(seen_path())
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn note_report(name: &str) {
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(seen_path())
    {
        let _ = writeln!(file, "{name}");
    }
}

/// Keeps `logs/` from growing by a report a launch: of the MetricKit reports that went to the PC,
/// all but the newest few are removed (`storage::reports_over_cap`). Their names stay in the seen
/// list, so the system offering them again does not bring them back.
fn cap_reports() {
    let docs = crate::data::documents();
    let entries: Vec<crate::storage::Entry> = std::fs::read_dir(crate::log::dir())
        .map(|dir| {
            dir.flatten()
                .filter_map(|e| {
                    let meta = e.metadata().ok()?;
                    Some(crate::storage::Entry {
                        path: format!("Documents/logs/{}", e.file_name().to_string_lossy()),
                        bytes: meta.len(),
                        modified: meta
                            .modified()
                            .ok()?
                            .duration_since(std::time::UNIX_EPOCH)
                            .ok()?
                            .as_secs(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let seen = seen_reports();
    let over = crate::storage::reports_over_cap(
        &entries,
        &crate::sync::pushed_once(&docs),
        crate::app::KEEP_REPORTS,
    );
    let (mut removed, mut bytes) = (0usize, 0u64);
    for path in &over {
        let name = path.rsplit('/').next().unwrap_or(path);
        if !seen.contains(name) {
            note_report(name);
        }
        let file = crate::log::dir().join(name);
        let size = std::fs::metadata(&file).map_or(0, |m| m.len());
        if std::fs::remove_file(&file).is_ok() {
            removed += 1;
            bytes += size;
        }
    }
    if removed > 0 {
        logln!(
            "metrickit: {removed} reports that are on the PC removed here ({} KB); the newest {} stay",
            bytes >> 10,
            crate::app::KEEP_REPORTS
        );
    }
}
