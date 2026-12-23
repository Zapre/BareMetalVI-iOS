//! Whether the game still gets anywhere: its own count of frames, which the heartbeat (`lastrun.rs`)
//! looks at once a second. A game that hangs leaves the app alive, so without this nothing says that the
//! run was over long before somebody closed it.

/// So many seconds at one frame, and the game is taken for frozen. That is a sign for the log and for
/// the player, never a reason to end the game: it has stood for up to 189 s and gone on (13 stands of over
/// a minute in the phone's logs, the last in the night to 18 December 2026; the 15 since then lasted until the
/// run ended).
pub const FROZEN_S: u32 = 60;

#[derive(Debug, Default)]
pub struct Standing {
    frame: Option<u64>,
    stood: u32,
    rested: bool,
}

impl Standing {
    /// One look, a second after the last: the game's frame count (`None` until it has made a frame) and
    /// whether it is meant to run now. Answers how many seconds it has stood at this frame.
    ///
    /// A rest counts for nothing. What was found before it stays while it lasts, because a player leaves a
    /// frozen game before he closes it; after it the game has the whole time again to get going.
    pub fn look(&mut self, frame: Option<u64>, runs: bool) -> u32 {
        if frame.is_none() || frame != self.frame {
            *self = Standing {
                frame,
                ..Standing::default()
            };
        } else if !runs {
            self.rested = true;
        } else if std::mem::take(&mut self.rested) {
            self.stood = 0;
        } else {
            self.stood += 1;
        }
        self.stood
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Looks at `frame` so often, running; the last answer.
    fn looks(standing: &mut Standing, frame: u64, times: u32) -> u32 {
        (0..times).fold(0, |_, _| standing.look(Some(frame), true))
    }

    #[test]
    fn the_sixtieth_equal_look_is_a_frozen_game_and_the_next_picture_ends_it() {
        let mut standing = Standing::default();
        assert_eq!(standing.look(Some(4282), true), 0, "a new frame");
        assert!(looks(&mut standing, 4282, 59) < FROZEN_S);
        assert_eq!(standing.look(Some(4282), true), FROZEN_S);
        assert_eq!(looks(&mut standing, 4282, 30), 90);
        assert_eq!(standing.look(Some(4283), true), 0);
        assert_eq!(standing.look(Some(4283), true), 1);
    }

    #[test]
    fn a_game_without_a_picture_yet_does_not_stand() {
        let mut standing = Standing::default();
        // The start works for minutes before the first frame.
        assert!((0..600).all(|_| standing.look(None, true) == 0));
        assert_eq!(standing.look(Some(1), true), 0);
        assert_eq!(standing.look(None, true), 0);
        assert_eq!(looks(&mut standing, 1, 60), 59);
    }

    #[test]
    fn a_rest_counts_for_nothing_and_what_was_found_before_it_stays() {
        let mut standing = Standing::default();
        looks(&mut standing, 7, 41);
        for _ in 0..600 {
            assert_eq!(standing.look(Some(7), false), 40);
        }
        assert_eq!(standing.look(Some(7), true), 0, "back: from the beginning");
        assert_eq!(looks(&mut standing, 7, 60), 60);
        // A frozen game is left first and closed then.
        assert_eq!(standing.look(Some(7), false), 60);
        assert_eq!(standing.look(Some(8), false), 0, "it went on behind our back");
    }
}
