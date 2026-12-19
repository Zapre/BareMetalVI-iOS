//! `BAREMETAL_METAL_RESIDENCY_SETS=pool-relief[:cap[:floor]]`: the pool's queue set as `pool`
//! gives it, and under memory pressure the pool buffers no submission named lately, whose work is
//! done, leave it (and join it again when a submission names them).
//!
//! The queue set got past the world-entry freeze (launches 1797653220 and 1797653570, after
//! launch 1797652699 hung without it): pool buffers wired once, not per submission. It also keeps
//! every pool buffer any submission ever named in the set, so their file pages stay in memory
//! (the title heaps 1,162 of 1,162 MiB in memory, against 143 of 1,162 without it). Under
//! pressure the system then takes back the GPU's own memory instead (phone wired 5,792 to 1,574
//! MB at a warning), Metal's allocations count in the footprint as they go, and the app ran out
//! (footprint 6,006 to 6,650 MB in 3 s). Launch 1797653570 held 4,383 MiB of runs of which 125 MiB
//! were marked in its last 64 frames. Here a pressure (a system warning, a GPU or allocator
//! failure, or the host running low, [`crate::pressure::running_low`]) takes the members idle for
//! [`IDLE_SUBMISSIONS`] out of the set first: their pages are the system's to take.
//!
//! A member leaves only once every command buffer of the submission that last named it is done:
//! those are made during that submission, so the work mark at the start of the next one lies above
//! them ([`Members::after`]). The encoders name a buffer that is not in the set themselves
//! (`gfx`, `is_resident`), and the next submission that names it puts it back in.

use std::collections::{HashMap, VecDeque};

/// Submissions a pool buffer goes unnamed before a pressure may take it out of the set (about
/// six frames at 40 a frame).
pub(crate) const IDLE_SUBMISSIONS: u64 = 256;
/// The window after a GPU out-of-memory failure or while the phone's wired memory is past its
/// ceiling: what is not named within about a frame goes.
pub(crate) const SHORT_IDLE_SUBMISSIONS: u64 = 32;
/// The least time between two reliefs while wired memory stays past its ceiling.
const WIRED_EVERY: std::time::Duration = std::time::Duration::from_secs(1);
/// The submissions whose start marks are kept.
const MARKS_KEPT: usize = 4096;

/// The pool set's members as relief sees them.
#[derive(Default)]
pub(crate) struct Members {
    /// Submissions so far (calls of the backend's `make_resident`).
    pub(crate) submissions: u64,
    /// By the address of the backend's buffer: the submission that last named it.
    seen: HashMap<usize, u64>,
    /// The work mark at the start of each recent submission, oldest first.
    marks: VecDeque<(u64, u64)>,
    /// The pressure count relief last acted on, the GPU failures it last saw, and when it last
    /// acted for wired memory.
    relieved: u32,
    gpu_seen: u32,
    wired_at: Option<std::time::Instant>,
}

impl Members {
    /// Submission `n` starts with work mark `mark`.
    pub(crate) fn begin(&mut self, mark: u64) -> u64 {
        self.submissions += 1;
        self.marks.push_back((self.submissions, mark));
        if self.marks.len() > MARKS_KEPT {
            self.marks.pop_front();
        }
        self.submissions
    }

    /// Submission `n` names the buffer at `key`.
    pub(crate) fn named(&mut self, key: usize, n: u64) {
        self.seen.insert(key, n);
    }

    /// The buffer at `key` is gone or left the set.
    pub(crate) fn gone(&mut self, key: usize) {
        self.seen.remove(&key);
    }

    /// A mark every command buffer of submission `n` lies below: the start of the first later
    /// submission kept (a later one than the next only if the next's is no longer kept, which is
    /// higher still). `None` while no later submission has started.
    fn after(&self, n: u64) -> Option<u64> {
        self.marks.iter().find(|&&(s, _)| s > n).map(|&(_, mark)| mark)
    }

    /// Whether pressure count `raised` is new since the last relief (and, if so, it is now the last).
    pub(crate) fn due(&mut self, raised: u32) -> bool {
        let due = raised != self.relieved;
        self.relieved = raised;
        due
    }

    /// The idle window a relief now uses, if one is due: [`SHORT_IDLE_SUBMISSIONS`] after a new
    /// GPU out-of-memory failure (`gpu`) or, at most every [`WIRED_EVERY`], while wired memory is
    /// past its ceiling (`wired_over`); [`IDLE_SUBMISSIONS`] for any other new pressure (`raised`).
    pub(crate) fn due_window(&mut self, raised: u32, gpu: u32, wired_over: bool, now: std::time::Instant) -> Option<u64> {
        let new = self.due(raised);
        if gpu != self.gpu_seen {
            self.gpu_seen = gpu;
            return Some(SHORT_IDLE_SUBMISSIONS);
        }
        if wired_over && self.wired_at.is_none_or(|t| now.duration_since(t) >= WIRED_EVERY) {
            self.wired_at = Some(now);
            return Some(SHORT_IDLE_SUBMISSIONS);
        }
        new.then_some(IDLE_SUBMISSIONS)
    }

