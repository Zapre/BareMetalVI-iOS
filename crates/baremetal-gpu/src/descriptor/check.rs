//! `BAREMETAL_VIEW_TABLE`: how the view table ([`super::table`]) is kept whole. Unset: by its own rules, without
//! a lock. `lock`: by one lock around every use, slower. `check`: by the lock at first, while this device runs
//! the stress test on a table of its own, and without it once that has found no fault.

use super::View;
use super::reclaim::sweep_named;
use super::table::{Table, hash};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::{Relaxed, SeqCst}};
use std::sync::{Mutex, Once, RwLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    Open,
    Lock,
    Check,
}

/// What the switch's value asks for; None: not a value it has.
fn parse(raw: Option<&str>) -> Option<Asked> {
    match raw.unwrap_or_default().trim() {
        "" | "0" | "open" => Some(Asked::Open),
        "1" | "lock" => Some(Asked::Lock),
        "check" => Some(Asked::Check),
        _ => None,
    }
}

/// Whether the table begins with its lock on. Asked once, at the first use of the table; with `check` that is
/// also when the check begins.
pub(super) fn lock_at_first() -> bool {
    let raw = baremetal_core::switches::VIEW_TABLE.var().ok();
    let asked = parse(raw.as_deref()).unwrap_or_else(|| {
        // The careful one: who set it wanted something else than the usual.
        tracing::warn!("BAREMETAL_VIEW_TABLE={}: expected open, lock or check; taken as lock", raw.unwrap_or_default());
        Asked::Lock
    });
    match asked {
        Asked::Open => {}
        Asked::Lock => tracing::info!("view table: every use takes one lock (BAREMETAL_VIEW_TABLE)"),
        Asked::Check => {
            static ONCE: Once = Once::new();
            ONCE.call_once(|| {
                let run = || check(&super::VIEWS, Duration::from_secs(2));
                if let Err(e) = std::thread::Builder::new().name("view table check".into()).spawn(run) {
                    tracing::warn!("view table: no thread to check it, every use takes one lock: {e}");
                }
            });
        }
    }
    asked != Asked::Open
}

/// Runs the stress test for `run` on a table made for it, and takes the lock off `table` if it finds no fault.
fn check(table: &Table, run: Duration) {
    tracing::info!("view table: checked on this device for {run:?}; every use takes one lock until then (BAREMETAL_VIEW_TABLE=check)");
    let made: *mut Table = Box::into_raw(Box::new(Table::new()));
    // SAFETY: made just now, and freed below only when every thread of the test has ended.
    let own: &'static Table = unsafe { &*made };
    // By itself it would ask the switch, as the title's does, and be tested with the lock on.
    own.lock_every_use(false);
    let found = stress(own, run);
    let found = if own.locks_every_use() { Err("tested with the lock on".into()) } else { found };
    // SAFETY: as above; nothing of it is kept.
    drop(unsafe { Box::from_raw(made) });
    conclude(table, found);
}

fn conclude(table: &Table, found: Result<String, String>) {
    match found {
        Ok(did) => {
            table.lock_every_use(false);
            tracing::info!("view table: no fault found on this device, used without a lock from now on ({did})");
        }
        Err(why) => {
            table.lock_every_use(true);
            tracing::error!("view table: not passed on this device, every use keeps its lock: {why}");
        }
    }
}

/// Numbers below `n`, one after the other from `seed`.
pub(super) fn rng(seed: u64) -> impl FnMut(u64) -> u64 {
    let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    move |n| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x >> 8) % n
    }
}

const VIEWS: u64 = 1 << 10;

/// View `n`: memory, constants, or one of 64 resources'.
pub(super) fn some(n: u64) -> View {
    match n % 4 {
        0 => View::Constant(n * 256, 256),
        1 => View::Shader(0x1000 + (n / 4 % 64) as usize, Some([n as u32; 10])),
        // What tells them apart is far into the view, as an address is.
        _ => View::Placed(n % 4 == 3, [2; 14], std::array::from_fn(|w| if w == 10 { n as u32 } else { 7 })),
    }
}

fn swept(view: &View) -> bool {
    matches!(view, View::Constant(..) | View::Placed(..))
}

