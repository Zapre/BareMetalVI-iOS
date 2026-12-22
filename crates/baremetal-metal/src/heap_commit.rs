//! The stall watchdog needs to see a heap commit even if it never returns.
//! Never ask Metal for anything here. Only the reporter walks slots or formats text.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::SeqCst};
use std::time::Instant;

#[derive(Default)]
struct Slot {
    version: AtomicU64,
    started: AtomicU64,
    gone_run: AtomicBool,
    adds: AtomicU64,
    removes: AtomicU64,
    held: AtomicU64,
    known: AtomicBool,
}

#[derive(Default)]
struct Active {
    used: AtomicU32,
    slots: [Slot; 32],
}

#[must_use]
pub(crate) struct Guard<'a>(Option<(&'a Active, usize)>);

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        if let Some((active, i)) = self.0 {
            active.slots[i].version.fetch_add(1, SeqCst); // even: no longer published
            active.used.fetch_and(!(1 << i), SeqCst);
        }
    }
}

impl Active {
    fn enter(&self, ms: u64, gone: bool, adds: u64, removes: u64, held: Option<u64>) -> Guard<'_> {
        // A title bind can overlap submission. Claim the lowest free bit in
        // one word. If all slots are in use, leave the older calls visible.
        let Ok(old) = self.used.fetch_update(SeqCst, SeqCst, |bits| {
            bits.checked_add(1).map(|next| bits | next)
        }) else {
            return Guard(None);
        };
        let i = old.trailing_ones() as usize;
        let s = &self.slots[i];
        s.started.store(ms, SeqCst);
        s.gone_run.store(gone, SeqCst);
        s.adds.store(adds, SeqCst);
        s.removes.store(removes, SeqCst);
        s.held.store(held.unwrap_or_default(), SeqCst);
        s.known.store(held.is_some(), SeqCst);
        s.version.fetch_add(1, SeqCst); // odd: all fields published
        Guard(Some((self, i)))
    }

    fn report(&self, ms: u64, line: &mut dyn FnMut(&str)) {
        for s in &self.slots {
            let before = s.version.load(SeqCst);
            if before & 1 == 0 {
                continue;
            }
            let age = ms.saturating_sub(s.started.load(SeqCst));
            let cause = if s.gone_run.load(SeqCst) { "gone_run" } else { "normal" };
            let adds = s.adds.load(SeqCst);
            let removes = s.removes.load(SeqCst);
            let held = s.known.load(SeqCst).then(|| s.held.load(SeqCst));
            // Skip a call that ended or whose slot was reused during the
            // snapshot. No retry or wait for the thread inside the driver.
            if s.version.load(SeqCst) == before {
                let held = held.map_or_else(|| "unknown".to_owned(), |n| n.to_string());
                line(&format!("cause={cause} adds={adds} removes={removes} held_bytes={held} age_ms={age}"));
            }
        }
    }
}

static CALLS: OnceLock<(Instant, Active)> = OnceLock::new();

/// Initialize at Metal startup. Both hot paths use only a nonblocking lookup.
pub(crate) fn reporter() -> fn(&mut dyn FnMut(&str)) {
    CALLS.get_or_init(|| (Instant::now(), Active::default()));
    |line| {
        if let Some((start, active)) = CALLS.get() {
            active.report(start.elapsed().as_millis() as u64, line);
        }
    }
}

pub(crate) fn begin(gone_run: bool, adds: u64, removes: u64, held_bytes: Option<u64>) -> Guard<'static> {
    let Some((start, active)) = CALLS.get() else { return Guard(None) };
    active.enter(start.elapsed().as_millis() as u64, gone_run, adds, removes, held_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(a: &Active, now: u64) -> Vec<String> {
        let mut out = Vec::new();
        a.report(now, &mut |s| out.push(s.to_owned()));
        out
    }

    #[test]
    fn only_the_guarded_call_appears() {
        let report = reporter();
        let guard = begin(true, 0, 57, Some(4_715_446_272));
        // Other Metal tests may be submitting concurrently.
        let visible = || {
            let mut found = false;
            report(&mut |s| {
                found |= s.starts_with("cause=gone_run adds=0 removes=57 held_bytes=4715446272 age_ms=");
            });
            found
        };
        assert!(visible());
        drop(guard);
        assert!(!visible());
    }

    #[test]
    fn the_watchdog_can_read_a_commit_before_the_submit_thread_returns() {
        let a = Active::default();
        let submit = a.enter(55, true, 0, 42, None);
        let got = std::thread::scope(|scope| scope.spawn(|| lines(&a, 30055)).join().unwrap());
        assert_eq!(got, ["cause=gone_run adds=0 removes=42 held_bytes=unknown age_ms=30000"]);
        drop(submit);
        assert!(lines(&a, 30056).is_empty());
    }

    #[test]
    fn overlapping_commits_survive_slot_reuse_and_report_their_own_age() {
        let a = Active::default();
        let first = a.enter(4, false, 7, 3, None);
        let _second = a.enter(9, true, 0, 80, Some(100));
        let gone = "cause=gone_run adds=0 removes=80 held_bytes=100 age_ms=30000";
        assert_eq!(lines(&a, 30009), ["cause=normal adds=7 removes=3 held_bytes=unknown age_ms=30005", gone]);
        drop(first);
        let _third = a.enter(30009, false, 1, 2, Some(0));
        assert_eq!(lines(&a, 30009), ["cause=normal adds=1 removes=2 held_bytes=0 age_ms=0", gone]);
    }

    #[test]
    fn a_full_report_never_overwrites_an_older_blocked_commit() {
        let a = Active::default();
        let guards: Vec<_> = (0..32).map(|i| a.enter(1, false, i, 2, None)).collect();
        let before = lines(&a, 20);
        assert_eq!(before.len(), 32);
        drop(a.enter(10, true, 0, 1, None));
        assert_eq!(lines(&a, 20), before);
        drop(guards);
        assert!(lines(&a, 30).is_empty());
    }
}
