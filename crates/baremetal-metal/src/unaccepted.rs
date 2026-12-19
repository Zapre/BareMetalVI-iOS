//! Command buffers the kernel has not accepted.
//!
//! A command buffer Metal has committed but never scheduled, with everything it waits for from
//! other work already signalled, is still in the kernel's submission: the GPU has not seen it.
//! Phone launch 1797605634 stood at world entry with two of them for 32 s while Metal's submit
//! thread sat in `IOGPUCommandQueueSubmitCommandBuffers` and title threads in page faults (the
//! phone at about 100 MiB free; the title's pools file-backed). Every hung world entry of that
//! day had a thread in such a kernel call, and none of the boots that ran.
//!
//! `gfx::recover_lost` paid those two as lost on age. That released the queues held behind them,
//! and the timer, which runs held work under the title lock, ran it into the same stuck kernel
//! and title-memory paths and did not come back: the title lock stayed taken for the rest of the
//! run. So such a command buffer is not paid on age and does not count for the stall rule
//! (`crate::stalled`). It is said once, and the title waits for it as it waits for a slow GPU.
//!
//! On the phone the GPU's watchdog fails a command buffer that waits on the GPU for an event after
//! about 5 s (launch 1797400734). So an event wait does not keep a command buffer from being
//! scheduled there, and one unscheduled for longer is not on the GPU. The waits are checked all
//! the same: one that waits for an event not yet signalled, or comes after such a one on its
//! queue, is judged as before.

use std::time::Duration;

/// One command buffer in flight, as [`judge`] sees it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Seen {
    pub(crate) queue: usize,
    pub(crate) age: Duration,
    /// Metal scheduled it, or a later command buffer of its queue has been reported on.
    pub(crate) scheduled: bool,
    /// Every event it waits for from other command buffers or the CPU is at its value.
    pub(crate) waits_met: bool,
    /// Committed before a command buffer Metal failed on its queue, long enough ago.
    pub(crate) behind_failure: bool,
}

/// What the recovery does with a command buffer in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Nothing yet.
    Keep,
    /// Lost: what it owes is paid on the CPU.
    Pay,
    /// Not accepted by the kernel: never paid on age, left out of the stall rule.
    Unaccepted,
}

/// The verdicts for `flights`, oldest first, with `anyway` the age rule
/// (`crate::late_work::lost_after`; `None`: none).
pub(crate) fn judge(flights: &[Seen], anyway: Option<Duration>) -> Vec<Verdict> {
    // Queues with an unscheduled command buffer that waits for an event not yet signalled: what
    // comes after it may be unscheduled behind it, not in the kernel.
    let mut behind_a_wait: Vec<usize> = Vec::new();
    flights
        .iter()
        .map(|f| {
            // The kernel has moved past it on its queue: lost, as before.
            if f.behind_failure {
                return Verdict::Pay;
            }
            if !f.scheduled {
                if f.waits_met && !behind_a_wait.contains(&f.queue) {
                    return Verdict::Unaccepted;
                }
                if !behind_a_wait.contains(&f.queue) {
                    behind_a_wait.push(f.queue);
                }
            }
            if anyway.is_some_and(|a| f.age >= a) { Verdict::Pay } else { Verdict::Keep }
        })
        .collect()
}

/// How long a command buffer stays unscheduled, everything it waits for signalled, before the
/// kernel counts as holding it ([`holds`]): one the kernel takes is scheduled within milliseconds.
pub(crate) const HELD_AFTER: Duration = Duration::from_secs(2);

/// Whether the kernel holds a submission: a command buffer of `flights` (oldest first) it has not
/// accepted ([`judge`]), `after` old or older.
pub(crate) fn holds(flights: &[Seen], after: Duration) -> bool {
    flights.iter().zip(judge(flights, None)).any(|(f, v)| v == Verdict::Unaccepted && f.age >= after)
}

/// How old a command buffer the kernel has not accepted is when it is said: the age rule's, else
/// its default.
pub(crate) fn said_after(anyway: Option<Duration>) -> Duration {
    anyway.unwrap_or(Duration::from_secs(30))
}

