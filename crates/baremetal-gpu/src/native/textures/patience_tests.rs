//! What the texture budget waits for (`textures/patience.rs`), by a clock the tests turn: at 2.5 and
//! at 30 pictures a second, and over the wired memory and the pace of three logged runs.

use super::super::incoming::tests::{KEY, Scene};
use super::*;
use crate::native::host::mirror_tests::{CoveredCopies, Recording};
use crate::native::textures::{TextureInfo, marks};
use baremetal_backend::resources::HeapKind;
use baremetal_formats::texture::{Desc, Dimension, Layout, Swizzle};
use std::rc::Rc;

const MIB: u64 = 1 << 20;
/// `BAREMETAL_TEXTURE_WIRED_CEILING_MB` of the phone.
const CEILING: u64 = 7168 * MIB;
/// Submissions a picture (17 to 18 on the phone in the world).
const PER_PICTURE: f64 = 17.0;
/// Pictures a second: what the phone makes now, and what it is to make.
const PACES: [f64; 2] = [2.5, 30.0];

/// A run of the phone, build 2141 with a texture budget of 768 MiB.
struct Run {
    name: &'static str,
    /// Its wired memory in MiB, as logged every five seconds.
    wired: &'static [u16],
    /// Tenths of a picture a second from each of these lines to the next.
    pace: &'static [u16],
}

const EVERY: f64 = 5.0;

const RUNS: [Run; 3] = [
    Run {
        name: "light-2",
        wired: &[
            1838, 1839, 1958, 2082, 2258, 2525, 2978, 3460, 3659, 3699, 4092, 4125, 4061, 4059, 4047, 4048, 3998, 3998, 4000, 3993, 3992, 3991, 4013, 4143, 4316, 4325,
            4441, 4759, 4886, 5106, 4812, 4800, 4792, 5289, 5754, 5989, 5786, 5822, 5783, 5849, 5954, 6212, 6106, 6243, 2410, 2882, 6266, 6381, 6841, 6468, 5385, 6460,
            6350, 6453, 6497, 6167, 5523, 7176, 7461, 7108, 5901, 4841, 5937, 2918, 7182, 6206, 5876, 5842, 5878, 5787, 5776, 1742, 1596, 1656, 1698, 1615, 1677, 1676,
            1707, 1588, 1652, 1674, 1567, 1695, 1695, 1673, 1674, 1565, 1648, 1562, 2424, 3410, 2818, 1665, 1691, 1610, 1668, 1668, 1560, 1587, 1560, 1668,
        ],
        pace: &[
            0, 0, 0, 256, 256, 256, 128, 128, 256, 256, 256, 256, 256, 384, 256, 384, 256, 384, 256, 256, 384, 256, 384, 256, 384, 256,
            256, 256, 384, 256, 256, 384, 128, 32, 32, 32, 32, 21, 21, 21, 21, 21, 21, 12, 12, 12, 12, 12, 12, 12, 12, 12,
            12, 12, 16, 16, 16, 16, 16, 16, 16, 16, 21, 21, 21, 21, 21, 21, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ],
    },
    Run {
        name: "warm-1",
        wired: &[
            1957, 1957, 1742, 2343, 2728, 3055, 3608, 3629, 3672, 3689, 4092, 4019, 4014, 4008, 3962, 4000, 4000, 3962, 3962, 3923, 3944, 3958, 3956, 3916, 3954, 3980,
            4076, 4205, 4204, 4388, 4330, 4516, 4765, 4805, 4945, 4903, 4952, 4597, 4538, 4848, 4767, 4860, 1707, 5552, 5838, 5636, 5765, 5641, 5737, 5799, 5954, 5962,
            6045, 1546, 2279, 6168, 6690, 6604, 6718, 6617, 6343, 6256, 6382, 6089, 6178, 6134, 6182, 6247, 6048, 6012, 5954, 5898, 5823, 5898, 5891, 5923, 5895, 5863,
            5862, 5864, 5849, 5808, 5860, 5766, 5814, 5806, 5809, 4976, 5841, 7028, 6955, 5911, 6789, 7159, 7173, 7127, 6029, 5709, 5697, 5580, 5666, 5650, 5572, 5314,
            5516,
        ],
        pace: &[
            0, 0, 256, 384, 256, 256, 128, 256, 256, 256, 256, 256, 256, 384, 256, 384, 256, 256, 384, 256, 384, 256, 256, 384, 256, 384,
            256, 256, 384, 256, 512, 256, 256, 384, 256, 128, 256, 256, 256, 256, 256, 18, 18, 18, 18, 18, 18, 18, 16, 16, 16, 16,
            16, 16, 16, 16, 14, 14, 14, 14, 14, 14, 14, 14, 14, 21, 21, 21, 21, 21, 21, 32, 32, 32, 32, 32, 32, 32,
            32, 26, 26, 26, 26, 26, 26, 26, 26, 26, 26, 21, 21, 21, 21, 21, 21, 26, 26, 26, 26, 26, 32, 32, 32, 32,
            0,
        ],
    },
    Run {
        name: "cuts-1",
        wired: &[
            1873, 1873, 2144, 2396, 2775, 3159, 3608, 3689, 3710, 4085, 4082, 4081, 4070, 4037, 4033, 3992, 3993, 4028, 4028, 4042, 4160, 4296, 4417, 4637, 4938, 4927,
            5102, 4574, 4657, 4962, 5039, 5486, 5740, 5971, 5819, 5665, 5801, 5952, 5912, 5997, 6049, 6106, 4222, 1864, 6623, 6768, 6374, 6535, 6034, 6232, 6325, 6402,
            6358, 6162, 6388, 6080, 5999, 6309, 6082, 6039, 6001, 5987, 5992, 6001, 5997, 5998, 5909, 5825, 2175, 5869, 5866, 5887, 5896, 5872, 5874, 5978, 5895, 5896,
            5915, 5915, 5906, 5751, 1524, 5700, 5661, 5642, 5600, 5275, 5548, 5526, 5507, 5477, 5510, 4185, 5514, 5236, 5438, 5439, 5419, 5421, 5433, 5374, 5394, 5396,
            5389, 5353, 2421, 5350, 4441, 5474, 5563, 5692, 4525, 6717, 6717, 5722, 5431, 5384, 5384, 5382, 3215, 5381, 5382, 5491, 5383, 1548, 5390, 5382, 3850, 5383,
            5389, 5471, 5393, 5396, 5398, 5394, 5283, 5397, 5399, 5218, 5403, 5407, 5402, 5427, 5429, 5429, 5409, 4843, 5416, 5434, 5434, 5371, 5349, 5233, 5354, 5352,
            5377, 5378, 5381, 5360, 2250, 5360, 5315, 5390, 5393, 5369, 5369, 5393, 5377, 5384, 5397, 5398, 5381, 5299, 5402, 5400, 5426, 5429, 5431, 5407, 4790, 5431,
            5623, 5465, 5554, 5488, 5369, 5452, 5167, 5446, 5442, 5409, 5396, 5459, 5502, 6288, 6272, 5526, 5988, 6664, 7222, 6514, 5339, 5301, 5401, 6231, 7029, 6553,
            5419, 5344, 5308, 5309, 5309, 5425, 5345, 5339, 5319, 5182, 5323, 5284, 5351, 5310, 5359, 5335, 5345, 5340, 5341, 5365, 5367, 5352, 4721, 5358, 5367, 5365,
            5346, 5283, 5347, 5348, 5371, 5472, 5444, 3651, 5732, 5394, 5388, 5373, 5374,
        ],
        pace: &[
            0, 0, 384, 256, 256, 256, 384, 256, 256, 384, 256, 384, 256, 384, 256, 256, 384, 256, 256, 384, 384, 256, 256, 256, 384, 256,
            256, 256, 256, 256, 64, 64, 21, 21, 21, 21, 21, 21, 18, 18, 18, 18, 18, 18, 18, 21, 21, 21, 21, 21, 21, 16,
            16, 16, 16, 16, 16, 16, 16, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32,
            32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 43, 43, 43, 32, 32, 32, 32, 32, 32, 32, 32, 43, 43,
            43, 32, 32, 32, 32, 26, 26, 26, 26, 26, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32,
            32, 32, 32, 32, 32, 32, 32, 32, 43, 43, 43, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32,
            32, 32, 32, 32, 32, 43, 43, 43, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 21, 21,
            21, 21, 21, 21, 32, 32, 32, 32, 26, 26, 26, 26, 26, 21, 21, 21, 21, 21, 21, 21, 21, 21, 21, 21, 21, 32,
            32, 32, 32, 26, 26, 26, 26, 26, 26, 26, 26, 26, 26, 21, 21, 21, 21, 21, 21, 32, 32, 32, 32, 26, 26, 26,
            26, 26, 21, 21, 21, 21, 21, 21, 0, 0, 0, 0, 0,
        ],
    },
];

