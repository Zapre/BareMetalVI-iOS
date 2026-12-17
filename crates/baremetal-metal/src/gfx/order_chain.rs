//! How far `BAREMETAL_ORDER_ENCODERS` chains encoders on a queue without a residency set (the
//! phone), where Metal orders work only through the buffers it names and two buffers over the same
//! title pages (a run and the extra run a range across runs gets) are strangers to it.
//!
//! `1`: the encoders of one command buffer, by a fence each waits on and updates; the first encoder
//! of each command buffer waits for nothing. `2`: one fence for the queue, kept across its command
//! buffers, so the first encoder of a command buffer also waits for the last of the one before: a
//! submission is cut into several command buffers (`BAREMETAL_PASSES_PER_BUFFER`) and the title
//! submits many a frame, and at each cut a pass that reads through one buffer could overlap the
//! pass before it that wrote the same bytes through another. Runs cut at 4 MiB
//! (`BAREMETAL_POOL_RUNS_LONGEST_MB=4`) flickered with static from the title screens with
//! concurrent compute off (build 0033, run 1797432376) and not with the runs whole. A fence is the
//! GPU's own, in commit order within a queue; behind a long command buffer, the next one may wait
//! at its first encoder, and the phone's watchdog has failed command buffers parked at the start on
//! an event behind a long one (`fill_order::chained`): so `2` is asked for, not the default.
//!
//! A queue with a residency set (`BAREMETAL_METAL_RESIDENCY_SETS`) is ordered by the host, because
//! Metal sees none of what its passes reach: each command buffer waits at its start for the queue's
//! order event, which the one before raises at its end, and its encoders are chained by a fence.
//! That event wait is the parked kind the phone's watchdog fails after about 5 s behind a long
//! command buffer (launch 1797400734), and a world's first frames have command buffers of 5 to 13 s.
//! So with `2` such a queue is ordered by the queue's fence alone ([`by_event`]): the first encoder
//! of a command buffer waits for the last of the one before, and nothing waits for the event. The
//! event is then used as on a queue without a set: only after a submission that held its signals
//! for its completion handler, which a fence cannot follow. A command buffer with no encoder (a
//! lone signal) waits for nothing either way there, as on the phone today, where Metal runs a
//! queue's command buffers in the order they were committed.
//!
//! Plain data, so a test on any host replays it.

/// How encoders are chained.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Chain {
    /// Not at all: Metal's tracking orders what it can see.
    Off,
    /// Within each command buffer.
    PerBuffer,
    /// Across the queue's command buffers too.
    PerQueue,
}

/// The chain for a queue: `2` chains across its command buffers, with a residency set or without;
/// else a queue with a set (its command buffers wait for the one before through the order event)
/// chains within a command buffer whatever the switch says, and one without as the switch says.
pub(crate) fn chain(queue_ordered: bool, value: Option<&str>) -> Chain {
    match value.map(str::trim) {
        Some("2") => Chain::PerQueue,
        _ if queue_ordered => Chain::PerBuffer,
        Some(v) if v.parse::<u64>().is_ok_and(|n| n != 0) || v.eq_ignore_ascii_case("on") => Chain::PerBuffer,
        _ => Chain::Off,
    }
}

/// Whether a queue's command buffers wait for its order event, each for the one before: a queue
/// with a residency set (`queue_ordered`) that has no fence of its own across its command buffers
/// (`queue_fence`: [`Chain::PerQueue`] was asked for and the fence was made). A queue without a
/// set never does (its order event only follows submissions that held their signals).
pub(crate) fn by_event(queue_ordered: bool, queue_fence: bool) -> bool {
    queue_ordered && !queue_fence
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether a new command buffer starts the chain again (its first encoder waits for nothing), as
    /// `Order::reset_piece` does: only the command buffer's own fence is begun again.
    fn restarts_at_buffer(chain: Chain) -> bool {
        chain != Chain::PerQueue
    }

    /// Encoders in command buffers, each `(buffer, encoder)`: whether each waits for the one before.
    fn waits(chain: Chain, buffers: &[usize]) -> Vec<bool> {
        let mut started = false;
        let mut out = Vec::new();
        for (b, &encoders) in buffers.iter().enumerate() {
            if b > 0 && restarts_at_buffer(chain) {
                started = false;
            }
            for _ in 0..encoders {
                out.push(chain != Chain::Off && started);
                started = chain != Chain::Off;
            }
        }
        out
    }

    #[test]
    fn the_switch_and_the_queue_choose_the_chain() {
        assert_eq!(chain(false, None), Chain::Off);
        assert_eq!(chain(false, Some("0")), Chain::Off);
        assert_eq!(chain(false, Some("1")), Chain::PerBuffer);
        assert_eq!(chain(false, Some("on")), Chain::PerBuffer);
        assert_eq!(chain(false, Some("2")), Chain::PerQueue);
        assert_eq!(chain(true, None), Chain::PerBuffer, "a residency set's queue: as before");
        assert_eq!(chain(true, Some("1")), Chain::PerBuffer);
        assert_eq!(chain(true, Some("0")), Chain::PerBuffer, "a set's queue is always ordered");
        assert_eq!(chain(true, Some("2")), Chain::PerQueue, "by its own fence across command buffers");
    }

    /// What a command buffer waits for at its start, by the queue and the switch: `(the order
    /// event, the queue's fence at its first encoder)`. `fence_made`: the device gave the queue its
    /// fence (`MTLDevice::newFence`).
    fn start_waits(queue_ordered: bool, value: Option<&str>, fence_made: bool) -> (bool, bool) {
        let chain = chain(queue_ordered, value);
        let queue_fence = chain == Chain::PerQueue && fence_made;
        (by_event(queue_ordered, queue_fence), queue_fence)
    }

    /// A queue with a residency set is ordered one way or the other, never by neither: by the
    /// order event (the wait the phone's watchdog fails behind a long command buffer), or with `2`
    /// by the queue's fence alone. If the fence could not be made, it stays with the event.
    #[test]
    fn a_set_queue_is_ordered_by_its_fence_or_by_the_event_never_by_neither() {
        assert_eq!(start_waits(true, None, true), (true, false), "unset: the event, as before");
        assert_eq!(start_waits(true, Some("1"), true), (true, false));
        assert_eq!(start_waits(true, Some("2"), true), (false, true), "the fence alone: no parked event wait");
        assert_eq!(start_waits(true, Some("2"), false), (true, false), "no fence: the event still orders it");
        for value in [None, Some("0"), Some("1"), Some("2")] {
            for fence_made in [false, true] {
                let (event, fence) = start_waits(true, value, fence_made);
                assert!(event != fence, "{value:?} {fence_made}: exactly one orders the queue");
                assert!(!start_waits(false, value, fence_made).0, "{value:?}: a queue without a set never waits for the event");
            }
        }
    }

    /// The flicker's cut: a submission in two command buffers, the second's first pass reading what
    /// the first's last pass wrote. Within each buffer only, that first pass waits for nothing.
    #[test]
    fn across_a_queue_the_first_encoder_of_a_buffer_waits_for_the_last_of_the_one_before() {
        assert_eq!(waits(Chain::PerBuffer, &[2, 2]), [false, true, false, true]);
        assert_eq!(waits(Chain::PerQueue, &[2, 2]), [false, true, true, true]);
        assert_eq!(waits(Chain::PerQueue, &[1, 1, 1]), [false, true, true], "each later buffer waits");
        assert_eq!(waits(Chain::Off, &[2, 2]), [false; 4]);
    }
}
