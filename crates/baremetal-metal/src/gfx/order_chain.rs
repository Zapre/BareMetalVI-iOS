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

/// The chain for a queue: one the host orders otherwise (a residency set: its command buffers wait
/// for the one before) chains within a command buffer; else the switch's value says.
pub(crate) fn chain(queue_ordered: bool, value: Option<&str>) -> Chain {
    match value.map(str::trim) {
        _ if queue_ordered => Chain::PerBuffer,
        Some("2") => Chain::PerQueue,
        Some(v) if v.parse::<u64>().is_ok_and(|n| n != 0) || v.eq_ignore_ascii_case("on") => Chain::PerBuffer,
        _ => Chain::Off,
    }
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
        assert_eq!(chain(true, Some("2")), Chain::PerBuffer, "its command buffers already wait");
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
