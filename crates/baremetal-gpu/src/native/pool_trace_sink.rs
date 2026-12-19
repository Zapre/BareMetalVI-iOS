//! `BAREMETAL_POOL_TRACE=<file>` (off by default): the host's side of the pool trace
//! (`pool_trace`, `pool_trace_rec`), for a replay of the pool runs' policy on a PC (`pool_replay`,
//! `tools/pool-replay`). The file is opened at the first follow; a relative path is under the app's
//! `Documents` as dumps are (`logs/pool` writes `Documents/logs/pool-<seconds>.bmpt`, which the
//! app's log push takes). It stops past 512 MiB, or past `<file>,cap=<MiB>` (the runs bursts of
//! launches 1797688272 and 1797691267 came after their traces stopped). Off, each hook is a load
//! of one flag.

use super::follow::{self, FollowInputs, FollowOpts};
use super::pool_trace::{BufferKind, Header, Mark, Sample, WriteSource};
use super::pool_trace_rec::{Recorder, ViewBuffer};
use super::regions::Regions;
use super::runs_idle::RunsIdle;
use std::cell::{Cell, RefCell};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

const CAP: u64 = 512 << 20;

/// The switch's value as `(file, cap in bytes)`: `<file>` or `<file>,cap=<MiB>` (16 MiB to 16 GiB;
/// another cap, or none, is [`CAP`]).
fn spec(value: &str) -> (&str, u64) {
    let v = value.trim();
    match v.rsplit_once(",cap=") {
        Some((file, mib)) => {
            let cap = mib.trim().parse::<u64>().ok().filter(|m| (16..=16 << 10).contains(m)).map_or(CAP, |m| m << 20);
            (file.trim(), cap)
        }
        None => (v, CAP),
    }
}

/// The recorder, once the file is open.
static REC: Mutex<Option<Recorder<std::fs::File>>> = Mutex::new(None);
/// Asked for, and not stopped (by the cap, a failed write or a failed open).
static ON: AtomicBool = AtomicBool::new(false);
static READ: std::sync::Once = std::sync::Once::new();
/// The texture copies' bytes and what the budget counts of them, as the title last kept to its
/// budget (`textures`).
static COPIES: [AtomicU64; 2] = [AtomicU64::new(u64::MAX), AtomicU64::new(u64::MAX)];

/// Whether the trace is asked for and still being written.
pub(crate) fn on() -> bool {
    READ.call_once(|| ON.store(baremetal_core::switches::POOL_TRACE.is_set(), Relaxed));
    ON.load(Relaxed)
}

/// Buffers whose last reference went (the backend tells, from whatever thread drops them), for
/// the recorder at its next call: never taken while the recorder is held.
static FREED: Mutex<Vec<(u64, usize)>> = Mutex::new(Vec::new());

#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
fn freed(key: usize, _bytes: u64) {
    if ON.load(Relaxed) {
        FREED.lock().unwrap_or_else(|e| e.into_inner()).push((crate::frame::current(), key));
    }
}

fn with(f: impl FnOnce(&mut Recorder<std::fs::File>)) {
    let mut g = REC.lock().unwrap_or_else(|e| e.into_inner());
    let Some(r) = g.as_mut() else { return };
    let gone = std::mem::take(&mut *FREED.lock().unwrap_or_else(|e| e.into_inner()));
    for (frame, key) in gone {
        r.freed(frame, key);
    }
    f(r);
    if r.stopped() {
        tracing::info!(bytes = r.written(), "pool trace: stopped (BAREMETAL_POOL_TRACE)");
        ON.store(false, Relaxed);
        *g = None;
    }
}

