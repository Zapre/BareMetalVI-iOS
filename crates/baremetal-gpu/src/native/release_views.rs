//! `BAREMETAL_POOL_RELEASE_GONE_RUNS`'s step 2 (`gone_runs`): a gone run's buffer goes only once no
//! entry of the title's names it; one an entry names waits, round after round, until the title writes
//! that entry's record again. The host writes no entry for it: the null view had a shader that takes
//! an entry at a heap index it computes read zeros, and mirroring the entry again over the runs there
//! were had work committed before the rewrite follow a buffer its pass had not named (a GPU address
//! fault, build 202612162237). The decision and the counts are plain here, for a test on any host.

/// Of the buffers step 2 had (`items`), those no entry names (they go to step 3) and those an entry
/// names (they wait anew), as `named` says of each in turn (`gone_runs`'s one look at every heap for
/// all of them). A buffer an entry names never goes.
pub(super) fn split_named<T>(items: Vec<T>, named: &[bool]) -> (Vec<T>, Vec<T>) {
    assert_eq!(items.len(), named.len(), "one answer a buffer");
    let (mut go, mut wait) = (Vec::new(), Vec::new());
    for (item, &n) in items.into_iter().zip(named) {
        if n { wait.push(item) } else { go.push(item) }
    }
    (go, wait)
}

/// When entries that name buffers release holds may be mirrored again over the runs there are now
/// (the safe form of e71659d1's step 2): only where no committed work can read them. On the phone a
/// pass makes resident the allocations its entries name as it is encoded, so work in flight that
/// read a rewritten entry would follow a buffer it never named (build 202612162237's address
/// fault).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rewrite {
    /// All work submitted so far has finished: rewrite now, before this submission is prepared.
    Now,
    /// Work is in flight: not now.
    Later,
    /// Work has been in flight at every look for `held_for` while release holds much: wait here, at
    /// the start of a submission, for the GPU to finish what it has, then rewrite.
    WaitFirst,
}

/// The rule, at the start of a submission: `idle`, all work submitted so far has finished; `held`,
/// the bytes release holds for entries that name them; `held_for`, how long rewrites have waited;
/// past `most` bytes held for `patience`, the GPU is waited for once.
pub(crate) fn rewrite_when(idle: bool, held: u64, held_for: std::time::Duration, (most, patience): (u64, std::time::Duration)) -> Rewrite {
    if idle {
        Rewrite::Now
    } else if held >= most && held_for >= patience {
        Rewrite::WaitFirst
    } else {
        Rewrite::Later
    }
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
    /// `BAREMETAL_POOL_RELEASE_REWRITE`, since launch: the entries mirrored again with no work in
    /// flight, the buffers that freed, and the rounds that would have waited for the GPU first.
    pub rewrites: (u64, u64, u64),
}

impl Tally {
    /// Step 2 let go of `freed` bytes of buffers, and the mirroring made runs of `kept` bytes.
    pub fn note(&mut self, freed: u64, kept: u64) {
        self.freed += freed;
        self.kept += kept;
    }

    /// A round mirrored `entries` entries again and `buffers` buffers no entry names any more go on.
    pub fn rewrote(&mut self, entries: usize, buffers: usize) {
        self.rewrites.0 += entries as u64;
        self.rewrites.1 += buffers as u64;
    }