/// The line for command buffer `serial` of queue `queue`, `age` old (`label`: its passes, with
/// `BAREMETAL_TRACE_GPU_FAILS=1`).
pub(crate) fn line(serial: u64, queue: usize, age: Duration, label: Option<&str>) -> String {
    format!(
        "metal: the kernel has not accepted command buffer #{serial} (queue {queue:#x}) for {:.1} s: Metal never scheduled it \
         and everything it waits for is signalled, so the GPU has not seen it (a submission stuck in the kernel, as when \
         memory is short). It is not paid on the CPU: that would send the work held behind it into the same stuck kernel \
         paths with the title lock held. The title waits for it.{}",
        age.as_secs_f64(),
        label.map_or_else(String::new, |l| format!(" Its passes: {l}"))
    )
}

#[cfg(target_vendor = "apple")]
pub(crate) use apple::*;

#[cfg(target_vendor = "apple")]
mod apple {
    use objc2::Message;
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_metal::MTLSharedEvent;
    use std::cell::RefCell;

    /// An event a command buffer waits for, and the value.
    pub(crate) type Wait = (Retained<ProtocolObject<dyn MTLSharedEvent>>, u64);

    std::thread_local! {
        /// The waits encoded into the command buffer this thread is encoding, from its making to
        /// its commit ([`waits_from_here`], [`waits_on`], [`take_waits`]).
        static WAITS: RefCell<Vec<Wait>> = const { RefCell::new(Vec::new()) };
    }

    /// This thread starts a command buffer: the waits noted so far were another's.
    pub(crate) fn waits_from_here() {
        WAITS.with(|w| w.borrow_mut().clear());
    }

    /// The command buffer being encoded waits for `event` to reach `value`, an event that other
    /// work or the CPU raises (not one it raises itself).
    pub(crate) fn waits_on(event: &ProtocolObject<dyn MTLSharedEvent>, value: u64) {
        WAITS.with(|w| w.borrow_mut().push((event.retain(), value)));
    }

    /// The waits of the command buffer being committed.
    pub(crate) fn take_waits() -> Vec<Wait> {
        WAITS.with(|w| std::mem::take(&mut *w.borrow_mut()))
    }

    /// Whether every one of `waits` is at its value.
    pub(crate) fn met(waits: &[Wait]) -> bool {
        waits.iter().all(|(e, v)| e.signaledValue() >= *v)
    }

    /// The newest serial Metal reported on, by queue: an unscheduled command buffer older than it
    /// on its queue has been taken by the kernel (its scheduled handler aside).
    static REPORTED: std::sync::Mutex<Vec<(usize, u64)>> = std::sync::Mutex::new(Vec::new());

    /// Metal reported on command buffer `serial` of `queue`.
    pub(crate) fn landed(queue: usize, serial: u64) {
        let mut r = REPORTED.lock().unwrap_or_else(|e| e.into_inner());
        match r.iter_mut().find(|(q, _)| *q == queue) {
            Some(at) => at.1 = at.1.max(serial),
            None => r.push((queue, serial)),
        }
    }