impl Run {
    /// The seconds from one submission to the next at time `at`.
    fn step(&self, at: f64) -> f64 {
        let pace = self.pace[((at / EVERY) as usize).min(self.pace.len() - 1)];
        1.0 / (f64::from(pace) / 10.0 * PER_PICTURE).max(10.0)
    }

    /// Bytes of wired memory at time `at`, on a straight line between two logged values.
    fn wired_at(&self, at: f64) -> u64 {
        let i = ((at / EVERY) as usize).min(self.wired.len() - 1);
        let (from, to) = (f64::from(self.wired[i]), f64::from(self.wired[(i + 1).min(self.wired.len() - 1)]));
        ((from + (to - from) * (at / EVERY).fract()) * MIB as f64) as u64
    }

    fn seconds(&self) -> f64 {
        EVERY * self.wired.len() as f64
    }
}

fn secs(s: f64) -> Duration {
    Duration::from_secs_f64(s)
}

fn patient() -> Patience {
    Patience { on: true, ..Patience::default() }
}

/// Wired memory of `bytes` under the phone's ceiling.
fn wired(bytes: u64) -> Wired {
    Wired { ceiling: CEILING, now: Some(bytes), hidden: false }
}

/// Wired memory passes its ceiling in all three runs, and the last resort cut 6,411, 3,199 and 1,502
/// textures there, in `cuts-1` for one look 34 MiB past it. The longest peak takes ten seconds.
#[test]
fn the_last_resort_does_not_act_at_the_peaks_of_three_logged_runs() {
    for run in &RUNS {
        let (mut p, mut serial, mut at, mut read) = (patient(), 0, 0.0, (f64::MIN, wired(0)));
        let (mut before, mut now, mut longest) = (0, 0, Duration::ZERO);
        while at < run.seconds() {
            serial += 1;
            p.clock = Some(secs(at));
            p.submission(serial);
            // The host reads it twice a second.
            if at - read.0 >= 0.5 {
                read = (at, wired(run.wired_at(at)));
            }
            p.look(read.1);
            longest = longest.max(p.past_for());
            // A check over the budget may come at any submission.
            if read.1.excess() > 0 {
                before += usize::from(Patience::default().acts(read.1.excess()));
                now += usize::from(p.acts(read.1.excess()));
            }
            at += run.step(at);
        }
        eprintln!("{}: {before} submissions past the ceiling, for {longest:?} at a time; acts at {now}", run.name);
        assert!(before > 0, "{}: without the wait it may act", run.name);
        assert_eq!(now, 0, "{}: a peak that falls again by itself", run.name);
        assert!(longest + secs(5.0) < HOLD, "{}: by five seconds, not by a hair: {longest:?}", run.name);
    }
}

