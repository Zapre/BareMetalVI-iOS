//! Where the time of the title's reads goes, for the line `dstorage: last` (`BAREMETAL_TRACE_PLACE`).
//!
//! A read the title enqueues waits three times before it is in the title's memory: until the queue is submitted
//! (the title submits once a frame, and a read into its physical pages is held for that), then until a worker
//! takes it, then while the worker runs it. Of the last, the worker's own processor time for the read says how
//! much was work; the rest it waited for a core or for the disk. Summed for every line, with how many reads the
//! title enqueued and how often it submitted, they tell which link is tight when a place comes in late: the title
//! asks for little (few reads, short waits), the reads wait in the queue (a long wait for a start), or the workers
//! stand without a core (long runs with little processor time).
//!
//! The sums are kept under the scheduler's lock, which every step takes anyway. With the switch off no clock is
//! read and the line is as before.

/// When a read was enqueued and when it went to the workers, in nanoseconds of [`Waits::now`]; 0: not noted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Stamps {
    enqueued: u64,
    submitted: u64,
}

/// Who submitted a queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum By {
    /// The title's Submit.
    Title,
    /// The queue itself, half full: reads into physical pages stay for the title's Submit.
    HalfFull,
    /// The queue itself, full of reads held for a Submit the title cannot make while it waits for room.
    Full,
}

/// The sums since the last line.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Waits {
    on: bool,
    enqueued: u64,
    submits: [u64; 3],
    /// Reads that went to the workers, and the time they had waited for that since their enqueue.
    submitted: u64,
    to_submit_ns: u64,
    /// Reads a worker took, and the time they had waited for that since they were submitted.
    started: u64,
    to_start_ns: u64,
    /// Reads that ended, the time from their start, and the worker's own processor time in it.
    finished: u64,
    running_ns: u64,
    cpu_ns: u64,
    /// Enqueues that waited for room in a full queue, and for how long.
    full: u64,
    room_ns: u64,
}

impl Waits {
    pub(crate) fn new(on: bool) -> Waits {
        Waits { on, ..Waits::default() }
    }

    pub(crate) fn on(&self) -> bool {
        self.on
    }

    /// The time now for the stamps, never 0; 0 with the switch off.
    pub(crate) fn now(&self) -> u64 {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        if !self.on {
            return 0;
        }
        START.get_or_init(std::time::Instant::now).elapsed().as_nanos() as u64 + 1
    }

    /// The title enqueued a read at `now`, after it had waited `room_ns` for room in a full queue.
    pub(crate) fn enqueue(&mut self, now: u64, room_ns: u64) -> Stamps {
        if !self.on {
            return Stamps::default();
        }
        self.enqueued += 1;
        if room_ns != 0 {
            self.full += 1;
            self.room_ns += room_ns;
        }
        Stamps { enqueued: now, submitted: 0 }
    }

    /// A queue was submitted.
    pub(crate) fn submit(&mut self, by: By) {
        self.submits[by as usize] += u64::from(self.on);
    }

    /// The read with `stamps` goes to the workers at `now`.
    pub(crate) fn submitted(&mut self, stamps: &mut Stamps, now: u64) {
        if self.on && stamps.enqueued != 0 {
            stamps.submitted = now;
            self.submitted += 1;
            self.to_submit_ns += now.saturating_sub(stamps.enqueued);
        }
    }

    /// A worker takes the read with `stamps` at `now`.
    pub(crate) fn started(&mut self, stamps: Stamps, now: u64) {
        if self.on && stamps.submitted != 0 {
            self.started += 1;
            self.to_start_ns += now.saturating_sub(stamps.submitted);
        }
    }

    /// A read ended `running_ns` after a worker took it, of which the worker had a processor for `cpu_ns`.
    pub(crate) fn finished(&mut self, running_ns: u64, cpu_ns: u64) {
        if self.on {
            self.finished += 1;
            self.running_ns += running_ns;
            self.cpu_ns += cpu_ns.min(running_ns);
        }
    }

    /// The sums for a line, in the order of [`Said`]; they start again.
    pub(crate) fn take(&mut self) -> Said {
        let was = std::mem::replace(self, Waits::new(self.on));
        let ms = |ns: u64| ns / 1_000_000;
        Said {
            enqueued: was.enqueued,
            title_submits: was.submits[By::Title as usize],
            half_full_submits: was.submits[By::HalfFull as usize],
            full_submits: was.submits[By::Full as usize],
            submitted: was.submitted,
            enqueue_to_submit_ms: ms(was.to_submit_ns),
            started: was.started,
            submit_to_start_ms: ms(was.to_start_ns),
            finished: was.finished,
            start_to_finish_ms: ms(was.running_ns),
            worker_cpu_ms: ms(was.cpu_ns),
            waited_for_room: was.full,
            room_ms: ms(was.room_ns),
        }
    }
}

