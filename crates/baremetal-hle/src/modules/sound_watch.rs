//! What the title's voices got from the decoder, for one line in the log every ten seconds: how many ran dry,
//! and whether the decoder was late or the title did not ask in time.
//!
//! The title asks for one packet (20 ms) of a voice at a time and keeps up to 240 ms ahead in a ring the voice
//! has. A voice whose ring is empty plays silence and then goes on where it was, so a hole is not to be seen in
//! what reaches the device. Here it is worked out from when each packet was asked for and when it was there.
//!
//! How fast the title plays a sound is not known. One played at a third of its speed asks every 60 ms, and was taken
//! for one with 40 ms of silence in each packet, a hundred and fifty holes a line (phone, 25 December 2026). What
//! comes next tells them apart: the title's mixer asks in every pass while the ring has room, so behind a real hole
//! the packets come in a burst, and a slow voice goes on as slowly as before.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::{Duration, Instant};

/// Time between two lines.
const EVERY: Duration = Duration::from_secs(10);
/// The most a voice has ahead: the title's ring of 11,520 frames.
const AHEAD: Duration = Duration::from_millis(240);
/// A shorter hole is not counted.
const HOLE: Duration = Duration::from_millis(40);
/// A voice that asked for nothing this long stood still: it is not among the holes, of which one pause of the game
/// would make a hundred.
const STOOD: Duration = Duration::from_secs(2);
/// So many packets after a suspected hole tell whether it was one. A mixer that fills the ring asks for each within
/// [`BURST`] of the last, also with passes of 20 ms and more or a decoder that takes a pass; a voice slow enough to
/// be suspected ([`HOLE`]) takes longer for each.
const JUDGES: u32 = 3;
const BURST: Duration = Duration::from_millis(45);
/// No packet of any voice was asked for this long, or one was with the decoder this long, with [`MANY`] active: the
/// whole app stood, and no ring ran out.
const HALT: Duration = Duration::from_millis(300);
const MANY: usize = 8;
/// A sound that begins with the opening of one that played to its end less than this before goes on with it.
const NEXT: Duration = Duration::from_secs(1);
/// The packets of a sound's opening (half a second): files begin with the same few packets of silence.
const OPENING: u32 = 25;
/// The same opening again within this time counts.
const AGAIN: Duration = Duration::from_secs(30);

/// One stream of the title, which it activates for each sound.
#[derive(Clone, Copy, Default)]
struct Stream {
    active: bool,
    /// When what it was given is played to its end; `None` before the first packet.
    until: Option<Instant>,
    /// When its first packet was there.
    from: Option<Instant>,
    /// The last packet was there, and how long one lasts when the title plays the sound slowly.
    last: Option<Instant>,
    pace: Duration,
    /// It was sent back to a place of the sound since the last packet: a loop, mostly.
    back: bool,
    /// A hole that the next packets have to prove: what for, how long, how many came since and how long the title
    /// took to ask for them.
    suspect: Option<(Why, Duration, u32, Duration)>,
    /// Packets of the opening so far, and what they are; none are added after a reset (a loop).
    opening: (u32, u64),
}

impl Stream {
    /// How long a full ring lasts, with packets that would last `plain` at the sound's own speed.
    fn ring(&self, plain: Duration) -> Duration {
        AHEAD.mul_f64(self.pace.max(plain).as_secs_f64() / plain.as_secs_f64())
    }
}

/// Holes in the title's voices, and how long they were together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Holes {
    pub(super) count: u32,
    pub(super) time: Duration,
}

impl Holes {
    fn add(&mut self, time: Duration) {
        self.count += 1;
        self.time += time;
    }
}

/// What a voice that ran dry waited for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    Decoder,
    Title,
    /// The title, to begin the next round of a loop.
    Loop,
}

