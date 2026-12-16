//! `BAREMETAL_POOL_RELEASE_GONE_RUNS`'s step 2 without the null view (`gone_runs`): an entry that
//! still names a gone run's buffer is mirrored again over the runs there are now, and a buffer goes
//! only once no entry of the title's names it. The null view was what a shader that takes an entry
//! at a heap index it computes (no table the host sees names it) read until something mirrored the
//! entry again: zeros where the title had a buffer (the reason the switch was off on the phone). The
//! decisions and the counts here are plain, for a test on any host.

/// Of the buffers step 2 had (`items`), those no entry names any more after the mirroring (they
/// go to step 3) and those an entry still names (its mirror failed, or a path wrote the buffer into
/// it again: they wait anew). A buffer an entry names never goes.
pub(super) fn split_named<T>(items: Vec<T>, still_named: impl Fn(&T) -> bool) -> (Vec<T>, Vec<T>) {
    items.into_iter().partition(|t| !still_named(t))
}

/// What release let go of, and what the entries it mirrored again keep, in bytes since launch; and
/// when that was last said.
#[derive(Default)]
pub(super) struct Tally {
    pub freed: u64,
    pub kept: u64,
    said: Option<(std::time::Instant, u64, u64, u64)>,
    /// Buffers an entry still named after the mirroring, since the last warning: how many, their
    /// bytes, the mirrors that failed, and the rounds with any in all.
    stuck: (usize, u64, usize),
    stuck_rounds: u64,
    warned: Option<std::time::Instant>,
}

impl Tally {
    /// Step 2 let go of `freed` bytes of buffers, and the mirroring made runs of `kept` bytes.
    pub fn note(&mut self, freed: u64, kept: u64) {
        self.freed += freed;
        self.kept += kept;
    }

    /// A round of step 2 where `n` buffers of `bytes` an entry still named wait anew, and `failed`
    /// mirrors wrote no view (an error, or a record that is no view the host makes).
    pub fn stuck(&mut self, n: usize, bytes: u64, failed: usize) {
        if n == 0 && failed == 0 {
            return;
        }
        self.stuck = (self.stuck.0 + n, self.stuck.1 + bytes, self.stuck.2 + failed);
        self.stuck_rounds += 1;
    }

    /// The warning to give now, at most once a second, about what waited since the last one.
    pub fn warning(&mut self, now: std::time::Instant) -> Option<String> {
        if self.stuck == (0, 0, 0) || self.warned.is_some_and(|at| now.duration_since(at).as_millis() < 1000) {
            return None;
        }
        self.warned = Some(now);
        let (n, bytes, failed) = std::mem::take(&mut self.stuck);
        Some(format!(
            "release: {n} buffers ({} MiB) still named by an entry after mirroring again wait anew; {failed} mirrors wrote no view; in all {} rounds",
            bytes >> 20,
            self.stuck_rounds
        ))
    }

    /// The line to say now, at most once a second and only after a change: what release let go of
    /// and what the views keep since the last line, beside what left Metal's allocation meanwhile
    /// (`metal`: the bytes of title-memory buffers whose last reference went, since launch; a
    /// buffer something still holds shows as freed here and not there), and in all.
    pub fn line(&mut self, now: std::time::Instant, metal: u64) -> Option<String> {
        let (at, freed, kept, gone) = self.said.unwrap_or((now, 0, 0, metal));
        if (freed, kept) == (self.freed, self.kept) || self.said.is_some() && now.duration_since(at).as_millis() < 1000 {
            return None;
        }
        self.said = Some((now, self.freed, self.kept, metal));
        let mib = |b: u64| b >> 20;
        Some(format!(
            "release: freed {} MiB, Metal let go of {} MiB, kept by views {} MiB (in all freed {} MiB, kept by views {} MiB)",
            mib(self.freed - freed),
            mib(metal.saturating_sub(gone)),
            mib(self.kept - kept),
            mib(self.freed),
            mib(self.kept)
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A buffer an entry still names after the mirroring waits; the others go.
    #[test]
    fn a_buffer_an_entry_still_names_never_goes() {
        let (go, wait) = split_named(vec![1, 2, 3, 4], |&b| b == 2 || b == 4);
        assert_eq!((go, wait), (vec![1, 3], vec![2, 4]));
        let (go, wait) = split_named(vec![1, 2], |_| true);
        assert!(go.is_empty() && wait == [1, 2], "a mirror that failed everywhere lets nothing go");
        let (go, wait) = split_named(Vec::<u32>::new(), |_| false);
        assert!(go.is_empty() && wait.is_empty());
    }

    /// The line says what changed since the last one, at most once a second.
    #[test]
    fn the_line_comes_once_a_second_with_what_changed() {
        let mut t = Tally::default();
        let t0 = Instant::now();
        assert_eq!(t.line(t0, 0), None, "nothing yet");
        t.note(64 << 20, 4 << 20);
        let first = t.line(t0, 10 << 20).expect("a first line at once");
        assert!(first.starts_with("release: freed 64 MiB, Metal let go of 0 MiB, kept by views 4 MiB"), "{first}");
        t.note(32 << 20, 0);
        assert_eq!(t.line(t0 + Duration::from_millis(500), 20 << 20), None, "not twice in a second");
        // Metal let go of 90 MiB since the first line: the 96 released, less what is still held.
        let second = t.line(t0 + Duration::from_millis(1500), 100 << 20).expect("a second later");
        assert!(second.contains("freed 32 MiB, Metal let go of 90 MiB, kept by views 0 MiB (in all freed 96 MiB, kept by views 4 MiB)"), "{second}");
        assert_eq!(t.line(t0 + Duration::from_secs(5), 100 << 20), None, "no change, no line");
    }

    /// Buffers that wait anew are warned of, at most once a second, with what waited since.
    #[test]
    fn buffers_that_wait_anew_are_warned_of() {
        let mut t = Tally::default();
        let t0 = Instant::now();
        t.stuck(0, 0, 0);
        assert_eq!(t.warning(t0), None, "nothing waited");
        t.stuck(2, 8 << 20, 1);
        t.stuck(1, 4 << 20, 0);
        let w = t.warning(t0).expect("at once");
        assert_eq!(w, "release: 3 buffers (12 MiB) still named by an entry after mirroring again wait anew; 1 mirrors wrote no view; in all 2 rounds");
        t.stuck(1, 1 << 20, 0);
        assert_eq!(t.warning(t0 + Duration::from_millis(300)), None, "not twice in a second");
        let w = t.warning(t0 + Duration::from_secs(2)).expect("later");
        assert!(w.starts_with("release: 1 buffers (1 MiB)") && w.ends_with("in all 3 rounds"), "{w}");
        assert_eq!(t.warning(t0 + Duration::from_secs(9)), None, "nothing since");
    }
}
