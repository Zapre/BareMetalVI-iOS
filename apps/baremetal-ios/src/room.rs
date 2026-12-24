//! The room that is really empty on the phone, and what the app decides by it. Plain Rust, tested on the PC with a
//! made-up phone; `room_watch.rs` reads the real one.
//!
//! "Really empty" is the file system's own count of free blocks (`statfs`). iOS also tells how much there could be
//! "for important use", which counts what it could clear: 55 GB more on this phone, of which it cleared nothing in 73
//! starts of the game between 56 and 7 GB really empty (22 to 24 December 2026). So that figure decides nothing here.
//!
//! Playing needs room. iOS writes the pages of the game's memory pools to their files, 570 to 1,230 MiB a minute, and
//! the game touched up to 4.7 GB of them in the runs of 24 December. What becomes of a page that finds no room is not
//! known. The lowest start that is known to have run is 7.13 GB.
//!
//! Not here on purpose: asking iOS to clear room, by setting aside more than is empty in one piece (`F_PREALLOCATE`
//! with `F_ALLOCATEALL`). Granted, it leaves what iOS cleared less what was asked beyond the empty room, which nobody
//! can say beforehand and may be nothing, for the whole phone, until the file is given back.

use std::time::Duration;

/// Room is counted as phones and shops do: a megabyte is a million bytes.
pub const MB: u64 = 1_000_000;

/// The game starts by itself with this much really empty (`BAREMETAL_START_ROOM_MB`).
pub const START_MB: u64 = 7_000;

/// `BAREMETAL_START_ROOM_MB` in bytes; 0: the start never asks. What is no number leaves the default, and says so.
pub fn start_limit(raw: Option<&str>) -> (u64, Option<String>) {
    let default = START_MB * MB;
    match raw.map(str::trim).filter(|r| !r.is_empty()) {
        None => (default, None),
        Some("off") => (0, None),
        Some(raw) => match raw.parse::<u64>().ok().and_then(|mb| mb.checked_mul(MB)) {
            Some(limit) => (limit, None),
            None => (
                default,
                Some(format!(
                    "BAREMETAL_START_ROOM_MB={raw}: expected a number of megabytes, 0 or off; {START_MB} counts"
                )),
            ),
        },
    }
}

/// A start that does not come by itself: too little is really empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Short {
    pub empty: u64,
    pub limit: u64,
}

/// Whether the game may start with `empty` bytes really empty. `anyway`: the player was asked and said so. A phone that
/// does not tell its room starts the game: the question would have no number to show.
pub fn may_start(empty: Option<u64>, limit: u64, anyway: bool) -> Result<(), Short> {
    match empty {
        Some(empty) if empty < limit && !anyway => Err(Short { empty, limit }),
        _ => Ok(()),
    }
}

/// Gigabytes with one digit after the point, never rounded up: 6.99 GB must not pass for the 7 that are asked for.
fn down(bytes: u64) -> String {
    let tenths = bytes / (100 * MB);
    format!("{}.{} GB", tenths / 10, tenths % 10)
}

/// The limit as it was set: `7 GB`, `7.13 GB`.
fn exact(bytes: u64) -> String {
    let text = format!("{:.3}", bytes as f64 / 1e9);
    format!("{} GB", text.trim_end_matches('0').trim_end_matches('.'))
}

/// For the log, two digits after the point, and never rounded up either: a start is refused with "6.99 GB really empty, 7
/// GB asked for", not with 7.00.
pub fn gb(bytes: u64) -> String {
    let hundredths = bytes / (10 * MB);
    format!("{}.{:02} GB", hundredths / 100, hundredths % 100)
}

impl Short {
    pub const TITLE: &'static str = "Not enough free space";
    /// Leads out of the question: nothing starts.
    pub const BACK: &'static str = "Not now";
    pub const ANYWAY: &'static str = "Start anyway";