/// What is counted between two lines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Counts {
    /// Streams that are active now, and activations.
    pub(super) streams: usize,
    pub(super) begun: u32,
    /// Sounds whose first half second had been played within the last 30 s: heard twice, or meant to be.
    pub(super) again: u32,
    pub(super) packets: u32,
    /// Packets that gave an error or nothing, and sounds that could not begin.
    pub(super) bad: u32,
    /// Commands the title was not let give, as those before them on the same stream had not come back.
    pub(super) refused: u32,
    /// Voices that ran dry while the packet they had asked for waited for the decoder.
    pub(super) late: Holes,
    /// Voices that ran dry because the next packet was asked for too late.
    pub(super) unasked: Holes,
    /// The same where a sound was sent back to its beginning or another place.
    pub(super) looped: Holes,
    /// What looked like a hole and was a sound played slowly.
    pub(super) slow: u32,
    /// The sound ended or went elsewhere before it could be told.
    pub(super) untold: u32,
    /// Sounds that went on with one that had just ended ([`NEXT`]), and the silence between the two.
    pub(super) next: Holes,
    /// Times the whole app stood ([`HALT`]).
    pub(super) halts: Holes,
    /// Voices that asked for nothing for [`STOOD`] and longer and then went on.
    pub(super) stood: u32,
    /// From a packet's order to its sound, the longest; and the orders that waited at the most.
    pub(super) longest: Duration,
    pub(super) waiting: usize,
    /// The time the decoder was in packets.
    pub(super) busy: Duration,
}

impl Counts {
    fn prove(&mut self, why: Why, hole: Duration) {
        match why {
            Why::Decoder => self.late.add(hole),
            Why::Title => self.unasked.add(hole),
            Why::Loop => self.looped.add(hole),
        }
    }
}

pub(super) struct Watch {
    since: Instant,
    streams: Vec<Stream>,
    /// When each opening was last played.
    openings: HashMap<u64, Opening>,
    /// The last packet of any voice was there.
    last: Option<Instant>,
    active: usize,
    counts: Counts,
}

/// The first half second of a sound that was played.
#[derive(Clone, Copy)]
struct Opening {
    at: Instant,
    /// When the sound was played to its end, once it ended.
    over: Option<Instant>,
}

impl Watch {
    pub(super) fn new(streams: usize, now: Instant) -> Watch {
        Watch {
            since: now,
            streams: vec![Stream::default(); streams],
            openings: HashMap::new(),
            last: None,
            active: 0,
            counts: Counts::default(),
        }
    }

    pub(super) fn begun(&mut self, stream: usize) {
        self.active += usize::from(!self.streams[stream].active);
        self.streams[stream] = Stream { active: true, ..Stream::default() };
        self.counts.begun += 1;
    }

    pub(super) fn ended(&mut self, stream: usize) {
        let s = std::mem::take(&mut self.streams[stream]);
        self.active -= usize::from(s.active);
        self.counts.untold += u32::from(s.suspect.is_some());
        if let (OPENING, Some(at)) = (s.opening.0, s.from) {
            self.openings.entry(s.opening.1).or_insert(Opening { at, over: None }).over = s.until;
        }
    }

    /// The title goes to another place of the sound; what the voice has ahead is played meanwhile.
    pub(super) fn reset(&mut self, stream: usize) {
        let s = &mut self.streams[stream];
        s.back = s.until.is_some();
        self.counts.untold += u32::from(s.suspect.take().is_some());
        if s.opening.0 < OPENING {
            s.opening.0 = OPENING + 1;
        }
    }

    /// A command was taken while `waiting` were there, itself among them, and `refused` more were not let in since
    /// the last.
    pub(super) fn taken(&mut self, waiting: usize, refused: u32) {
        self.counts.waiting = self.counts.waiting.max(waiting);
        self.counts.refused += refused;
    }

    /// A sound could not begin, or a packet came for one that had not.
    pub(super) fn failed(&mut self) {
        self.counts.bad += 1;
    }

