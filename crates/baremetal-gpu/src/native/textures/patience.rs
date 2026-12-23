//! `BAREMETAL_TEXTURE_PATIENCE=1`: the texture budget waits before it makes a texture coarse that
//! heap entries show, and brings back first what its last resort cut.
//!
//! Its waits were counted in what a phone has few of at 2.5 pictures a second. A texture was idle
//! 128 submissions after work last named it, 16 far over the budget: at about 17 submissions a
//! picture that is seven pictures, or less than one, and a look to the side and back made textures
//! coarse. The last resort acted on one look at the phone's wired memory, which jumps past its
//! ceiling for some seconds while a scene is read in and falls again by itself: in one run 34 MiB
//! past it at one look cut 1,502 textures to 4 texels a side for 68 MiB, and four minutes later
//! 2,206 were still coarse.
//!
//! With the switch:
//! - idle is a time as well, [`IDLE`] or [`FAR_IDLE`], besides the submissions. The time is taken
//!   once a submission and turned into a number of submissions, so a texture costs one comparison
//!   as before. A pause between submissions counts as [`PAUSE`] at most: nothing is idle because
//!   the title stood still.
//! - the last resort acts once wired memory was past its ceiling for [`HOLD`] of the last
//!   [`WITHIN`], at once when it is more than [`FAR_PAST`] past it, and at once for a while after
//!   the system warned ([`WARNED`]). When it acts at once it takes what is idle for [`FAR_IDLE`].
//!   What a warning itself makes the host give up (`pressure.rs`) waits for nothing, as before.
//! - what the last resort cut gets back the size it had, the last named first, once every look at
//!   wired memory for [`CALM`] found it [`ROOM`] below its ceiling: a few at a time
//!   ([`STEP_COPIES`], [`STEP_BYTES`]), with a new look before each step, and none right after a
//!   warning. Nothing else the budget restores comes before it.
//!
//! One look alone decides neither. In 19 logged runs of a phone one look in thirty, in one run one
//! in ten, found 700 MiB or more less than the looks around it, and mostly for that look only: a
//! rule that starts again at each of them would never act on memory that stays past its ceiling,
//! and one that takes each for room would bring back what it is about to cut again.
//!
//! The numbers are guesses from the runs of one phone.

use super::super::host::DescriptorBackend;
use super::super::title::Title;
use super::{FastSet, host_texture_bytes, incoming, shrink};
use baremetal_backend::resources::PresentBackend;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// How long work names a shown texture no more before levels are left off it, and how long far over
/// the budget (`shrink::far_over`).
pub(super) const IDLE: Duration = Duration::from_secs(5);
pub(super) const FAR_IDLE: Duration = Duration::from_secs(1);
/// The most the time between two submissions counts for [`IDLE`].
const PAUSE: Duration = Duration::from_secs(1);
/// The submissions whose time is kept are at least this far apart.
const GRAIN: Duration = Duration::from_millis(100);

/// How long wired memory was past its ceiling, of the last [`WITHIN`], before the last resort acts.
/// The longest peak in the logs that went by itself took 10 s, 13 at most.
pub(super) const HOLD: Duration = Duration::from_secs(15);
const WITHIN: Duration = Duration::from_secs(20);
/// How far past its ceiling it is when the last resort acts at once. One look is enough for that, so
/// the peaks must not get there: the highest of some 2,000 looks in 20 runs was 545 MiB past it, and
/// stood alone between two low ones. A GPU without memory was seen from 760 MiB past it on, and
/// mostly from 1,800.
pub(super) const FAR_PAST: u64 = 1 << 30;
/// Looks further apart than this say nothing of the time between them.
const APART: Duration = Duration::from_secs(5);
/// How long after a warning of the system the last resort acts at once and nothing it cut comes
/// back.
const WARNED: Duration = Duration::from_secs(10);

/// How far wired memory is below its ceiling when a step brings back what the last resort cut, and
/// for how long at every look; how far apart steps are (wired memory is read twice a second); and
/// what one brings back at most.
const ROOM: u64 = 256 << 20;
const CALM: Duration = Duration::from_secs(5);
const STEP: Duration = Duration::from_millis(500);
const STEP_COPIES: usize = 64;
const STEP_BYTES: u64 = 8 << 20;
/// Cut textures one step looks at, at most.
const STEP_LOOKS: usize = 4 * STEP_COPIES;

/// The system's wired memory and the ceiling set for it, in bytes, as last read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::native) struct Wired {
    /// 0: none is set.
    pub(super) ceiling: u64,
    /// `None`: it could not be read.
    pub(super) now: Option<u64>,
}

impl Wired {
    /// Bytes past the ceiling.
    pub(super) fn excess(self) -> u64 {
        self.now.filter(|_| self.ceiling != 0).map_or(0, |now| now.saturating_sub(self.ceiling))
    }

    /// Bytes left below the ceiling.
    fn room(self) -> u64 {
        self.now.map_or(0, |now| self.ceiling.saturating_sub(now))
    }
}

