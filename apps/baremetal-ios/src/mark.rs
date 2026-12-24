//! The owner's mark (`BAREMETAL_TRACE_PLACE`): both sticks of the controller pressed in for a second write one
//! line with the time and the title's frame into the log. Whoever plays marks the moment a thing vanished or the
//! picture stuttered, and the lines around it (the camera's place, the counted groups, the pages that read zeros,
//! the loading) are then read for that moment. `pad` reads the sticks; this decides when a hold is a mark.

/// Milliseconds both sticks are held in before the mark is written.
pub const HELD_MS: u64 = 1_000;

/// Since when both sticks have been held in, and whether this hold has had its mark.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Mark {
    since: Option<u64>,
    marked: bool,
}

impl Mark {
    /// No hold yet.
    pub const fn new() -> Mark {
        Mark { since: None, marked: false }
    }

    /// A reading of the pad at `now_ms` (any clock that only goes on), with both sticks pressed in or not:
    /// whether the mark is to be written now. Once for each hold of [`HELD_MS`] or longer, however long it lasts,
    /// and however often the pad is read; letting either stick go ends the hold.
    pub fn read(&mut self, both: bool, now_ms: u64) -> bool {
        if !both {
            *self = Mark::default();
            return false;
        }
        let since = *self.since.get_or_insert(now_ms);
        if self.marked || now_ms.saturating_sub(since) < HELD_MS {
            return false;
        }
        self.marked = true;
        true
    }
}

/// The line: when (`unix_ms`) and in which frame of the title.
pub fn line(unix_ms: u128, frame: u64) -> String {
    format!("owner mark: unix_ms={unix_ms} frame={frame} (both sticks held in for a second; BAREMETAL_TRACE_PLACE)")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pad is read 120 times a second: a hold of a second marks once, at the second, and not again until
    /// the sticks were let go.
    #[test]
    fn a_hold_of_a_second_marks_once() {
        let mut mark = Mark::default();
        let marks = |mark: &mut Mark, from: u64, ms: u64, both: bool| -> Vec<u64> {
            (0..ms * 120 / 1000).map(|i| from + i * 1000 / 120).filter(|&at| mark.read(both, at)).collect()
        };
        assert_eq!(marks(&mut mark, 0, 900, true), [], "not a second yet");
        assert_eq!(marks(&mut mark, 900, 5_000, true), [1_000], "at the second, and once however long it is held");
        assert_eq!(marks(&mut mark, 5_900, 100, false), []);
        assert_eq!(marks(&mut mark, 6_000, 2_000, true), [7_000], "a new hold");
    }

    /// One stick alone, or the two one after the other, is no mark, and a hold that is let go for one reading
    /// starts again.
    #[test]
    fn a_hold_that_is_let_go_starts_again() {
        let mut mark = Mark::default();
        assert!(!mark.read(true, 0) && !mark.read(true, 999));
        assert!(!mark.read(false, 1_000), "let go just before the second");
        assert_eq!(mark, Mark::default());
        assert!(!mark.read(true, 1_001) && !mark.read(true, 2_000));
        assert!(mark.read(true, 2_001));
        assert!(!mark.read(true, 2_002) && !mark.read(true, 90_000));
        // A clock that stood or went back does no harm.
        let mut mark = Mark::default();
        assert!(!mark.read(true, 500) && !mark.read(true, 400) && mark.read(true, 1_500));
    }

    #[test]
    fn the_line_has_the_time_and_the_frame() {
        assert_eq!(line(1_798_143_323_250, 6424), "owner mark: unix_ms=1798143323250 frame=6424 (both sticks held in for a second; BAREMETAL_TRACE_PLACE)");
    }
}
