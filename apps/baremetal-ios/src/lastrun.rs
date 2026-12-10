//! What became of the previous run: a crash, an `exit()`, or a kill by iOS (for memory or not).
//!
//! iOS gives an app no direct answer to "why did I end last time" without a Mac, so this module
//! puts three sources together at the next launch:
//!
//! - the last words in the log (`crash.rs`): `FATAL:` lines for a signal, an `EXIT:` line for
//!   `exit()`, a `CLOSED:` line when iOS told the app it was being closed;
//! - a heartbeat, `Documents/logs/alive.txt`, rewritten every second with the footprint, the
//!   memory left before the limit, the count and time of memory warnings and whether the app was in
//!   front. A run that ends with no last words, little memory left and warnings just before was
//!   killed for memory; one that ends with plenty left was not;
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

/// Below this much memory left, a silent end is put down to memory.
const LOW_MB: u64 = 400;
/// A memory warning this recently before the last heartbeat counts as "just before".
const RECENT_S: u64 = 20;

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
        loop {
            let footprint = baremetal_platform::mem::footprint() as u64 >> 20;
            let available = baremetal_platform::mem::available().map_or(0, |b| b as u64 >> 20);
            // One record of fixed length at the start of the file: a kill between two writes
            // leaves the one before whole.
            let record = format!(
                "unix={} footprint_mb={footprint} available_mb={available} warnings={} last_warning={} foreground={}",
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

/// What the previous run left behind. Read before the log is opened and the heartbeat starts.
pub struct Previous {
    fatal: Vec<String>,
    exit: Option<String>,
    closed: Option<String>,
    alive: Option<String>,
}

/// Reads the previous run's last words (the end of the log) and its last heartbeat.
pub fn read_previous() -> Previous {
    let mut tail = String::new();
    if let Ok(mut file) = std::fs::File::open(crate::log::path()) {
        let size = file.metadata().map_or(0, |m| m.len());
        let _ = file.seek(SeekFrom::Start(size.saturating_sub(256 << 10)));
        let mut bytes = Vec::new();
        let _ = file.read_to_end(&mut bytes);
        tail = String::from_utf8_lossy(&bytes).into_owned();
    }
    // Only what follows the last start line belongs to the previous run.
    let run = tail
        .rfind("=== baremetal-ios")
        .map_or(tail.as_str(), |at| &tail[at..]);
    let starting = |prefix: &str| -> Vec<String> {
        run.lines()
            .filter(|l| l.starts_with(prefix))
            .map(str::to_owned)
            .collect()
    };
    Previous {
        fatal: starting("FATAL:").into_iter().take(8).collect(),
        exit: starting("EXIT:").pop(),
        closed: starting("CLOSED:").pop(),
        alive: std::fs::read_to_string(alive_path())
            .ok()
            .map(|s| s.trim().to_owned()),
    }
}

fn field(record: &str, name: &str) -> Option<u64> {
    record
        .split_whitespace()
        .find_map(|pair| pair.strip_prefix(name)?.strip_prefix('=')?.parse().ok())
}

impl Previous {
    /// The verdict, as log lines. `unfinished` is the stage the run was in when it ended.
    pub fn lines(&self, unfinished: Option<&str>) -> Vec<String> {
        let mut out = Vec::new();
        let stage = unfinished.unwrap_or("no stage");
        if !self.fatal.is_empty() {
            out.push(format!(
                "LAST RUN: CRASHED during '{stage}' (a fatal signal). Its last words:"
            ));
            out.extend(self.fatal.iter().map(|l| format!("LAST RUN:   {l}")));
        } else if let Some(exit) = &self.exit {
            if unfinished.is_some() {
                out.push(format!("LAST RUN: ENDED ITSELF during '{stage}' through exit(): not a crash and not a kill."));
                out.push(format!("LAST RUN:   {exit}"));
            }
        } else if let Some(closed) = &self.closed {
            if unfinished.is_some() {
                out.push(format!("LAST RUN: CLOSED during '{stage}': iOS told the app it was being closed (swiped away, or ended by the system)."));
                out.push(format!("LAST RUN:   {closed}"));
            }
        } else if unfinished.is_some() {
            match &self.alive {
                Some(record) => {
                    let get = |name| field(record, name).unwrap_or(0);
                    let (at, footprint, available) = (get("unix"), get("footprint_mb"), get("available_mb"));
                    let (warnings, last) = (get("warnings"), get("last_warning"));
                    let recent = warnings > 0 && at.saturating_sub(last) <= RECENT_S;
                    let what = if available < LOW_MB || recent {
                        "most likely KILLED BY iOS FOR MEMORY"
                    } else if get("foreground") == 0 {
                        "ended while in the background (iOS ends background apps freely)"
                    } else {
                        "KILLED OR CLOSED WITH MEMORY TO SPARE (closed by hand, a watchdog, or _exit/abort inside a library)"
                    };
                    out.push(format!("LAST RUN: {what} during '{stage}': no signal and no exit() were seen."));
                    out.push(format!(
                        "LAST RUN:   last heartbeat: footprint {footprint} MB, {available} MB left before the limit (limit about {} MB), {warnings} memory warnings{}",
                        footprint + available,
                        if warnings > 0 {
                            format!(", the last {} s before the heartbeat", at.saturating_sub(last))
                        } else {
                            String::new()
                        }
                    ));
                }
                None => out.push(format!(
                    "LAST RUN: went away during '{stage}' with no last words and no heartbeat (killed by iOS, or closed)."
                )),
            }
        }
        if out.is_empty() {
            out.push("last run: ended in order (or this is the first)".to_owned());
        } else {
            out.push("LAST RUN: nothing starts by itself now. MetricKit lines below, if any, are the system's own account.".to_owned());
        }
        out
    }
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
            if path.exists() {
                continue;
            }
            let saved = std::fs::write(&path, bytes).is_ok();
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
}