/// Around the peak of `ownlight-max`: every reading its log has, with the seconds since the first, not
/// only the line every five seconds. The highest of all runs stands alone between two low ones.
const READINGS: [(f64, u16); 19] = [
    (0.0, 5871), (6.0, 7155), (7.0, 7256), (8.0, 7263), (9.0, 7274), (10.0, 7203), (11.0, 7151), (13.0, 7378), (13.5, 7312), (14.0, 7384),
    (14.5, 7432), (15.0, 7450), (15.5, 7375), (16.0, 7149), (16.5, 7119), (20.0, 3776), (21.0, 7713), (24.0, 2881), (27.0, 5802),
];

/// The last resort cut 2,629 textures there. That was nine seconds, and one look far past the ceiling
/// five seconds later.
#[test]
fn a_high_look_by_itself_does_not_set_off_the_last_resort() {
    for pace in PACES {
        let (mut p, mut serial, mut at, mut before, mut now, mut highest) = (patient(), 0, 0.0, 0, 0, 0);
        while at < 30.0 {
            serial += 1;
            p.clock = Some(secs(at));
            p.submission(serial);
            // Each stands until the next.
            let read = wired(u64::from(READINGS.iter().rev().find(|r| r.0 <= at).unwrap().1) * MIB);
            p.look(read);
            if read.excess() > 0 {
                highest = highest.max(read.excess());
                before += usize::from(Patience::default().acts(read.excess()));
                now += usize::from(p.acts(read.excess()));
            }
            at += 1.0 / (pace * PER_PICTURE);
        }
        assert!(before > 0 && highest == 545 * MIB, "without the wait it may act");
        assert_eq!(now, 0, "{pace} pictures a second");
    }
}

/// `cuts-1` stays between 5,218 and 5,623 MiB for six minutes, but for six looks of its own between 1,548
/// and 4,843, each no longer than the five seconds to the next one. Under a ceiling of 5,200 MiB the
/// last resort acts once, and at none of the six what it cut comes back.
#[test]
fn the_low_looks_of_a_logged_run_decide_nothing() {
    let run = &RUNS[2];
    let ceiling = 5200 * MIB;
    let (mut p, mut serial, mut at) = (patient(), 0, 116.0 * EVERY);
    let (mut cut, mut cuts, mut back, mut low, mut last) = (false, Vec::new(), 0, 0, 0);
    while at < 188.0 * EVERY {
        let row = (at / EVERY) as usize;
        let now = Wired { ceiling, now: Some(u64::from(run.wired[row]) * MIB), hidden: false };
        low += usize::from(now.excess() == 0 && last != row);
        last = row;
        serial += 1;
        p.clock = Some(secs(at));
        p.submission(serial);
        p.look(now);
        if !cut && now.excess() > 0 && p.acts(now.excess()) {
            cut = true;
            cuts.push(at - 116.0 * EVERY);
        }
        if cut && p.calm() {
            cut = false;
            back += 1;
        }
        at += run.step(at);
    }
    eprintln!("cut after {cuts:.1?} s, brought back {back} times at {low} low looks");
    assert_eq!((low, cuts.len(), back), (6, 1, 0));
    assert!((15.0..15.1).contains(&cuts[0]));
}

/// Memory that stays past its ceiling, or is far past it, is acted on. A look or two at or below it
/// are not counted, and do not begin the wait again.
#[test]
fn the_last_resort_acts_after_15_of_20_seconds_at_once_far_past_and_after_a_warning() {
    for pace in PACES {
        let step = 1.0 / (pace * PER_PICTURE);
        // The seconds at which it first may act, with memory `past` its ceiling at each time.
        let first = |past: &dyn Fn(f64) -> u64, warned: Option<f64>| {
            let (mut p, mut serial, mut at) = (patient(), 0, 0.0);
            while at < 60.0 {
                serial += 1;
                p.clock = Some(secs(at));
                p.submission(serial);
                p.look(wired(CEILING + past(at)));
                if warned.is_some_and(|w| at >= w && at < w + step) {
                    p.warn();
                }
                if past(at) > 0 && p.acts(past(at)) {
                    return Some(at);
                }
                at += step;
            }
            None
        };
        let near = |at: Option<f64>, want: f64| at.is_some_and(|at| at >= want - 1e-6 && at <= want + 3.0 * step);
        assert!(near(first(&|_| 34 * MIB, None), 15.0), "past it all the time, {pace} pictures a second");
        assert!(near(first(&|_| 1024 * MIB, None), 15.0), "not more than 1,024 MiB past it");
        assert!(near(first(&|at| if at < 3.0 { 34 * MIB } else { 1025 * MIB }, None), 3.0), "far past it: at once");
        assert!(near(first(&|at| if (9.0..9.5).contains(&at) { 0 } else { 34 * MIB }, None), 15.5), "a low look: half a second more");
        // One look in ten, or five seconds of twenty: about as often as in the worst run, and worse than any.
        let every = first(&|at| if at % 5.0 >= 4.5 { 0 } else { 34 * MIB }, None).unwrap();
        assert!((16.0..18.0).contains(&every), "one look in ten is low: {every}");
        assert_eq!(first(&|at| if at % 20.0 < 14.9 { 400 * MIB } else { 0 }, None), None, "14.9 of 20 seconds");
        assert_eq!(first(&|at| if at % 2.0 < 1.0 { 400 * MIB } else { 0 }, None), None, "half of the time");
        assert!(near(first(&|_| 34 * MIB, Some(4.0)), 4.0), "the system warned: at once");
        assert!(near(first(&|at| if at < 15.0 { 0 } else { 34 * MIB }, Some(4.0)), 30.0), "it warned long ago");
    }
    // Nobody looked for a while (the app was away): nothing is known of that time.
    let mut p = patient();
    for (serial, at) in [0.0, 1.0, 10.0, 20.0, 30.0, 60.0, 61.0].into_iter().enumerate() {
        p.clock = Some(secs(at));
        p.submission(serial as u64);
        p.look(wired(CEILING + MIB));
        assert!(!p.acts(MIB), "at {at} s");
    }
    // Off: as without the wait.
    assert!(Patience::default().acts(1));
}