/// What the budget waits for. Times are since the first submission.
#[derive(Default)]
pub(in crate::native) struct Patience {
    pub(super) on: bool,
    began: Option<Instant>,
    /// The time of the submission being made.
    now: Duration,
    /// The same without the pauses between submissions ([`PAUSE`]).
    busy: Duration,
    /// Submissions and `busy` at each, [`GRAIN`] apart, the oldest first: back to [`IDLE`].
    seen: VecDeque<(u64, Duration)>,
    /// From when to when look after look found wired memory past its ceiling, the oldest first: back
    /// to [`WITHIN`].
    past: VecDeque<(Duration, Duration)>,
    /// Since when every look found [`ROOM`] below the ceiling, and the time of the last look.
    room_since: Option<Duration>,
    looked: Duration,
    warned: Option<Duration>,
    /// What the last resort cut, the last named last. Some may be whole again, or gone, by now.
    cut: VecDeque<usize>,
    /// The last step that brought some back, and whether it found any.
    stepped: Option<Duration>,
    coming: bool,
    #[cfg(test)]
    pub(super) clock: Option<Duration>,
    #[cfg(test)]
    pub(super) wired: Option<Wired>,
}

/// What became of one cut texture at a step.
enum Undone {
    /// On its way back, this many bytes larger.
    Back(u64),
    /// It does not fit in this step any more.
    Full,
    /// Its memory does not hold the levels now, or another copy of it is on its way.
    Later,
    /// Not cut any more, or gone.
    Over,
}

impl Patience {
    pub(in crate::native) fn from_env() -> Self {
        Self { on: baremetal_core::switches::TEXTURE_PATIENCE.on(), ..Self::default() }
    }

    fn time(&mut self) -> Duration {
        #[cfg(test)]
        if let Some(at) = self.clock {
            return at;
        }
        self.began.get_or_insert_with(Instant::now).elapsed()
    }

    /// Submission `serial` is being made.
    fn submission(&mut self, serial: u64) {
        let now = self.time();
        self.busy += now.saturating_sub(self.now).min(PAUSE);
        self.now = now;
        if self.seen.back().is_none_or(|&(_, at)| self.busy - at >= GRAIN) {
            self.seen.push_back((serial, self.busy));
        }
        while self.seen.get(1).is_some_and(|&(_, at)| self.busy - at >= IDLE) {
            self.seen.pop_front();
        }
    }

    /// The submissions a texture goes unnamed before it is idle at submission `serial`: `least`,
    /// and as many as were made in [`IDLE`] ([`FAR_IDLE`] if `far` over the budget). Nothing is
    /// idle while there were none that long ago.
    pub(super) fn idle(&self, least: u64, serial: u64, far: bool) -> u64 {
        if !self.on {
            return least;
        }
        let long = if far { FAR_IDLE } else { IDLE };
        let then = self.seen.iter().rev().find(|&&(_, at)| self.busy - at >= long);
        then.map_or(u64::MAX, |&(then, _)| least.max(serial.saturating_sub(then)))
    }

    /// What the look at wired memory of this submission found.
    fn look(&mut self, wired: Wired) {
        let last = std::mem::replace(&mut self.looked, self.now);
        let apart = self.now.saturating_sub(last) > APART;
        if wired.excess() > 0 {
            match self.past.back_mut().filter(|span| span.1 == last && !apart) {
                Some(span) => span.1 = self.now,
                None => self.past.push_back((self.now, self.now)),
            }
        }
        while self.past.front().is_some_and(|span| self.now.saturating_sub(span.1) >= WITHIN) {
            self.past.pop_front();
        }
        if wired.room() < ROOM {
            self.room_since = None;
        } else if self.room_since.is_none() || apart {
            self.room_since = Some(self.now);
        }
    }

    /// The system warned.
    #[cfg(any(target_vendor = "apple", test))]
    pub(super) fn warn(&mut self) {
        self.warned = Some(self.now);
    }

    /// How long wired memory was past its ceiling in the last [`WITHIN`].
    pub(super) fn past_for(&self) -> Duration {
        let from = self.now.saturating_sub(WITHIN);
        self.past.iter().map(|&(began, ended)| ended.saturating_sub(began.max(from))).sum()
    }

    /// Whether the last resort may act with wired memory `excess` bytes past its ceiling.
    pub(super) fn acts(&self, excess: u64) -> bool {
        !self.on || self.urgent(excess) || self.past_for() >= HOLD
    }

    /// Whether memory is so short that the last resort waits for nothing.
    fn urgent(&self, excess: u64) -> bool {
        excess > FAR_PAST || self.warned_lately()
    }

    /// Whether every look for [`CALM`] found room for what the last resort cut.
    fn calm(&self) -> bool {
        self.room_since.is_some_and(|since| self.now.saturating_sub(since) >= CALM)
    }

    fn warned_lately(&self) -> bool {
        self.warned.is_some_and(|at| self.now.saturating_sub(at) < WARNED)
    }

    /// Texture `key` was cut, or could not be brought back yet.
    pub(super) fn cut_again(&mut self, key: usize) {
        self.cut.push_front(key);
    }
}