    /// The members unnamed for `window` submissions whose last submission's work is `done`.
    pub(crate) fn idle(&self, window: u64, done: impl Fn(u64) -> bool) -> Vec<usize> {
        let now = self.submissions;
        let mut keys: Vec<usize> = self
            .seen
            .iter()
            .filter(|&(_, &n)| now.saturating_sub(n) >= window && self.after(n).is_some_and(&done))
            .map(|(&key, _)| key)
            .collect();
        keys.sort_unstable();
        keys
    }
}

pub(crate) static MEMBERS: std::sync::LazyLock<std::sync::Mutex<Members>> = std::sync::LazyLock::new(Default::default);

/// Whether relief keeps its members (the switch's value): set once, by `Metal::new`.
pub(crate) static ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `BAREMETAL_TEXTURE_WIRED_CEILING_MB` (the texture budget's own ceiling): bytes of the phone's
/// wired memory past which relief gives back (0: never). Unset: 8,192 MiB on a phone, off
/// elsewhere.
fn wired_ceiling(var: Option<&str>, phone: bool) -> u64 {
    match var.map(str::trim) {
        Some(v) => v.parse::<u64>().map_or(0, |mb| mb << 20),
        None if phone => 8192 << 20,
        None => 0,
    }
}

/// With relief on, the bytes of the phone's wired memory past the ceiling, read at most twice a
/// second; `None` when it is not past it (or relief is off).
#[cfg(target_vendor = "apple")]
pub(crate) fn wired_excess() -> Option<u64> {
    if !ON.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    static CEILING: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let ceiling = *CEILING.get_or_init(|| {
        wired_ceiling(baremetal_core::switches::TEXTURE_WIRED_CEILING_MB.var().ok().as_deref(), cfg!(target_os = "ios"))
    });
    if ceiling == 0 {
        return None;
    }
    static LAST: std::sync::Mutex<Option<(std::time::Instant, u64)>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let excess = match *last {
        Some((at, excess)) if at.elapsed() < std::time::Duration::from_millis(500) => excess,
        _ => {
            let excess = crate::memory_trace::wired_mib().map_or(0, |mib| (mib << 20).saturating_sub(ceiling));
            *last = Some((std::time::Instant::now(), excess));
            excess
        }
    };
    (excess > 0).then_some(excess)
}

#[cfg(not(target_vendor = "apple"))]
pub(crate) fn wired_excess() -> Option<u64> {
    None
}

/// A heap set's commit gave `count` members (`bytes`) to the passes for wired memory
/// ([`wired_excess`]), the set holding `before` bytes (Metal's count) when it began: one line a
/// pass, each with the set's MiB before and after and the phone's wired memory, so that a run
/// shows whether it gives back gigabytes. A pass that gave nothing says nothing. Past
/// [`SHED_LINES`] lines, one every ten seconds with the passes since.
pub(crate) fn note_shed(count: usize, bytes: u64, before: u64) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static LINES: AtomicU64 = AtomicU64::new(0);
    static SINCE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
    static SAID: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    if count == 0 {
        return;
    }
    SINCE[0].fetch_add(count as u64, Relaxed);
    SINCE[1].fetch_add(bytes, Relaxed);
    SINCE[2].fetch_add(1, Relaxed);
    if LINES.fetch_add(1, Relaxed) >= SHED_LINES {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if said.is_some_and(|t| t.elapsed().as_secs() < 10) {
            return;
        }
        *said = Some(std::time::Instant::now());
    }
    let (members, mib, passes) = (SINCE[0].swap(0, Relaxed), SINCE[1].swap(0, Relaxed) >> 20, SINCE[2].swap(0, Relaxed));
    #[cfg(target_vendor = "apple")]
    let wired = crate::memory_trace::wired_mib().map_or(-1, |w| w as i64);
    #[cfg(not(target_vendor = "apple"))]
    let wired = -1i64;
    tracing::info!(
        members,
        mib,
        passes,
        set_mb = format_args!("{} -> {}", before >> 20, before.saturating_sub(bytes) >> 20),
        phone_wired_mib = wired,
        excess_mib = wired_excess().unwrap_or(0) >> 20,
        "metal: pool set relief: the phone's wired memory is past its ceiling (BAREMETAL_TEXTURE_WIRED_CEILING_MB): a heap set gave its largest members to the passes and adds none"
    );
}