/// The submissions that make a texture idle take five seconds, one far over the budget, at every
/// pace the three runs had. Without the switch they took the time printed here.
#[test]
fn idle_takes_seconds_at_every_pace_of_three_logged_runs() {
    for run in &RUNS {
        for (far, least, long) in [(false, 128, IDLE), (true, 16, FAR_IDLE)] {
            let (mut p, mut at, mut times) = (patient(), 0.0, vec![Duration::ZERO]);
            let (mut shortest, mut counted) = (Duration::MAX, Duration::MAX);
            while at < run.seconds() {
                let (now, serial) = (secs(at), times.len() as u64);
                times.push(now);
                p.clock = Some(now);
                p.submission(serial);
                if serial > least && at > 60.0 {
                    counted = counted.min(now - times[(serial - least) as usize]);
                }
                let idle = p.idle(least, serial, far);
                assert!(idle >= least);
                if idle <= serial {
                    let took = now - times[(serial - idle) as usize];
                    assert!(took >= long, "{}: {took:?} for {idle} submissions", run.name);
                    // Not much longer either, where the submissions do not ask for more.
                    assert!(idle == least || took <= long + GRAIN + secs(2.0 * run.step(at)), "{}: {took:?}", run.name);
                    shortest = shortest.min(took);
                } else {
                    let begun = serial <= least || at < long.as_secs_f64() + 0.2;
                    assert!(begun, "{}: nothing idle at {at}", run.name);
                }
                at += run.step(at);
            }
            eprintln!("{}, far over {far}: {least} submissions took {counted:?} at the least, idle takes {shortest:?}", run.name);
        }
    }
}

/// The title stands still for a minute: what work named shortly before that is not idle after it.
#[test]
fn a_pause_makes_nothing_idle() {
    let mut p = patient();
    let mut serial = 0;
    let mut submit = |p: &mut Patience, at: f64| {
        serial += 1;
        p.clock = Some(secs(at));
        p.submission(serial);
        serial
    };
    // Eight seconds of work, then a minute without any. It was named half a second before that.
    let work: Vec<u64> = (0..400).map(|i| submit(&mut p, f64::from(i) * 0.02)).collect();
    let named = work[375];
    for i in 0..170 {
        let serial = submit(&mut p, 68.0 + f64::from(i) * 0.02);
        assert!(serial - named < p.idle(16, serial, false), "{i}: idle after the pause");
    }
    // The pause counted as one second: three and a half more of work.
    let last = (0..15).map(|i| submit(&mut p, 71.4 + f64::from(i) * 0.02)).last().unwrap();
    assert!(last - named >= p.idle(16, last, false), "five seconds after it was named it is");
    assert!(p.seen.len() < 60, "the record stays short: {}", p.seen.len());
}

/// `n` textures of `side` texels a side with all their levels (RGBA8, each in memory of its own),
/// made, shown by the entries of a heap, the GPU work that named them retired. Texture `i` is named
/// at submission `i`.
pub(in crate::native::textures) fn shown(n: usize, side: u32) -> (Title<Recording>, Vec<Vec<u8>>) {
    let layout = Layout::new(&Desc {
        dimension: Dimension::Tex2d,
        width: side,
        height: side,
        depth: 1,
        mips: side.ilog2() + 1,
        element_bytes: 4,
        block: 1,
        samples: 1,
        swizzle: Swizzle::LINEAR,
    })
    .unwrap();
    let mut t = Title::new(Recording::default(), Default::default());
    t.incoming.fill_first = false;
    t.marks = marks::Marks::new(false);
    t.patience = patient();
    t.cold_heap_evict = true;
    let heap = t.host.heap(HeapKind::Resource, 0x1000, n).unwrap();
    let mut memory = Vec::new();
    for key in 1..=n {
        let bytes = vec![0x5au8; layout.size as usize];
        let info = TextureInfo {
            dimension: Dimension::Tex2d,
            format: 28,
            width: side,
            height: side,
            depth_or_layers: 1,
            flags: 0,
            layout: layout.clone(),
            memory: bytes.as_ptr(),
            size: bytes.len(),
        };
        memory.push(bytes);
        t.texture_created(key, info);
        assert!(t.realize(key));
        heap.shows(key - 1, Some(key));
        let made = t.textures.get_mut(&key).unwrap();
        (made.last_named_epoch, made.used) = (4, key as u64);
    }
    t.retired_epoch = 5;
    t.budget.serial = n as u64;
    (t, memory)
}

/// The phone's wired memory is `now` MiB.
pub(in crate::native::textures) fn wire(t: &mut Title<Recording>, now: u64) {
    t.patience.wired = Some(wired(now * MIB));
}

/// Submissions from time `at` for `long` seconds at `pace` pictures a second, until `done`. The time.
pub(in crate::native::textures) fn run(t: &mut Title<Recording>, at: f64, long: f64, pace: f64, mut done: impl FnMut(&mut Title<Recording>) -> bool) -> f64 {
    let step = 1.0 / (pace * PER_PICTURE);
    let mut now = at;
    while now < at + long {
        t.patience.clock = Some(secs(now));
        t.keep_to_budget();
        if done(t) {
            return now;
        }
        now += step;
    }
    now
}

