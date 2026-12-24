//! The distance factors the title draws with, for the log (`BAREMETAL_TRACE_PLACE`, `crate::place`).
//!
//! What the title does (its executable, version 1.0.2.1, image offsets). It has a factor for each of its seven
//! levels of detail at +0xa15e0ac (the items `lod0` to `lod6` hold them) and one for all at +0xa15e200
//! (`lod_scale`). Every frame it multiplies each with the one for all into a working copy at +0xa15e12c, which
//! eases over a few frames, and the object scan and each object's switch distance go by that copy; the one for all
//! as it works (with the time of day and the view's angle in it) is at +0xa15e100. While bit 1 of the word at
//! +0xab44324 is set (a story scene) the title takes the one for all as 1 at the least; the seven are not
//! held so. So in a story scene ours may ask for less than the title would allow itself, and an object without a
//! coarser stand-in is then gone beyond its shortened distance.
//!
//! Nothing here writes. One line is said when the working factors, what stands in the title's data, or the bit
//! change, once they have settled, and at most six in a minute.

use crate::place::Limit;

/// The seven levels' factors and the one for all, as held in the title's data and as it works with them, and the
/// word with the story bit.
const LEVELS: usize = 0xA15_E0AC;
const ALL: usize = 0xA15_E200;
const WORKING_LEVELS: usize = 0xA15_E12C;
const WORKING_ALL: usize = 0xA15_E100;
const STORY: usize = 0xAB4_4324;
const STORY_BIT: u32 = 1 << 1;
/// A working factor counts as another from this difference on: the title eases them, and the one for all moves
/// with the view's angle.
const OTHER: f32 = 0.02;
/// Lines in a minute at the most.
const LINES: usize = 6;
/// A change that does not settle is said after this long all the same.
const SETTLE_MS: u64 = 2_000;

/// The factors at one look.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Factors {
    /// What the title draws with: the seven levels, and the one for all.
    working: [f32; 7],
    working_all: f32,
    /// What stands in its data: ours where an item holds it.
    levels: [f32; 7],
    all: f32,
    /// The title holds the one for all at 1 or more (a story scene).
    story: bool,
}

/// The factors, read with `word` (the four bytes at an image offset; `None`: not mapped).
pub(crate) fn read(word: &dyn Fn(usize) -> Option<u32>) -> Option<Factors> {
    let float = |at: usize| word(at).map(f32::from_bits);
    let seven = |at: usize| -> Option<[f32; 7]> {
        let mut all = [0.0; 7];
        for (i, one) in all.iter_mut().enumerate() {
            *one = float(at + 4 * i)?;
        }
        Some(all)
    };
    Some(Factors {
        working: seven(WORKING_LEVELS)?,
        working_all: float(WORKING_ALL)?,
        levels: seven(LEVELS)?,
        all: float(ALL)?,
        story: word(STORY)? & STORY_BIT != 0,
    })
}

impl Factors {
    /// Whether these are others than `said`: a working factor by [`OTHER`] or more, what the data holds or the
    /// story bit at all.
    fn other_than(&self, said: &Factors) -> bool {
        let moved = |a: f32, b: f32| (a - b).abs() >= OTHER || a.is_nan() != b.is_nan();
        self.story != said.story
            || self.levels.map(f32::to_bits) != said.levels.map(f32::to_bits)
            || self.all.to_bits() != said.all.to_bits()
            || moved(self.working_all, said.working_all)
            || self.working.iter().zip(said.working).any(|(&a, b)| moved(a, b))
    }

    fn line(&self, frame: u64) -> String {
        let seven = |f: &[f32; 7]| f.iter().map(|f| format!("{f:.2}")).collect::<Vec<_>>().join(" ");
        let story = if self.story { "set: a story scene, the title takes the one for all as 1 at the least" } else { "clear" };
        format!(
            "title values: distance factors the title draws with: levels {} and for all {:.2}; in its data (ours where held): levels {} and for all {:.2}; story bit {story}; frame={frame}",
            seven(&self.working),
            self.working_all,
            seven(&self.levels),
            self.all
        )
    }
}

/// What was said of the factors, and when.
#[derive(Debug)]
pub(crate) struct Distances {
    said: Option<Factors>,
    /// The look before this one, and since when the factors have been others than those said.
    before: Option<Factors>,
    changing_since: Option<u64>,
    /// A line that was due waited for the minute to have room.
    waited: bool,
    limit: Limit,
}

impl Default for Distances {
    fn default() -> Self {
        Distances { said: None, before: None, changing_since: None, waited: false, limit: Limit::new(LINES) }
    }
}

