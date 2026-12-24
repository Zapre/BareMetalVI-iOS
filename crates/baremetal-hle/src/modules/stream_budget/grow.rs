//! A budget of streamed memory that grows by need (`BAREMETAL_STREAM_GROW`).
//!
//! A phone starts with a budget of 2,048 MiB (`BAREMETAL_STREAM_BUDGET_MIB`); with more from the start the way into
//! the world stood still more than once. A scene of the city wants 2,104 to 2,317 MiB, some up to 3,072, so in play
//! the title refuses its own requests for as long as it draws one, and what it had to drop comes back blurred. With
//! room the refusals end within seconds. So the budget is raised in play, a little at a time, while the title refuses
//! and the phone has room. The numbers below are from the phone's logs, most of 23 December 2026 (build 2141).
//!
//! **In the world** is where frames draw [`WORLD_DRAWS`] or more. Before the first frame of a world (start, films,
//! menu, loading screens) no frame had more than 53 draws, and that first frame had 2,102 at the least. Time counts
//! only while frames come: one that stands says nothing, and its flag of a refusal is an old one.
//!
//! With `BAREMETAL_STREAM_MARGIN_MIB` the title's fit of its texture levels leaves that much free, so that it refuses
//! nothing: a pool filled up to about that margin counts as a refusal then ([`full_to_margin`]), or no budget would grow.
//!
//! **Only the pool's budget grows**, not the ten category budgets below it. The refusal goes by the pool alone
//! (+0x14c6cb). With the categories left at 51 % of the title's own and room in the pool the use came to rest at
//! 2,278 to 2,317 MiB, at 64 % at 2,290 to 2,430, at 77 % at 2,104 to 2,251: they do not decide what a scene holds.
//!
//! **Down again** it comes in two cases, and never under the use and one step of room: at a budget of just its use
//! the title refuses everything until it has let go of the rest, 70 and 170 seconds in the two cases on record.
//!
//! - No frame of a world for [`GONE`]: a load, or the menu. The next world is entered with what the first one was. A
//!   frame that stands counts too while less than half of the budget is in use: with a world it was 68 % or more.
//! - Memory runs short (the system's warning, or the wired memory past its ceiling for [`LONG`] of the last
//!   [`WITHIN`]). Nothing is raised for [`REST`] then. What the title holds it keeps: only it can let go of that.
//!
//! So what the title has filled stays, whatever the phone's memory does later. For that reason nothing is raised for
//! [`REST`] after any look past the ceiling, and the most to grow to is to be what the scenes want, not all there is:
//! 2,560 MiB leaves a step over the 2,430 above.
//!
//! The budget is written by `title_values` alone (`hold`), which takes the larger of what is asked for here and of
//! `tex_budget` there.

use std::collections::VecDeque;
use std::time::Duration;

use super::{MIB, page_up};
use baremetal_gpu::native::wired_room::OWN;

/// One raise. The title reads 250 to 470 MiB in five seconds at that time, so it is filled within a look or two; and
/// it adds about 80 MiB to the phone's wired memory (1,024 MiB added 577 and 662).
const STEP: u64 = 128 * MIB;
/// The time between two raises, over which the looks before one are weighed. Where a raise is enough the refusals end
/// within five seconds.
const PAUSE: Duration = Duration::from_secs(10);
/// The time in the world before the first raise.
const SETTLED: Duration = Duration::from_secs(45);
/// The draws of a frame of a world, at the least (module docs).
const WORLD_DRAWS: u64 = 300;

/// Whether `frames` new frames with `draws` draws in all are a world's (module docs).
pub(crate) fn draws_a_world(frames: u64, draws: u64) -> bool {
    frames > 0 && draws >= frames.saturating_mul(WORLD_DRAWS)
}

