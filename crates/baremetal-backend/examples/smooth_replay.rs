//! What the view does in fast turns with `BAREMETAL_SMOOTH`: the timeline and the pacer driven as on
//! a phone at three to four pictures a second, each handed over long before it is there, by a camera
//! that goes round what it follows. Counts where the view stood, where it jumped and how even its
//! steps were in the pictures shown, 30 a second.
//!
//! `cargo run --release -p baremetal-backend --example smooth_replay -- [key=value ...]`
//!
//! - `turns=<sum>`: the rules for fast turns, as `BAREMETAL_SMOOTH_TURNS` (15)
//! - `behind=<steps>`: as in `BAREMETAL_SMOOTH` (1)
//! - `cadence=<file>|steady`: the ms between the title's pictures, one a line, used again and again;
//!   `steady`: all `interval=<ms>` apart; without it, as uneven as a phone's while its camera turns
//! - `lead=<ms> jitter=<ms>`: from a frame handed over to its picture, and how much that varies
//! - `px=<n>|profile`: the turn from one picture to the next, in pixels of 1280 at the picture's
//!   middle; `profile`: two minutes of slow looks, sweeps and one whip
//! - `two=<px>`: the pictures are taken for two shots from this turn on (0: never). The timeline
//!   does not look at pictures: this stands for what `Field::shots` says of them (`warp.rs`)
//! - `world=<ms> follow=<m> speed=<m/s>`: the longest step of the title's world, how far what the
//!   camera follows is, and how fast that moves
//! - `seconds=<n> seed=<n> list=<from>:<to>`: `list` prints every picture shown in those seconds

use baremetal_backend::smooth::pace::{Pacer, STEP, Timeline};
use baremetal_backend::smooth::rules::Rules;
use baremetal_backend::smooth::view::View;
use std::collections::HashMap;

/// The lens in play: 79 degrees across.
const TAN_Y: f32 = 0.4663;
const TAN_X: f64 = TAN_Y as f64 * 16.0 / 9.0;

/// The ms between the title's pictures while its camera turns and new scenery is loaded.
const TURNING: [f64; 19] = [
    300.0, 333.0, 267.0, 433.0, 367.0, 300.0, 633.0, 267.0, 333.0, 467.0, 300.0, 367.0, 267.0,
    533.0, 333.0, 300.0, 433.0, 267.0, 367.0,
];

/// A camera `far` behind what it follows at `about`, turned by `yaw`.
fn camera(about: [f32; 3], yaw: f32, far: f32) -> View {
    let (sy, cy) = yaw.sin_cos();
    let (sp, cp) = (-0.1f32).sin_cos();
    let forward = [-sy * cp, cy * cp, sp];
    let right = [cy, sy, 0.0];
    let back = forward.map(|x| -x);
    let up = [
        back[1] * right[2] - back[2] * right[1],
        back[2] * right[0] - back[0] * right[2],
        back[0] * right[1] - back[1] * right[0],
    ];
    View {
        right,
        up,
        back,
        eye: std::array::from_fn(|i| about[i] + back[i] * far),
        tan_y: TAN_Y,
        aspect: 16.0 / 9.0,
        near: 0.1,
        far: 5000.0,
    }
}

/// How far the middle of the picture moves for a turn (pixels of 1280), and the turn for that.
fn px_of(angle: f64) -> f64 {
    angle.tan() / (2.0 * TAN_X) * 1280.0
}

fn angle_of(px: f64) -> f64 {
    (px / 1280.0 * 2.0 * TAN_X).atan()
}

/// Slow looks, pauses, fast sweeps both ways and one whip: the turn at the time `t` (seconds).
fn profile(t: f64) -> f64 {
    let turns = [
        (12.0, 0.0),
        (25.0, -60.0),
        (28.0, 0.0),
        (33.0, -35.0),
        (45.0, 0.0),
        (46.8, -160.0),
        (47.8, -210.0),
        (50.0, -230.0),
        (54.0, 0.0),
        (60.0, 55.0),
        (64.0, 0.0),
        (68.0, -40.0),
        (77.0, 55.0),
        (80.5, 0.0),
        (81.0, -250.0),
        (82.5, -330.0),
        (83.0, -440.0),
        (84.0, -220.0),
        (86.0, 0.0),
        (88.0, 60.0),
        (92.0, -70.0),
        (93.0, -120.0),
        (95.0, -200.0),
        (96.0, 0.0),
        (100.0, -180.0),
        (101.0, 100.0),
        (107.0, 210.0),
    ];
    let t = t % 110.0;
    turns
        .iter()
        .find(|turn| t < turn.0)
        .map_or(0.0, |turn| turn.1)
}

