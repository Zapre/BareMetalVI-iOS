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
    said: Option<(std::time::Instant, u64, u64)>,
}

impl Tally {
    /// Step 2 let go of `freed` bytes of buffers, and the mirroring made runs of `kept` bytes.
    pub fn note(&mut self, freed: u64, kept: u64) {
        self.freed += freed;
        self.kept += kept;
    }

    /// The line to say now, at most once a second and only after a change: what went and what the
    /// views keep since the last line, and in all.
    pub fn line(&mut self, now: std::time::Instant) -> Option<String> {
        let (at, freed, kept) = self.said.unwrap_or((now, 0, 0));
        if (freed, kept) == (self.freed, self.kept) || self.said.is_some() && now.duration_since(at).as_millis() < 1000 {
            return None;
        }
        self.said = Some((now, self.freed, self.kept));
        let mib = |b: u64| b >> 20;
        Some(format!(
            "release: freed {} MiB, kept by views {} MiB (in all freed {} MiB, kept by views {} MiB)",
            mib(self.freed - freed),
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
        assert_eq!(t.line(t0), None, "nothing yet");
        t.note(64 << 20, 4 << 20);
        let first = t.line(t0).expect("a first line at once");
        assert!(first.starts_with("release: freed 64 MiB, kept by views 4 MiB"), "{first}");
        t.note(32 << 20, 0);
        assert_eq!(t.line(t0 + Duration::from_millis(500)), None, "not twice in a second");
        let second = t.line(t0 + Duration::from_millis(1500)).expect("a second later");
        assert!(second.contains("freed 32 MiB, kept by views 0 MiB (in all freed 96 MiB, kept by views 4 MiB)"), "{second}");
        assert_eq!(t.line(t0 + Duration::from_secs(5)), None, "no change, no line");
    }
}