    /// The packet of `stream` that was `asked` for then, that the decoder began at `begun`, is `there` now: its
    /// bytes and the frames it gave, or `None` for an error.
    pub(super) fn packet(&mut self, stream: usize, asked: Instant, begun: Instant, there: Instant, gave: Option<(&[u8], u32)>) {
        let counts = &mut self.counts;
        counts.packets += 1;
        counts.longest = counts.longest.max(there.saturating_duration_since(asked));
        counts.busy += there.saturating_duration_since(begun);
        let Some((bytes, frames)) = gave.filter(|g| g.1 > 0) else {
            counts.bad += 1;
            return;
        };
        if let Some(last) = self.last.replace(there) {
            let stood = asked.saturating_duration_since(last).max(there.saturating_duration_since(begun));
            if stood >= HALT && self.active >= MANY {
                counts.halts.add(stood);
                for s in &mut self.streams {
                    (s.until, s.last) = (s.until.map(|t| t + stood), s.last.map(|t| t + stood));
                }
            }
        }
        let s = &mut self.streams[stream];
        let plain = Duration::from_micros(u64::from(frames) * 1000 / 48);
        let last = s.last.replace(there).unwrap_or(asked);
        let took = asked.saturating_duration_since(last);
        // The title waited as long as a packet lasts and the voice still had some: its ring was full.
        let full = took >= plain && s.until.is_some_and(|u| there < u);
        s.pace = if full { (s.pace.max(plain) * 3 + took) / 4 } else { s.pace.min(took) };
        if let Some((why, hole, came, took_before)) = s.suspect.take() {
            let slow = took > BURST;
            let (came, took) = (came + 1, took_before + took);
            if slow {
                // It was never short of anything: the title asks as soon as the ring has room for one more.
                counts.slow += 1;
                s.pace = took / came;
                s.until = Some(last + s.ring(plain));
            } else if came < JUDGES {
                s.suspect = Some((why, hole, came, took));
            } else {
                counts.prove(why, hole);
            }
        }
        if let Some(until) = s.until {
            let hole = there.saturating_duration_since(until);
            if hole >= HOLE {
                let decoder = there.saturating_duration_since(asked.max(until));
                let why = if decoder * 2 >= hole {
                    Why::Decoder
                } else if s.back {
                    Why::Loop
                } else {
                    Why::Title
                };
                if why != Why::Decoder && hole >= STOOD {
                    counts.stood += 1;
                } else if let Some((why, hole, ..)) = s.suspect.replace((why, hole, 0, Duration::ZERO)) {
                    // Dry again before the ring was filled.
                    counts.prove(why, hole);
                }
            }
        }
        s.back = false;
        let from = *s.from.get_or_insert(there);
        let ahead = s.until.map_or(there, |u| u.max(there)) + s.pace.max(plain);
        let most = there + s.ring(plain);
        s.until = Some(if full { most } else { ahead.min(most) });
        if s.opening.0 < OPENING {
            let mut hash = DefaultHasher::new();
            (s.opening.1, bytes).hash(&mut hash);
            s.opening = (s.opening.0 + 1, hash.finish());
            if s.opening.0 == OPENING
                && let Some(before) = self.openings.insert(s.opening.1, Opening { at: there, over: None })
            {
                counts.again += u32::from(there.saturating_duration_since(before.at) < AGAIN);
                if let Some(over) = before.over
                    && from < over + NEXT
                    && over < from + AHEAD
                {
                    counts.next.add(from.saturating_duration_since(over));
                }
            }
        }
    }

    /// The counts of the last ten seconds, once they are over; none when nothing was asked for.
    pub(super) fn due(&mut self, now: Instant) -> Option<Counts> {
        if now.saturating_duration_since(self.since) < EVERY {
            return None;
        }
        self.since = now;
        self.openings.retain(|_, o| now.saturating_duration_since(o.at) < AGAIN || o.over.is_some_and(|over| now < over + NEXT));
        let mut counts = std::mem::take(&mut self.counts);
        counts.streams = self.streams.iter().filter(|s| s.active).count();
        (counts.packets > 0 || counts.bad > 0 || counts.refused > 0).then_some(counts)
    }

    /// The line itself, when it is due.
    pub(super) fn log(&mut self, now: Instant) {
        let since = self.since;
        let Some(c) = self.due(now) else { return };
        let (voices, limit) = title_voices().unwrap_or((-1, -1));
        let ms = |d: Duration| d.as_millis() as u64;
        tracing::info!(
            voices,
            limit,
            streams = c.streams,
            begun = c.begun,
            again = c.again,
            packets = c.packets,
            bad = c.bad,
            refused = c.refused,
            dry_decoder_late = c.late.count,
            dry_decoder_late_ms = ms(c.late.time),
            dry_not_asked = c.unasked.count,
            dry_not_asked_ms = ms(c.unasked.time),
            dry_at_loop = c.looped.count,
            dry_at_loop_ms = ms(c.looped.time),
            slow_voices = c.slow,
            dry_not_told = c.untold,
            went_on = c.next.count,
            went_on_silence_ms = ms(c.next.time),
            app_stood = c.halts.count,
            app_stood_ms = ms(c.halts.time),
            stood = c.stood,
            longest_wait_ms = ms(c.longest),
            most_waiting = c.waiting,
            busy_ms = ms(c.busy),
            seconds = now.saturating_duration_since(since).as_secs(),
            "sound: the title's voices mixed now, at the most, and what they waited for"
        );
    }
}