/// Time with other frames only after which the world is gone. A load takes 61 to 123 s.
const GONE: Duration = Duration::from_secs(20);
/// Wired memory that stays free under the ceiling (`BAREMETAL_TEXTURE_WIRED_CEILING_MB`), past which our side cuts
/// textures down. With 2,048 MiB the phone never had more than 6,045 to 6,296 MiB wired, by the run, and within ten
/// seconds 180 MiB or more come on top once in ten times, 290 once in twenty.
const MARGIN: u64 = 512 * MIB;
/// What the app must have left. All eight steps together take 240 to 280 MiB of it, and under 600 MiB the memory
/// relief starts to give things back.
const LEAST_LEFT: u64 = 1280 * MIB;
/// The time the wired memory was past its ceiling, of the last [`WITHIN`], that counts as short of memory. The longest
/// on record that went by itself was 10 s. Not every look has to find it so: one in thirty reads 700 MiB or more under
/// those around it.
const LONG: Duration = Duration::from_secs(30);
const WITHIN: Duration = Duration::from_secs(40);
/// The time without a raise after memory ran short, and after each look that found wired memory past its ceiling.
const REST: Duration = Duration::from_secs(60);
/// The most one look counts for: the thread may have waited, or the app slept.
const LOOK_MOST: Duration = Duration::from_secs(6);

/// `BAREMETAL_STREAM_GROW`: the most the budget may grow to, in bytes; `None` when it is not to grow (unset, empty,
/// `off` or `0`). From 2,048 MiB, what a phone starts with, to 3,977, the title's own.
pub(crate) fn parse(raw: Option<&str>) -> Result<Option<u64>, String> {
    let Some(raw) = raw.map(str::trim).filter(|r| !r.is_empty() && !matches!(*r, "off" | "0")) else {
        return Ok(None);
    };
    match raw.parse::<u64>() {
        Ok(mib) if (2048..=3977).contains(&mib) => Ok(Some(mib * MIB)),
        _ => Err(format!(
            "BAREMETAL_STREAM_GROW={raw}: expected a number of MiB from 2048 to 3977, or off; the budget does not grow"
        )),
    }
}

/// `BAREMETAL_STREAM_MARGIN_MIB` in bytes, read as the lift reads it (`stream_patch.h`): the digits it begins with, 256
/// at the most.
pub(crate) fn margin(raw: Option<&str>) -> u64 {
    let digits = raw.unwrap_or("").bytes().take_while(u8::is_ascii_digit);
    digits.fold(0, |n: u64, d| (n * 10 + u64::from(d - b'0')).min(256)) * MIB
}

/// Whether the pool is as full as the title's fit makes it when it leaves `margin` free (0: it leaves none). The fit
/// rests within half of the margin of it, and what let-go textures give back comes two frames later.
fn full_to_margin(free: u64, margin: u64) -> bool {
    margin != 0 && free <= margin + margin / 2 + 16 * MIB
}

/// What the names of `title_values` say about the budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ByHand {
    Nothing,
    /// So many bytes at the least (`tex_budget=<n>`): the larger one counts, and this one has no limit here.
    AtLeast(u64),
    /// The title's own (`tex_budget=title`, `off`): nothing grows.
    Leave,
}

/// What there is at one look. Memory is in bytes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Look {
    /// The time since the look before.
    pub after: Duration,
    /// The title's frames and the draws it recorded, since its start.
    pub frame: u64,
    pub draws: u64,
    pub used: u64,
    pub budget: u64,
    /// The title refused a hand-out since its last frame.
    pub refused: bool,
    /// What the title's fit of its texture levels leaves free ([`margin`]).
    pub margin: u64,
    /// The pool's size: a budget cannot be larger.
    pub pool: u64,
    /// The phone's wired memory as it counts and its ceiling (0: none); `hidden`: it is or just was past it, but the phone has
    /// room and nothing of that counts (`BAREMETAL_WIRED_ROOM_MB`).
    pub wired: u64,
    pub ceiling: u64,
    pub hidden: bool,
    /// What the app may still take.
    pub left: u64,
    /// The system's memory warnings since the start.
    pub warnings: u64,
    /// Relief holds the budget up for a frame that stood (`BAREMETAL_STREAM_RELIEF`).
    pub relief: bool,
}

