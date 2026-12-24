//! Decoded Opus packets that are kept, because the title has the same sounds decoded again and again
//! (`BAREMETAL_SOUND_STORE_MB`): steps, engines, loops.
//!
//! A decoder's output hangs on every packet since it was reset, not on the one before alone: with the packet and the
//! one before it as the key, 17 % of the repeated packets of a recorded walk through the town had other samples than
//! the last time. So the key is a hash over all packets since the reset, and what the store gives is bit for bit what
//! the decoder would have given. A sound that begins anew and a loop that resets its stream find their packets again.
//!
//! A decoder whose packets came from here falls [`Behind`]. When the store has no more of its sound it first decodes
//! what it missed, at most [`FAR`] packets; the title has 240 ms of each voice ahead. All decoders together miss at
//! most [`MISSED`] bytes.
//!
//! All of it belongs to the decoding thread: there is no lock.

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
use std::rc::Rc;
use std::time::{Duration, Instant};

use opus_pure::OpusDecoder;

/// The most the store may take, whatever is asked for: it counts against the app's limit.
const MOST_MB: usize = 24;
/// Samples of one place: a mono packet of 20 ms. Longer ones and stereo (34 of 65,560 sounds) are not kept.
const PLACE: usize = 960;
/// A place, what is known of it and its entry in the index, which has up to four times the room it needs.
const PLACE_BYTES: usize = PLACE * 4 + size_of::<Kept>() + 4 * (size_of::<(u128, u32)>() + 1);
/// Counters of how often a packet was asked for lately, and after how many packets all of them are halved (40 s).
const COUNTERS: usize = 1 << 18;
const HALVED: u32 = 200_000;
/// The least used of so many places, picked by chance, makes room.
const PICKED: usize = 8;
/// What is set aside for the packets that all decoders missed: 0.66 MB at the most in the recorded walk, with the
/// room that is not in use. Of the packets themselves half as much is kept: a list has up to twice the room it needs.
const MISSED: usize = 1 << 20;
const MISSED_BYTES: usize = MISSED / 2;
/// Bytes of room a stream's list may keep when it is empty.
const LEAST_ROOM: usize = 1 << 10;
/// A decoder falls no further behind than this many packets (about 7 ms of decoding on the phone).
const FAR: usize = 256;
/// Time between two lines in the log.
const EVERY: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Default)]
struct Kept {
    key: u128,
    /// Times it was asked for, as it stood in [`Store::halved`] `at`.
    uses: u16,
    at: u16,
    len: u16,
}

/// The keys are hashes already.
#[derive(Default)]
struct AsItIs(u64);

impl Hasher for AsItIs {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = self.0.rotate_left(8) ^ u64::from(b);
        }
    }
    fn write_u128(&mut self, key: u128) {
        self.0 = key as u64;
    }
}

/// What a stream's decoder has not decoded since its last reset, as the store had it.
pub(super) struct Behind {
    /// Of all packets since the reset.
    key: u128,
    /// The missed packets' lengths, and their bytes from `from` on.
    lengths: VecDeque<u32>,
    bytes: Vec<u8>,
    from: usize,
    /// Bytes missed by all streams of the connection.
    all: Rc<Cell<usize>>,
}

impl Behind {
    /// One for each stream of a connection.
    pub(super) fn of_streams(streams: usize) -> Vec<Behind> {
        let all = Rc::default();
        (0..streams).map(|_| Behind::new(&all)).collect()
    }

    fn new(all: &Rc<Cell<usize>>) -> Behind {
        Behind {
            key: 0,
            lengths: VecDeque::new(),
            bytes: Vec::new(),
            from: 0,
            all: all.clone(),
        }
    }