fn main() {
    let args: HashMap<String, String> = std::env::args()
        .skip(1)
        .filter_map(|a| {
            a.split_once('=')
                .map(|(k, v)| (k.to_string(), v.to_string()))
        })
        .collect();
    let text = |k: &str, or: &str| args.get(k).cloned().unwrap_or_else(|| or.to_string());
    let number = |k: &str, or: f64| args.get(k).and_then(|v| v.parse().ok()).unwrap_or(or);
    let seconds = number("seconds", 110.0);
    let (lead, jitter) = (number("lead", 400.0) / 1e3, number("jitter", 90.0) / 1e3);
    let (two, speed) = (number("two", 0.0), number("speed", 0.0));
    let (world, follow) = (number("world", 100.0) / 1e3, number("follow", 8.0) as f32);
    let behind = number("behind", 1.0);
    let rules = Rules::parse(&text("turns", "")).expect("turns");
    let mut seed = 0x2545_f491_4f6c_dd1d ^ (number("seed", 1.0) as u64).wrapping_mul(0x9e37_79b9);
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 40) as f64 / (1u64 << 24) as f64
    };

    // The title's frames: when each picture is there, and when its frame was handed over.
    let cadence = match text("cadence", "").as_str() {
        "" => TURNING.to_vec(),
        "steady" => vec![number("interval", 250.0)],
        file => std::fs::read_to_string(file)
            .expect("the file of times")
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .collect(),
    };
    let (mut arrive, mut at) = (vec![], 1.0);
    while at < seconds + 2.0 {
        at += cadence[arrive.len() % cadence.len()] / 1e3;
        arrive.push(at);
    }
    let mut handed: Vec<f64> = vec![];
    for &there in &arrive {
        let before = (lead + jitter * (2.0 * random() - 1.0)).max(0.02);
        let least = handed.last().map_or(0.0, |h| h + 0.03);
        handed.push((there - before).max(least).min(there - 0.005));
    }
    // The turn of each frame, and the camera it was drawn with.
    let turn = text("px", "profile");
    let mut yaw = vec![0.0f64; arrive.len()];
    let mut about = vec![[0.0f32, 0.0, 1.5]; arrive.len()];
    let mut px = vec![0.0f64; arrive.len()];
    for k in 1..arrive.len() {
        px[k] = turn.parse().unwrap_or_else(|_| profile(handed[k]));
        yaw[k] = yaw[k - 1] + angle_of(px[k]);
        // The world moves on by its step, however long the frame took.
        let step = (handed[k] - handed[k - 1]).clamp(STEP[0], world);
        about[k] = [
            about[k - 1][0],
            about[k - 1][1] + (speed * step) as f32,
            1.5,
        ];
    }
    let views: Vec<View> = (0..arrive.len())
        .map(|k| camera(about[k], yaw[k] as f32, follow))
        .collect();

    let (mut line, mut pacer) = (Timeline::new(30.0, behind, follow), Pacer::new(30.0));
    line.rule(rules, world);
    let mut events: Vec<(f64, bool, usize)> = (0..arrive.len())
        .flat_map(|k| [(handed[k], false, k), (arrive[k], true, k)])
        .collect();
    events.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (mut next, mut now, mut newest, mut cuts) = (0, 1.0f64, 0usize, 0);
    let (mut last, mut before) = (None::<(u64, f32)>, None::<f64>);
    let mut held = vec![false; arrive.len()];
    // Of each picture shown: when, how far the view moved (pixels), whether it was drawn, the
    // picture it is made of and how far from it, and how.
    let mut shown: Vec<(f64, f64, bool, u64, f32, &str)> = vec![];
    let mut late = vec![];
    while now < seconds {
        now = pacer.due(false).max(now);
        while next < events.len() && events[next].0 <= now {
            let (t, there, k) = events[next];
            if there {
                line.arrived(t, k as u64);
                newest = k;
            } else {
                line.handed_over(t, Some(views[k]), true);
                cuts += line.take_counts().cuts;
            }
            next += 1;
        }
        let Some(s) = line.show(pacer.went(now)) else {
            continue;
        };
        let n = s.number as usize;
        // Nothing is drawn for the picture that is there already (`Board::next`).
        let same = last.replace((s.number, s.ahead)) == Some((s.number, s.ahead));
        let part = 1.0 + f64::from(s.ahead);
        let two_shots = two > 0.0 && px[n].abs() >= two;
        let (view, how) = match (&s.warp, s.ahead < 0.0) {
            (None, _) => (yaw[n], "as it is"),
            (Some(_), true) if two_shots && s.before.is_some() => {
                held[n] = true;
                (if part < 0.5 { yaw[n - 1] } else { yaw[n] }, "two shots")
            }
            (Some(_), true) => (yaw[n - 1] + part * (yaw[n] - yaw[n - 1]), "between"),
            (Some(_), false) if two_shots => (yaw[n], "two shots"),
            (Some(_), false) => {
                let on = yaw.get(n + 1).map_or(0.0, |y| y - yaw[n]);
                (yaw[n] + f64::from(s.ahead) * on, "beyond")
            }
        };
        let moved = before.map_or(0.0, |b| px_of(view - b));
        if !same {
            before = Some(view);
        }
        shown.push((
            now,
            if same { 0.0 } else { moved },
            !same,
            s.number,
            s.ahead,
            how,
        ));
        late.push((newest as f64 - (n as f64 + f64::from(s.ahead))).max(0.0));
    }

    if let Some((from, to)) = args.get("list").and_then(|l| l.split_once(':')) {
        let (from, to): (f64, f64) = (from.parse().expect("from"), to.parse().expect("to"));
        for &(t, moved, drawn, number, ahead, how) in &shown {
            if (from..to).contains(&t) {
                let moved = if drawn {
                    format!("{moved:7.1}")
                } else {
                    " (none)".to_string()
                };
                println!("{t:8.3} {moved} px  picture {number} {ahead:+.2} {how}");
            }
        }
    }
    // While the camera turns: where the view stood for 100 ms and more, where it jumped by more
    // than 40 pixels, and its steps otherwise.
    let turning = shown
        .iter()
        .filter(|s| px[s.3 as usize].abs() >= 1.0 || s.1.abs() >= 1.0);
    let turning: Vec<_> = turning.collect();
    let (mut stands, mut jumps, mut steps, mut still) = (vec![], vec![], vec![], 0.0);
    for pair in turning.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if b.0 - a.0 > 0.2 {
            still = 0.0;
        } else if b.1.abs() < 1.0 {
            still += b.0 - a.0;
        } else {
            if still > 0.09 {
                stands.push(still * 1e3);
            }
            still = 0.0;
            if b.1.abs() > 40.0 {
                jumps.push(b.1.abs());
            } else {
                steps.push(b.1.abs());
            }
        }
    }
    let drawn: Vec<f64> = shown.iter().filter(|s| s.2).map(|s| s.0).collect();
    let gaps: Vec<f64> = drawn.windows(2).map(|w| (w[1] - w[0]) * 1e3).collect();
    let over = |ms: f64| gaps.iter().filter(|&&g| g > ms).count();
    let sorted = |v: &[f64]| {
        let mut v = v.to_vec();
        v.sort_by(f64::total_cmp);
        v
    };
    let part = |v: &[f64], p: f64| match v.len() {
        0 => 0.0,
        n => v[((n - 1) as f64 * p) as usize],
    };
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len().max(1) as f64;
    let (stands, jumps, steps) = (sorted(&stands), sorted(&jumps), sorted(&steps));
    let between: Vec<f64> = arrive.windows(2).map(|w| (w[1] - w[0]) * 1e3).collect();
    println!(
        "{:?}, {behind} behind, two shots from {two} px; {} title pictures in {seconds:.0} s, \
         {:.0} ms apart ({:.0} to {:.0}), handed over {:.0} +- {:.0} ms before",
        rules,
        arrive.iter().filter(|&&a| a < seconds).count(),
        mean(&between),
        part(&sorted(&between), 0.0),
        part(&sorted(&between), 1.0),
        lead * 1e3,
        jitter * 1e3
    );
    println!(
        "  shown {} (drawn {}), gaps over 50 ms {}, over 100 ms {}, longest {:.0} ms",
        shown.len(),
        drawn.len(),
        over(50.0),
        over(100.0),
        gaps.iter().fold(0.0f64, |most, &g| most.max(g))
    );
    println!(
        "  while turning: stands of 100 ms and more {} (half over {:.0} ms, longest {:.0}); jumps \
         over 40 px {} (half over {:.0} px, {:.0} to {:.0})",
        stands.len(),
        part(&stands, 0.5),
        part(&stands, 1.0),
        jumps.len(),
        part(&jumps, 0.5),
        part(&jumps, 0.0),
        part(&jumps, 1.0)
    );
    println!(
        "  steps between them, px a picture shown: 5% under {:.1}, half under {:.1}, 5% over \
         {:.1}: {:.2} times",
        part(&steps, 0.05),
        part(&steps, 0.5),
        part(&steps, 0.95),
        part(&steps, 0.95) / part(&steps, 0.05).max(0.01)
    );
    println!(
        "  pairs of pictures shown as two shots {}, cuts by the cameras {cuts}; behind the newest \
         picture {:.2} steps on average, about {:.0} ms",
        held.iter().filter(|h| **h).count(),
        mean(&late),
        mean(&late) * mean(&between)
    );
}