/// A heap commit that added nothing did not ask for residency (`gfx` `commit_heap`): counted, and
/// said once a minute.
pub(crate) fn note_request_skipped() {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static SKIPPED: AtomicU64 = AtomicU64::new(0);
    static SAID: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    SKIPPED.fetch_add(1, Relaxed);
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.is_some_and(|t| t.elapsed().as_secs() < 60) {
        return;
    }
    *said = Some(std::time::Instant::now());
    tracing::info!(skipped = SKIPPED.swap(0, Relaxed), "metal: pool set relief: heap commits that added nothing asked for no residency, in the last minute (BAREMETAL_METAL_RESIDENCY_SETS=pool-relief)");
}

/// Lines [`note_shed`] writes one a pass before it writes one every ten seconds.
const SHED_LINES: u64 = 512;

/// A pool buffer at `key` is dropped: it is no member any more.
pub(crate) fn dropped(key: usize) {
    if ON.load(std::sync::atomic::Ordering::Relaxed) {
        MEMBERS.lock().unwrap_or_else(|e| e.into_inner()).gone(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A member leaves once it went unnamed long enough and the work of the submission that last
    /// named it is done; never while that submission is the last one started.
    #[test]
    fn a_member_leaves_once_idle_and_its_last_work_is_done() {
        let mut m = Members::default();
        let first = m.begin(10);
        m.named(0xA0, first);
        m.named(0xB0, first);
        assert!(m.idle(IDLE_SUBMISSIONS, |_| true).is_empty(), "named just now");
        for i in 0..IDLE_SUBMISSIONS {
            let n = m.begin(20 + i);
            m.named(0xB0, n);
        }
        // 0xA0 was named in submission 1: its command buffers lie below submission 2's mark (20).
        assert_eq!(m.idle(IDLE_SUBMISSIONS, |mark| mark >= 20), vec![0xA0]);
        assert!(m.idle(IDLE_SUBMISSIONS, |mark| mark < 20).is_empty(), "its work is not done");
        m.gone(0xA0);
        assert!(m.idle(IDLE_SUBMISSIONS, |_| true).is_empty());
    }

    /// Without a later submission there is no mark for the last one: nothing of it leaves.
    #[test]
    fn the_last_submission_has_no_mark_yet() {
        let mut m = Members::default();
        let n = m.begin(5);
        m.named(0xC0, n);
        m.submissions += IDLE_SUBMISSIONS;
        assert!(m.idle(IDLE_SUBMISSIONS, |_| true).is_empty(), "no submission after it has started");
        assert_eq!(m.after(n), None);
    }

    /// A GPU out-of-memory failure, and wired memory past its ceiling at most once a second, use
    /// the short window; another new pressure the long one; nothing new, none.
    #[test]
    fn the_window_follows_what_pressed() {
        let mut m = Members::default();
        let t0 = std::time::Instant::now();
        assert_eq!(m.due_window(0, 0, false, t0), None);
        assert_eq!(m.due_window(1, 0, false, t0), Some(IDLE_SUBMISSIONS), "a warning");
        assert_eq!(m.due_window(1, 0, false, t0), None);
        assert_eq!(m.due_window(2, 1, false, t0), Some(SHORT_IDLE_SUBMISSIONS), "a GPU failure");
        assert_eq!(m.due_window(2, 1, true, t0), Some(SHORT_IDLE_SUBMISSIONS), "wired past the ceiling");
        assert_eq!(m.due_window(2, 1, true, t0 + std::time::Duration::from_millis(500)), None, "not twice in a second");
        assert_eq!(m.due_window(2, 1, true, t0 + std::time::Duration::from_secs(1)), Some(SHORT_IDLE_SUBMISSIONS));
        // The short window takes members named a few frames ago.
        let mut m = Members::default();
        let n = m.begin(1);
        m.named(0xD0, n);
        for i in 0..SHORT_IDLE_SUBMISSIONS {
            m.begin(2 + i);
        }
        assert_eq!(m.idle(SHORT_IDLE_SUBMISSIONS, |_| true), vec![0xD0]);
        assert!(m.idle(IDLE_SUBMISSIONS, |_| true).is_empty());
    }

    #[test]
    fn the_wired_ceiling_is_8_gib_on_a_phone_unless_set() {
        assert_eq!(wired_ceiling(None, true), 8192 << 20);
        assert_eq!(wired_ceiling(None, false), 0);
        assert_eq!(wired_ceiling(Some(" 7168 "), false), 7168 << 20);
        assert_eq!(wired_ceiling(Some("0"), true), 0);
        assert_eq!(wired_ceiling(Some("lots"), true), 0);
    }

    /// A pressure is acted on once.
    #[test]
    fn a_pressure_is_due_once() {
        let mut m = Members::default();
        assert!(!m.due(0));
        assert!(m.due(1));
        assert!(!m.due(1));
        assert!(m.due(3));
    }
}
