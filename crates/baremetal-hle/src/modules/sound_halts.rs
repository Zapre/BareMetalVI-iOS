//! Whole sound again right after the app was held up (`BAREMETAL_SOUND_HALTS`).
//!
//! The device plays from a queue of a few buffers of 10 ms, and its time goes on when the app stands: a debugger or a
//! profiler that halts it, a load that holds every core, the app switcher. What the queue is given afterwards belongs
//! to the time that is over, so the device throws it away. It hands every buffer back at its next cycle and does so
//! until the missed time is made up: 6 buffers in a cycle of 1,024 frames, 2.8 times real speed (measured on the
//! phone, 25 December 2026: 135,000 frames a second after each halt, as many as the halt had missed). The title was
//! asked for all of them, came no faster than twice real speed, and the queue of its passes ran dry seven times a
//! second: a halt of a second cost one or two more of chopped sound.
//!
//! Here the missed time goes out as one long buffer of silence. The device throws that away whole at its next cycle,
//! and the title's sound goes on where it was. A few buffers behind it are silent too, for the title to come back.
//!
//! Whether the device counts the time it had nothing is only known by what it does: silence that takes its own time
//! to come back was played, so it was not missed, and no more of it is sent. The first one is a short one, and so is
//! each after one that was played. Until one was thrown away a halt that missed less than that is left alone, and
//! after [`TRIALS`] played in a row all are: on a device that waits every silence is only one more.
//
// Ported from nothing: what the device does was read in the phone's log.

// Outside the phone and the Mac only the tests use what follows.
#![cfg_attr(not(target_vendor = "apple"), allow(dead_code))]

use std::time::{Duration, Instant};

/// Less missed than this is left to the device: it makes it up within a cycle or two.
const LEAST: Duration = Duration::from_millis(40);
/// The device may have had so much more to play than its callbacks tell, as it is a cycle ahead of them. The long
/// silence is shorter by this, and buffers of silence make up the rest: all of it is over when the device gets it, and
/// none is played by one that begins a buffer it is only partly late with at its start.
const SPARE: Duration = Duration::from_millis(30);
/// The longest silence that goes out at once.
pub(crate) const MOST: Duration = Duration::from_secs(2);
/// From this on the app was not held up but put aside, and the device may have stood as well: a short silence first,
/// as when it is not known yet what the device does.
const ASIDE: Duration = Duration::from_secs(5);
const PROBE: Duration = Duration::from_millis(250);
/// So many silences played in a row, and the device is taken for one that waits.
const TRIALS: u32 = 3;

/// What a buffer that came back is to be filled with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fill {
    Sound,
    /// The first sound behind a silence.
    Rising,
    /// Nothing, and the title is not asked.
    Silence,
}

/// The device's queue as seen by its callbacks, one after the other.
#[derive(Debug)]
pub(crate) struct Halts {
    on: bool,
    /// How many buffers there are, and how long each plays.
    buffers: u32,
    each: Duration,
    /// The last callback: the queue was full then.
    last: Option<Instant>,
    /// After a halt: until when the device has something to play. What lies between that and now it has missed.
    till: Option<Instant>,
    /// Buffers of silence still to come behind the missed time.
    still: u32,
    /// Sound comes back with the next buffer that has some.
    rising: bool,
    /// The device threw the last long silence away.
    proven: bool,
    /// It played the last ones, so many.
    played: u32,
    /// The long silence that is with the device: since when, and how long it is.
    out: Option<(Instant, Duration)>,
}

/// The long silence came back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Returned {
    pub(crate) length: Duration,
    pub(crate) after: Duration,
    /// It is to go out again, this long.
    pub(crate) again: Option<Duration>,
}

impl Halts {
    pub(crate) fn new(on: bool, buffers: usize, each: Duration) -> Halts {
        Halts {
            on,
            buffers: buffers as u32,
            each,
            last: None,
            till: None,
            still: 0,
            rising: false,
            proven: false,
            played: 0,
            out: None,
        }
    }

    /// The first sound rises from silence: the device is a new one in the middle of the title's sound.
    pub(crate) fn rise(&mut self) {
        self.rising = self.on;
    }

