//! `BAREMETAL_FENCE_LAG_MS`: `ID3D12Fence::GetCompletedValue` reports a value only once the
//! fence has had it for that long.
//!
//! The title takes a page of command data again when a fence's completed value reaches the
//! value in the page's descriptor, with no event and no wait. If the host ever reports a value
//! before all the work it stands for has run (a signal paid from the CPU for a command buffer
//! that failed, work on another queue still in flight), the page is used again while that
//! work still reads it. A phone's runs end on such pages holding other data than their lists
//! say. With the lag, work that was running when the value was reached has that long to end
//! before the title hears of it: faults that go with it point at a value that runs ahead.
//!
//! A test, not a fix: only the polled value is late. A wait on the fence
//! (`SetEventOnCompletion`) ends when the value is really reached, as before.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The values one fence has reached and when each was first seen; `None`: long enough ago.
#[derive(Default)]
pub struct Lag {
    reached: VecDeque<(u64, Option<Instant>)>,
}

impl Lag {
    /// The value to report at `now` for a fence whose value is `value`: the highest it has had
    /// for `lag` or longer. The first value ever seen is reported at once (the fence was made
    /// with it), and so is a value below the last (the title set the fence back).
    pub fn report(&mut self, value: u64, now: Instant, lag: Duration) -> u64 {
        match self.reached.back() {
            None => self.reached.push_back((value, None)),
            Some(&(last, _)) if value < last => {
                self.reached.clear();
                self.reached.push_back((value, None));
            }
            Some(&(last, _)) if value > last => self.reached.push_back((value, Some(now))),
            Some(_) => {}
        }
        let old = |at: Option<Instant>| at.is_none_or(|at| now.saturating_duration_since(at) >= lag);
        // The values are in rising order of both value and time: the last old one is the answer,
        // and the ones before it are of no more use.
        let keep = self.reached.iter().rposition(|&(_, at)| old(at)).unwrap_or(0);
        self.reached.drain(..keep);
        let (reported, at) = &mut self.reached[0];
        *at = None;
        *reported
    }
}

/// The switch's value: milliseconds, none or 0 for no lag, at most a second (the title's
/// watchdog ends a run whose fences stand for some 25 s; a second is far from that).
pub fn parse(raw: Option<&str>) -> Option<Duration> {
    let ms = raw?.trim().parse::<u64>().ok().filter(|&ms| ms != 0)?;
    Some(Duration::from_millis(ms.min(1000)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_is_reported_once_the_fence_has_had_it_long_enough() {
        let lag = Duration::from_millis(100);
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut f = Lag::default();
        // The value it was made with: at once.
        assert_eq!(f.report(7, at(0), lag), 7);
        // Reached 8 at 10 ms and 9 at 50 ms: each is reported 100 ms after it was first seen.
        assert_eq!(f.report(8, at(10), lag), 7);
        assert_eq!(f.report(9, at(50), lag), 7);
        assert_eq!(f.report(9, at(109), lag), 7);
        assert_eq!(f.report(9, at(110), lag), 8);
        assert_eq!(f.report(9, at(149), lag), 8);
        assert_eq!(f.report(9, at(150), lag), 9);
        assert_eq!(f.report(9, at(1000), lag), 9);
        // A jump over several values is one sighting.
        assert_eq!(f.report(20, at(1000), lag), 9);
        assert_eq!(f.report(20, at(1100), lag), 20);
        // Set back by the title: the lower value at once, and the climb from it is late again.
        assert_eq!(f.report(3, at(1200), lag), 3);
        assert_eq!(f.report(4, at(1210), lag), 3);
        assert_eq!(f.report(4, at(1310), lag), 4);
    }

    #[test]
    fn the_switch_is_milliseconds_up_to_a_second() {
        assert_eq!(parse(None), None);
        assert_eq!(parse(Some("0")), None);
        assert_eq!(parse(Some("soon")), None);
        assert_eq!(parse(Some(" 50 ")), Some(Duration::from_millis(50)));
        assert_eq!(parse(Some("60000")), Some(Duration::from_millis(1000)));
    }
}
