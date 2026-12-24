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

/// `off`, `0`, empty or unset for [`RunsIdle::Off`]; `measure`; or a number of frames in [`FRAMES`]. Any
/// of them may be followed by `,wired` ([`graceless_when_wired`]) and `,same` ([`remaps_keep_age`]).
pub fn parse(raw: Option<&str>) -> Result<RunsIdle, String> {
    let raw = match raw.map(tokens) {
        Some(Err(bad)) => return Err(format!("BAREMETAL_POOL_RUNS_IDLE: `{bad}` is not wired or same; off")),
        Some(Ok((v, _, _))) => Some(v),
        None => None,
    };
    match raw {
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

/// The value before its first comma, and whether `wired` and `same` follow it; `Err` names a word
/// that is neither.
fn tokens(raw: &str) -> Result<(&str, bool, bool), &str> {
    let mut parts = raw.split(',').map(str::trim);
    let head = parts.next().unwrap_or("");
    let (mut wired, mut same) = (false, false);
    for t in parts {
        match t {
            "wired" => wired = true,
            "same" => same = true,
            other => return Err(other),
        }
    }
    Ok((head, wired, same))
}

/// `BAREMETAL_POOL_RUNS_IDLE=<frames>,wired`: while the phone's wired memory is past its ceiling
/// (`BAREMETAL_TEXTURE_WIRED_CEILING_MB`), a page shown anew or under a mapping change gets no
/// grace (the GPU side's `runs_idle`). Read once.
pub fn graceless_when_wired() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| switches::POOL_RUNS_IDLE.var().ok().is_some_and(|v| tokens(&v).is_ok_and(|t| t.1)))
}

/// `BAREMETAL_POOL_RUNS_IDLE=<frames>,same`: a title range unmapped and mapped again as it was (the
/// same pool pages at the same addresses) keeps its pages' age instead of starting their grace
/// again (the GPU side's `runs_idle`). Read once.
pub fn remaps_keep_age() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| switches::POOL_RUNS_IDLE.var().ok().is_some_and(|v| tokens(&v).is_ok_and(|t| t.2)))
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

/// `BAREMETAL_POOL_RUNS_VIEWED`: whose pages under the title's buffer views never go for want of
/// marks (the GPU side's `view_pages`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunsViewed {
    /// None: a page no lookup marked goes, and reads zeros at the next until a sweep finds its mark.
    Off,
    /// The title's stream pool's (textures and geometry: every such miss in two phone traces).
    Stream,
    /// Every pool's.
    All,
}

/// `off` or `0`, `all`, anything else [`RunsViewed::Stream`].
pub fn viewed_of(raw: &str) -> RunsViewed {
    match raw.trim() {
        "off" | "0" => RunsViewed::Off,
        "all" => RunsViewed::All,
        _ => RunsViewed::Stream,
    }
}

/// What the switch asks for. The host reads it as it is made.
pub fn viewed() -> RunsViewed {
    viewed_of(&switches::POOL_RUNS_VIEWED.value())
}

/// `BAREMETAL_POOL_RUNS_LOOK`: the frames between two reads of the shaders' marks; `None`: not a
/// number.
pub fn look_frames() -> Option<u64> {
    look_frames_of(&switches::POOL_RUNS_LOOK.value())
}

pub fn look_frames_of(raw: &str) -> Option<u64> {
    raw.trim().parse().ok()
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

/// The pool the title's streamed textures and geometry live in, as the system layer found it: the pool
/// its pager keeps a view of every page of (`xmem_physical`, "title pager" line). For the GPU side's
/// share of runs over it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamPool {
    /// The pool's number, as the pool observers number pools (`PoolInfo::id` on both sides).
    pub pool: usize,
    /// The pool's own mapping in this process, and its bytes (`PoolInfo::base`, `len`).
    pub base: usize,
    pub len: usize,
    /// The title address of the pager's view of every page of it, and the view's bytes. A page is in use
    /// while another mapping of the title shows it.
    pub view: usize,
    pub view_len: usize,
}

static STREAM_POOL: std::sync::Mutex<Option<StreamPool>> = std::sync::Mutex::new(None);

/// The system layer says which pool is the title's stream pool once the title has made it and mapped its
/// pager's view, and `None` when that pool is released.
pub fn set_stream_pool(pool: Option<StreamPool>) {
    *STREAM_POOL.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = pool;
}

/// The title's stream pool ([`set_stream_pool`]): `None` until the title has made it (and in a title
/// build or host that has none known). Cheap enough to read at every look.
pub fn stream_pool() -> Option<StreamPool> {
    *STREAM_POOL.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stream_pool_is_what_was_said_last() {
        // The only test that touches the process-wide value.
        assert_eq!(stream_pool(), None);
        let pool = StreamPool { pool: 7, base: 0x76_0000_0000, len: 2560 << 20, view: 0x70_0400_0000, view_len: 2560 << 20 };
        set_stream_pool(Some(pool));
        assert_eq!(stream_pool(), Some(pool));
        set_stream_pool(None);
        assert_eq!(stream_pool(), None);
    }

    #[test]
    fn the_switch_is_off_measure_or_a_number_of_frames() {
        for off in [None, Some(""), Some(" off "), Some("0")] {
            assert_eq!(parse(off), Ok(RunsIdle::Off), "{off:?}");
        }
        assert_eq!(parse(Some("measure")), Ok(RunsIdle::Measure));
        assert_eq!(parse(Some(" 60 ")), Ok(RunsIdle::Drop { frames: 60 }));
        assert_eq!(parse(Some("2")), Ok(RunsIdle::Drop { frames: 2 }));
        assert_eq!(parse(Some("100000")), Ok(RunsIdle::Drop { frames: 100_000 }));
        for bad in ["1", "100001", "-5", "on", "60f", "measure:8", "32,wire", "wired", "32,same,x"] {
            assert!(parse(Some(bad)).is_err(), "{bad}");
        }
        assert_eq!(parse(Some(" 32,wired ")), Ok(RunsIdle::Drop { frames: 32 }));
        assert_eq!(parse(Some("32, same ,wired")), Ok(RunsIdle::Drop { frames: 32 }));
        assert_eq!((tokens("32,wired"), tokens(" 32 ")), (Ok(("32", true, false)), Ok(("32", false, false))));
        assert_eq!(tokens("32,same,wired"), Ok(("32", true, true)));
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