    /// The stream's decoder is new, was reset or is let go of.
    pub(super) fn reset(&mut self) {
        self.key = 0;
        self.all
            .set(self.all.get() - (self.bytes.len() - self.from));
        self.lengths.clear();
        self.bytes.clear();
        // The title has 256 streams: a long sound's room is not kept in each.
        self.bytes.shrink_to(LEAST_ROOM);
        self.lengths.shrink_to(LEAST_ROOM / 64);
        self.from = 0;
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    fn missed(&mut self, packet: &[u8]) {
        self.lengths.push_back(packet.len() as u32);
        self.bytes.extend_from_slice(packet);
        self.all.set(self.all.get() + packet.len());
    }

    /// Decodes the first packet missed, if there is one.
    fn catch_up(&mut self, decoder: &mut OpusDecoder, frames: usize, pcm: &mut [f32]) -> bool {
        let Some(length) = self.lengths.pop_front() else {
            return false;
        };
        let packet = &self.bytes[self.from..][..length as usize];
        // A packet that is refused now would have been then, too.
        let _ = decoder.decode(packet, frames, pcm);
        self.from += packet.len();
        self.all.set(self.all.get() - packet.len());
        if self.from * 2 >= self.bytes.len() {
            self.bytes.drain(..self.from);
            self.bytes.shrink_to((self.bytes.len() * 2).max(LEAST_ROOM));
            self.from = 0;
        }
        true
    }
}

/// `key` and one packet more: two 64-bit hashes of multiplications side by side.
fn after(key: u128, packet: &[u8]) -> u128 {
    fn folded(a: u64, b: u64) -> u64 {
        let product = u128::from(a) * u128::from(b);
        product as u64 ^ (product >> 64) as u64
    }
    let (mut a, mut b) = (key as u64, (key >> 64) as u64);
    let mut take = |word: u64| {
        a = folded(a ^ word ^ 0xa076_1d64_78bd_642f, 0xe703_7ed1_a0b4_28db);
        b = folded(b ^ word ^ 0x8ebc_6af0_9c88_c6e3, 0x5899_65cc_7537_4cc3);
    };
    take(packet.len() as u64);
    let (words, rest) = packet.as_chunks::<8>();
    for word in words {
        take(u64::from_le_bytes(*word));
    }
    let mut last = [0u8; 8];
    last[..rest.len()].copy_from_slice(rest);
    take(u64::from_le_bytes(last));
    u128::from(b) << 64 | u128::from(a)
}

/// `BAREMETAL_SOUND_STORE_MB`, as it is written.
pub(super) fn megabytes(asked: &str) -> usize {
    asked.trim().parse().unwrap_or_else(|_| {
        tracing::warn!(
            asked,
            most = MOST_MB,
            "BAREMETAL_SOUND_STORE_MB is no number: the most it may be is taken"
        );
        MOST_MB
    })
}

/// What is counted between two lines in the log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Counts {
    pub(super) packets: u32,
    /// Given without the decoder, and of these those that were decoded later all the same.
    pub(super) kept: u32,
    pub(super) caught_up: u32,
    /// The most packets one had to wait for.
    pub(super) longest: u32,
}

pub(super) struct Store {
    /// How many there may be, and what is there: the memory is only taken as it fills.
    most: usize,
    places: Vec<Kept>,
    pcm: Vec<f32>,
    index: HashMap<u128, u32, BuildHasherDefault<AsItIs>>,
    /// How often each packet was asked for, kept or not, in three places of which the least counts.
    asked: Vec<u8>,
    since_halved: u32,
    halved: u16,
    chance: u64,
    counts: Counts,
    told: Instant,
    /// The packet that is decoded: the title's own memory may be written meanwhile, and then the samples would be kept
    /// under the key of another packet and given for it from then on.
    packet: Vec<u8>,
    /// Bytes of packets that all streams together may have missed.
    missed_most: usize,
}

impl Store {
    /// A store that takes at most so much, with all that belongs to it; none for 0 (and 1, which has no room).
    pub(super) fn of_megabytes(mb: usize, now: Instant) -> Option<Store> {
        let places = (mb.min(MOST_MB) << 20).saturating_sub(COUNTERS + MISSED) / PLACE_BYTES;
        (places > 0).then(|| Store::with_places(places, now))
    }

    fn with_places(most: usize, now: Instant) -> Store {
        Store {
            most,
            places: Vec::with_capacity(most),
            pcm: Vec::with_capacity(most * PLACE),
            // With no more than this in use at half of it, entries that were taken out never make it grow.
            index: HashMap::with_capacity_and_hasher(2 * most + 2, BuildHasherDefault::default()),
            asked: vec![0; COUNTERS],
            since_halved: 0,
            halved: 0,
            chance: 1,
            counts: Counts::default(),
            told: now,
            packet: Vec::new(),
            missed_most: MISSED_BYTES,
        }
    }

