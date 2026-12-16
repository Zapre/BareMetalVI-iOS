//! `BAREMETAL_POOL_RUNS_IDLE`: what becomes of the runs of title pool pages the GPU has views of
//! (`BAREMETAL_POOL_PAIRS=pages`) that no shader has used for a while.
//!
//! In pages mode every shader that looks title memory up in the page table names every run, so the
//! GPU driver keeps every run's pages resident, and the phone's wired memory grows with the title's
//! streamed data: 4.8 GB of runs and 8.3-8.6 GB of phone wired at a 2,048 MiB stream pool (launch
//! 1797388973), about 9.5-10 GB projected at the title's own budget of 3,977 MiB. Shaders that mark
//! the runs they reach let the host give the GPU views only of the runs used lately: a run no mark
//! has touched for some frames is let go (its pair views nulled, its buffer released) and made again
//! when a mark asks for it.
//!
//! This module only says what was asked; the marks, the letting go and the residency are the GPU
//! crates' (`baremetal-gpu`, `baremetal-metal`, the translator).

use crate::switches;

/// What `BAREMETAL_POOL_RUNS_IDLE` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunsIdle {
    /// Every run stays as it is (the default).
    Off,
    /// Shaders mark the runs they reach and the host says how much was marked, lets nothing go: the
    /// run that tells how much a phone would keep.
    Measure,
    /// Runs no mark has touched for this many frames are let go.
    Drop { frames: u32 },
}

/// The fewest and most frames a run may go unmarked before it is let go: a run in use is marked
/// every frame it is drawn from, and one let go too soon is made again at once.
pub const FRAMES: std::ops::RangeInclusive<u32> = 2..=100_000;

/// `off`, `0`, empty or unset for [`RunsIdle::Off`]; `measure`; or a number of frames in [`FRAMES`].
pub fn parse(raw: Option<&str>) -> Result<RunsIdle, String> {
    match raw.map(str::trim) {
        None | Some("" | "off" | "0") => Ok(RunsIdle::Off),
        Some("measure") => Ok(RunsIdle::Measure),
        Some(n) => match n.parse::<u32>() {
            Ok(frames) if FRAMES.contains(&frames) => Ok(RunsIdle::Drop { frames }),
            _ => Err(format!(
                "BAREMETAL_POOL_RUNS_IDLE={n}: expected off, measure or a number of frames from {} to {}; off",
                FRAMES.start(),
                FRAMES.end()
            )),
        },
    }
}

/// What the switch asks for in this process, read once. `Err` says why the value is not one: the caller
/// says so and takes it as [`RunsIdle::Off`].
pub fn asked() -> Result<RunsIdle, &'static str> {
    static ASKED: std::sync::OnceLock<Result<RunsIdle, String>> = std::sync::OnceLock::new();
    ASKED
        .get_or_init(|| parse(switches::POOL_RUNS_IDLE.var().ok().as_deref()))
        .as_ref()
        .copied()
        .map_err(String::as_str)
}

impl RunsIdle {
    /// Whether shaders are to mark the runs they reach (measured or acted on).
    pub fn marks(self) -> bool {
        self != RunsIdle::Off
    }

    /// The frames a run may go unmarked before it is let go; `None` when nothing is let go.
    pub fn drop_after(self) -> Option<u32> {
        match self {
            RunsIdle::Drop { frames } => Some(frames),
            RunsIdle::Off | RunsIdle::Measure => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_off_measure_or_a_number_of_frames() {
        for off in [None, Some(""), Some(" off "), Some("0")] {
            assert_eq!(parse(off), Ok(RunsIdle::Off), "{off:?}");
        }
        assert_eq!(parse(Some("measure")), Ok(RunsIdle::Measure));
        assert_eq!(parse(Some(" 60 ")), Ok(RunsIdle::Drop { frames: 60 }));
        assert_eq!(parse(Some("2")), Ok(RunsIdle::Drop { frames: 2 }));
        assert_eq!(parse(Some("100000")), Ok(RunsIdle::Drop { frames: 100_000 }));
        for bad in ["1", "100001", "-5", "on", "60f", "measure:8"] {
            assert!(parse(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_a_number_lets_runs_go_and_both_mark() {
        assert!(!RunsIdle::Off.marks());
        assert!(RunsIdle::Measure.marks());
        assert!(RunsIdle::Drop { frames: 8 }.marks());
        assert_eq!(RunsIdle::Off.drop_after(), None);
        assert_eq!(RunsIdle::Measure.drop_after(), None);
        assert_eq!(RunsIdle::Drop { frames: 8 }.drop_after(), Some(8));
    }
}