/// What a line says of the reads since the last: counts, and waits summed over the reads, in milliseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Said {
    pub enqueued: u64,
    pub title_submits: u64,
    pub half_full_submits: u64,
    pub full_submits: u64,
    pub submitted: u64,
    pub enqueue_to_submit_ms: u64,
    pub started: u64,
    pub submit_to_start_ms: u64,
    pub finished: u64,
    pub start_to_finish_ms: u64,
    pub worker_cpu_ms: u64,
    pub waited_for_room: u64,
    pub room_ms: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    /// Three reads of one frame: enqueued one after the other, submitted together by the title, started as the
    /// workers come free, and run with more or less of a processor.
    #[test]
    fn the_waits_of_a_read_are_summed_where_they_end() {
        let mut waits = Waits::new(true);
        let mut reads = [waits.enqueue(10 * MS, 0), waits.enqueue(12 * MS, 0), waits.enqueue(15 * MS, 3 * MS)];
        waits.submit(By::HalfFull);
        // The queue's own submit leaves the third, a read into physical pages, for the title's.
        for read in &mut reads[..2] {
            waits.submitted(read, 20 * MS);
        }
        waits.submit(By::Title);
        waits.submitted(&mut reads[2], 260 * MS);
        waits.started(reads[0], 21 * MS);
        waits.started(reads[1], 50 * MS);
        waits.started(reads[2], 261 * MS);
        waits.finished(30 * MS, 4 * MS);
        waits.finished(6 * MS, 5 * MS);
        // A clock that says more than the read took does not count for more.
        waits.finished(2 * MS, 9 * MS);
        let said = waits.take();
        assert_eq!(
            said,
            Said {
                enqueued: 3,
                title_submits: 1,
                half_full_submits: 1,
                full_submits: 0,
                submitted: 3,
                enqueue_to_submit_ms: 10 + 8 + 245,
                started: 3,
                submit_to_start_ms: 1 + 30 + 1,
                finished: 3,
                start_to_finish_ms: 38,
                worker_cpu_ms: 4 + 5 + 2,
                waited_for_room: 1,
                room_ms: 3,
            }
        );
        // The next line starts from nothing, and the switch stays on.
        assert_eq!(waits.take(), Said::default());
        assert!(waits.on() && waits.now() != 0);
        waits.submit(By::Full);
        assert_eq!(waits.take().full_submits, 1);
    }

    /// A read enqueued before a line and ended after it counts in each line with the wait that ended there.
    #[test]
    fn a_read_counts_in_the_line_its_wait_ends_in() {
        let mut waits = Waits::new(true);
        let mut read = waits.enqueue(MS, 0);
        assert_eq!(waits.take(), Said { enqueued: 1, ..Said::default() });
        waits.submitted(&mut read, 101 * MS);
        assert_eq!(waits.take(), Said { submitted: 1, enqueue_to_submit_ms: 100, ..Said::default() });
        waits.started(read, 151 * MS);
        waits.finished(7 * MS, 7 * MS);
        assert_eq!(waits.take(), Said { started: 1, submit_to_start_ms: 50, finished: 1, start_to_finish_ms: 7, worker_cpu_ms: 7, ..Said::default() });
    }

    /// Off: no clock is read, no read is stamped, nothing is summed.
    #[test]
    fn off_nothing_is_noted() {
        let mut waits = Waits::new(false);
        assert_eq!(waits.now(), 0);
        let mut read = waits.enqueue(5, 7);
        assert_eq!(read, Stamps::default());
        for by in [By::Title, By::HalfFull, By::Full] {
            waits.submit(by);
        }
        waits.submitted(&mut read, 9);
        waits.started(read, 11);
        waits.finished(13, 13);
        assert_eq!(waits, Waits::new(false));
        assert_eq!(waits.take(), Said::default());
        // A read stamped by nobody (a test's, or one enqueued before the switch was read) adds no wait.
        let mut on = Waits::new(true);
        let mut unstamped = Stamps::default();
        on.submitted(&mut unstamped, 9 * MS);
        on.started(unstamped, 11 * MS);
        assert_eq!(on.take(), Said::default());
    }
}