/// One look, as it counts for a raise.
#[derive(Debug, Clone, Copy)]
struct Weighed {
    after: Duration,
    /// The title drew its world and refused its own streaming with less than a step of its budget left, or had filled
    /// the budget up to its margin.
    refused: bool,
    room: bool,
}

/// The growth from one look to the next.
#[derive(Debug, Default)]
pub(crate) struct Growth {
    /// The most to grow to.
    most: u64,
    /// At the last look that found new frames.
    frame: u64,
    draws: u64,
    warnings: u64,
    /// The time in the world, and the time since with other frames only.
    world: Duration,
    gone: Duration,
    /// The looks that make up [`WITHIN`], and whether each found wired memory past its ceiling.
    over: VecDeque<(Duration, bool)>,
    /// What is left of [`REST`] since the last of those that did, and since memory ran short, with its reason.
    wary: Duration,
    rest: Duration,
    short: &'static str,
    /// The last looks that make up [`PAUSE`]: none from before the last step.
    looks: VecDeque<Weighed>,
    /// The budget asked for (0: none), and the one there is without it.
    wish: u64,
    start: u64,
}

impl Growth {
    pub(crate) fn new(most: u64) -> Growth {
        Growth { most, ..Growth::default() }
    }

    /// The line of the start: that the budget is to grow. Its raises are the next one, and there may be none.
    pub(crate) fn begins(&self) -> String {
        format!(
            "the pool's budget is to grow by need, {} MiB at a time to {} MiB at most (BAREMETAL_STREAM_GROW); first after {} s in the world",
            STEP / MIB,
            self.most / MIB,
            SETTLED.as_secs()
        )
    }

    /// The budget asked for, in bytes; 0 while none is.
    pub(crate) fn wish(&self) -> u64 {
        self.wish
    }

    /// One look. When another budget is asked for from now on, that is the line for the log.
    pub(crate) fn look(&mut self, l: &Look, hand: ByHand) -> Option<String> {
        let after = l.after.min(LOOK_MOST);
        let world = self.count(l, after);
        self.weigh_memory(l, after);
        let least = match hand {
            ByHand::Nothing => 0,
            ByHand::AtLeast(bytes) => bytes,
            ByHand::Leave => {
                self.wish = 0;
                self.looks.clear();
                return None;
            }
        };
        if self.wish <= least {
            self.wish = 0;
        }
        // Relief takes back itself what it has raised.
        if l.budget == 0 || l.relief {
            self.looks.clear();
            return None;
        }
        if self.wish == 0 {
            self.start = l.budget;
        }
        let free = l.budget.saturating_sub(l.used);
        let refused = world && (l.refused && free < STEP || full_to_margin(free, l.margin));
        let room = (l.ceiling == 0 || l.wired + MARGIN <= l.ceiling) && l.left >= LEAST_LEFT;
        self.weigh(Weighed { after, refused, room });

        if self.gone >= GONE {
            let to = self.take_back(l, least)?;
            return Some(format!(
                "pool back from {} to {} MiB: no frame of a world for {} s (a load, or the menu), {} MiB in use; the next raise comes after {} s in the world",
                l.budget / MIB,
                to / MIB,
                GONE.as_secs(),
                l.used / MIB,
                SETTLED.as_secs()
            ));
        }
        if !self.rest.is_zero() {
            let to = self.take_back(l, least)?;
            return Some(format!(
                "pool lowered from {} to {} MiB, by what nobody used ({} MiB in use): {}; wired {} MiB of {}, {} MiB left for the app; no raise for {} s after that",
                l.budget / MIB,
                to / MIB,
                l.used / MIB,
                self.short,
                l.wired / MIB,
                l.ceiling / MIB,
                l.left / MIB,
                REST.as_secs()
            ));
        }
        // The last one is not there yet: it comes at the end of a frame.
        if self.wish > l.budget {
            return None;
        }
        let time = |of: &dyn Fn(&Weighed) -> bool| self.looks.iter().filter(|w| of(w)).map(|w| w.after).sum::<Duration>();
        let (all, against) = (time(&|_| true), time(&|w| w.refused));
        let to = l.budget.saturating_add(STEP).min(self.most).min(l.pool);
        let ready = refused
            && self.world >= SETTLED
            && self.wary.is_zero()
            && all >= PAUSE
            && against * 2 >= all
            && self.looks.iter().all(|w| w.room);
        if !ready || to <= l.budget {
            return None;
        }
        let looks = (self.looks.iter().filter(|w| w.refused).count(), self.looks.len());
        self.wish = to;
        self.looks.clear();
        Some(format!(
            "pool raised from {} to {} MiB (at most {}): the title refused its streaming{} in {} of the last {} looks ({} s) with {} MiB in use, {} s in the world; wired {} MiB of {}, {} MiB left for the app",
            l.budget / MIB,
            to / MIB,
            self.most / MIB,
            if l.margin == 0 { "" } else { " or had filled its pool up to the margin" },
            looks.0,
            looks.1,
            all.as_secs(),
            l.used / MIB,
            self.world.as_secs(),
            l.wired / MIB,
            l.ceiling / MIB,
            l.left / MIB
        ))
    }