    /// A callback at `now`; how long there was none, if the device ran dry over it by more than [`LEAST`].
    fn woke(&mut self, now: Instant) -> Option<Duration> {
        let last = self.last.replace(now)?;
        let gap = now.saturating_duration_since(last);
        let full = self.each * self.buffers;
        // A long silence that is played, not thrown away, keeps the device busy for its length.
        let silence = self.out.map_or(Duration::ZERO, |(_, length)| length);
        if gap < silence + full + LEAST {
            return None;
        }
        let missed = gap - full;
        if missed >= ASIDE {
            self.played = 0;
        }
        if self.till.is_none() && !self.proven && (missed < PROBE + SPARE || self.played >= TRIALS) {
            return None;
        }
        self.till.get_or_insert(last + full + SPARE);
        self.still = self.buffers / 2 + (SPARE.as_micros() / self.each.as_micros().max(1)) as u32;
        Some(gap)
    }

    /// What the device has missed and was not given.
    fn owed(&self, now: Instant) -> Duration {
        self.till
            .map_or(Duration::ZERO, |till| now.saturating_duration_since(till))
    }

    /// The next piece of it, if the long silence is here to carry it.
    fn send(&mut self, now: Instant, most: Duration) -> Option<Duration> {
        let piece = self.owed(now).min(most);
        if piece.is_zero() || self.out.is_some() {
            return None;
        }
        self.till = self.till.map(|till| till + piece);
        self.out = Some((now, piece));
        Some(piece)
    }

    /// A buffer of 10 ms came back at `now`. A silence of the length given goes to the device first, then this
    /// buffer, filled as said; and how long the app was held up, once for each time.
    pub(crate) fn back(&mut self, now: Instant) -> (Option<Duration>, Fill, Option<Duration>) {
        if !self.on {
            return (None, Fill::Sound, None);
        }
        let held = self.woke(now);
        if self.till.is_none() {
            return (
                None,
                if std::mem::take(&mut self.rising) {
                    Fill::Rising
                } else {
                    Fill::Sound
                },
                None,
            );
        }
        let short = !self.proven || held.is_some_and(|h| h >= ASIDE);
        let silence = self.send(now, if short { PROBE } else { MOST });
        // With all of it given, [`SPARE`] and half the buffers more: until the device's next cycle, and for the
        // title's passes.
        if self.owed(now).is_zero() {
            self.still -= 1;
        }
        self.till = if self.still == 0 {
            None
        } else {
            self.till.map(|till| till + self.each)
        };
        self.rising = true;
        (silence, Fill::Silence, held)
    }

    /// The long silence came back at `now`.
    pub(crate) fn silence_back(&mut self, now: Instant) -> Returned {
        let held = self.woke(now).is_some();
        let (since, length) = self.out.take().unwrap_or((now, Duration::ZERO));
        let after = now.saturating_duration_since(since);
        // Held up again with the silence out: when it would have come back is not known, and the new time is missed too.
        // The callbacks are late on a busy phone, so not much less than its length counts as thrown away.
        let played = !held && after * 4 >= length * 3;
        // Shorter than a few of the device's cycles tells nothing.
        if length >= PROBE && !held {
            self.proven = !played;
            self.played = if played { self.played + 1 } else { 0 };
        }
        if played && self.till.is_some() {
            // Not thrown away: the device had missed nothing (or this was a last short piece).
            self.till = Some(now);
        }
        Returned {
            length,
            after,
            again: self.send(now, if self.proven || !held { MOST } else { PROBE }),
        }
    }

    /// The app paused the device itself and starts it again: its time stood, and nothing was missed.
    pub(crate) fn paused(&mut self) {
        self.last = None;
    }