/// Over the budget a shown texture is made smaller five seconds after work named it last, one far
/// over it. By submissions alone it took 3 s and less than half a second at 2.5 pictures a second.
#[test]
fn a_shown_texture_keeps_its_levels_for_seconds_at_either_pace() {
    let time = |pace: f64, far: bool, on: bool| {
        let (mut t, _memory) = shown(1, 1024);
        t.patience.on = on;
        t.shrink_far_over = 25;
        // Five percent over the budget, or far over it.
        t.set_texture_budget(if far { MIB / 4 } else { t.textures[&1].host_bytes * 20 / 21 });
        // It is named for ten seconds.
        let at = run(&mut t, 0.0, 10.0, pace, |t| {
            let serial = t.budget.serial;
            t.textures.get_mut(&1).unwrap().used = serial;
            false
        });
        assert!(!t.shrunk.contains(&1));
        run(&mut t, at, 60.0, pace, |t| t.shrunk.contains(&1)) - at
    };
    for pace in PACES {
        // A check is due every 64 submissions, far over the budget every 8.
        let (check, far_check) = (64.0 / (pace * PER_PICTURE) + 0.2, 8.0 / (pace * PER_PICTURE) + 0.2);
        let (near, far) = (time(pace, false, true), time(pace, true, true));
        let (was_near, was_far) = (time(pace, false, false), time(pace, true, false));
        eprintln!("{pace} pictures a second: {near:.2} s, far over {far:.2} s; without the switch {was_near:.2} s and {was_far:.2} s");
        assert!((5.0..5.0 + check).contains(&near), "{pace}: {near}");
        assert!((1.0..1.0 + far_check).contains(&far), "{pace}: {far}");
        assert!(was_near < 4.6 && was_far < 0.6, "{pace}: {was_near} {was_far}");
    }
}

/// The budget is full and wired memory 34 MiB past its ceiling: the last resort waits until it was so
/// for 15 seconds, a low look in between or not. Once there was room for five seconds the texture
/// gets its size back, though the budget is as full as before.
#[test]
fn the_last_resort_waits_and_what_it_cut_comes_back() {
    for pace in PACES {
        let (mut t, _memory) = shown(1, 256);
        let whole = t.textures[&1].host_bytes;
        t.set_texture_budget(1);
        // Idle by any count.
        wire(&mut t, 7000);
        let at = run(&mut t, 0.0, 20.0, pace, |t| t.textures[&1].dropped != 0);
        assert!(at >= 20.0, "wired memory below its ceiling: never");
        // Fourteen seconds past it, a look that finds little (the GPU stood still), then past it for good.
        wire(&mut t, 7202);
        let since = at;
        let at = run(&mut t, at, 14.0, pace, |t| t.textures[&1].dropped != 0);
        assert_eq!(t.textures[&1].dropped, 0, "{pace}: fourteen seconds are not enough");
        wire(&mut t, 1700);
        let at = run(&mut t, at, 0.5, pace, |_| false);
        wire(&mut t, 7202);
        let cut = run(&mut t, at, 60.0, pace, |t| t.textures[&1].dropped != 0) - since;
        let check = 64.0 / (pace * PER_PICTURE) + 0.2;
        assert!((15.5 - 0.1..15.5 + check).contains(&cut), "{pace}: {cut}");
        assert_eq!(t.textures[&1].dropped, 6, "256 texels a side down to 4");
        assert_eq!(t.patience.cut, [1]);
        assert!(t.textures[&1].host_bytes * 100 < whole && t.host.texture_in_use(1));
        // Just below the ceiling there is no room yet.
        wire(&mut t, 7000);
        let at = run(&mut t, 100.0, 10.0, pace, |t| t.textures[&1].dropped != 6);
        assert_eq!(t.textures[&1].dropped, 6, "168 MiB of room: not yet");
        // Nor at a low look now and then, or at 4.9 seconds of them.
        let mut at = at;
        for (low, high) in [(0.5, 2.0), (0.5, 0.5), (4.9, 0.5)] {
            wire(&mut t, 1700);
            at = run(&mut t, at, low, pace, |_| false);
            wire(&mut t, 7202);
            at = run(&mut t, at, high, pace, |_| false);
            assert_eq!(t.textures[&1].dropped, 6, "{pace}: {low} s of room");
        }
        wire(&mut t, 7168 - 256);
        let back = run(&mut t, at, 10.0, pace, |t| t.textures[&1].dropped != 6) - at;
        assert!((4.99..5.6).contains(&back), "{pace}: {back}");
        assert_eq!(t.textures[&1].dropped, 0, "the size it had");
        assert_eq!(t.textures[&1].host_bytes, whole);
        assert!(!t.shrunk.contains(&1) && t.patience.cut.is_empty());
        assert!(t.budget_counted() > t.budget.limit, "the budget is still full");
        assert!(t.unloaded.contains(&1), "filled from title memory at the next sync");
    }
}

/// More than 1,024 MiB past the ceiling, or after a warning of the system, it acts at once, as every
/// time without the switch.
#[test]
fn the_last_resort_does_not_wait_far_past_the_ceiling_or_after_a_warning() {
    let cut_after = |now: u64, warned: bool, on: bool| {
        let (mut t, _memory) = shown(1, 256);
        t.patience.on = on;
        t.set_texture_budget(1);
        wire(&mut t, 7000);
        let at = run(&mut t, 0.0, 20.0, 2.5, |_| false);
        wire(&mut t, now);
        if warned {
            t.patience.warn();
        }
        run(&mut t, at, 60.0, 2.5, |t| t.textures[&1].dropped != 0) - at
    };
    // The next check over the budget is at most 64 submissions away.
    let check = 64.0 / (2.5 * PER_PICTURE) + 0.1;
    assert!(cut_after(7202, false, false) <= check, "without the switch: at one look");
    assert!(cut_after(7202, false, true) >= 15.0);
    assert!(cut_after(7168 + 1024, false, true) >= 15.0);
    assert!(cut_after(7168 + 1025, false, true) <= check);
    assert!(cut_after(7202, true, true) <= check);
}