    /// The samples of `packet`, the next one of the stream that `behind` and `decoder` belong to: from here, or decoded
    /// into `pcm` (room for `frames`), which it may use in any case.
    pub(super) fn decode<'a>(
        &'a mut self,
        behind: &mut Behind,
        decoder: &mut OpusDecoder,
        packet: &[u8],
        frames: usize,
        pcm: &'a mut [f32],
    ) -> Result<&'a [f32], opus_pure::Error> {
        let channels = decoder.channels();
        self.counts.packets += 1;
        if channels != 1 {
            return decoder
                .decode(packet, frames, pcm)
                .map(|n| &pcm[..n * channels]);
        }
        let mut own = std::mem::take(&mut self.packet);
        own.clear();
        own.extend_from_slice(packet);
        behind.key = after(behind.key, &own);
        let uses = self.count(behind.key);
        if let Some(&at) = self.index.get(&behind.key) {
            let place = &mut self.places[at as usize];
            (place.uses, place.at) = (uses, self.halved);
            behind.missed(&own);
            self.packet = own;
            self.counts.kept += 1;
            #[cfg(test)]
            GIVEN.lock().unwrap().insert(behind.key);
            while (behind.lengths.len() > FAR || behind.all.get() > self.missed_most)
                && behind.catch_up(decoder, frames, pcm)
            {
                self.counts.caught_up += 1;
            }
            return Ok(&self.pcm[at as usize * PLACE..][..usize::from(place.len)]);
        }
        let mut waited = 0;
        while behind.catch_up(decoder, frames, pcm) {
            waited += 1;
        }
        self.counts.caught_up += waited;
        self.counts.longest = self.counts.longest.max(waited);
        let decoded = decoder.decode(&own, frames, pcm);
        self.packet = own;
        let n = decoded?;
        self.keep(behind.key, uses, &pcm[..n]);
        Ok(&pcm[..n])
    }

    /// Counts that `key` was asked for, and tells how often it was lately.
    fn count(&mut self, key: u128) -> u16 {
        let at = [0, 40, 80].map(|shift| (key >> shift) as usize % COUNTERS);
        let least = at.iter().map(|&i| self.asked[i]).min().unwrap_or(0);
        for i in at {
            if self.asked[i] == least {
                self.asked[i] = least.saturating_add(1);
            }
        }
        self.since_halved += 1;
        if self.since_halved == HALVED {
            self.since_halved = 0;
            self.halved = self.halved.wrapping_add(1);
            self.asked.iter_mut().for_each(|n| *n >>= 1);
        }
        u16::from(least) + 1
    }

    /// Keeps a packet's samples: while there is room, and then in the place of one that is asked for less.
    fn keep(&mut self, key: u128, uses: u16, pcm: &[f32]) {
        if pcm.is_empty() || pcm.len() > PLACE {
            return;
        }
        let place = Kept {
            key,
            uses,
            at: self.halved,
            len: pcm.len() as u16,
        };
        let at = if self.places.len() < self.most {
            self.places.push(place);
            self.pcm.resize(self.places.len() * PLACE, 0.0);
            self.places.len() - 1
        } else {
            let Some((at, least)) = (0..PICKED)
                .map(|_| self.pick())
                .min_by_key(|&(_, uses)| uses)
            else {
                return;
            };
            if least >= uses {
                return;
            }
            self.index.remove(&self.places[at].key);
            self.places[at] = place;
            at
        };
        self.pcm[at * PLACE..][..pcm.len()].copy_from_slice(pcm);
        self.index.insert(key, at as u32);
    }

    /// Any place, and how often it was asked for lately.
    fn pick(&mut self) -> (usize, u16) {
        self.chance ^= self.chance << 13;
        self.chance ^= self.chance >> 7;
        self.chance ^= self.chance << 17;
        let at = (self.chance % self.places.len() as u64) as usize;
        let place = &self.places[at];
        (at, place.uses >> self.halved.wrapping_sub(place.at).min(15))
    }

    fn due(&mut self, now: Instant) -> Option<Counts> {
        if now.saturating_duration_since(self.told) < EVERY {
            return None;
        }
        self.told = now;
        Some(std::mem::take(&mut self.counts)).filter(|c| c.packets > 0)
    }

    pub(super) fn log(&mut self, now: Instant) {
        let Some(c) = self.due(now) else { return };
        tracing::info!(
            packets = c.packets,
            kept = c.kept,
            caught_up = c.caught_up,
            longest_catch_up = c.longest,
            places = self.places.len(),
            of = self.most,
            "sound: packets asked for in ten seconds, those given from the store, and of these those decoded later all the same (BAREMETAL_SOUND_STORE_MB)"
        );
    }
}