impl Distances {
    /// A look at `now_ms`, in the title's frame `frame`: the line, if the factors are others than those said last
    /// and stand as at the look before (or have been changing for [`SETTLE_MS`]), and the minute has room for it.
    pub(crate) fn look(&mut self, now_ms: u64, now: Factors, frame: u64) -> Option<String> {
        let before = self.before.replace(now);
        if self.said.is_some_and(|said| !now.other_than(&said)) {
            self.changing_since = None;
            return None;
        }
        let since = *self.changing_since.get_or_insert(now_ms);
        let settled = self.said.is_none() || before.is_some_and(|before| !now.other_than(&before));
        if !(settled || now_ms.saturating_sub(since) >= SETTLE_MS) {
            return None;
        }
        if !self.limit.open(now_ms) {
            // Said when the minute has room again, as it stands then.
            self.waited = true;
            return None;
        }
        let _ = self.limit.take(now_ms);
        (self.said, self.changing_since) = (Some(now), None);
        let more = if std::mem::take(&mut self.waited) { format!(" (changes before this were not said: {LINES} lines a minute at the most)") } else { String::new() };
        Some(format!("{}{more}", now.line(frame)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::camera::tests::memory;

    const BASE: usize = 0x1_4000_0000;

    /// The title's data with these factors, as the camera's tests make memory.
    fn data(working: [f32; 7], working_all: f32, levels: [f32; 7], all: f32, story: u32) -> impl Fn(usize) -> Option<u32> {
        let floats = |f: &[f32]| f.iter().flat_map(|f| f.to_le_bytes()).collect::<Vec<u8>>();
        let memory = memory(vec![
            (BASE + WORKING_LEVELS, floats(&working)),
            (BASE + WORKING_ALL, floats(&[working_all])),
            (BASE + LEVELS, floats(&levels)),
            (BASE + ALL, floats(&[all])),
            (BASE + STORY, story.to_le_bytes().to_vec()),
        ]);
        move |at| {
            let mut word = [0; 4];
            memory(BASE + at, &mut word).then(|| u32::from_le_bytes(word))
        }
    }

    fn factors(working: f32, story: bool) -> Factors {
        Factors { working: [working; 7], working_all: 1.0, levels: [0.65; 7], all: 1.0, story }
    }

    #[test]
    fn the_factors_are_read_from_the_titles_data() {
        let levels = [0.5, 0.6, 0.6, 0.7, 0.8, 0.5, 0.8];
        let working = levels.map(|f| f * 1.25);
        // 1667 has bit 1 set, as the boat scene's word had; 1665 has not.
        let read_of = |story: u32| read(&data(working, 1.25, levels, 1.0, story));
        assert_eq!(read_of(1667), Some(Factors { working, working_all: 1.25, levels, all: 1.0, story: true }));
        assert_eq!(read_of(1665).map(|f| f.story), Some(false));
        // Not mapped (another build's image is shorter): nothing is said of it.
        let short = memory(vec![(BASE + WORKING_LEVELS, vec![0; 28])]);
        assert_eq!(read(&|at| {
            let mut word = [0; 4];
            short(BASE + at, &mut word).then(|| u32::from_le_bytes(word))
        }), None);
    }

    /// The first look says what stands; a change is said once it has settled, with ours beside it; what the title
    /// eases through on the way is not.
    #[test]
    fn a_change_of_the_factors_is_said_once_it_has_settled() {
        let mut distances = Distances::default();
        let first = distances.look(0, factors(1.0, true), 50);
        assert_eq!(
            first.as_deref(),
            Some("title values: distance factors the title draws with: levels 1.00 1.00 1.00 1.00 1.00 1.00 1.00 and for all 1.00; in its data (ours where held): levels 0.65 0.65 0.65 0.65 0.65 0.65 0.65 and for all 1.00; story bit set: a story scene, the title takes the one for all as 1 at the least; frame=50")
        );
        assert_eq!(distances.look(250, factors(1.0, true), 51), None, "as said");
        assert_eq!(distances.look(500, factors(1.01, true), 52), None, "less than the difference that counts");
        // The title eases to ours over some frames.
        for (i, eased) in [0.9, 0.8, 0.7, 0.65].into_iter().enumerate() {
            assert_eq!(distances.look(750 + 250 * i as u64, factors(eased, true), 53), None, "on the way: {eased}");
        }
        let settled = distances.look(1_750, factors(0.65, true), 57).expect("it stands");
        assert!(settled.contains("draws with: levels 0.65 0.65 0.65 0.65 0.65 0.65 0.65 and for all 1.00;"), "{settled}");
        assert!(settled.ends_with("frame=57"), "{settled}");
        assert_eq!(distances.look(2_000, factors(0.65, true), 58), None);
        // The story bit goes: said at the next look that finds it so again.
        assert_eq!(distances.look(2_250, factors(0.65, false), 59), None);
        let story = distances.look(2_500, factors(0.65, false), 60).expect("the bit");
        assert!(story.contains("story bit clear; frame=60"), "{story}");
        // What we hold changes (the file's item is taken out): the title's data says so at once.
        let ours = Factors { levels: [1.0; 7], ..factors(0.65, false) };
        assert_eq!(distances.look(2_750, ours, 61), None);
        assert!(distances.look(3_000, ours, 62).expect("ours").contains("in its data (ours where held): levels 1.00 1.00"));
    }

    /// A factor that never stands still is said every two seconds, and a minute has six lines at the most; the
    /// line after says how many were left out.
    #[test]
    fn factors_that_keep_moving_are_said_now_and_then_and_six_times_a_minute() {
        let mut distances = Distances::default();
        let mut lines = Vec::new();
        for i in 0..400u64 {
            // The view's angle changes all the time, as in a cutscene.
            let now = Factors { working_all: 1.0 + 0.05 * i as f32, ..factors(1.0, true) };
            lines.extend(distances.look(250 * i, now, i).map(|line| (250 * i, line)));
        }
        let at: Vec<u64> = lines.iter().map(|(at, _)| *at).collect();
        assert_eq!(at[..7], [0, 2_250, 4_500, 6_750, 9_000, 11_250, 60_000], "{at:?}");
        assert!(lines[6].1.ends_with("(changes before this were not said: 6 lines a minute at the most)"), "{}", lines[6].1);
        assert!(!lines[5].1.contains("not said"));
    }
}