    /// The device did not take the long silence: nothing is made up.
    pub(crate) fn refused(&mut self) {
        (self.out, self.till) = (None, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    const RATE: u64 = 48_000;
    const PASS: usize = 480;
    /// The phone's cycle: 21 ms, as its log has it.
    const CYCLE: u64 = 1024;
    const BUFFERS: usize = 6;

    fn frames(d: Duration) -> u64 {
        (d.as_micros() as u64 * RATE).div_ceil(1_000_000)
    }

    /// The queue of the title's passes behind the device, as `host_posix::wasapi::Shared` keeps it on the phone: 50
    /// to 250 ms ahead, held until it is back to half of that after it ran dry.
    struct Passes {
        queued: usize,
        lead: usize,
        dry: bool,
        dry_spells: u32,
    }

    impl Passes {
        /// A pass if there is room, and the time to the next look.
        fn tick(&mut self) -> u64 {
            let short = self.queued + 2 * PASS < self.lead;
            self.queued += if self.queued < self.lead { PASS } else { 0 };
            if short { 5_000 } else { 10_000 }
        }

        fn render(&mut self) -> bool {
            if self.dry && self.queued < self.lead / 2 {
                return false;
            }
            if self.queued < PASS {
                if !self.dry {
                    self.dry_spells += 1;
                    self.lead = (self.lead + (self.lead / 2).max(2 * PASS)).min(25 * PASS);
                }
                self.dry = true;
                return false;
            }
            self.dry = false;
            self.queued -= PASS;
            true
        }
    }

    struct Run {
        /// Silences that were heard, in milliseconds: when, and how long.
        holes: Vec<(u64, u64)>,
        dry_spells: u32,
        /// Milliseconds of the title's sound that the device threw away.
        lost: u64,
        /// The most the title was asked for in a second, against real time.
        fastest: f64,
    }

    /// Fifteen seconds and more of a device that plays in cycles of its own, whose time goes on when the app is
    /// `held` (from, for: milliseconds). With `counts` a buffer belongs behind the last one, over or not, as on the
    /// phone; without it the device waits for the next.
    fn play(on: bool, held: &[(u64, u64)], counts: bool) -> Run {
        let start = Instant::now();
        let at = |us: u64| start + Duration::from_micros(us);
        let free = |us: u64| {
            held.iter()
                .map(|&(f, l)| (f * 1000, (f + l) * 1000))
                .find(|h| (h.0..h.1).contains(&us))
                .map_or(us, |h| h.1)
        };
        let mut halts = Halts::new(on, BUFFERS, Duration::from_millis(10));
        let mut passes = Passes {
            queued: 5 * PASS,
            lead: 5 * PASS,
            dry: false,
            dry_spells: 0,
        };
        let over = held.iter().map(|h| h.0 + h.1).max().unwrap_or(0) * 1000 + 15_000_000;
        // With the device: where it begins, its frames, whether it is sound, whether it is the long silence.
        let mut queue: VecDeque<(u64, u64, bool, bool)> = (0..BUFFERS as u64)
            .map(|i| (i * 480, 480, false, false))
            .collect();
        let mut end = BUFFERS as u64 * 480;
        let mut returned: VecDeque<bool> = VecDeque::new();
        let mut heard = vec![false; (over * RATE / 1_000_000 + 2 * CYCLE) as usize];
        let (mut position, mut tick, mut lost) = (0, 0, 0);
        // Buffers asked of the title, by tenths of a second.
        let mut asked = vec![0u32; over as usize / 100_000 + 1];
        loop {
            let cycle = position * 1_000_000 / RATE;
            if cycle >= over {
                break;
            }
            // The title's passes and the callbacks until this cycle, none while the app is held.
            loop {
                let calls = if returned.is_empty() {
                    u64::MAX
                } else {
                    free(cycle.saturating_sub(CYCLE * 1_000_000 / RATE))
                };
                let pass = free(tick);
                if calls.min(pass) >= cycle {
                    break;
                }
                if pass <= calls {
                    tick = pass + passes.tick();
                    continue;
                }
                let mut put = |frames: u64, sound: bool, long: bool| {
                    if !counts {
                        end = end.max(position);
                    }
                    lost += if sound {
                        position.saturating_sub(end).min(frames)
                    } else {
                        0
                    };
                    queue.push_back((end, frames, sound, long));
                    end += frames;
                };
                if returned.pop_front().unwrap() {
                    if let Some(again) = halts.silence_back(at(calls)).again {
                        put(frames(again), false, true);
                    }
                    continue;
                }
                let (silence, fill, _) = halts.back(at(calls));
                if let Some(silence) = silence {
                    put(frames(silence), false, true);
                }
                asked[calls as usize / 100_000] += u32::from(fill != Fill::Silence);
                put(480, fill != Fill::Silence && passes.render(), false);
            }
            while let Some(&(from, long, sound, silence)) = queue.front() {
                if from >= position + CYCLE {
                    break;
                }
                let till = from + long;
                if sound {
                    (from.max(position)..till.min(position + CYCLE))
                        .for_each(|f| heard[f as usize] = true);
                }
                if till > position + CYCLE {
                    break;
                }
                queue.pop_front();
                returned.push_back(silence);
            }
            position += CYCLE;
        }
        let mut holes: Vec<(u64, u64)> = Vec::new();
        let mut quiet = 0;
        for (f, sound) in heard
            .iter()
            .enumerate()
            .take(position as usize - CYCLE as usize)
            .skip(RATE as usize)
        {
            if !sound {
                quiet += 1;
            } else if quiet > 0 {
                holes.push(((f as u64 - quiet) * 1000 / RATE, quiet * 1000 / RATE));
                quiet = 0;
            }
        }
        assert_eq!(quiet, 0, "the sound came back");
        let fastest = asked
            .windows(10)
            .map(|w| w.iter().sum::<u32>())
            .max()
            .map_or(0.0, |most| f64::from(most) / 100.0);
        Run {
            holes,
            dry_spells: passes.dry_spells,
            lost: lost * 1000 / RATE,
            fastest,
        }
    }

    /// The phone's log of 25 December 2026 over again: two halts of 1.1 s with a moment between them. The device
    /// takes 2.8 times as much for a second, the title's passes run dry again and again, and what they bring is
    /// thrown away: two halts of 1.1 s are over a second more without sound. With the missed time given back as
    /// silence each halt is one hole, as long as the halt.
    #[test]
    fn a_halt_costs_itself_and_not_a_second_more() {
        let halts = [(5_000, 1_120), (6_220, 1_130)];
        let before = play(false, &halts, true);
        assert!(
            (2.6..3.0).contains(&before.fastest),
            "asked for {} times real time",
            before.fastest
        );
        let quiet = |r: &Run| r.holes.iter().map(|h| h.1).sum::<u64>();
        assert!(
            (5..=10).contains(&before.dry_spells),
            "{} dry spells",
            before.dry_spells
        );
        assert!(
            quiet(&before) >= 1_120 + 1_130 + 900 && before.lost > 500,
            "{:?}, {} ms lost",
            before.holes,
            before.lost
        );
        let after = play(true, &halts, true);
        println!(
            "without: {:.2} times real time, {} dry spells, {} ms lost, quiet {:?}; with: {:.2}, {}, {}, {:?}",
            before.fastest,
            before.dry_spells,
            before.lost,
            before.holes,
            after.fastest,
            after.dry_spells,
            after.lost,
            after.holes
        );
        assert_eq!((after.dry_spells, after.lost), (0, 0));
        assert!(after.holes.len() <= 2, "{:?}", after.holes);
        assert!(quiet(&after) <= 1_120 + 1_130 + 100, "{:?}", after.holes);
        assert!(
            after.fastest < 1.2,
            "asked for {} times real time",
            after.fastest
        );
    }

    /// One hole no longer than the halt, however long it was and wherever in the device's cycle it fell.
    #[test]
    fn a_halt_of_any_length_is_one_hole() {
        for length in [130, 200, 375, 1_100, 1_990, 2_100, 3_155, 4_900, 5_100, 60_000] {
            for phase in [0, 3, 8, 13, 19] {
                // A short one is made up once the device has shown what it does with silence that is late.
                let first = if length < 375 { &[(2_000, 600)][..] } else { &[] };
                let mut r = play(true, &[first, &[(4_000 + phase, length)]].concat(), true);
                r.holes.drain(..first.len());
                assert_eq!(
                    (r.dry_spells, r.lost, r.holes.len()),
                    (0, 0, 1),
                    "{length} ms at {phase}: {:?}",
                    r.holes
                );
                // A minute is made up in pieces of two seconds, one a cycle.
                let more = if length > 2_000 { 80 + length / 60 } else { 60 };
                assert!(
                    r.holes[0].1 <= length + more,
                    "{length} ms at {phase}: {:?}",
                    r.holes
                );
            }
        }
    }

    /// A callback that is late by less than the queue holds changes nothing, and neither does the switch turned off.
    #[test]
    fn without_a_halt_every_buffer_is_sound() {
        let start = Instant::now();
        let mut halts = Halts::new(true, BUFFERS, Duration::from_millis(10));
        for ms in [0, 0, 0, 21, 21, 42, 42, 141, 141, 162] {
            assert_eq!(
                halts.back(start + Duration::from_millis(ms)),
                (None, Fill::Sound, None),
                "{ms}"
            );
        }
        let mut off = Halts::new(false, BUFFERS, Duration::from_millis(10));
        off.back(start);
        assert_eq!(
            off.back(start + Duration::from_secs(3)),
            (None, Fill::Sound, None)
        );
        assert!(play(true, &[], true).holes.is_empty());
        assert!(
            play(true, &[(4_000, 90)], true)
                .holes
                .iter()
                .map(|h| h.1)
                .sum::<u64>()
                < 90
        );
    }

    /// The order after a halt: a short silence as a trial, the rest once the device threw it away, a few buffers
    /// silent, then sound that rises once. The next halt goes out in one piece.
    #[test]
    fn the_silence_goes_in_front() {
        use Fill::*;
        let ms = Duration::from_millis;
        let start = Instant::now();
        let mut halts = Halts::new(true, BUFFERS, ms(10));
        halts.back(start);
        let now = start + ms(1_060);
        assert_eq!(halts.back(now), (Some(PROBE), Silence, Some(ms(1_060))));
        assert!((1..6).all(|_| halts.back(now) == (None, Silence, None)));
        // What is left at the next cycle: the time it took is missed too, and six buffers went out.
        let now = now + ms(21);
        // All but SPARE, which goes out in buffers.
        let rest = ms(1_000 - 30 - 250 - 60 + 21);
        let back = halts.silence_back(now);
        assert_eq!(
            (back.length, back.after, back.again),
            (PROBE, ms(21), Some(rest))
        );
        let fills = |halts: &mut Halts, now| (0..5).map(|_| halts.back(now).1).collect::<Vec<_>>();
        assert_eq!(
            fills(&mut halts, now),
            [Silence, Silence, Silence, Silence, Silence]
        );
        assert_eq!(halts.silence_back(now + ms(21)).again, None);
        assert_eq!(
            fills(&mut halts, now + ms(21)),
            [Silence, Rising, Sound, Sound, Sound]
        );
        let now = now + ms(21 + 1_060);
        assert_eq!(halts.back(now), (Some(ms(970)), Silence, Some(ms(1_060))));
        assert_eq!(
            fills(&mut halts, now),
            [Silence, Silence, Silence, Silence, Silence]
        );
    }

    /// A device that waited for the app, as it may when the app was put aside, plays what it is given: one short
    /// silence, no more, then sound.
    #[test]
    fn a_device_that_waited_is_not_given_the_time_again() {
        // Nor at the second halt, or the third.
        let r = play(
            true,
            &[(4_000, 1_100), (7_000, 1_100), (10_000, 1_100)],
            false,
        );
        assert!(
            r.holes.len() == 3 && r.holes.iter().all(|h| h.1 <= 1_500),
            "{:?}",
            r.holes
        );
        for (length, more) in [(600_000, 400), (8_000, 400), (1_100, 400), (400, 400)] {
            let r = play(true, &[(4_000, length)], false);
            assert_eq!(r.holes.len(), 1, "{length} ms: {:?}", r.holes);
            assert!(r.holes[0].1 <= length + more, "{length} ms: {:?}", r.holes);
        }
    }

    /// On a device that waits the silences are only more silence. After three played in a row there are no more, and
    /// short halts never get one; a device that throws them away again after the app was put aside gets them again.
    #[test]
    fn a_device_that_waits_gets_three_silences_and_no_more() {
        let quiet = |on, halts: &[(u64, u64)]| {
            play(on, halts, false).holes.iter().map(|h| h.1).sum::<u64>()
        };
        for (halts, more) in [
            ((0..12).map(|i| (3_000 + i * 2_000, 1_100)).collect::<Vec<_>>(), 1_300),
            ((0..30).map(|i| (3_000 + i * 300, 110)).collect(), 0),
        ] {
            let (on, off) = (quiet(true, &halts), quiet(false, &halts));
            assert!(on <= off + more, "{on} ms quiet, {off} without the repair");
        }
        let ms = Duration::from_millis;
        let mut now = Instant::now();
        let mut halts = Halts::new(true, BUFFERS, ms(10));
        halts.back(now);
        // One so short that its silence would tell nothing is left alone, however often it comes.
        for _ in 0..5 {
            now += ms(330);
            assert_eq!(halts.back(now), (None, Fill::Sound, None));
        }
        let mut sent = Vec::new();
        for (held, after) in [(1_000, 270), (1_000, 270), (1_000, 270), (1_000, 270), (9_000, 21), (1_000, 21)] {
            now += ms(held);
            let silence = halts.back(now).0;
            sent.push(silence.map(|d| d.as_millis()));
            if silence.is_some() {
                now += ms(after);
                while halts.silence_back(now).again.is_some() {
                    now += ms(after);
                }
            }
            (0..12).for_each(|_| _ = halts.back(now));
        }
        assert_eq!(sent, [Some(250), Some(250), Some(250), None, Some(250), Some(910)]);
    }

    /// The device refuses the long silence: sound goes on with the next buffer, and nothing is owed.
    #[test]
    fn a_refused_silence_is_forgotten() {
        let start = Instant::now();
        let mut halts = Halts::new(true, BUFFERS, Duration::from_millis(10));
        halts.back(start);
        let now = start + Duration::from_secs(1);
        assert_eq!(halts.back(now).0, Some(PROBE));
        halts.refused();
        assert_eq!(halts.back(now), (None, Fill::Rising, None));
        assert_eq!(halts.back(now), (None, Fill::Sound, None));
    }

    /// The app is held up again before the silence for the last halt is back: that says nothing about the device, and
    /// the new halt is made up like any other.
    #[test]
    fn a_halt_with_the_silence_out_is_made_up_too() {
        for apart in [3, 9, 15, 20] {
            let r = play(true, &[(4_000, 1_100), (5_100 + apart, 1_100)], true);
            let quiet = r.holes.iter().map(|h| h.1).sum::<u64>();
            assert!(quiet <= 2_200 + 100, "{apart} ms apart: {:?}", r.holes);
            assert!(r.fastest < 1.2, "{apart} ms apart: asked for {} times real time", r.fastest);
        }
    }

    /// Halts in any order and as close as may be, also one that falls while the long silence is with the device: the
    /// sound always comes back, and never later than without the repair by more than a few buffers.
    #[test]
    fn halts_on_halts_never_make_it_worse() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut random = move |below: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % below
        };
        let (mut with, mut without) = (0, 0);
        for run in 0..150 {
            let mut from = 3_000;
            let halts: Vec<(u64, u64)> = (0..5)
                .map(|_| {
                    let (long, apart) = (
                        [200, 1_500, 4_000][random(3) as usize],
                        [60, 400, 3_000][random(3) as usize],
                    );
                    let halt = (from, 20 + random(long));
                    from += halt.1 + 5 + random(apart);
                    halt
                })
                .collect();
            let quiet = |r: Run| r.holes.iter().map(|h| h.1).sum::<u64>();
            let (on, off) = (
                quiet(play(true, &halts, true)),
                quiet(play(false, &halts, true)),
            );
            assert!(
                on <= off + 150,
                "run {run}: {on} ms quiet, {off} without the repair: {halts:?}"
            );
            let held: u64 = halts.iter().map(|h| h.1).sum();
            assert!(
                quiet(play(true, &halts, false)) <= 2 * held + 1_000,
                "run {run}, a device that waits: {halts:?}"
            );
            (with, without) = (with + on - on.min(held), without + off - off.min(held));
        }
        assert!(
            with * 5 < without,
            "beyond the halts {with} ms quiet, {without} without the repair"
        );
        println!(
            "beyond the halts themselves: {with} ms quiet in 150 runs, {without} ms without the repair"
        );
    }
}