/// The keys of the packets given without the decoder, by any store.
#[cfg(test)]
static GIVEN: std::sync::Mutex<std::collections::BTreeSet<u128>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

/// Whether a stream's first packet was ever given without the decoder.
#[cfg(test)]
pub(super) fn was_given(first: &[u8]) -> bool {
    GIVEN.lock().unwrap().contains(&after(0, first))
}

#[cfg(test)]
mod tests {
    use super::*;
    use opus_pure::{Application, OpusEncoder};

    const FRAMES: usize = 5760;

    /// A sound of so many packets: a tone that wanders, with noise, coded as speech or as music.
    fn sound(seed: u32, packets: usize, speech: bool) -> Vec<Vec<u8>> {
        let as_what = if speech {
            Application::Voip
        } else {
            Application::Audio
        };
        let mut encoder = OpusEncoder::new(48_000, 1, as_what).unwrap();
        let (mut noise, mut phase) = (seed.wrapping_mul(0x9e37_79b9) | 1, 0.0f32);
        (0..packets * 960)
            .map(|i| {
                noise ^= noise << 13;
                noise ^= noise >> 17;
                noise ^= noise << 5;
                phase += 0.02 + 0.01 * ((i / 700) as f32 * (seed % 97) as f32).sin();
                phase.sin() * 0.4 + (noise as f32 / u32::MAX as f32 - 0.5) * 0.1
            })
            .collect::<Vec<f32>>()
            .chunks(960)
            .map(|pcm| {
                let mut packet = [0u8; 1500];
                let n = encoder.encode(pcm, 960, &mut packet).unwrap();
                packet[..n].to_vec()
            })
            .collect()
    }

    fn decoder() -> OpusDecoder {
        OpusDecoder::new(48_000, 1).unwrap()
    }

    fn bits(pcm: &[f32]) -> Vec<u32> {
        pcm.iter().map(|s| s.to_bits()).collect()
    }

    /// A stream through the store beside one without it.
    struct Both {
        decoder: OpusDecoder,
        behind: Behind,
        plain: OpusDecoder,
    }

    impl Both {
        fn new() -> Both {
            Both {
                decoder: decoder(),
                behind: Behind::new(&Rc::default()),
                plain: decoder(),
            }
        }

        fn reset(&mut self) {
            self.decoder.reset_state().unwrap();
            self.plain.reset_state().unwrap();
            self.behind.reset();
        }

        fn play(&mut self, store: &mut Store, packet: &[u8]) {
            let (mut pcm, mut plain) = (vec![0f32; FRAMES], vec![0f32; FRAMES]);
            let n = self.plain.decode(packet, FRAMES, &mut plain).ok();
            let got = store
                .decode(
                    &mut self.behind,
                    &mut self.decoder,
                    packet,
                    FRAMES,
                    &mut pcm,
                )
                .ok()
                .map(bits);
            assert_eq!(
                got,
                n.map(|n| bits(&plain[..n])),
                "the samples are not the decoder's"
            );
        }
    }

    /// Sounds that begin again, break off, go back to their start, end differently after the same beginning, and
    /// packets that are damaged, on streams side by side and with a store far too small for them: each packet has the
    /// decoder's own samples.
    #[test]
    fn what_the_store_gives_is_what_the_decoder_gives() {
        let mut sounds: Vec<Vec<Vec<u8>>> = (0..8).map(|i| sound(i + 1, 24, i % 2 == 0)).collect();
        // The same beginning and another end; the same end after another beginning, which is where the packet before
        // alone does not tell.
        let (first, second) = (sounds[1].clone(), sounds[3].clone());
        sounds.push([&first[..12], &second[12..]].concat());
        sounds.push([&second[..3], &first[3..]].concat());
        let mut damaged = first.clone();
        damaged[5] = vec![0xff; 3];
        damaged[9].truncate(4);
        sounds.push(damaged);
        for places in [40, 100, 1000] {
            let mut store = Store::with_places(places, Instant::now());
            let mut streams: Vec<(Both, usize, usize)> =
                (0..6).map(|i| (Both::new(), i, 0)).collect();
            let mut chance = 7u32;
            for _ in 0..4000 {
                chance = chance.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let (stream, turn) = ((chance >> 8) as usize % 6, chance >> 16);
                let (both, which, at) = &mut streams[stream];
                if *at == sounds[*which].len() || turn.is_multiple_of(50) {
                    both.reset();
                    // Some sounds are heard more often than others.
                    (*which, *at) = (((turn >> 6) % 11).min((turn >> 10) % 11) as usize, 0);
                }
                both.play(&mut store, &sounds[*which][*at]);
                *at += 1;
            }
            assert!(store.places.len() <= places && store.index.len() == store.places.len());
            let c = store.counts;
            assert_eq!(c.packets, 4000);
            assert!(
                c.kept > 400 && c.caught_up > 0 && c.caught_up < c.kept,
                "{places}: {c:?}"
            );
        }
    }