/// Opens the file at the first follow, when the pools' chunk is known.
fn open(chunk: u64) {
    let mut g = REC.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_some() {
        return;
    }
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let value = baremetal_core::switches::POOL_TRACE.value();
    let (asked, cap) = spec(&value);
    #[cfg(target_vendor = "apple")]
    let path = super::present_dump::dump_dir(&format!("{asked}-{secs}.bmpt"));
    #[cfg(not(target_vendor = "apple"))]
    let path = std::path::PathBuf::from(format!("{asked}-{secs}.bmpt"));
    let stream_pool = baremetal_core::pool_runs::stream_pool().map(|s| s.pool as u64);
    let header = Header { page: super::regions::PAGE, chunk, sweep_frames: super::use_marks::SWEEP_FRAMES as u32, stream_pool };
    let made = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::File::create(&path))
        .and_then(|file| Recorder::new(file, &header, cap));
    match made {
        Ok(r) => {
            tracing::info!(path = %path.display(), ?stream_pool, cap_mib = cap >> 20, "pool trace: writing (BAREMETAL_POOL_TRACE)");
            let mut r = r;
            for m in std::mem::take(&mut *EARLY.lock().unwrap_or_else(|e| e.into_inner())) {
                put_mapping(&mut r, m);
            }
            *g = Some(r);
            // Told by the backend as each buffer's last reference goes (`BufferEvent::Freed`).
            #[cfg(target_vendor = "apple")]
            let _ = baremetal_metal::metal::ON_POOL_BUFFER_FREED.set(freed);
        }
        Err(e) => {
            tracing::warn!(error = %e, path = %path.display(), "pool trace: not written (BAREMETAL_POOL_TRACE)");
            ON.store(false, Relaxed);
        }
    }
}

/// `follow::follow_pools`, with its inputs and the pool ranges its mapping changes gave recorded.
pub(crate) fn follow_pools(idle: &mut RunsIdle, runs: &mut Regions, inp: FollowInputs, opts: &FollowOpts) -> Vec<(usize, usize, usize)> {
    if !on() {
        return follow::follow_pools(idle, runs, &inp, opts);
    }
    open(inp.chunk);
    let (changed, pool_ranges) = (inp.changed, inp.pool_ranges);
    let (all, ranges) = (Cell::new(false), RefCell::new(Vec::new()));
    let changed = |since| {
        let c = changed(since);
        all.set(all.get() || c.is_none());
        c
    };
    let pool_ranges = |at, n| {
        let r = pool_ranges(at, n);
        ranges.borrow_mut().extend(r.iter().map(|&(pool, off, len)| (pool as u64, off, len)));
        r
    };
    let inp = FollowInputs { changed: &changed, pool_ranges: &pool_ranges, ..inp };
    let gone = follow::follow_pools(idle, runs, &inp, opts);
    let mapped = (!all.get()).then(|| ranges.take());
    with(|r| r.follow(&inp, mapped));
    gone
}

/// Where a sweep gathers what it found, when the trace is on.
pub(crate) fn marks() -> Option<Vec<Mark>> {
    on().then(Vec::new)
}

/// A sweep, what it found, and what was measured then (`measure`: Metal's allocation and the
/// spans' bytes): written, then the file catches up.
pub(crate) fn sweep(frame: u64, marks: Option<Vec<Mark>>, measure: impl FnOnce() -> (u64, u64)) {
    let Some(marks) = marks else { return };
    let (metal_allocated, spans) = measure();
    let sample = sample(metal_allocated, spans);
    sampled_now();
    with(|r| {
        r.sweep(frame, marks);
        r.frame(frame, sample);
        r.drain();
    });
}

/// Milliseconds since the trace's clock started when a frame was last sampled.
static SAMPLED_MS: AtomicU64 = AtomicU64::new(0);

fn clock_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1
}

fn sampled_now() {
    SAMPLED_MS.store(clock_ms(), Relaxed);
}

