//! What the title's voices got from the decoder, for one line in the log every ten seconds: how many ran dry,
//! and whether the decoder was late or the title did not ask in time.
//!
//! The title asks for one packet (20 ms) of a voice at a time and keeps up to 240 ms ahead in a ring the voice
//! has. A voice whose ring is empty plays silence and then goes on where it was, so a hole is not to be seen in
//! what reaches the device. Here it is worked out from when each packet was asked for and when it was there, at
//! the sound's own speed: one the title plays slower lasts longer than is reckoned, one it plays faster not as
//! long.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::{Duration, Instant};

/// Time between two lines.
const EVERY: Duration = Duration::from_secs(10);
/// The most a voice has ahead: the title's ring of 11,520 frames.
const AHEAD: Duration = Duration::from_millis(240);
/// A shorter hole is not counted: a sound played at a lower pitch makes 20 ms last for longer.
const HOLE: Duration = Duration::from_millis(40);
/// A voice that asked for nothing this long stood still: it is not among the holes, of which one pause of the game
/// would make a hundred.
const STOOD: Duration = Duration::from_secs(2);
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
    /// Packets of the opening so far, and what they are; none are added after a reset (a loop).
    opening: (u32, u64),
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
    /// Voices that asked for nothing for [`STOOD`] and longer and then went on.
    pub(super) stood: u32,
    /// From a packet's order to its sound, the longest; and the orders that waited at the most.
    pub(super) longest: Duration,
    pub(super) waiting: usize,
    /// The time the decoder was in packets.
    pub(super) busy: Duration,
}

pub(super) struct Watch {
    since: Instant,
    streams: Vec<Stream>,
    /// When each opening was last played.
    openings: HashMap<u64, Instant>,
    counts: Counts,
}

impl Watch {
    pub(super) fn new(streams: usize, now: Instant) -> Watch {
        Watch {
            since: now,
            streams: vec![Stream::default(); streams],
            openings: HashMap::new(),
            counts: Counts::default(),
        }
    }

    pub(super) fn begun(&mut self, stream: usize) {
        self.streams[stream] = Stream { active: true, ..Stream::default() };
        self.counts.begun += 1;
    }

    pub(super) fn ended(&mut self, stream: usize) {
        self.streams[stream] = Stream::default();
    }

    /// The title goes to another place of the sound: what it had ahead says nothing any more.
    pub(super) fn reset(&mut self, stream: usize) {
        self.streams[stream].until = None;
        self.streams[stream].opening.0 = OPENING;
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
        let s = &mut self.streams[stream];
        if let Some(until) = s.until {
            let hole = there.saturating_duration_since(until);
            if hole >= HOLE {
                let decoder = there.saturating_duration_since(asked.max(until));
                if decoder * 2 >= hole {
                    counts.late.add(hole);
                } else if hole >= STOOD {
                    counts.stood += 1;
                } else {
                    counts.unasked.add(hole);
                }
            }
        }
        let ahead = s.until.map_or(there, |u| u.max(there)) + Duration::from_micros(u64::from(frames) * 1000 / 48);
        s.until = Some(ahead.min(there + AHEAD));
        if s.opening.0 < OPENING {
            let mut hash = DefaultHasher::new();
            (s.opening.1, bytes).hash(&mut hash);
            s.opening = (s.opening.0 + 1, hash.finish());
            if s.opening.0 == OPENING {
                let before = self.openings.insert(s.opening.1, there);
                counts.again += u32::from(before.is_some_and(|b| there.saturating_duration_since(b) < AGAIN));
            }
        }
    }

    /// The counts of the last ten seconds, once they are over; none when nothing was asked for.
    pub(super) fn due(&mut self, now: Instant) -> Option<Counts> {
        if now.saturating_duration_since(self.since) < EVERY {
            return None;
        }
        self.since = now;
        self.openings.retain(|_, at| now.saturating_duration_since(*at) < AGAIN);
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

    /// The decoder is held up for as long as the phone's was (129 ms): a voice that has only two packets ahead
    /// runs dry, one with a full ring does not.
    #[test]
    fn a_late_decoder_leaves_a_hole_only_when_the_ring_runs_out() {
        for (ahead, holes, time) in [(2, 1, 89), (12, 0, 0)] {
            let (mut watch, at) = begun();
            (0..ahead).for_each(|_| give(&mut watch, &at, 0, 0));
            give(&mut watch, &at, 10, 129);
            let c = watch.due(at(10_000)).unwrap();
            assert_eq!((c.late, c.unasked), (Holes { count: holes, time: Duration::from_millis(time) }, Holes::default()), "{ahead} ahead");
            assert_eq!((c.packets, c.longest), (ahead + 1, Duration::from_millis(119)));
        }
    }

    /// The title that does not ask is told from a decoder that is late; a sound that ended, or went to another
    /// place, has no hole.
    #[test]
    fn a_packet_not_asked_for_is_not_the_decoders() {
        let (mut watch, at) = begun();
        give(&mut watch, &at, 0, 1);
        give(&mut watch, &at, 400, 401);
        let c = watch.due(at(10_000)).unwrap();
        assert_eq!((c.late, c.unasked), (Holes::default(), Holes { count: 1, time: Duration::from_millis(380) }));

        watch.ended(0);
        watch.begun(0);
        give(&mut watch, &at, 10_000, 10_001);
        watch.reset(0);
        give(&mut watch, &at, 11_000, 11_001);
        watch.ended(0);
        watch.begun(0);
        give(&mut watch, &at, 12_000, 12_001);
        let c = watch.due(at(20_000)).unwrap();
        assert_eq!((c.late.count, c.unasked.count, c.begun, c.streams), (0, 0, 2, 1));
    }

    /// A pause of the game is no hole of the voices it stopped; a decoder that is as late is one.
    #[test]
    fn a_voice_that_stood_still_is_no_hole() {
        let (mut watch, at) = begun();
        give(&mut watch, &at, 0, 1);
        give(&mut watch, &at, 5_000, 5_001);
        give(&mut watch, &at, 5_010, 8_000);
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
}