/// Threads record views and write their records into a heap, two decode what the heap holds, one releases
/// resources and one sweeps, all at once, for `run` or until that was enough to say something. A record always
/// reads as the view it was made for; one of memory or constants that is in the heap is never stale. What was
/// done, or the first fault.
pub(super) fn stress(table: &'static Table, run: Duration) -> Result<String, String> {
    // A record: generation, entry, view.
    let pack = |i: u32, g: u32, n: u64| u64::from(g) << 32 | u64::from(i) << 10 | n;
    let heap: Vec<AtomicU64> = (0..200).map(|_| AtomicU64::new(0)).collect();
    // The title does not make a view of a resource it is releasing.
    let resources: Vec<RwLock<()>> = (0..64).map(|_| RwLock::new(())).collect();
    let held = |r: usize| resources[r - 0x1000].read().unwrap_or_else(|e| e.into_inner());
    let (stop, fault) = (AtomicBool::new(false), Mutex::new(None::<String>));
    let wrong = |what: String| {
        fault.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(what);
        stop.store(true, Relaxed);
    };
    // Every view is left alone for a few sweeps in each eight, but for a rare one made at any
    // time: some go idle however long a sweep takes, and come back while sweeps free them.
    let sweeps = AtomicU64::new(0);
    let resting = |n: u64| (n + sweeps.load(Relaxed)) % 8 < 4;
    let (made, decoded, stale, freed, released) = <(AtomicU64, AtomicU64, AtomicU64, AtomicU64, AtomicU64)>::default();
    let done = || [&made, &decoded, &stale, &sweeps, &freed, &released].map(|c| c.load(Relaxed));
    // On a busy machine sweeps are few: on until there were enough to say something.
    let enough = || matches!(done(), [made, decoded, _, _, freed, released] if made > 1000 && decoded > 1000 && freed > 100 && released > 100);
    std::thread::scope(|s| {
        for thread in 0..4 {
            let (heap, held, stop, made, resting, wrong) = (&heap, &held, &stop, &made, &resting, &wrong);
            s.spawn(move || {
                let mut next = rng(100 + thread);
                while !stop.load(Relaxed) {
                    let n = 1 + next(VIEWS - 1);
                    if resting(n) && next(4096) != 0 {
                        continue;
                    }
                    let view = some(n);
                    let _held = view.resources().iter().find(|&&r| r != 0).map(|&r| held(r));
                    let mut reading = table.read();
                    let (i, g) = match reading.find(hash(&view), &view, swept(&view)) {
                        Some(found) => found,
                        None => {
                            drop(reading);
                            let mut t = table.lock();
                            let (i, g, _) = t.make(hash(&view), &view, swept(&view));
                            reading = table.read();
                            (i, g)
                        }
                    };
                    let has = reading.get(i, g).map(|(v, _)| v);
                    if has != Some(&view) {
                        return wrong(format!("entry {i} at {g} was just made for {view:?} and holds {has:?}"));
                    }
                    if next(64) == 0 {
                        std::thread::yield_now();
                    }
                    heap[next(heap.len() as u64) as usize].store(pack(i, g, n), SeqCst);
                    drop(reading);
                    made.fetch_add(1, Relaxed);
                }
            });
        }
        for thread in 0..2 {
            let (heap, stop, decoded, stale, wrong) = (&heap, &stop, &decoded, &stale, &wrong);
            s.spawn(move || {
                let mut next = rng(200 + thread);
                while !stop.load(Relaxed) {
                    let reading = table.read();
                    for _ in 0..next(40) {
                        let at = &heap[next(heap.len() as u64) as usize];
                        let record = at.load(SeqCst);
                        if record == 0 {
                            continue;
                        }
                        let (i, g, view) = (record as u32 >> 10, (record >> 32) as u32, some(record & 0x3ff));
                        match reading.get(i, g) {
                            Some((v, _)) => {
                                // Twice: it is not written over while it is looked at.
                                for _ in 0..2 {
                                    if v != &view {
                                        return wrong(format!("entry {i} at {g} was made for {view:?} and reads as {v:?}"));
                                    }
                                    std::hint::spin_loop();
                                }
                                decoded.fetch_add(1, Relaxed);
                            }
                            None => {
                                if swept(&view) && at.load(SeqCst) == record {
                                    return wrong(format!("a sweep freed entry {i} at {g}, which the heap names"));
                                }
                                stale.fetch_add(1, Relaxed);
                            }
                        }
                    }
                    // A thread that always reads lets no sweep begin; the real ones read in short bursts.
                    drop(reading);
                    std::thread::yield_now();
                }
            });
        }
        let (heap, resources, stop, freed, released, sweeps) = (&heap, &resources, &stop, &freed, &released, &sweeps);
        s.spawn(move || {
            let mut next = rng(300);
            while !stop.load(Relaxed) {
                let r = next(64) as usize;
                let _held = resources[r].write().unwrap_or_else(|e| e.into_inner());
                let mut t = table.lock();
                for i in t.w.by_resource.remove(&(0x1000 + r)).unwrap_or_default() {
                    released.fetch_add(u64::from(t.view(i).resources()[0] == 0x1000 + r && t.release(i)), Relaxed);
                }
                t.settle();
            }
        });
        s.spawn(move || {
            while !stop.load(Relaxed) {
                if !table.wait_for_readers(1000, std::thread::yield_now) {
                    continue;
                }
                let named: Vec<(u32, u32)> = heap.iter().map(|r| r.load(SeqCst)).filter(|&r| r != 0).map(|r| (r as u32 >> 10, (r >> 32) as u32)).collect();
                freed.fetch_add(sweep_named(table, &named), Relaxed);
                sweeps.fetch_add(1, Relaxed);
            }
        });
        let started = Instant::now();
        while !stop.load(Relaxed) && (started.elapsed() < run || !enough() && started.elapsed() < run * 20) {
            std::thread::sleep(Duration::from_millis(5));
        }
        stop.store(true, Relaxed);
    });
    let [made, decoded, stale, sweeps, freed, released] = done();
    let did = format!("made {made}, decoded {decoded}, stale {stale}, freed by {sweeps} sweeps {freed}, released {released}, entries {}", table.len());
    match fault.into_inner().unwrap_or_else(|e| e.into_inner()) {
        Some(fault) => Err(format!("FAULT: {fault} ({did})")),
        // Not a fault: the device was busy with other things.
        None if !enough() => Err(format!("too little was done to say something ({did})")),
        None if table.len() >= 1 << 17 => Err(format!("FAULT: entries are not used again ({did})")),
        None => Ok(did),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How long the stress tests run at least.
    fn run() -> Duration {
        Duration::from_millis(std::env::var("BAREMETAL_TABLE_TEST_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(1500))
    }

    #[test]
    fn records_name_their_views_while_views_come_and_go_and_sweeps_run() {
        for lock in [false, true] {
            let table: &'static Table = Box::leak(Box::new(Table::new()));
            table.lock_every_use(lock);
            eprintln!("lock {lock}: {}", stress(table, run()).unwrap());
        }
    }

    /// A table that does not note which views were made again loses some that the heap names. The check says so,
    /// and every use of the title's table takes the lock from then on; without a fault none does.
    #[test]
    fn the_check_finds_a_fault_and_then_keeps_the_lock() {
        let faulty: &'static Table = Box::leak(Box::new(Table::new()));
        faulty.lock_every_use(false);
        faulty.forgetful.store(true, Relaxed);
        let found = stress(faulty, Duration::from_secs(20));
        assert!(found.as_ref().is_err_and(|why| why.starts_with("FAULT: a sweep freed entry")), "{found:?}");
        let titles = Table::new();
        for (found, locked) in [(found, true), (Ok("enough".into()), false), (Err("another".into()), true)] {
            conclude(&titles, found);
            assert_eq!(titles.locks_every_use(), locked);
        }
        titles.lock_every_use(true);
        check(&titles, Duration::from_millis(100));
        assert!(!titles.locks_every_use(), "no fault: the lock comes off");
    }

    /// The whole way, in processes of their own: the title's table has the lock from its first use on if the
    /// switch says so, and loses it when this device has passed the check, not before.
    #[test]
    fn the_titles_table_keeps_to_the_switch() {
        const INNER: &str = "VIEW_TABLE_TEST_INNER";
        if std::env::var_os(INNER).is_none() {
            for value in ["open", "lock", "check"] {
                let out = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "descriptor::check::tests::the_titles_table_keeps_to_the_switch", "--nocapture"])
                    .envs([(INNER, "1"), ("BAREMETAL_VIEW_TABLE", value)])
                    .output()
                    .unwrap();
                let said = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
                assert!(out.status.success() && said.contains("1 passed"), "{value}: {said}");
            }
            return;
        }
        let value = baremetal_core::switches::VIEW_TABLE.var().unwrap();
        let (table, started) = (&super::super::VIEWS, Instant::now());
        drop(table.read());
        assert_eq!(table.locks_every_use(), value != "open");
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(table.locks_every_use(), value != "open");
        if value == "check" {
            while table.locks_every_use() {
                assert!(started.elapsed() < Duration::from_secs(90), "the check finds no end or a fault");
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(started.elapsed() >= Duration::from_secs(2));
        }
    }

    #[test]
    fn the_switch_has_three_values() {
        for (raw, asked) in [
            (None, Some(Asked::Open)), (Some(""), Some(Asked::Open)), (Some("0"), Some(Asked::Open)), (Some("open"), Some(Asked::Open)),
            (Some("1"), Some(Asked::Lock)), (Some(" lock "), Some(Asked::Lock)), (Some("check"), Some(Asked::Check)), (Some("yes"), None),
        ] {
            assert_eq!(parse(raw), asked, "{raw:?}");
        }
    }
}
