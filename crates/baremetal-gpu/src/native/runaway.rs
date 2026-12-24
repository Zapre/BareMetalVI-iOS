//! An end to a command list the title fills without one.
//!
//! On 24 December 2026 a loop of the title's that never ended (its face networks, see `face_turns` in
//! `baremetal-hle`) recorded 4,194,304 dispatches into one command list within seconds. The next doubling of
//! the list's memory was 1.8 GB in one piece, which the phone refused, and the app aborted. Whatever makes
//! the title do that, a list does not have to grow with it.
//!
//! Past [`MOST`] compute commands since its `Reset` a list takes no more of them. The first one left out is
//! said in the log, once for each list, with what it would have run, whether the last ones were all the
//! same, and where the title is (the hook of [`set_where`]). What was recorded before stays as it is.
//!
//! The title's loop goes on if it has no end: this keeps the app from ending, not the title from standing
//! still. Each command left out therefore waits a millisecond, so that such a loop costs no power.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

/// The most compute commands (dispatches of any kind, an indirect one is one) a list takes. On the phone in
/// December 2026 the title made at most 4,310 direct ones a frame, over all lists. A looser count, by heap
/// lookups and with indirect ones, has 17,000 a frame at most on 24 December and 52,000 in an older build's
/// first frames of the world. This is 5 times the highest of these, 59 MB of commands, and a 16th of what the
/// endless list had.
pub(crate) const MOST: u32 = 1 << 18;

/// How many of the last commands [`Repeats`] looks at.
pub(crate) const LOOKED_AT: usize = 4096;

/// The most lists that are written about.
const SAID: u32 = 8;

const REST: Duration = Duration::from_millis(1);

/// The compute commands of a list since its `Reset`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Count(u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Next {
    Record,
    /// Left out; `first` for the first one of the list.
    LeaveOut { first: bool },
}

impl Count {
    /// Whether the list takes one more.
    pub(crate) fn next(&mut self) -> Next {
        if self.0 < MOST {
            self.0 += 1;
            return Next::Record;
        }
        let first = self.0 == MOST;
        self.0 = MOST + 1;
        Next::LeaveOut { first }
    }
}

/// How many different programs and different commands (program, arguments and groups) the last commands of a
/// list are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Repeats {
    pub looked_at: usize,
    pub programs: usize,
    pub commands: usize,
}

/// Counts them; each command is its program and a hash of all of it.
pub(crate) fn repeats(last: impl Iterator<Item = (u32, u64)>) -> Repeats {
    let (mut programs, mut commands) = (std::collections::HashSet::new(), std::collections::HashSet::new());
    let looked_at = last.take(LOOKED_AT).map(|(program, all)| (programs.insert(program), commands.insert(all))).count();
    Repeats { looked_at, programs: programs.len(), commands: commands.len() }
}

impl std::fmt::Display for Repeats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the last {} were {} different ones of {} programs", self.looked_at, self.commands, self.programs)
    }
}

/// Says where the title is, on the thread that records: its calls, and what it knows of its own lists.
static WHERE: OnceLock<fn() -> String> = OnceLock::new();

pub fn set_where(hook: fn() -> String) {
    let _ = WHERE.set(hook);
}

/// After a compute command of `list` was left out, with the list not locked: `what` it was, for the first.
pub(crate) fn left_out(list: usize, what: Option<String>) {
    static LISTS: AtomicU32 = AtomicU32::new(0);
    if let Some(what) = what
        && LISTS.fetch_add(1, Ordering::Relaxed) < SAID
    {
        let title = WHERE.get().map_or_else(String::new, |at| at());
        tracing::error!(
            "command list {list:#x} without an end: it has {MOST} compute commands, no more are recorded until its Reset; the first left out: {what}; {title}"
        );
    }
    std::thread::sleep(REST);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_takes_so_many_compute_commands_and_says_once_that_it_is_full() {
        let mut count = Count::default();
        assert!((0..MOST).all(|_| count.next() == Next::Record));
        assert_eq!(count.next(), Next::LeaveOut { first: true });
        assert!((0..3 * MOST).all(|_| count.next() == Next::LeaveOut { first: false }));
    }

    #[test]
    fn a_reset_list_takes_commands_again() {
        let mut list = crate::native::title::TitleList::<crate::native::host::mirror_tests::Recording>::default();
        while list.compute.next() == Next::Record {}
        list.reset();
        assert_eq!(list.compute.next(), Next::Record);
    }

    #[test]
    fn the_same_command_over_and_over_is_told_from_many() {
        let told = repeats((0..10_000).map(|_| (7, 1)));
        assert_eq!(told, Repeats { looked_at: LOOKED_AT, programs: 1, commands: 1 });
        assert_eq!(told.to_string(), "the last 4096 were 1 different ones of 1 programs");
        assert_eq!(repeats((0..300).map(|i| (i % 3, u64::from(i)))), Repeats { looked_at: 300, programs: 3, commands: 300 });
    }
}