/// The title's voices that are mixed now, and the most it mixes at once (`voices` of `BAREMETAL_TITLE_VALUES`
/// holds that one): the filled places of its table of 255 and the limit, in the known build's data.
fn title_voices() -> Option<(i32, i32)> {
    const TABLE: usize = 0x9CE_15A0;
    const PLACES: usize = 255;
    const LIMIT: usize = 0x9CE_1118;
    let base = super::stream_budget::image()??;
    // SAFETY: writable data of the known build's mapped image, aligned, read a word at a time as the title does.
    unsafe {
        use std::sync::atomic::{AtomicI32, AtomicU64, Ordering::Relaxed};
        let filled = (0..PLACES).filter(|i| AtomicU64::from_ptr((base + TABLE + i * 8) as *mut u64).load(Relaxed) != 0).count();
        Some((filled as i32, AtomicI32::from_ptr((base + LIMIT) as *mut i32).load(Relaxed)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PACKET: u64 = 20;

    /// A voice of stream 0, and the clock of a test in milliseconds.
    fn begun() -> (Watch, impl Fn(u64) -> Instant) {
        let start = Instant::now();
        let mut watch = Watch::new(2, start);
        watch.begun(0);
        (watch, move |ms| start + Duration::from_millis(ms))
    }

    /// Asks at `asked` for a packet that is there at `there`.
    fn give(watch: &mut Watch, at: &impl Fn(u64) -> Instant, asked: u64, there: u64) {
        watch.packet(0, at(asked), at(there), at(there), Some((&asked.to_le_bytes(), 960)));
    }

    /// The burst behind a hole: a packet in each of the mixer's passes of 10 ms.
    fn fill(watch: &mut Watch, at: &impl Fn(u64) -> Instant, from: u64) {
        (1..=12).for_each(|i| give(watch, at, from + i * 10, from + i * 10 + 1));
    }

    /// The decoder is held up for as long as the phone's was (129 ms): a voice that has only two packets ahead
    /// runs dry, one with a full ring does not.
    #[test]
    fn a_late_decoder_leaves_a_hole_only_when_the_ring_runs_out() {
        for (ahead, holes, time) in [(2, 1, 89), (12, 0, 0)] {
            let (mut watch, at) = begun();
            (0..ahead).for_each(|_| give(&mut watch, &at, 0, 0));
            give(&mut watch, &at, 10, 129);
            fill(&mut watch, &at, 129);
            let c = watch.due(at(10_000)).unwrap();
            assert_eq!((c.late, c.unasked), (Holes { count: holes, time: Duration::from_millis(time) }, Holes::default()), "{ahead} ahead");
            assert_eq!((c.packets, c.longest), (ahead + 13, Duration::from_millis(119)));
        }
    }

    /// The title that does not ask is told from a decoder that is late; a sound that ended, or went to another
    /// place, has no hole.
    #[test]
    fn a_packet_not_asked_for_is_not_the_decoders() {
        let (mut watch, at) = begun();
        give(&mut watch, &at, 0, 1);
        give(&mut watch, &at, 400, 401);
        fill(&mut watch, &at, 401);
        let c = watch.due(at(10_000)).unwrap();
        assert_eq!((c.late, c.unasked), (Holes::default(), Holes { count: 1, time: Duration::from_millis(380) }));

        watch.ended(0);
        watch.begun(0);
        give(&mut watch, &at, 10_000, 10_001);
        watch.reset(0);
        give(&mut watch, &at, 11_000, 11_001);
        fill(&mut watch, &at, 11_001);
        watch.ended(0);
        watch.begun(0);
        give(&mut watch, &at, 12_000, 12_001);
        let c = watch.due(at(20_000)).unwrap();
        assert_eq!((c.late.count, c.unasked.count, c.begun, c.streams), (0, 0, 2, 1));
        assert_eq!(c.looped, Holes { count: 1, time: Duration::from_millis(980) }, "between two rounds of a loop");
    }

    /// A pause of the game is no hole of the voices it stopped; a decoder that is as late is one.
    #[test]
    fn a_voice_that_stood_still_is_no_hole() {
        let (mut watch, at) = begun();
        give(&mut watch, &at, 0, 1);
        give(&mut watch, &at, 5_000, 5_001);
        give(&mut watch, &at, 5_010, 8_000);
        fill(&mut watch, &at, 8_000);
        let c = watch.due(at(10_000)).unwrap();
        assert_eq!((c.unasked, c.stood), (Holes::default(), 1));
        assert_eq!(c.late, Holes { count: 1, time: Duration::from_millis(2_979) });
    }

    /// What was refused or failed is told, also when no packet was decoded beside it.
    #[test]
    fn refusals_and_failures_are_told_without_a_packet() {
        let (mut watch, at) = begun();
        watch.taken(1, 2);
        watch.taken(1, 1);
        watch.failed();
        let c = watch.due(at(10_000)).unwrap();
        assert_eq!((c.packets, c.refused, c.bad), (0, 3, 1));
        watch.taken(1, 0);
        assert_eq!(watch.due(at(20_000)), None);
    }

    /// Packets that come as they are used up make no hole, over ten seconds and at a pitch of a half as well.
    #[test]
    fn a_voice_that_is_fed_has_no_holes() {
        for every in [PACKET, 2 * PACKET] {
            let (mut watch, at) = begun();
            (0..300).for_each(|i| give(&mut watch, &at, i * every, i * every + 9));
            let c = watch.due(at(12_000)).unwrap();
            assert_eq!((c.late, c.unasked, c.bad), (Holes::default(), Holes::default(), 0), "one in {every} ms");
        }
    }

    /// The same half second in a new play counts within 30 s; a loop, another sound and a later play do not.
    #[test]
    fn a_sound_that_begins_again_is_counted() {
        let (mut watch, at) = begun();
        let play = |watch: &mut Watch, from: u64, what: u8, packets: u64| {
            for i in 0..packets {
                let t = at(from + i * PACKET);
                watch.packet(0, t, t, t, Some((&[what, i as u8, 7], 960)));
            }
        };
        play(&mut watch, 0, 1, 40);
        watch.reset(0);
        play(&mut watch, 1_000, 1, 40);
        watch.begun(0);
        play(&mut watch, 2_000, 2, 40);
        assert_eq!(watch.counts.again, 0, "a loop, and another sound");
        for (from, packets, again) in [(12_000, 24, 0), (14_000, 25, 1), (60_000, 25, 1)] {
            watch.begun(0);
            play(&mut watch, from, 1, packets);
            assert_eq!(watch.counts.again, again, "from {from}, {packets} packets");
        }
    }

    /// A line comes every ten seconds at the most, and none for a silence.
    #[test]
    fn the_line_comes_every_ten_seconds_while_there_is_sound() {
        let (mut watch, at) = begun();
        watch.taken(3, 0);
        watch.packet(0, at(0), at(1), at(4), None);
        assert_eq!(watch.due(at(9_999)), None);
        let c = watch.due(at(10_000)).unwrap();
        assert_eq!((c.packets, c.bad, c.waiting, c.busy), (1, 1, 3, Duration::from_millis(3)));
        assert_eq!(watch.due(at(30_000)), None, "nothing was decoded");
    }

    /// A sound at 0.3 of its speed with a full ring, as the phone's log had it on 25 December 2026: a hole of 47 ms
    /// was counted in every packet. It has none; when the title then really is late with it, that is one.
    #[test]
    fn a_sound_played_slowly_has_no_holes() {
        // With a ring that was filled at the start, and with one the reckoning takes for empty at once.
        for (every, first, slow) in [(66, 12, 0..=0), (40, 12, 0..=0), (25, 12, 0..=0), (66, 1, 1..=3), (90, 1, 1..=3)] {
            let (mut watch, at) = begun();
            (0..first).for_each(|i| give(&mut watch, &at, i, i));
            let packets = 9_000 / every;
            // The mixer looks every 10 ms, so the orders are not quite even.
            (1..packets).for_each(|i| give(&mut watch, &at, 20 + i * every / 10 * 10, 21 + i * every / 10 * 10));
            assert_eq!((watch.counts.late, watch.counts.unasked), (Holes::default(), Holes::default()), "one in {every} ms");
            assert!(slow.contains(&watch.counts.slow), "one in {every} ms: {} times", watch.counts.slow);
            // The ring lasts 12 packets; the next comes 200 ms after that.
            let dry = 21 + (packets - 1) * every + 12 * every + 200;
            give(&mut watch, &at, dry, dry + 1);
            fill(&mut watch, &at, dry + 1);
            assert_eq!(watch.counts.unasked.count, 1, "one in {every} ms");
            let ms = watch.counts.unasked.time.as_millis();
            assert!((100..=450).contains(&ms), "one in {every} ms: {ms}");
        }
    }

    /// A decoder that stays too slow for a voice leaves a hole at each packet, and all are told.
    #[test]
    fn a_voice_that_stays_dry_is_counted_each_time() {
        let (mut watch, at) = begun();
        give(&mut watch, &at, 0, 1);
        (0..10).for_each(|i| give(&mut watch, &at, 10 + i * 100, 101 + i * 100));
        fill(&mut watch, &at, 1_001);
        assert_eq!(watch.counts.late, Holes { count: 10, time: Duration::from_millis(800) });
        // One whose sound ends before it can be told is not among them.
        give(&mut watch, &at, 1_900, 1_901);
        watch.ended(0);
        assert_eq!((watch.counts.unasked.count, watch.counts.untold), (0, 1));
    }

    /// The app is held for a second: no voice asks, none plays, and none has a hole. One voice of eight that asks
    /// for nothing while the others go on has one.
    #[test]
    fn a_halt_of_the_app_is_no_hole_of_its_voices() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut watch = Watch::new(8, start);
        (0..8).for_each(|s| watch.begun(s));
        let feed = |watch: &mut Watch, from: u64, till: u64, but: usize| {
            for t in (from..till).step_by(20) {
                (0..8).filter(|&s| s != but).for_each(|s| watch.packet(s, at(t), at(t), at(t), Some((&t.to_le_bytes(), 960))));
            }
        };
        feed(&mut watch, 0, 1_000, 8);
        feed(&mut watch, 2_100, 3_000, 8);
        assert_eq!((watch.counts.unasked.count, watch.counts.untold, watch.counts.halts.count), (0, 0, 1));
        assert_eq!(watch.counts.halts.time, Duration::from_millis(1_120));
        feed(&mut watch, 3_000, 4_000, 5);
        (0..5).for_each(|i| watch.packet(5, at(4_000 + i * 10), at(4_000 + i * 10), at(4_000 + i * 10), Some((&[1], 960))));
        assert_eq!((watch.counts.unasked.count, watch.counts.halts.count), (1, 1));
    }

    /// The halt falls while the decoder has a packet, as it does one time in five: the orders behind it are no holes.
    #[test]
    fn a_halt_with_a_packet_at_the_decoder_is_one_too() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut watch = Watch::new(8, start);
        (0..8).for_each(|s| watch.begun(s));
        let feed = |watch: &mut Watch, from: u64, till: u64| {
            for t in (from..till).step_by(20) {
                (0..8).for_each(|s| watch.packet(s, at(t), at(t), at(t), Some((&t.to_le_bytes(), 960))));
            }
        };
        feed(&mut watch, 0, 1_000);
        watch.packet(0, at(1_000), at(1_000), at(2_100), Some((&[1], 960)));
        (1..8).for_each(|s| watch.packet(s, at(1_000), at(2_100), at(2_100), Some((&[1], 960))));
        feed(&mut watch, 2_110, 3_000);
        let c = watch.counts;
        assert_eq!((c.late.count, c.unasked.count, c.untold, c.halts.count), (0, 0, 0, 1));
        assert_eq!(c.halts.time, Duration::from_millis(1_100));
    }

    /// A real hole on a busy phone: the mixer's passes behind it come 20 and 30 ms apart, not 10.
    #[test]
    fn a_hole_is_told_with_slow_passes_too() {
        for every in [20, 30] {
            let (mut watch, at) = begun();
            give(&mut watch, &at, 0, 1);
            give(&mut watch, &at, 200, 201);
            (1..=6).for_each(|i| give(&mut watch, &at, 201 + i * every, 202 + i * every));
            assert_eq!((watch.counts.unasked.count, watch.counts.slow), (1, 0), "a pass in {every} ms");
        }
    }

    /// A sound that begins again as soon as it is over: how often, and the silence between.
    #[test]
    fn a_sound_that_goes_on_with_itself_is_told_with_its_pause() {
        let (mut watch, at) = begun();
        let play = |watch: &mut Watch, from: u64| {
            watch.begun(0);
            for i in 0..50 {
                let t = at(from + i * PACKET);
                watch.packet(0, t, t, t, Some((&[i as u8, 7], 960)));
            }
            watch.ended(0);
        };
        // Each is over 1,000 ms after it began.
        for (from, next) in [(0, Holes::default()), (1_080, Holes { count: 1, time: Duration::from_millis(80) }), (5_000, Holes { count: 1, time: Duration::from_millis(80) })] {
            play(&mut watch, from);
            assert_eq!(watch.counts.next, next, "from {from}");
        }
    }
}