    /// A round found work in flight for long enough, with enough held, to wait for the GPU first.
    pub fn would_wait(&mut self) {
        self.rewrites.2 += 1;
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
            "release: {n} buffers ({} MiB) an entry of the title's still names wait on until the title writes it again{}; in all {} rounds",
            bytes >> 20,
            if failed > 0 { format!("; {failed} mirrors wrote no view") } else { String::new() },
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
        let rewrites = match self.rewrites {
            (0, 0, 0) => String::new(),
            (entries, buffers, waits) => format!("; {entries} entries mirrored again with no work in flight freed {buffers} buffers, {waits} rounds found work in flight too long"),
        };
        Some(format!(
            "release: freed {} MiB, Metal let go of {} MiB, kept by views {} MiB (in all freed {} MiB, kept by views {} MiB{rewrites})",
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

    /// [`split_named`] with each buffer's answer from `still_named`.
    fn split<T>(items: Vec<T>, still_named: impl Fn(&T) -> bool) -> (Vec<T>, Vec<T>) {
        let named: Vec<bool> = items.iter().map(still_named).collect();
        split_named(items, &named)
    }

    /// A buffer an entry still names after the mirroring waits; the others go.
    #[test]
    fn a_buffer_an_entry_still_names_never_goes() {
        let (go, wait) = split(vec![1, 2, 3, 4], |&b| b == 2 || b == 4);
        assert_eq!((go, wait), (vec![1, 3], vec![2, 4]));
        let (go, wait) = split(vec![1, 2], |_| true);
        assert!(go.is_empty() && wait == [1, 2], "a mirror that failed everywhere lets nothing go");
        let (go, wait) = split(Vec::<u32>::new(), |_| false);
        assert!(go.is_empty() && wait.is_empty());
    }

    /// Whether any entry of a heap's table names `buf` as the GPU will read it: what each entry's
    /// descriptor names now (`table`, the backend's: `DescriptorBackend::entries_naming`), whatever the
    /// title's record there says. An entry whose record the host could not make a view of (a resource
    /// not registered yet, an unknown kind) keeps the descriptor it had, and so still names its buffer.
    fn table_names<T: PartialEq>(table: &[Option<T>], buf: &T) -> bool {
        table.iter().any(|e| e.as_ref() == Some(buf))
    }

    /// An entry whose title record names nothing the host can make (unregistered, unknown) but whose
    /// descriptor still names buffer 7 keeps 7 waiting: the GPU reads the descriptor, not the record.
    #[test]
    fn a_buffer_a_kept_descriptor_names_waits_whatever_the_record_says() {
        // The title's records: 0 names 7 no more (unknown), 1 names 9. The table as the GPU reads it:
        // 0 still shows 7, 1 shows 9.
        let records: [Option<u32>; 2] = [None, Some(9)];
        let table: [Option<u32>; 2] = [Some(7), Some(9)];
        assert!(!records.contains(&Some(7)), "by the records alone 7 would go");
        let (go, wait) = split(vec![7u32, 8], |b| table_names(&table, b));
        assert_eq!((go, wait), (vec![8], vec![7]));
    }

    /// Entries are written again only where no committed work can read them: at once when the GPU has
    /// finished all it was given; with work always in flight, only after waiting for it, and only once
    /// enough is held for long enough.
    #[test]
    fn entries_are_rewritten_only_with_no_work_in_flight() {
        use std::time::Duration;
        let limit = (512 << 20, Duration::from_secs(5));
        assert_eq!(rewrite_when(true, 0, Duration::ZERO, limit), Rewrite::Now);
        assert_eq!(rewrite_when(true, 4 << 30, Duration::from_secs(60), limit), Rewrite::Now);
        assert_eq!(rewrite_when(false, 4 << 30, Duration::from_secs(1), limit), Rewrite::Later, "not yet waited long");
        assert_eq!(rewrite_when(false, 100 << 20, Duration::from_secs(60), limit), Rewrite::Later, "too little held to stall for");
        assert_eq!(rewrite_when(false, 4 << 30, Duration::from_secs(6), limit), Rewrite::WaitFirst);
    }

    /// A buffer an entry names waits round after round, whatever else goes, and goes in the first
    /// round after the title wrote that entry again (no entry names it then).
    #[test]
    fn a_named_buffer_waits_until_the_title_writes_its_entry_again() {
        let named = std::cell::Cell::new(true);
        let mut waiting = vec![7u32];
        for _ in 0..30 {
            let (go, wait) = split(waiting, |&b| b == 7 && named.get());
            assert!(go.is_empty(), "never while named");
            waiting = wait;
        }
        named.set(false);
        let (go, wait) = split(waiting, |&b| b == 7 && named.get());
        assert_eq!((go, wait), (vec![7], vec![]));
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
        assert_eq!(w, "release: 3 buffers (12 MiB) an entry of the title's still names wait on until the title writes it again; 1 mirrors wrote no view; in all 2 rounds");
        t.stuck(1, 1 << 20, 0);
        assert_eq!(t.warning(t0 + Duration::from_millis(300)), None, "not twice in a second");
        let w = t.warning(t0 + Duration::from_secs(2)).expect("later");
        assert_eq!(w, "release: 1 buffers (1 MiB) an entry of the title's still names wait on until the title writes it again; in all 3 rounds");
        assert_eq!(t.warning(t0 + Duration::from_secs(9)), None, "nothing since");
    }
}