    /// What the start page says, a paragraph each.
    pub fn text(&self) -> [String; 3] {
        [
            format!(
                "This iPhone has {} of free space. The game needs {}.",
                down(self.empty),
                exact(self.limit)
            ),
            "It writes several gigabytes while it runs. If the space runs out, the game can stop and progress since the last save is lost."
                .to_owned(),
            "Free up space in Settings > General > iPhone Storage. The free space shown there can be higher, because it includes space that iOS could clear but has not."
                .to_owned(),
        ]
    }

    /// The same for the log.
    pub fn line(&self) -> String {
        format!(
            "boot: NOT STARTED: {} really empty, {} asked for (BAREMETAL_START_ROOM_MB). The start page asks; 'Start anyway' starts it",
            gb(self.empty),
            exact(self.limit)
        )
    }
}

/// Follows the room: the first figure at once, then a line every [`Watch::SAY`] with the lowest so far.
#[derive(Debug, Default)]
pub struct Watch {
    /// What the lowest is counted from: the app's start, then the game's.
    from: Option<(Duration, u64)>,
    game: bool,
    lowest: Option<(Duration, u64)>,
    said: Option<Duration>,
    /// The longest a reading took: what this costs, in the log of every run.
    longest: Duration,
    /// The phone was asked and did not tell.
    silent: bool,
}

impl Watch {
    /// Time between two looks. iOS writes up to 20 MiB a second for the game: a look every 10 s could miss the lowest
    /// by 200 MiB.
    pub const LOOK: Duration = Duration::from_secs(2);
    /// Time between two lines.
    pub const SAY: Duration = Duration::from_secs(10);

    /// The game starts at `at` with `empty`: the lowest is counted anew, so that its distance from here is what the game
    /// took.
    pub fn game_starts(&mut self, at: Duration, empty: Option<u64>) -> Option<String> {
        let empty = empty?;
        self.from = Some((at, empty));
        self.lowest = self.from;
        self.said = Some(at);
        self.game = true;
        Some(format!(
            "room: the game starts with {} really empty",
            gb(empty)
        ))
    }

    /// One look, `at` after the app's start, that took `took`. A line when one is due.
    pub fn look(&mut self, at: Duration, empty: Option<u64>, took: Duration) -> Option<String> {
        self.longest = self.longest.max(took);
        let Some(empty) = empty else {
            let first = !std::mem::replace(&mut self.silent, true);
            return first
                .then(|| "room: the phone does not tell how much is really empty".to_owned());
        };
        let (_, start) = *self.from.get_or_insert((at, empty));
        let lowest = match self.lowest {
            Some(lowest) if lowest.1 <= empty => lowest,
            _ => (at, empty),
        };
        self.lowest = Some(lowest);
        let Some(said) = self.said else {
            self.said = Some(at);
            return Some(format!(
                "room: {} really empty at the app's start",
                gb(empty)
            ));
        };
        if at.saturating_sub(said) < Self::SAY {
            return None;
        }
        self.said = Some(at);
        Some(format!(
            "room: {} really empty, lowest {} at {} s, {} less than at the {} start; a reading takes {} us at most",
            gb(empty),
            gb(lowest.1),
            lowest.0.as_secs(),
            gb(start.saturating_sub(lowest.1)),
            if self.game { "game's" } else { "app's" },
            self.longest.as_micros()
        ))
    }
}

/// When the count of shader files is told: a minute after the game's start, and with the first pictures of a world,
/// where the loading ends. Once each.
#[derive(Debug, Default)]
pub struct Told {
    minute: bool,
    world: bool,
}

impl Told {
    pub const MINUTE: Duration = Duration::from_secs(60);

