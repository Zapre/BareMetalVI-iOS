//! Pictures between the title's own frames (`BAREMETAL_SMOOTH`): the parts that need no GPU.

pub mod board;
pub mod judge;
pub mod pace;
pub mod rules;
pub mod turn;
pub mod view;
pub mod warp;

/// What `BAREMETAL_SMOOTH` asks for: `<pictures a second>[:<steps behind>[:<late turn>]]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub per_second: f64,
    /// How many of the title's steps the moment shown is behind a picture when that comes
    /// ([`pace::Timeline::new`]): up to 1, and what is more is kept in hand for a picture that comes
    /// late.
    pub behind: f64,
    /// Whether a picture is turned by the stick as it goes to the screen ([`turn`]).
    pub late: turn::Late,
}

/// The title's camera follows its player from about this far (metres), until its pictures tell
/// ([`judge::Fit::follow`]). A guess of ours: it only matters for what goes along with a camera while
/// its turn changes.
pub const FOLLOW: f32 = 4.0;

const WANT: &str = "<10-120>[:<0-1.5>[:watch|turn|turn<2-25>]]";

impl Settings {
    /// `Ok(None)`: not asked for.
    pub fn parse(text: &str) -> Result<Option<Settings>, String> {
        let text = text.trim();
        if matches!(text, "" | "0" | "off") {
            return Ok(None);
        }
        let mut parts = text.splitn(3, ':');
        let number = |part: Option<&str>, or: f64, from: f64, to: f64| match part.map(str::parse) {
            None => Ok(or),
            Some(Ok(v)) if (from..=to).contains(&v) => Ok(v),
            Some(_) => Err(format!("BAREMETAL_SMOOTH={text}: want {WANT}")),
        };
        Ok(Some(Settings {
            per_second: number(parts.next(), 30.0, 10.0, 120.0)?,
            behind: number(parts.next(), 1.0, 0.0, 1.5)?,
            late: match parts.next().map(turn::Late::parse) {
                None => turn::Late::Off,
                Some(Some(late)) => late,
                Some(None) => return Err(format!("BAREMETAL_SMOOTH={text}: want {WANT}")),
            },
        }))
    }
}

/// The shares of cells or pixels at which the GPU may differ from [`warp`]: up to the first it does
/// the same (a number at the edge of a cell falls to either side of it), above the second its
/// pictures are not to be shown.
const DIFFERS: [f64; 2] = [0.01, 0.1];

/// What the shaders are worth on this GPU.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kernels {
    Right,
    /// Good enough to be looked at by somebody who reads the log.
    Rough,
    Wrong,
}

impl Kernels {
    /// By the shares that differ, each step of the shaders for itself.
    pub fn of(shares: &[f64]) -> Kernels {
        // A share that is no number is within nothing.
        let within = |limit: f64| shares.iter().all(|s| (0.0..=limit).contains(s));
        match DIFFERS.map(within) {
            [true, _] => Kernels::Right,
            [_, true] => Kernels::Rough,
            _ => Kernels::Wrong,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Kernels, Settings, turn};

    /// One step that goes wrong is enough, whichever it is.
    #[test]
    fn a_gpu_that_does_something_else_is_found_out() {
        assert_eq!(Kernels::of(&[0.0, 0.004, 0.01]), Kernels::Right);
        assert_eq!(Kernels::of(&[0.0, 0.03, 0.0]), Kernels::Rough);
        for wrong in [0.11, 0.5, 1.0, f64::NAN] {
            for at in 0..3 {
                let mut shares = [0.0; 3];
                shares[at] = wrong;
                assert_eq!(Kernels::of(&shares), Kernels::Wrong, "{shares:?}");
            }
        }
    }

    #[test]
    fn the_switch_names_a_rate_and_how_far_behind() {
        let late = turn::Late::Off;
        let some = |per_second, behind| {
            Ok(Some(Settings {
                per_second,
                behind,
                late,
            }))
        };
        // Alone, a rate shows moments between two pictures only.
        assert_eq!(Settings::parse("30"), some(30.0, 1.0));
        assert_eq!(Settings::parse(" 60:0.25 "), some(60.0, 0.25));
        assert_eq!(Settings::parse("30:0.5"), some(30.0, 0.5));
        // More than a step behind: the rest is kept in hand for pictures that come late.
        assert_eq!(Settings::parse("30:1.35"), some(30.0, 1.35));
        // A third word turns the pictures by the stick; without it nothing of that is on.
        let turned = |text: &str| Settings::parse(text).map(|s| s.map(|s| s.late));
        assert_eq!(
            turned("30:1:turn"),
            Ok(Some(turn::Late::Turn { share: turn::SHARE }))
        );
        assert_eq!(
            turned("24:1:turn15"),
            Ok(Some(turn::Late::Turn { share: 0.15 }))
        );
        assert_eq!(turned("30:1:watch"), Ok(Some(turn::Late::Watch)));
        assert_eq!(
            Settings::parse("30:0.8:turn").map(|s| s.map(|s| s.behind)),
            Ok(Some(0.8))
        );
        for off in ["", "0", "off"] {
            assert_eq!(Settings::parse(off), Ok(None));
        }
        for bad in [
            "yes",
            "5",
            "30:2",
            "30:",
            "NaN",
            "30:0.5:4",
            "30:1:",
            "30:1:turn:2",
            "30:turn",
        ] {
            assert!(Settings::parse(bad).is_err(), "{bad}");
        }
    }
}