    /// Whether a command buffer of `queue` after `serial` has been reported on.
    pub(crate) fn passed(queue: usize, serial: u64) -> bool {
        REPORTED.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|&(q, s)| q == queue && s > serial)
    }

    /// Says each of `unaccepted` (serial, queue, age, label) once; the first 16, then every
    /// power of two.
    pub(crate) fn say(unaccepted: &[(u64, usize, std::time::Duration, Option<String>)]) {
        static SAID: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());
        static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        for (serial, queue, age, label) in unaccepted {
            {
                let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
                if said.contains(serial) {
                    continue;
                }
                if said.len() >= 256 {
                    said.remove(0);
                }
                said.push(*serial);
            }
            let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if n <= 16 || n.is_power_of_two() {
                tracing::error!(unaccepted = n, "{}", super::line(*serial, *queue, *age, label.as_deref()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(queue: usize, age: u64, scheduled: bool, waits_met: bool) -> Seen {
        Seen { queue, age: Duration::from_secs(age), scheduled, waits_met, behind_failure: false }
    }

    /// Launch 1797640295: three command buffers the kernel had not taken for 31 s at world entry,
    /// while the streamed-memory relief raised the title's budget. The kernel holds a submission
    /// only for one unscheduled with its waits met, old enough.
    #[test]
    fn the_kernel_holds_a_submission_only_for_one_it_has_not_taken_for_a_while() {
        let after = HELD_AFTER;
        assert!(holds(&[seen(1, 31, false, true)], after));
        assert!(holds(&[seen(1, 0, true, true), seen(2, 3, false, true)], after), "any queue's");
        assert!(!holds(&[], after), "nothing in flight");
        assert!(!holds(&[seen(1, 1, false, true)], after), "taken within moments, as usual");
        assert!(!holds(&[seen(1, 31, true, true)], after), "scheduled: on the GPU, slow at most");
        assert!(!holds(&[seen(1, 31, false, false)], after), "waits for an event not yet signalled");
        // Behind one that waits on its queue: unscheduled behind it, not in the kernel.
        assert!(!holds(&[seen(1, 31, false, false), seen(1, 31, false, true)], after));
        let behind = Seen { behind_failure: true, ..seen(1, 31, false, true) };
        assert!(!holds(&[behind], after), "lost behind a failure: paid, not held");
    }

    /// Launch 1797605634: two command buffers of one queue with no waits, never scheduled, 32 s
    /// old. They were paid on age, and the title lock was taken for good after.
    #[test]
    fn a_command_buffer_the_kernel_has_not_taken_is_not_paid_on_age() {
        let a = Some(Duration::from_secs(30));
        let v = judge(&[seen(1, 32, false, true), seen(1, 32, false, true)], a);
        assert_eq!(v, [Verdict::Unaccepted, Verdict::Unaccepted]);
        // Young or old, scheduled or not: an unaccepted one is never paid.
        assert_eq!(judge(&[seen(1, 1, false, true)], a), [Verdict::Unaccepted]);
        assert_eq!(judge(&[seen(1, 3600, false, true)], None), [Verdict::Unaccepted]);
    }

    /// What the GPU has (scheduled, or waiting for an event not yet signalled) is paid on age as
    /// before: the lost command buffers of the two games on one Mac, and one parked on an event
    /// nobody signals.
    #[test]
    fn scheduled_or_waiting_command_buffers_are_paid_on_age_as_before() {
        let a = Some(Duration::from_secs(30));
        assert_eq!(judge(&[seen(1, 31, true, true)], a), [Verdict::Pay]);
        assert_eq!(judge(&[seen(1, 29, true, true)], a), [Verdict::Keep]);
        assert_eq!(judge(&[seen(1, 31, false, false)], a), [Verdict::Pay], "waits for an unsignalled event");
        assert_eq!(judge(&[seen(1, 31, true, true)], None), [Verdict::Keep], "no age rule");
    }

    /// One unscheduled behind a waiter on its queue may be held back by it, not by the kernel: it
    /// is judged as before. Another queue is not held back by it.
    #[test]
    fn what_comes_after_a_waiter_on_its_queue_is_judged_as_before() {
        let a = Some(Duration::from_secs(30));
        let v = judge(&[seen(1, 40, false, false), seen(1, 35, false, true), seen(2, 35, false, true)], a);
        assert_eq!(v, [Verdict::Pay, Verdict::Pay, Verdict::Unaccepted]);
        // A waiter after an unaccepted one on its queue: the first is still the kernel's.
        let v = judge(&[seen(1, 40, false, true), seen(1, 35, false, false)], a);
        assert_eq!(v, [Verdict::Unaccepted, Verdict::Pay]);
    }

    /// Committed before a command buffer Metal failed on its queue: the kernel took it, scheduled
    /// handler or not, and it is lost as before.
    #[test]
    fn one_behind_a_failure_is_paid_scheduled_or_not() {
        let mut f = seen(1, 6, false, true);
        f.behind_failure = true;
        assert_eq!(judge(&[f], None), [Verdict::Pay]);
    }

    #[test]
    fn the_line_names_the_command_buffer_its_age_and_why_it_is_not_paid() {
        let l = line(10654, 0x7a90e2d000, Duration::from_millis(31_900), Some("compute: 4 passes"));
        assert!(l.contains("#10654") && l.contains("0x7a90e2d000") && l.contains("31.9 s"));
        assert!(l.contains("not paid") && l.ends_with("Its passes: compute: 4 passes"));
        assert_eq!(said_after(None), Duration::from_secs(30));
        assert_eq!(said_after(Some(Duration::from_secs(5))), Duration::from_secs(5));
    }
}
