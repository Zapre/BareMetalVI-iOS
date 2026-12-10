//! What the app does when iOS sends a memory warning.
//!
//! The warning arrives on the main thread. The work is done on a thread of its own, which is
//! neither the main thread (the screen stays alive) nor a title thread (an entry that waits for
//! something the title holds delays only this thread). Each entry of `ENTRIES` is asked to give
//! memory back and says in a line what it did; the footprint, the memory left and the phone's
//! wired memory are logged before and after.
//!
//! An entry is `fn() -> String`. It may be called from any thread while the title runs, any
//! number of times, and should not wait long for a lock the title holds (try the lock, or give
//! up after a moment, and say so in its line). The GPU and system owners' entries go in `ENTRIES`.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::logln;

type Entry = (&'static str, fn() -> String);

/// Who gives memory back, in this order.
const ENTRIES: &[Entry] = &[("malloc zones", malloc_relief)];

/// Warnings not yet acted on.
static PENDING: (Mutex<u32>, Condvar) = (Mutex::new(0), Condvar::new());
/// The entry being run (index + 1; 0 for none) and when it started, in ms since `EPOCH`.
static RUNNING: AtomicUsize = AtomicUsize::new(0);
static SINCE_MS: AtomicU64 = AtomicU64::new(0);
static REPORTED: AtomicUsize = AtomicUsize::new(0);
static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

/// Warnings closer together than this are answered once.
const APART: Duration = Duration::from_secs(2);
/// An entry that has not come back after this long is named in the log.
const SLOW_MS: u64 = 5000;

unsafe extern "C" {
    fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
}

/// Asks every malloc zone to hand its unused pages back to the system.
fn malloc_relief() -> String {
    // SAFETY: a null zone means all zones, a goal of 0 means as much as possible; the call takes
    // each zone's own lock for a moment and may be made from any thread.
    let bytes = unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
    format!("{} MB of unused heap pages handed back", bytes >> 20)
}

fn now_ms() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn figures() -> (u64, u64, u64) {
    (
        baremetal_platform::mem::footprint() as u64 >> 20,
        baremetal_platform::mem::available().map_or(0, |b| b as u64 >> 20),
        crate::status::wired_mb().unwrap_or(0),
    )
}

/// iOS sent a memory warning. Main thread; returns at once.
pub fn warn() {
    let (count, wake) = &PENDING;
    *count.lock().unwrap_or_else(|e| e.into_inner()) += 1;
    wake.notify_one();
}

/// Starts the thread that answers warnings. Once, at launch.
pub fn start() {
    now_ms();
    let spawned = std::thread::Builder::new()
        .name("memory-warning".into())
        .spawn(|| {
            let (count, wake) = &PENDING;
            let mut round = 0u32;
            loop {
                let warnings = {
                    let mut pending = count.lock().unwrap_or_else(|e| e.into_inner());
                    while *pending == 0 {
                        pending = wake.wait(pending).unwrap_or_else(|e| e.into_inner());
                    }
                    std::mem::take(&mut *pending)
                };
                round += 1;
                let before = figures();
                for (index, (name, entry)) in ENTRIES.iter().enumerate() {
                    SINCE_MS.store(now_ms(), Ordering::Relaxed);
                    RUNNING.store(index + 1, Ordering::Relaxed);
                    let started = Instant::now();
                    let said = std::panic::catch_unwind(entry)
                        .unwrap_or_else(|_| "PANICKED".to_owned());
                    RUNNING.store(0, Ordering::Relaxed);
                    logln!(
                        "memory warning: {name}: {said} ({} ms)",
                        started.elapsed().as_millis()
                    );
                }
                let after = figures();
                logln!(
                    "memory warning: answer {round} to {warnings} warning(s): footprint {} -> {} MB, left {} -> {} MB, phone wired {} -> {} MB",
                    before.0,
                    after.0,
                    before.1,
                    after.1,
                    before.2,
                    after.2
                );
                std::thread::sleep(APART);
            }
        });
    if spawned.is_err() {
        logln!("memory warning: the thread could not be started; warnings are only logged");
    }
}

/// Says once, in the log, when an entry has not come back for a while. Called every second.
pub fn watch() {
    let running = RUNNING.load(Ordering::Relaxed);
    if running == 0 {
        REPORTED.store(0, Ordering::Relaxed);
        return;
    }
    let waited = now_ms().saturating_sub(SINCE_MS.load(Ordering::Relaxed));
    if waited >= SLOW_MS && REPORTED.swap(running, Ordering::Relaxed) != running {
        let name = ENTRIES.get(running - 1).map_or("?", |e| e.0);
        logln!(
            "memory warning: '{name}' has not come back after {} s (it may be waiting for something the title holds); the title and the screen are not held up by it",
            waited / 1000
        );
    }
}