/// When the last resort acts at once it takes what work named no more for a second, and as many
/// submissions as without the switch, not for five.
#[test]
fn in_an_emergency_a_second_without_a_name_is_enough() {
    for pace in PACES {
        for (now, warned, urgent) in [(7168 + 1025, false, true), (7202, true, true), (7202, false, false)] {
            let (mut t, _memory) = shown(1, 256);
            t.set_texture_budget(1);
            wire(&mut t, 7202);
            // Past its ceiling for long, with the texture named all the time.
            let at = run(&mut t, 0.0, 30.0, pace, |t| {
                let serial = t.budget.serial;
                t.textures.get_mut(&1).unwrap().used = serial;
                false
            });
            assert_eq!(t.textures[&1].dropped, 0, "named: never");
            wire(&mut t, now);
            if warned {
                t.patience.warn();
            }
            let cut = run(&mut t, at, 60.0, pace, |t| t.textures[&1].dropped != 0) - at;
            let (submission, idle) = (1.0 / (pace * PER_PICTURE), if urgent { 1.0 } else { 5.0 });
            let least = f64::max(idle, 128.0 * submission);
            let check = 64.0 * submission + 0.2;
            assert!((least - 0.1..least + check).contains(&cut), "{pace}, {now} MiB, warned {warned}: {cut}");
        }
    }
}

/// A texture that is cut, named (whole again) and cut once more is one texture to bring back.
#[test]
fn a_texture_cut_twice_is_listed_once() {
    let (mut t, _memory) = shown(3, 64);
    wire(&mut t, 7202);
    for _ in 0..20 {
        assert!(t.shrink_deep_to(vec![(1, 0, 1), (2, 0, 2), (3, 0, 3)], u64::MAX) > 0);
        t.restore_shrunk(1);
        assert!(!t.shrunk.contains(&1));
        assert!(t.shrink_deep_to(vec![(1, 0, 4)], u64::MAX) > 0);
        assert_eq!(t.patience.cut, [2, 3, 1], "the last named last");
        t.restore_shrunk(2);
        t.restore_shrunk(3);
        t.restore_shrunk(1);
    }
}

/// What was cut comes back a few at a time, what was named last first, each step after a look at
/// wired memory; what the budget had made smaller besides waits until all of it is back.
#[test]
fn cut_textures_come_back_first_and_a_few_at_a_time() {
    const N: usize = 150;
    let (mut t, _memory) = shown(N, 64);
    t.set_texture_budget(1);
    wire(&mut t, 7168 + 1100);
    let at = run(&mut t, 0.0, 20.0, 2.5, |t| t.shrunk.len() == N);
    assert_eq!((t.shrunk.len(), t.cut_now()), (N, N), "all cut");
    // One the budget had shrunk before that, with room for it now.
    t.set_texture_budget(1 << 40);
    t.patience.cut.retain(|&k| k != 75);
    wire(&mut t, 6000);
    let mut back = Vec::new();
    let mut steps = Vec::new();
    let at = run(&mut t, at, 60.0, 2.5, |t| {
        let now: Vec<usize> = (1..=N).filter(|k| !t.shrunk.contains(k) && !back.contains(k)).collect();
        if !now.is_empty() {
            steps.push((t.patience.now, now.len()));
            // Every one of this step was named later than any that still waits.
            let waiting = (1..=N).filter(|k| t.shrunk.contains(k) && *k != 75).max().unwrap_or(0);
            assert!(now.iter().all(|&k| k > waiting || k == 75), "{now:?} before {waiting}");
            assert!(now.contains(&75) == (waiting == 0 && now == [75]), "the other one waits for them");
            back.extend(now);
        }
        steps.len() == 2
    });
    assert_eq!(steps.iter().map(|s| s.1).collect::<Vec<_>>(), [64, 64], "a few at a time");
    assert!(steps[1].0 - steps[0].0 >= STEP);
    // Wired memory climbs meanwhile: the rest waits.
    wire(&mut t, 7000);
    let at = run(&mut t, at, 20.0, 2.5, |t| t.shrunk.len() < N - 128);
    assert_eq!((t.shrunk.len(), t.cut_now()), (N - 128, N - 129), "no room, nothing comes back");
    // Nor right after a warning of the system.
    wire(&mut t, 6000);
    t.patience.warn();
    let at = run(&mut t, at, 9.0, 2.5, |t| t.shrunk.len() < N - 128);
    assert_eq!(t.shrunk.len(), N - 128);
    run(&mut t, at, 20.0, 2.5, |t| t.shrunk.is_empty());
    assert!(t.shrunk.is_empty() && t.patience.cut.is_empty());

    // Larger ones: 8 MiB a step.
    let (mut t, _memory) = shown(60, 256);
    let each = t.textures[&1].host_bytes;
    t.set_texture_budget(1);
    wire(&mut t, 7168 + 1100);
    let at = run(&mut t, 0.0, 20.0, 2.5, |t| t.shrunk.len() == 60);
    wire(&mut t, 6000);
    run(&mut t, at, 20.0, 2.5, |t| t.shrunk.len() < 60);
    let came = 60 - t.shrunk.len() as u64;
    assert!(came * each <= STEP_BYTES + each && came >= 20, "{came} of {each} bytes");
}