/// A frame sample at most once a second besides the sweeps' (the sweeps run only once shaders
/// look pages up, and the loading climbs before that): written, then the file catches up.
fn sample_due(measure: impl FnOnce() -> (u64, u64)) {
    let now = clock_ms();
    if now.saturating_sub(SAMPLED_MS.load(Relaxed)) < 1000 {
        return;
    }
    SAMPLED_MS.store(now, Relaxed);
    let (metal_allocated, spans) = measure();
    let sample = sample(metal_allocated, spans);
    with(|r| {
        r.frame(crate::frame::current(), sample);
        r.drain();
    });
}

fn sample(metal_allocated: u64, spans: u64) -> Sample {
    let mib = |b: u64| (b != u64::MAX).then(|| u32::try_from(b >> 20).unwrap_or(u32::MAX));
    #[cfg(target_vendor = "apple")]
    let (wired, footprint, (waiting, taken), metal_freed) = (
        baremetal_metal::memory_trace::wired_mib().map(|w| u32::try_from(w).unwrap_or(u32::MAX)),
        mib(baremetal_platform::mem::footprint() as u64),
        baremetal_metal::render_warm_held(),
        baremetal_metal::metal::POOL_BUFFERS_FREED.load(Relaxed),
    );
    #[cfg(not(target_vendor = "apple"))]
    let (wired, footprint, (waiting, taken), metal_freed) = (None, None, (0usize, 0usize), u64::MAX);
    Sample {
        wired_mib: wired,
        footprint_mib: footprint,
        metal_allocated_mib: mib(metal_allocated),
        texture_copies_mib: mib(COPIES[0].load(Relaxed)),
        texture_budget_counted_mib: mib(COPIES[1].load(Relaxed)),
        spans_mib: mib(spans),
        warm_waiting: Some(waiting as u32),
        warm_taken: Some(taken as u32),
        // What left Metal's allocation: buffers over title memory whose last reference went (with
        // or without release), not what release decided (`BufferEvent::Freed` has each).
        released_mib: mib(metal_freed),
        view_kept_mib: mib(RELEASE[1].load(Relaxed)),
    }
}

/// What release decided to let go of and what the entries it mirrored again keep, in bytes since
/// launch (`release_views`); the first is in the log's release line, the second in the samples.
static RELEASE: [AtomicU64; 2] = [AtomicU64::new(u64::MAX), AtomicU64::new(u64::MAX)];

pub(crate) fn release(freed: u64, kept: u64) {
    if on() {
        RELEASE[0].store(freed, Relaxed);
        RELEASE[1].store(kept, Relaxed);
    }
}

/// The texture copies' bytes and what the budget counts, as the title keeps to its budget.
pub(crate) fn textures(copies: u64, counted: u64) {
    if on() {
        COPIES[0].store(copies, Relaxed);
        COPIES[1].store(counted, Relaxed);
    }
}

pub(crate) fn ask(pool: usize, at: u64, size: u64, root: bool) {
    if on() {
        with(|r| r.ask(crate::frame::current(), pool, at, size, root, None));
    }
}

/// A mapping change of the title's, as the pool table hears of it: kept until the file opens, so
/// that a trace holds every mapping from the first.
enum Mapping {
    Map { frame: u64, title_at: u64, len: u64, pool: usize, offset: u64, gpu: bool },
    Unmap { frame: u64, title_at: u64, len: u64 },
}

/// Mapping changes heard before the file opened (at its first follow).
static EARLY: Mutex<Vec<Mapping>> = Mutex::new(Vec::new());

fn mapping(m: Mapping) {
    let mut g = REC.lock().unwrap_or_else(|e| e.into_inner());
    let Some(r) = g.as_mut() else {
        // At most a million (boot maps some thousands): past them the earliest are what counts.
        let mut early = EARLY.lock().unwrap_or_else(|e| e.into_inner());
        if early.len() < 1 << 20 {
            early.push(m);
        }
        return;
    };
    let early = std::mem::take(&mut *EARLY.lock().unwrap_or_else(|e| e.into_inner()));
    for m in early.into_iter().chain(std::iter::once(m)) {
        put_mapping(r, m);
    }
}