    /// Two sounds with the same packets behind another beginning: the packet and the one before are the same, the
    /// samples are not.
    #[test]
    fn the_packet_before_is_not_enough() {
        let (one, other) = (sound(20, 12, false), sound(21, 12, false));
        let mut store = Store::with_places(100, Instant::now());
        let mut both = Both::new();
        one.iter().for_each(|p| both.play(&mut store, p));
        both.reset();
        // As decoded behind its own beginning it would be wrong here; `play` compares.
        other[..4]
            .iter()
            .chain(&one[4..])
            .for_each(|p| both.play(&mut store, p));
        assert_eq!(store.counts.kept, 0);
    }

    /// A long sound out of the store: its decoder falls no further behind than it may, so what comes when the store
    /// has no more of it does not wait for long.
    #[test]
    fn a_decoder_falls_only_so_far_behind() {
        let packets = sound(30, FAR + 40, false);
        let mut store = Store::with_places(1000, Instant::now());
        let mut both = Both::new();
        packets.iter().for_each(|p| both.play(&mut store, p));
        both.reset();
        packets.iter().for_each(|p| both.play(&mut store, p));
        assert_eq!(
            (store.counts.kept, store.counts.caught_up),
            (FAR as u32 + 40, 40)
        );
        both.play(&mut store, &packets[7]);
        let c = store.counts;
        assert_eq!((c.longest, c.caught_up), (FAR as u32, FAR as u32 + 40));
    }

    /// Many long sounds out of the store at once: what their decoders missed keeps to its share, also when most of the
    /// streams stand still, and the samples are right.
    #[test]
    fn all_decoders_together_miss_only_so_much() {
        let packets = sound(31, 60, false);
        let mut store = Store::with_places(1000, Instant::now());
        store.missed_most = packets.iter().map(Vec::len).sum::<usize>() * 3;
        let mut streams = Behind::of_streams(20).into_iter().map(|behind| Both {
            behind,
            ..Both::new()
        });
        let mut first = streams.next().unwrap();
        packets.iter().for_each(|p| first.play(&mut store, p));
        let mut streams: Vec<Both> = streams.collect();
        for both in &mut streams {
            for p in &packets {
                both.play(&mut store, p);
                assert!(both.behind.all.get() <= store.missed_most);
            }
        }
        assert!(store.counts.kept == 19 * 60 && store.counts.caught_up >= 16 * 60);
        // Streams that are let go of give their share back, all of it.
        streams.iter_mut().for_each(Both::reset);
        first.reset();
        assert_eq!(first.behind.all.get(), 0);
        let caught_up = store.counts.caught_up;
        packets.iter().for_each(|p| first.play(&mut store, p));
        assert_eq!(store.counts.caught_up, caught_up);
    }