/// With `BAREMETAL_TEXTURE_FILL_FIRST=1` an entry shows the cut copy until the larger one is filled.
/// It gets back its mip tail, which the budget had left it, and stays small until it is named.
#[test]
fn a_cut_copy_comes_back_filled_and_no_larger_than_it_was() {
    let mut s = Scene::with(None, |t| {
        t.incoming.fill_first = true;
        t.marks = marks::Marks::new(false);
        t.patience = patient();
        t.cold_heap_evict = true;
    });
    let (mips, floor) = (s.info.layout.mips.len(), s.floor());
    let tail = shrink::tail_levels(mips, 1024).max(floor);
    assert!(s.t.shrink(KEY) > 0 || tail == floor);
    s.t.sync_dirty();
    assert_eq!(s.dropped(), tail);
    wire(&mut s.t, 7202);
    assert!(s.t.shrink_deep_to(vec![(KEY, 0, 0)], u64::MAX) > 0);
    s.t.sync_dirty();
    assert_eq!((s.dropped(), s.texel(8)), (8, 0x33), "1024 texels a side down to 4");
    let small = s.shown();
    assert_eq!(s.t.patience.cut, [KEY]);

    // Its memory is gone: it keeps what it shows, and is asked for again later.
    let size = s.info.size;
    s.unmap(0, size);
    wire(&mut s.t, 6000);
    for i in 0..12 {
        s.t.patience.clock = Some(secs(100.0 + f64::from(i)));
        s.t.sync_dirty();
    }
    assert!(s.t.patience.stepped.is_some(), "it was looked at");
    assert_eq!((s.dropped(), s.shown(), s.t.cut_now()), (8, small, 1), "nothing to read it from");
    s.map(0, size);
    s.memory.fill(0x33);
    for i in 0..200 {
        s.t.patience.clock = Some(secs(200.0 + f64::from(i)));
        s.t.sync_dirty();
        assert_ne!(s.texel(8), 0, "never shown empty");
        if s.dropped() != 8 {
            break;
        }
    }
    assert_eq!((s.dropped(), s.texel(tail)), (tail, 0x33), "the size it had");
    assert_ne!(s.shown(), small);
    assert_eq!(s.t.shrunk.contains(&KEY), tail > floor, "smaller on purpose until it is named");
    assert!(s.t.patience.cut.is_empty());
    s.t.restore_shrunk(KEY);
    s.t.sync_dirty();
    assert_eq!((s.dropped(), s.t.shrunk.contains(&KEY)), (floor, false), "named: whole");

    // Named while it is on its way back: whole at once.
    s.t.shrink(KEY);
    s.t.sync_dirty();
    s.t.shrink_deep_to(vec![(KEY, 0, 0)], u64::MAX);
    s.t.sync_dirty();
    assert_eq!(s.dropped(), 8);
    assert!(s.t.wish_uncut(KEY, tail));
    s.t.restore_shrunk(KEY);
    s.t.sync_dirty();
    assert_eq!(s.dropped(), floor);
}

/// A scene with filled-first textures and patience, its texture cut by the last resort: smaller at the
/// next sync, not yet.
fn cut_scene() -> Scene {
    let mut s = Scene::with(None, |t| {
        t.incoming.fill_first = true;
        t.marks = marks::Marks::new(false);
        t.patience = patient();
        t.cold_heap_evict = true;
    });
    s.t.shrink(KEY);
    s.t.sync_dirty();
    wire(&mut s.t, 7202);
    s.t.patience.clock = Some(secs(100.0));
    s.t.keep_to_budget();
    assert!(s.t.shrink_deep_to(vec![(KEY, 0, 0)], u64::MAX) > 0);
    s
}

/// With `BAREMETAL_TEXTURE_FILL_FIRST=1` a cut texture has its levels until the smaller copy is
/// filled. A step that comes in between leaves it on the list: it is cut all the same.
#[test]
fn a_cut_that_is_not_there_yet_is_undone_later() {
    let mut s = cut_scene();
    let tail = s.dropped();
    assert!(tail < 8 && s.t.incoming.is_wished(KEY));
    // Room for ten seconds before the next sync.
    wire(&mut s.t, 1700);
    for i in 0..20 {
        s.t.patience.clock = Some(secs(101.0 + f64::from(i) / 2.0));
        s.t.keep_to_budget();
    }
    assert!(s.t.patience.stepped.is_some(), "steps were made");
    assert_eq!((s.dropped(), &s.t.patience.cut), (tail, &[KEY].into()), "still listed");
    s.t.sync_dirty();
    assert_eq!(s.dropped(), 8, "cut");
    for i in 0..20 {
        s.t.patience.clock = Some(secs(120.0 + f64::from(i)));
        s.t.sync_dirty();
    }
    assert_eq!((s.dropped(), s.texel(tail)), (tail, 0x33), "back at the size it had");
}

/// A cut texture is on its way back when it is named, and its memory is gone at that moment: it
/// stays small, and stays listed for when the memory is there.
#[test]
fn a_cut_texture_named_without_its_memory_is_still_brought_back() {
    let mut s = cut_scene();
    let tail = s.dropped();
    s.t.sync_dirty();
    assert_eq!(s.dropped(), 8);
    let key = s.t.patience.cut.pop_back();
    assert_eq!(key, Some(KEY));
    assert!(s.t.wish_uncut(KEY, tail));
    let size = s.info.size;
    s.unmap(0, size);
    s.t.restore_shrunk(KEY);
    s.t.sync_dirty();
    assert_eq!((s.dropped(), s.t.incoming.is_wished(KEY), &s.t.patience.cut), (8, false, &[KEY].into()));
    // The memory comes back, and nobody names it.
    s.map(0, size);
    s.memory.fill(0x33);
    wire(&mut s.t, 6000);
    for i in 0..40 {
        s.t.patience.clock = Some(secs(110.0 + f64::from(i)));
        s.t.sync_dirty();
    }
    assert_eq!((s.dropped(), s.texel(tail)), (tail, 0x33), "the size it had");
}

/// Off, nothing of this is done: no time, no list of what was cut.
#[test]
fn off_the_budget_acts_as_before() {
    let (mut t, _memory) = shown(1, 256);
    t.patience.on = false;
    t.set_texture_budget(1);
    t.budget.serial = 400;
    wire(&mut t, 7169);
    t.keep_to_budget();
    assert_eq!(t.textures[&1].dropped, 6, "one look past the ceiling");
    assert!(t.patience.cut.is_empty() && t.patience.seen.is_empty() && t.patience.past.is_empty());
    assert_eq!((t.patience.idle(128, 500, false), t.cold_idle(128)), (128, 128));
}

