//! How evenly pictures move with `BAREMETAL_SMOOTH`, over frame times recorded in a run.
//!
//! `cargo run --release -p baremetal-backend --example smooth_pace -- <file> [from] [count] [frames a second] [lead] [behind] [turns]`
//!
//! The file has one frame time a line, in ms (the `wall=` of a run's `frame time:` lines). With a
//! rate the times are scaled to it: the unevenness of a slow run at the rate of a faster one.
//! `lead`: how long before its picture a frame is handed over, in mean intervals (default 1).
//! `behind`: the steps behind of `BAREMETAL_SMOOTH` (default 1, as there). `turns`: the rules for
//! fast turns, as `BAREMETAL_SMOOTH_TURNS` (default all; 0: the pace before them).

use baremetal_backend::smooth::pace::{Pacer, STEP, Timeline, step_of};
use baremetal_backend::smooth::rules::Rules;
use baremetal_backend::smooth::view::View;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let text =
        std::fs::read_to_string(args.first().expect("a file of frame times")).expect("the file");
    let number = |i: usize, or: f64| {
        args.get(i)
            .and_then(|a| a.parse::<f64>().ok())
            .unwrap_or(or)
    };
    let times = text
        .lines()
        .filter_map(|l| l.trim().parse::<f64>().ok())
        .skip(number(1, 0.0) as usize);
    let mut times: Vec<f64> = times
        .take(number(2, 1e9) as usize)
        .map(|ms| ms / 1e3)
        .collect();
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len().max(1) as f64;
    let rate = number(3, 0.0);
    if rate > 0.0 {
        let scale = mean(&times) * rate;
        times.iter_mut().for_each(|t| *t /= scale);
    }
    let lead = number(4, 1.0) * mean(&times);

    let (mut line, mut pacer) = (Timeline::new(30.0, number(5, 1.0), 4.0), Pacer::new(30.0));
    let rules = Rules::parse(args.get(6).map_or("", |a| a)).expect("turns");
    line.rule(rules, STEP[1]);
    let (mut at, mut title) = (1.0, 0.0);
    let frames: Vec<(f64, f64, f64)> = times
        .iter()
        .map(|&t| {
            at += t;
            title += step_of(t);
            (at, title, step_of(t))
        })
        .collect();
    let still = View {
        right: [1.0, 0.0, 0.0],
        up: [0.0, 0.0, 1.0],
        back: [0.0, -1.0, 0.0],
        eye: [0.0; 3],
        tan_y: 0.42,
        aspect: 16.0 / 9.0,
        near: 0.1,
        far: 5000.0,
    };
    // What each picture shown moved on, smoothed and held; how far it was carried; how long after a
    // frame came its own moment was shown.
    let (mut smooth, mut held, mut carried, mut late) = (vec![], vec![], vec![], vec![]);
    let (mut over, mut there, mut reached, mut before) = (0, 0, 0, None::<(f64, f64)>);
    let mut now = 1.0 - lead;
    while now < at {
        now = pacer.due(false).max(now);
        while over < frames.len() && frames[over].0 - lead <= now {
            line.handed_over(frames[over].0 - lead, Some(still), true);
            over += 1;
        }
        while there < frames.len() && frames[there].0 <= now {
            line.arrived(frames[there].0, there as u64);
            there += 1;
        }
        let Some(shown) = line.show(pacer.went(now)) else {
            continue;
        };
        let (_, title, step) = frames[shown.number as usize];
        let moment = title + f64::from(shown.ahead) * step;
        // Held, it would be the newest there is.
        let newest = frames[there - 1].1;
        if let Some((s, h)) = before.replace((moment, newest)) {
            smooth.push(moment - s);
            held.push(newest - h);
        }
        carried.push(f64::from(shown.ahead));
        while reached < there && frames[reached].1 <= moment + 1e-9 {
            late.push(now - frames[reached].0);
            reached += 1;
        }
    }
    // How much the speed changes from one picture to the next, over the mean speed.
    let change = |v: &[f64]| {
        (mean(
            &v.windows(2)
                .map(|w| (w[1] - w[0]).powi(2))
                .collect::<Vec<_>>(),
        ))
        .sqrt()
            / mean(v)
    };
    let stands = |v: &[f64]| {
        v.iter().filter(|&&m| m < 0.25 * mean(v)).count() as f64 / v.len() as f64 * 100.0
    };
    let sorted = |mut v: Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v
    };
    let part = |v: &[f64], p: f64| v[((v.len() - 1) as f64 * p) as usize];
    let world = title / (at - 1.0) * 100.0;
    println!(
        "{} frames, {:.1} a second, the world at {world:.0}% of its speed",
        times.len(),
        1.0 / mean(&times)
    );
    println!(
        "  pictures that stand still: held {:.0}%, smooth {:.1}%",
        stands(&held),
        stands(&smooth)
    );
    println!(
        "  change of speed from picture to picture: held {:.2}, smooth {:.2}",
        change(&held),
        change(&smooth)
    );
    let jumps = |v: &[f64]| {
        let times = v.iter().map(|m| m / mean(v)).collect::<Vec<_>>();
        let many = times.iter().filter(|&&t| t > 3.0).count() as f64 / v.len() as f64 * 100.0;
        (many, times.into_iter().fold(0.0, f64::max))
    };
    let (held, smooth) = (jumps(&held), jumps(&smooth));
    println!(
        "  jumps of more than 3 times the mean: held {:.1}%, smooth {:.2}%; the largest: held {:.1}, smooth {:.1} times",
        held.0, smooth.0, held.1, smooth.1
    );
    let far = mean(&carried.iter().map(|c| c.abs()).collect::<Vec<_>>());
    let carried = sorted(carried);
    println!(
        "  carried, steps: 5% {:+.2}, half {:+.2}, 95% {:+.2}; {far:.2} on average",
        part(&carried, 0.05),
        part(&carried, 0.5),
        part(&carried, 0.95),
    );
    let late = sorted(late);
    println!(
        "  a frame's own moment is shown after it came: half {:.0} ms, 95% {:.0} ms",
        part(&late, 0.5) * 1e3,
        part(&late, 0.95) * 1e3
    );
}