    /// The title may write to its memory while a packet is decoded: what is kept under a packet's key is that packet's
    /// samples all the same.
    #[test]
    fn a_packet_written_over_while_it_is_decoded_spoils_nothing() {
        use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};
        let (one, other) = (sound(50, 1, false).remove(0), sound(51, 1, false).remove(0));
        let len = one.len().min(other.len());
        let memory: Vec<AtomicU8> = one[..len].iter().map(|&b| AtomicU8::new(b)).collect();
        let done = AtomicBool::new(false);
        let mut spoilt = 0;
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Relaxed) {
                    for packet in [&other, &one] {
                        memory.iter().zip(packet).for_each(|(m, &b)| m.store(b, Relaxed));
                        let since = Instant::now();
                        while since.elapsed() < Duration::from_micros(5) {
                            std::hint::spin_loop();
                        }
                    }
                }
            });
            // SAFETY: as the title's memory is read; the bytes are there for as long as the slice.
            let packet = unsafe { std::slice::from_raw_parts(memory.as_ptr().cast::<u8>(), len) };
            let mut pcm = vec![0f32; FRAMES];
            for _ in 0..200 {
                let mut store = Store::with_places(10, Instant::now());
                let (mut behind, mut decoder) = (Behind::new(&Rc::default()), decoder());
                let _ = store.decode(&mut behind, &mut decoder, packet, FRAMES, &mut pcm);
                for real in [&one[..len], &other[..len]] {
                    if let Some(&at) = store.index.get(&after(0, real)) {
                        let n = self::decoder().decode(real, FRAMES, &mut pcm).unwrap();
                        let kept = &store.pcm[at as usize * PLACE..][..n];
                        spoilt += u32::from(bits(kept) != bits(&pcm[..n]));
                    }
                }
            }
            done.store(true, Relaxed);
        });
        assert_eq!(spoilt, 0, "another packet's samples were kept");
    }

    /// The store keeps to its size, with all it needs beside the samples, and what is asked for often stays.
    #[test]
    fn the_store_keeps_to_its_size() {
        assert!(Store::of_megabytes(0, Instant::now()).is_none());
        assert!(Store::of_megabytes(1, Instant::now()).is_none());
        let sizes = [2, 24, 4000].map(|mb| {
            let store = Store::of_megabytes(mb, Instant::now()).unwrap();
            let index = store.index.capacity() * 8 / 7 * (size_of::<(u128, u32)>() + 1);
            let bytes = store.pcm.capacity() * 4
                + store.places.capacity() * size_of::<Kept>()
                + index
                + store.asked.len();
            assert!(bytes + MISSED <= mb.min(MOST_MB) << 20, "{mb} MiB: {bytes}");
            store.most
        });
        assert_eq!(sizes[1], sizes[2]);
        assert!(sizes[1] > 5900, "{sizes:?}");

        let mut store = Store::with_places(50, Instant::now());
        let often = after(1, b"often");
        for i in 0..2000u32 {
            // It comes when the store is full.
            let uses = if i < 100 { 0 } else { store.count(often) };
            if uses == 0 {
                assert!(!store.index.contains_key(&often));
            } else if !store.index.contains_key(&often) {
                store.keep(often, uses, &[0.5; 960]);
            } else {
                let at = store.index[&often] as usize;
                (store.places[at].uses, store.places[at].at) = (uses, store.halved);
            }
            let once = after(2, &i.to_le_bytes());
            let uses = store.count(once);
            store.keep(once, uses, &[0.0; 960]);
        }
        assert_eq!(
            (store.places.len(), store.pcm.len(), store.index.len()),
            (50, 50 * PLACE, 50)
        );
        // Entries that come and go do not make the index grow.
        for places in [50, 57, 100, 450, 6057] {
            let mut store = Store::with_places(places, Instant::now());
            let room = store.index.capacity();
            for i in 0..places as u64 * 40 {
                let key = after(3, &i.to_le_bytes());
                if i >= places as u64 {
                    let old = after(3, &(i - places as u64).to_le_bytes());
                    store.index.remove(&old);
                }
                store.index.insert(key, 0);
            }
            // What was taken out can lessen it until the index is put in order again.
            assert_eq!(store.index.len(), places);
            assert!(store.index.capacity() <= room, "{places}: from {room} to {}", store.index.capacity());
        }
        assert!(store.index.contains_key(&often));
        assert_eq!(store.pcm[store.index[&often] as usize * PLACE], 0.5);
    }

    #[test]
    fn the_size_is_read_as_it_is_written() {
        assert_eq!(
            ["0", " 12 ", "24", "much"].map(megabytes),
            [0, 12, 24, MOST_MB]
        );
        assert_eq!(
            megabytes(&baremetal_core::switches::SOUND_STORE_MB.default),
            MOST_MB
        );
    }

    #[test]
    fn the_counts_come_every_ten_seconds() {
        let now = Instant::now();
        let mut store = Store::with_places(100, now);
        let packets = sound(40, 5, false);
        let mut both = Both::new();
        for _ in 0..2 {
            packets.iter().for_each(|p| both.play(&mut store, p));
            both.reset();
        }
        assert_eq!(store.due(now + EVERY / 2), None);
        assert_eq!(
            store.due(now + EVERY),
            Some(Counts {
                packets: 10,
                kept: 5,
                caught_up: 0,
                longest: 0
            })
        );
        assert_eq!(store.due(now + EVERY * 2), None);
    }
}