/// A heap of its own for texture `key` with one entry that shows it, and the memory of that entry.
fn table_of(t: &mut Title<Recording>, key: usize) -> (Rc<crate::native::list::NativeHeap<Recording>>, Box<[u32; 8]>) {
    let records = Box::new([0u32; 8]);
    let start = records.as_ptr() as u64;
    let heap = t.host.heap(HeapKind::Resource, start, 1).unwrap();
    let mut srv = [0u32; 10];
    (srv[0], srv[1], srv[5]) = (28, 4, 1);
    crate::descriptor::create_srv(std::ptr::null(), key as _, &srv, start);
    assert!(t.host.mirror(start).unwrap());
    (heap, records)
}

/// Over the budget the submissions of a picture go by the names of its first one, and what the budget
/// cut came back only when a check fell on the submission that names it: with 8 submissions a picture
/// (they share a factor with the 64 between two checks) never, though every picture reads the texture
/// through a table. Now it is whole at the next submission, and stays so while it is read.
#[test]
fn a_cut_texture_only_a_later_submission_names_is_whole_again_over_the_budget() {
    use crate::native::textures::names::Mode;
    const LATER: usize = 3;
    for fill_first in [false, true] {
        let (mut t, _memory) = shown(LATER, 1024);
        t.incoming.fill_first = fill_first;
        assert!(t.ensure_queue(0x100).is_ok());
        wire(&mut t, 6000);
        // The work of the pictures comes after what `shown` says of the work before.
        t.gpu_epoch = t.retired_epoch;
        let whole = t.textures[&LATER].dropped;
        let tables: Vec<_> = (1..=LATER).map(|key| table_of(&mut t, key)).collect();
        // Everything is in use and all of it together is over the budget, with the later one cut or not.
        t.set_texture_budget(t.textures[&1].host_bytes);
        let mut submission = 0u64;
        let mut picture = |t: &mut Title<Recording>, number: u64, reads: bool| {
            for i in 0..8 {
                t.patience.clock = Some(secs(submission as f64 / 20.0));
                submission += 1;
                let named: &[usize] = if i == 0 { &[1, 2] } else if i == 5 && reads { &[LATER] } else { &[] };
                let lists: Vec<_> = named.iter().map(|&key| CoveredCopies::list(&tables[key - 1].0)).collect();
                let names = t.names_for_frame(number, Mode::On, |t| t.host.resources_named(lists.iter()));
                t.sync_dirty();
                t.submit_synced(0x100, lists.into_iter().map(|l| (l, Vec::new())).collect());
                t.finish_submission_names(names);
                t.retired_epoch = t.gpu_epoch;
            }
        };
        for number in 1..=20 {
            picture(&mut t, number, true);
        }
        assert_eq!(t.textures[&LATER].dropped, whole, "read in every picture: never cut");
        assert!(t.shrink(LATER) > 0);
        t.sync_dirty();
        assert!(t.shrunk.contains(&LATER) && t.textures[&LATER].dropped > whole);
        let mut back = None;
        for number in 21..=60 {
            picture(&mut t, number, true);
            assert!(t.budget_counted() > t.budget.limit, "over the budget all the time");
            let is_whole = !t.shrunk.contains(&LATER) && t.textures[&LATER].dropped == whole;
            assert!(back.is_none() || is_whole, "cut again while it is read");
            back = back.or(is_whole.then_some(number - 20));
        }
        assert!(back.is_some_and(|pictures| pictures <= 2), "fill first {fill_first}: whole after {back:?} pictures");
        // No work reads it any more: the budget may cut it as before.
        for number in 61..=90 {
            picture(&mut t, number, false);
        }
        assert!(t.shrunk.contains(&LATER), "fill first {fill_first}: idle for twelve seconds");
        assert!(!t.shrunk.contains(&1) && !t.shrunk.contains(&2), "those in use stay whole");
        for key in 1..=LATER {
            crate::descriptor::forget(key);
        }
    }
}

/// iOS takes 1.3 GB for its own model, and the phone has room for it (`BAREMETAL_WIRED_ROOM_MB`): nothing shown is
/// made smaller, and what was made smaller before does not come back in that time. It does once it is over.
#[test]
fn hidden_memory_neither_cuts_nor_brings_back() {
    let hidden = Wired { ceiling: CEILING, now: Some(CEILING), hidden: true };
    // A budget with room, wired memory far past the ceiling: the last resort at once, unless it is hidden.
    for (wired, cut) in [(wired(7713 * MIB), 8), (hidden, 0)] {
        let (mut t, _memory) = shown(8, 256);
        t.set_texture_budget(1024 * MIB);
        t.budget.live += 100 * MIB;
        t.patience.wired = Some(wired);
        run(&mut t, 0.0, 60.0, 2.5, |_| false);
        assert_eq!(t.textures.values().filter(|t| t.dropped != 0).count(), cut, "{wired:?}");
    }
    // One texture as its mip tail, one cut to 4 texels, and a budget with room for both.
    let (mut t, _memory) = shown(2, 512);
    t.set_texture_budget(1024 * MIB);
    wire(&mut t, 7202);
    assert!(t.shrink(1) > 0 && t.shrink(2) > 0 && t.shrink_deep_to(vec![(2, 0, 0)], u64::MAX) > 0);
    let small = |t: &Title<Recording>| (t.textures[&1].dropped, t.textures[&2].dropped);
    let was = small(&t);
    t.patience.wired = Some(hidden);
    run(&mut t, 0.0, 60.0, 2.5, |_| false);
    assert_eq!(small(&t), was, "in the jump");
    // Without anything cut by the last resort, too: then the tails would come first.
    let cut = std::mem::take(&mut t.patience.cut);
    run(&mut t, 60.0, 60.0, 2.5, |_| false);
    assert_eq!(small(&t), was, "in the jump, nothing listed as cut");
    t.patience.cut = cut;
    wire(&mut t, 5900);
    run(&mut t, 120.0, 60.0, 2.5, |_| false);
    assert_eq!(small(&t), (0, 0), "after it");
}
