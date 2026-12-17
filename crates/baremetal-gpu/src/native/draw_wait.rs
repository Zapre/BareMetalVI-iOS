//! `BAREMETAL_DRAW_WAIT_S`: how long a frame may hold for the new pipelines of its draws.
//!
//! A frame has a budget for new pipelines, counted from the first one it makes
//! ([`FrameBudget`]). Inside it a draw waits for its pipeline: the translation of its
//! shaders, the library the PC converts, Metal's compile. Past it the pipeline is put off and
//! the draw is dropped for that frame, while the compile goes on for a later one. That is the
//! cap that keeps a cold frame of a thousand first binds from looking like a freeze.
//!
//! Ten seconds is the cap unless the switch gives another. A phone's first frame of a cutscene
//! bound 173 render pipelines no earlier run had bound; the 58 compiles Metal timed in it took
//! 16.5 s between them, so the frame spent its ten seconds and the draws of the pipelines asked
//! for after that were dropped, 84 of them by the next report: objects missing, and passes
//! reading targets their dropped draws had not filled. With a longer budget such a frame is held
//! until its pipelines are made and is drawn whole. Compute dispatches have their own wait
//! (`compute_hold`), whatever this budget says.

use std::time::{Duration, Instant};

/// How long a frame may run, from its first new host pipeline, before pipelines whose shaders
/// are not translated yet are put off ([`FrameBudget`]), unless the switch says ([`seconds`]):
/// well under the title's 30 s watchdog.
pub(crate) const FIRST_BIND_BUDGET: Duration = Duration::from_secs(10);

/// When the current frame made its first new host pipeline. Wall time, not time spent making
/// pipelines: the frame's thread also translates inline elsewhere (rectangle lists, extra
/// parameters, thread counts), and the watchdog counts all of it.
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub(crate) struct FrameBudget {
    frame: u64,
    started: Option<Instant>,
    /// [`FrameBudget::spend`] was called for this frame: none of its budget is left, whatever
    /// time has passed, and a compile crashed Metal's compiler to take it.
    crashed: bool,
}

#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
impl FrameBudget {
    pub(crate) const fn new() -> Self {
        FrameBudget { frame: 0, started: None, crashed: false }
    }

    /// What frame `frame`, making a new pipeline at `now`, has left of `budget` since its first
    /// (zero: spent).
    pub(crate) fn left(&mut self, frame: u64, now: Instant, budget: Duration) -> Duration {
        if frame != self.frame || self.started.is_none() {
            *self = FrameBudget { frame, started: Some(now), crashed: false };
        }
        if self.crashed {
            return Duration::ZERO;
        }
        self.started.map_or(budget, |t| budget.saturating_sub(now.saturating_duration_since(t)))
    }

    /// Spends what frame `frame` has left of its budget: [`Self::left`] is zero for it from `now`
    /// on, and the next frame starts with the full budget again, as one that never spends. A
    /// compile that crashed Metal's compiler spends its frame: the frame's other new pipelines
    /// are put off rather than each paying a crash of its own (issue #181).
    pub(crate) fn spend(&mut self, frame: u64, now: Instant) {
        if frame != self.frame || self.started.is_none() {
            *self = FrameBudget { frame, started: Some(now), crashed: false };
        }
        self.crashed = true;
    }

    /// Whether a compile that crashed Metal's compiler spent this frame, rather than the frame
    /// running out of time. The compiler service may be down for the rest of such a frame, so it
    /// gets no new pipeline at all; a frame merely past its time still gets the short wait a
    /// pipeline the archive holds takes. False for the next frame.
    pub(crate) fn spent_by_crash(&self) -> bool {
        self.crashed
    }
}

/// The most the switch gives: a compile that never ends must still let its frame go.
const MOST: u64 = 120;

/// The frame's budget the switch's value gives: whole seconds from 1 to [`MOST`] (more is
/// [`MOST`]). Unset, empty, 0 or not a number: the default, [`FIRST_BIND_BUDGET`].
pub(crate) fn seconds(raw: Option<&str>) -> Duration {
    match raw.map(str::trim).and_then(|text| text.parse::<u64>().ok()) {
        Some(s) if s > 0 => Duration::from_secs(s.min(MOST)),
        _ => FIRST_BIND_BUDGET,
    }
}

/// The frame's budget for new pipelines (the switch is read once).
#[cfg(target_vendor = "apple")]
pub(super) fn budget() -> Duration {
    static BUDGET: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *BUDGET.get_or_init(|| {
        let raw = baremetal_core::switches::DRAW_WAIT_S.var().ok();
        let budget = seconds(raw.as_deref());
        if raw.is_some() {
            tracing::info!(seconds = budget.as_secs(), "a frame holds this long for the new pipelines of its draws before the rest are put off (BAREMETAL_DRAW_WAIT_S)");
        }
        budget
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_gives_the_frames_budget_in_seconds() {
        assert_eq!(seconds(None), FIRST_BIND_BUDGET);
        assert_eq!(seconds(Some("")), FIRST_BIND_BUDGET);
        assert_eq!(seconds(Some(" 30 ")), Duration::from_secs(30));
        assert_eq!(seconds(Some("1")), Duration::from_secs(1));
        // No frame is held without end, and what is no number of seconds changes nothing.
        assert_eq!(seconds(Some("100000")), Duration::from_secs(120));
        assert_eq!(seconds(Some("0")), FIRST_BIND_BUDGET);
        assert_eq!(seconds(Some("-5")), FIRST_BIND_BUDGET);
        assert_eq!(seconds(Some("long")), FIRST_BIND_BUDGET);
    }

    /// The phone's frame 1626: its new pipelines were asked for over some 16.5 s of compiles. With
    /// the default budget the pipelines asked for after ten seconds get no wait and their draws
    /// are dropped; with 30 each of them is still waited for, and the next frame starts whole.
    #[test]
    fn a_longer_budget_still_waits_where_the_default_has_put_draws_off() {
        let first = Instant::now();
        let asked = [0.0, 4.0, 9.5, 10.5, 13.0, 16.5].map(|s| first + Duration::from_secs_f64(s));
        let waits = |budget: Duration| {
            let mut frame = FrameBudget::new();
            asked.map(|at| frame.left(1626, at, budget))
        };
        let default = waits(seconds(None));
        assert_eq!(default.map(|left| left.is_zero()), [false, false, false, true, true, true]);
        let longer = waits(seconds(Some("30")));
        assert!(longer.iter().all(|left| !left.is_zero()), "{longer:?}");
        assert_eq!(longer[5], Duration::from_secs_f64(13.5));
        // The cap is a frame's: the next one has the whole budget again.
        let mut frame = FrameBudget::new();
        assert_eq!(frame.left(1626, first + Duration::from_secs(40), seconds(Some("30"))), Duration::from_secs(30));
        assert!(frame.left(1626, first + Duration::from_secs(75), seconds(Some("30"))).is_zero());
        assert_eq!(frame.left(1627, first + Duration::from_secs(76), seconds(Some("30"))), Duration::from_secs(30));
    }
}
