//! Five-second display throughput measured by the existing heartbeat. Each interval
//! includes real time spent waiting, even if no more frames ever complete.

use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct Meter {
    start: Option<(Instant, u64)>,
}

impl Meter {
    pub(crate) fn sample(&mut self, now: Instant, shown: u64, foreground: bool) -> Option<(u64, Duration)> {
        if !foreground || shown == 0 {
            self.start = None;
            return None;
        }
        let (first, before) = *self.start.get_or_insert((now, shown));
        let elapsed = now.saturating_duration_since(first);
        if shown < before {
            self.start = Some((now, shown));
            return None;
        }
        if elapsed < Duration::from_secs(5) {
            return None;
        }
        self.start = Some((now, shown));
        Some((shown - before, elapsed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_time_even_after_a_freeze() {
        let origin = Instant::now();
        let mut meter = Meter::default();
        let mut read = |s, n| meter.sample(origin + Duration::from_secs(s), n, true);
        assert_eq!(read(0, 0), None);
        assert_eq!(read(70, 1), None);
        assert_eq!(read(74, 100), None);
        assert_eq!(read(75, 151), Some((150, Duration::from_secs(5))));
        assert_eq!(read(110, 151), Some((0, Duration::from_secs(35))));
    }

    #[test]
    fn a_background_interval_or_counter_reset_invalidates_the_window() {
        let now = Instant::now();
        let mut meter = Meter::default();
        for (s, n, front) in [(0, 2, true), (3, 44, false), (90, 47, true), (95, 1, true)] {
            assert_eq!(meter.sample(now + Duration::from_secs(s), n, front), None);
        }
        assert_eq!(meter.sample(now + Duration::from_secs(101), 181, true), Some((180, Duration::from_secs(6))));
    }
}