impl<B: PresentBackend + DescriptorBackend> Title<B> {
    /// Wired memory against its ceiling, read at most twice a second.
    pub(super) fn wired(&self) -> Wired {
        #[cfg(test)]
        if let Some(wired) = self.patience.wired {
            return wired;
        }
        shrink::wired()
    }

    /// The time of the submission being made, and its look at wired memory.
    pub(super) fn count_patience(&mut self) {
        if !self.patience.on {
            return;
        }
        self.patience.submission(self.budget.serial);
        let wired = self.wired();
        self.patience.look(wired);
    }

    /// The submissions a shown texture goes unnamed before the last resort may cut it: `least`, and
    /// as many as took [`IDLE`], or [`FAR_IDLE`] when it acts at once.
    pub(super) fn cold_idle(&self, least: u64) -> u64 {
        let urgent = self.patience.urgent(self.wired().excess());
        self.patience.idle(least, self.budget.serial, urgent)
    }

    /// The last resort cut `keys`, the last named last. One that was cut before and whole in between
    /// is in the list once.
    pub(super) fn note_cuts(&mut self, keys: Vec<usize>) {
        if !self.patience.on || self.wired().ceiling == 0 {
            return;
        }
        let (shrunk, new) = (&self.shrunk, keys.iter().copied().collect::<FastSet<usize>>());
        self.patience.cut.retain(|k| shrunk.contains(k) && !new.contains(k));
        self.patience.cut.extend(keys);
    }

    /// Textures the last resort cut that are not back yet, for the log.
    pub(super) fn cut_now(&self) -> usize {
        self.patience.cut.iter().filter(|k| self.shrunk.contains(k)).count()
    }

    /// Once wired memory has had room below its ceiling for a while, a few textures the last resort
    /// cut get back the size they had. Whether the rest of what the budget made smaller waits: some
    /// still come back, or wait for room.
    pub(super) fn undo_cuts(&mut self) -> bool {
        if self.patience.cut.is_empty() {
            return false;
        }
        if !self.patience.calm() || self.patience.warned_lately() {
            return true;
        }
        let now = self.patience.now;
        if self.patience.stepped.is_some_and(|at| now.saturating_sub(at) < STEP) {
            return self.patience.coming;
        }
        self.patience.stepped = Some(now);
        let (mut copies, mut bytes, mut later) = (0, 0, Vec::new());
        for _ in 0..STEP_LOOKS {
            if copies == STEP_COPIES {
                break;
            }
            let Some(key) = self.patience.cut.pop_back() else { break };
            match self.undo_cut(key, STEP_BYTES - bytes, bytes == 0) {
                Undone::Back(more) => {
                    copies += 1;
                    bytes = (bytes + more).min(STEP_BYTES);
                }
                Undone::Full => {
                    self.patience.cut.push_back(key);
                    break;
                }
                Undone::Later => later.push(key),
                Undone::Over => {}
            }
        }
        for key in later {
            self.patience.cut_again(key);
        }
        shrink::count_undone(copies as u64);
        self.patience.coming = copies != 0;
        self.patience.coming
    }

    /// Cut texture `key` gets back the size it had: at most `shrink::TAIL_SIDE` texels a side, since
    /// the budget shrinks larger ones to that before its last resort looks at them. Not one that
    /// takes more than `left` bytes, unless it is the `first` of the step.
    fn undo_cut(&mut self, key: usize, left: u64, first: bool) -> Undone {
        // The smaller copy is not there yet: the texture still has its levels, and is about to lose
        // them (`incoming.rs`).
        if self.incoming.is_wished(key) {
            return Undone::Later;
        }
        let Some(t) = self.textures.get(&key).filter(|t| self.shrunk.contains(&key) && !t.kept_from_memory()) else {
            return Undone::Over;
        };
        let floor = t.info.dropped_levels();
        let had = shrink::tail_levels(t.info.layout.mips.len(), t.info.width.max(t.info.height)).max(floor);
        // The bytes of a kept covered copy are not in its memory any more (`kept.rs`): only work
        // that names it says it reads what is there now.
        if t.dropped <= had || self.kept.contains(key) {
            return Undone::Over;
        }
        let Some(levels) = incoming::finest_mapped(&t.info, &self.host.memory(), had).filter(|&l| l < t.dropped) else {
            return Undone::Later;
        };
        let Some(desc) = t.info.host_desc_without(levels) else { return Undone::Over };
        let more = host_texture_bytes(&desc).saturating_sub(t.host_bytes);
        if more > left && !first {
            return Undone::Full;
        }
        // A large array: it waits until work names it.
        if more > ROOM / 4 {
            return Undone::Over;
        }
        if self.fills_first(key) {
            return if self.wish_uncut(key, levels) { Undone::Back(more) } else { Undone::Later };
        }
        if self.replace_levels(key, levels, &desc, floor).is_none() {
            return Undone::Later;
        }
        if levels <= floor {
            self.shrunk.remove(&key);
        }
        Undone::Back(more)
    }
}

#[cfg(test)]
#[path = "patience_tests.rs"]
pub(super) mod tests;