    /// One look, `since` the game's start; `world`: it draws one now. What the line is headed with, when one is due.
    pub fn look(&mut self, since: Duration, world: bool) -> Option<String> {
        if world && !self.world {
            self.world = true;
            return Some(format!(
                "at the end of loading, {} s after the start",
                since.as_secs()
            ));
        }
        if since >= Self::MINUTE && !self.minute {
            self.minute = true;
            return Some(format!("{} s after the start", since.as_secs()));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_000 * MB;
    const S: fn(u64) -> Duration = Duration::from_secs;

    /// A phone whose files take room while the game runs: what `statfs` would say, and what iOS promises.
    struct Phone {
        empty: u64,
        clearable: u64,
    }

    impl Phone {
        fn really_empty(&self) -> Option<u64> {
            Some(self.empty)
        }
        fn important(&self) -> u64 {
            self.empty + self.clearable
        }
    }

    #[test]
    fn the_start_goes_by_what_is_really_empty_not_by_what_ios_promises() {
        // The phone on 24 December 2026, 15:45: 7.13 GB really empty, 61.70 by iOS's word.
        let mut phone = Phone {
            empty: 7_130 * MB,
            clearable: 54_570 * MB,
        };
        let (limit, note) = start_limit(None);
        assert_eq!((limit, note), (7 * GB, None));
        assert_eq!(may_start(phone.really_empty(), limit, false), Ok(()));
        phone.empty = 6_999 * MB;
        assert!(phone.important() > 8 * limit);
        let short = may_start(phone.really_empty(), limit, false).unwrap_err();
        assert_eq!(
            short,
            Short {
                empty: 6_999 * MB,
                limit
            }
        );
        // The player's word counts, and exactly the limit is enough.
        assert_eq!(may_start(phone.really_empty(), limit, true), Ok(()));
        phone.empty = limit;
        assert_eq!(may_start(phone.really_empty(), limit, false), Ok(()));
    }

    #[test]
    fn a_phone_that_does_not_tell_and_a_limit_of_nothing_start_the_game() {
        assert_eq!(may_start(None, 7 * GB, false), Ok(()));
        for off in ["0", "off", " 0 "] {
            let (limit, note) = start_limit(Some(off));
            assert_eq!((limit, note), (0, None), "{off}");
            assert_eq!(may_start(Some(0), limit, false), Ok(()), "{off}");
        }
    }

    #[test]
    fn the_switch_takes_megabytes_and_a_slip_leaves_the_default() {
        assert_eq!(start_limit(Some("9500")).0, 9_500 * MB);
        assert_eq!(start_limit(Some("")), (7 * GB, None));
        for slip in [
            "7 GB",
            "-1",
            "7000.5",
            "99999999999999999999",
            "18446744073709551615",
        ] {
            let (limit, note) = start_limit(Some(slip));
            assert_eq!(limit, 7 * GB, "{slip}");
            assert!(note.is_some_and(|n| n.contains(slip)), "{slip}");
        }
    }

    #[test]
    fn the_page_shows_both_numbers_and_never_rounds_the_empty_room_up_to_the_limit() {
        let words = |empty, limit| Short { empty, limit }.text()[0].clone();
        assert_eq!(
            words(5_240 * MB, 7 * GB),
            "This iPhone has 5.2 GB of free space. The game needs 7 GB."
        );
        assert_eq!(
            words(7 * GB - 1, 7 * GB),
            "This iPhone has 6.9 GB of free space. The game needs 7 GB."
        );
        assert_eq!(
            words(40 * MB, 7_130 * MB),
            "This iPhone has 0.0 GB of free space. The game needs 7.13 GB."
        );
        assert!(
            words(9 * GB, 10 * GB).ends_with("needs 10 GB."),
            "a whole ten keeps its nought"
        );
        for (empty, said) in [(5_240 * MB, "5.24"), (7 * GB - 1, "6.99"), (0, "0.00")] {
            let limit = 7 * GB;
            let line = Short { empty, limit }.line();
            let start = format!("boot: NOT STARTED: {said} GB really empty, 7 GB asked for");
            assert!(line.starts_with(&start), "{line}");
        }
    }

    /// The lines of a watch over `rooms`, a look every two seconds.
    fn lines(watch: &mut Watch, from: u64, rooms: impl IntoIterator<Item = u64>) -> Vec<String> {
        let each = (from..).step_by(2).zip(rooms);
        each.filter_map(|(s, mb)| watch.look(S(s), Some(mb * MB), Duration::from_micros(9)))
            .collect()
    }

    #[test]
    fn a_line_at_once_then_every_ten_seconds_with_the_lowest_between_them() {
        let mut watch = Watch::default();
        // The lowest, 8,400, falls between two lines: at 6 s.
        let said = lines(
            &mut watch,
            0,
            [
                9_000, 8_900, 8_800, 8_400, 8_850, 8_800, 8_790, 8_780, 8_770, 8_760, 8_750,
            ],
        );
        assert_eq!(said.len(), 3, "0, 10 and 20 s: {said:?}");
        assert_eq!(said[0], "room: 9.00 GB really empty at the app's start");
        assert_eq!(
            said[1],
            "room: 8.80 GB really empty, lowest 8.40 GB at 6 s, 0.60 GB less than at the app's start; a reading takes 9 us at most"
        );
        assert!(
            said[2].contains("8.75 GB really empty, lowest 8.40 GB at 6 s"),
            "{}",
            said[2]
        );
    }

    #[test]
    fn what_the_game_took_is_counted_from_the_games_start() {
        let mut watch = Watch::default();
        // Something else took the room and gave it back before the game: that is not the game's.
        lines(&mut watch, 0, [9_000, 3_000, 9_000]);
        let start = watch.game_starts(S(5), Some(8_900 * MB)).unwrap();
        assert_eq!(start, "room: the game starts with 8.90 GB really empty");
        let said = lines(&mut watch, 6, [8_800, 7_000, 5_000, 4_300, 4_600, 4_700]);
        assert_eq!(said.len(), 1, "10 s after the game's own line: {said:?}");
        assert!(
            said[0].contains("lowest 4.30 GB at 12 s, 4.60 GB less than at the game's start"),
            "{}",
            said[0]
        );
    }

    #[test]
    fn a_phone_that_does_not_tell_is_named_once_and_a_gap_is_no_room() {
        let mut watch = Watch::default();
        assert!(
            watch
                .look(S(0), None, S(0))
                .unwrap()
                .contains("does not tell")
        );
        assert!((1..60).all(|s| watch.look(S(s), None, S(0)).is_none()));
        assert_eq!(watch.game_starts(S(60), None), None);
        assert_eq!(
            watch.look(S(61), Some(9 * GB), S(0)).unwrap(),
            "room: 9.00 GB really empty at the app's start"
        );
        watch.look(S(65), None, S(0));
        let line = watch.look(S(71), Some(8 * GB), S(0)).unwrap();
        assert!(
            line.contains("lowest 8.00 GB"),
            "a look without an answer is not 0: {line}"
        );
    }

    #[test]
    fn the_shader_files_are_told_twice_and_a_world_that_comes_early_does_not_eat_the_minute() {
        let mut told = Told::default();
        let mut said = Vec::new();
        for s in (0..400).step_by(2) {
            said.extend(told.look(S(s), s >= 182));
        }
        assert_eq!(
            said,
            [
                "60 s after the start",
                "at the end of loading, 182 s after the start"
            ]
        );
        let mut told = Told::default();
        let said: Vec<_> = (0..200)
            .step_by(2)
            .filter_map(|s| told.look(S(s), s >= 40))
            .collect();
        assert_eq!(
            said,
            [
                "at the end of loading, 40 s after the start",
                "60 s after the start"
            ]
        );
        // Both due at one look: neither is lost.
        let mut told = Told::default();
        assert!(told.look(S(90), true).unwrap().contains("end of loading"));
        assert_eq!(told.look(S(92), true).unwrap(), "92 s after the start");
        assert_eq!(told.look(S(94), true), None);
    }
}
