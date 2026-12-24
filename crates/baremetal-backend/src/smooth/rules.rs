//! The rules for fast turns, each of which `BAREMETAL_SMOOTH_TURNS` can take back.
//!
//! At three to four pictures a second an ordinary turn of the stick moves the view by a fifth of
//! the picture and more from one picture of the title's to the next. The rules before these took
//! such a turn for another shot, and showed the two pictures one after the other as they stand: the
//! view stood for a third of a second and jumped. And the moment shown ran towards each picture
//! faster and faster, and stood when one came late.

/// Which of the rules apply. The switch is their sum: 1, 2, 4 and 8.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rules {
    /// 1: what the picture before shows at the place a thing came from is held against the
    /// distance the thing had there. Before, against its distance now: a turn alone changes the
    /// distance along the view, and a band beside what it brought in counted as hidden.
    pub there: bool,
    /// 2: two pictures too unlike for their movements, but not unlike enough for two shots, are
    /// carried by the camera alone; and what does not move by itself is not doubted for its look
    /// (water, leaves, light). Before, such pictures were two shots, and such a thing stayed where
    /// it was on the screen.
    pub camera: bool,
    /// 4: a cut is told from the cameras by what a stick can do in the title's own time. Before, by
    /// a turn and a way of the eye in one frame, however long the world's step.
    pub rate: bool,
    /// 8: the moment shown moves on at the title's own mean speed. Before, at what was left to the
    /// newest picture over the time left until the next one was expected.
    pub steady: bool,
}

impl Rules {
    pub const ALL: Rules = Rules::of(15);
    /// As before all of them.
    pub const OLD: Rules = Rules::of(0);

    pub const fn of(sum: u32) -> Rules {
        Rules {
            there: sum & 1 != 0,
            camera: sum & 2 != 0,
            rate: sum & 4 != 0,
            steady: sum & 8 != 0,
        }
    }

    pub fn sum(self) -> u32 {
        [self.there, self.camera, self.rate, self.steady]
            .iter()
            .enumerate()
            .map(|(bit, on)| u32::from(*on) << bit)
            .sum()
    }

    /// What `BAREMETAL_SMOOTH_TURNS` says; unset or empty: all of them.
    pub fn parse(text: &str) -> Result<Rules, String> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(Rules::ALL);
        }
        match text.parse::<u32>() {
            Ok(sum) if sum <= Rules::ALL.sum() => Ok(Rules::of(sum)),
            _ => Err(format!("BAREMETAL_SMOOTH_TURNS={text}: want 0 to 15")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Rules;

    #[test]
    fn the_switch_is_a_sum_and_nothing_set_means_all() {
        assert_eq!(Rules::parse(""), Ok(Rules::ALL));
        assert_eq!(Rules::parse(" 15 "), Ok(Rules::ALL));
        assert_eq!(Rules::parse("0"), Ok(Rules::OLD));
        for sum in 0..16 {
            assert_eq!(Rules::of(sum).sum(), sum);
            assert_eq!(Rules::parse(&sum.to_string()), Ok(Rules::of(sum)));
        }
        let only = Rules::parse("5").expect("a sum");
        assert!(only.there && !only.camera && only.rate && !only.steady);
        for bad in ["16", "-1", "on", "1,2", "0x3"] {
            assert!(Rules::parse(bad).is_err(), "{bad}");
        }
    }
}