    /// Counts the time in the world and out of it: whether this look found new frames of one.
    fn count(&mut self, l: &Look, after: Duration) -> bool {
        let frames = l.frame.saturating_sub(self.frame);
        let world = draws_a_world(frames, l.draws.saturating_sub(self.draws));
        // The draws of a frame that still stands count for it once it is over.
        let stands = l.frame == self.frame;
        if !stands {
            (self.frame, self.draws) = (l.frame, l.draws);
        }
        if world {
            self.gone = Duration::ZERO;
            self.world += after;
        } else if !stands || l.used < l.budget / 2 {
            self.gone += after;
            if self.gone >= GONE {
                self.world = Duration::ZERO;
            }
        }
        world
    }

    /// Whether memory runs short, by the system's word or by the wired memory.
    fn weigh_memory(&mut self, l: &Look, after: Duration) {
        self.rest = self.rest.saturating_sub(after);
        let past = l.ceiling != 0 && l.wired > l.ceiling;
        self.wary = if past { REST } else { self.wary.saturating_sub(after) };
        self.over.push_back((after, past));
        let mut all: Duration = self.over.iter().map(|o| o.0).sum();
        while let Some(first) = self.over.front().filter(|o| all - o.0 >= WITHIN) {
            all -= first.0;
            self.over.pop_front();
        }
        let over: Duration = self.over.iter().filter(|o| o.1).map(|o| o.0).sum();
        // While another program's memory is let be the phone has room. The app itself may still be near its own limit.
        let foreign = l.hidden && l.left >= OWN;
        if l.warnings != self.warnings && !foreign {
            (self.rest, self.short) = (REST, "the system warned that memory is short");
        } else if over >= LONG {
            (self.rest, self.short) = (REST, "wired memory was past its ceiling for 30 of the last 40 s");
        }
        self.warnings = l.warnings;
    }

    /// Adds a look and drops those that are not needed any more for a whole [`PAUSE`].
    fn weigh(&mut self, look: Weighed) {
        self.looks.push_back(look);
        let mut all: Duration = self.looks.iter().map(|w| w.after).sum();
        while let Some(first) = self.looks.front().filter(|w| all - w.after >= PAUSE) {
            all -= first.after;
            self.looks.pop_front();
        }
    }

    /// Asks for no more than the use and a step of room, or for nothing where the budget without ours has that: what
    /// the budget becomes, if that is a whole step less than now, or the end of it.
    fn take_back(&mut self, l: &Look, least: u64) -> Option<u64> {
        let without = self.start.max(least);
        let to = page_up(l.used).saturating_add(STEP).max(without);
        if self.wish == 0 || to >= l.budget || (to > without && l.budget - to < STEP) {
            return None;
        }
        self.wish = if to > without { to } else { 0 };
        self.looks.clear();
        Some(to)
    }
}

#[cfg(test)]
#[path = "grow_tests.rs"]
mod tests;