fn put_mapping(r: &mut Recorder<std::fs::File>, m: Mapping) {
    match m {
        Mapping::Map { frame, title_at, len, pool, offset, gpu } => r.map(frame, title_at, len, (Some(pool), offset), gpu),
        Mapping::Unmap { frame, title_at, len } => r.unmap(frame, title_at, len),
    }
}

/// The title mapped `[title_at, +len)` over pool `pool` from byte `offset` (any thread).
pub(crate) fn map(title_at: u64, len: u64, pool: usize, offset: u64) {
    if on() {
        // For the GPU unless the title made the range for the CPU only (`title_memory`; the pool table
        // hears only of mappings over pools, and a range the title said nothing of counts as the GPU's).
        let gpu = baremetal_core::title_memory::title_protection(title_at, len).and_then(|p| p.gpu) != Some(false);
        mapping(Mapping::Map { frame: crate::frame::current(), title_at, len, pool, offset, gpu });
    }
}

/// The title unmapped `[title_at, +len)` (any thread).
pub(crate) fn unmap(title_at: u64, len: u64) {
    if on() {
        mapping(Mapping::Unmap { frame: crate::frame::current(), title_at, len });
    }
}

/// Heap entry `entry` (its descriptor's address) got a view over `[offset, +len)` of `pool`, named
/// at `title_at`, over `buffer`; `again`: the entry had a view before.
pub(crate) fn view(entry: u64, title_at: u64, (pool, offset): (usize, u64), len: u64, writable: bool, again: bool, buffer: ViewBuffer) {
    if on() {
        with(|r| r.view(crate::frame::current(), entry, title_at, (pool, offset), len, writable, again, buffer));
    }
}

/// The buffer (its id) heap entry `entry`'s last view written is over: for a mirror kept to be used
/// again (`mirror_cache`), whose own descriptor does not say.
pub(crate) fn entry_buffer(entry: u64) -> Option<u64> {
    if !on() {
        return None;
    }
    let mut found = None;
    with(|r| found = r.entry_buffer(entry));
    found
}

/// The host wrote `[title_at, +len)` of title memory through `[offset, +len)` of `pool`.
pub(crate) fn write(title_at: u64, len: u64, (pool, offset): (usize, u64), source: WriteSource) {
    if on() {
        with(|r| r.write(crate::frame::current(), title_at, len, (pool, offset), source));
    }
}

/// The key a buffer goes by in the trace: its address, while the host holds it.
pub(crate) fn key_of<T>(buffer: &T) -> usize {
    std::ptr::from_ref(buffer).cast::<()>() as usize
}

/// A buffer over pool memory made ([`key_of`]) at byte `at` of pool `pool`.
pub(crate) fn made(key: usize, kind: BufferKind, bytes: u64, (pool, at): (usize, u64)) {
    if on() {
        with(|r| r.made(crate::frame::current(), key, kind, bytes, (pool, at)));
    }
}

/// The buffers a submission names, and a frame sample if one is due (`measure` as for [`sweep`]).
pub(crate) fn named(keys: impl IntoIterator<Item = usize>, measure: impl FnOnce() -> (u64, u64)) {
    if on() {
        with(|r| r.named(crate::frame::current(), keys));
        sample_due(measure);
    }
}

/// A buffer the host let go of.
pub(crate) fn released(key: usize) {
    if on() {
        with(|r| r.released(crate::frame::current(), key));
    }
}

#[cfg(test)]
mod tests {
    use super::{CAP, spec};

    #[test]
    fn the_value_is_a_file_and_maybe_a_cap() {
        assert_eq!(spec("logs/pool"), ("logs/pool", CAP));
        assert_eq!(spec(" logs/pool,cap=2048 "), ("logs/pool", 2048 << 20));
        assert_eq!(spec("logs/pool,cap=8"), ("logs/pool", CAP), "below 16 MiB: the default");
        assert_eq!(spec("logs/pool,cap=lots"), ("logs/pool", CAP));
    }
}
