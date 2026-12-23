//! What counts of wired memory, over the phone's own logs (`wired_room_runs.txt`) and at the edges.

use super::*;

const MIB: u64 = 1 << 20;
const CEILING: u64 = 7168 * MIB;
/// What to serve in `BAREMETAL_WIRED_ROOM_MB`.
const ROOM: u64 = 1280 * MIB;
const ON: (u64, u64) = (CEILING, ROOM);
const OFF: (u64, u64) = (CEILING, 0);

fn mem(wired: u64, available: u64) -> Reading {
    Reading { wired: wired * MIB, available: available * MIB }
}

fn secs(s: f64) -> Duration {
    Duration::from_secs_f64(s)
}

struct Row {
    at: f64,
    read: Reading,
    graphics: u64,
}

/// A run's lines, and the second of the last one before the GPU first failed.
fn run(name: &str) -> (Vec<Row>, Option<f64>) {
    let text = include_str!("wired_room_runs.txt");
    let from = text.find(&format!("\nrun {name} ")).expect("a run of that name") + 1;
    let mut lines = text[from..].lines();
    let failed = lines.next().unwrap().rsplit(' ').next().unwrap().parse().ok();
    let rows = lines.take_while(|l| !l.starts_with("run ")).map(|line| {
        let n: Vec<f64> = line.trim_start_matches("~ ").split(' ').map(|n| n.parse().unwrap()).collect();
        let [at, wired, free, ahead, files, graphics] = n[..] else { panic!("{name}: {line}") };
        Row { at, read: Reading::of([wired, free, ahead, files].map(|n| n as u64 * MIB)), graphics: graphics as u64 * MIB }
    });
    (rows.collect(), failed)
}

/// What a run comes to under `limits`, looked at twice a second on a straight line between its rows.
#[derive(Debug, Default)]
struct Told {
    /// The seconds at which something counted, how often it began to (5 s apart), and the most MiB.
    at: Vec<f64>,
    times: usize,
    most: u64,
    lines: Vec<(f64, String)>,
}

fn told(rows: &[Row], limits: (u64, u64), until: f64) -> Told {
    let (mut watch, mut out, mut i, mut at) = (Watch::default(), Told::default(), 0, rows[0].at);
    while at <= until.min(rows[rows.len() - 1].at) {
        while i + 2 < rows.len() && rows[i + 1].at <= at {
            i += 1;
        }
        let (a, b) = (&rows[i], &rows[i + 1]);
        let part = (at - a.at) / (b.at - a.at);
        let between = |of: fn(&Reading) -> u64| (of(&a.read) as f64 + (of(&b.read) as f64 - of(&a.read) as f64) * part) as u64;
        let read = Reading { wired: between(|r| r.wired), available: between(|r| r.available) };
        out.lines.extend(watch.look(secs(at), Some(read), 0, limits, || a.graphics).map(|line| (at, line)));
        let excess = watch.wired.excess();
        if excess > 0 {
            out.times += usize::from(out.at.last().is_none_or(|last| at - last > 5.0));
            out.at.push(at);
            out.most = out.most.max(excess / MIB);
        }
        at += 0.5;
    }
    out
}

/// Four runs of 23 December 2026 in which iOS's own model came and went: what counted as ours, and what does with the
/// room. What is left is one time, in `light-2`, where iOS itself warned that memory is short.
#[test]
fn foreign_memory_does_not_count_in_the_runs_of_the_phone() {
    for (name, before, after) in [("ownlight-max", 2, 0), ("light-2", 3, 1), ("cuts-1", 1, 0), ("levers-5", 0, 0)] {
        let (rows, _) = run(name);
        let (off, on) = (told(&rows, OFF, f64::MAX), told(&rows, ON, f64::MAX));
        println!(
            "{name}: before {} times, {} s, {} MiB at the most; now {} times, {} s, {} MiB",
            off.times, off.at.len() as f64 / 2.0, off.most, on.times, on.at.len() as f64 / 2.0, on.most
        );
        assert_eq!((off.times, on.times), (before, after), "{name}");
        assert!(off.lines.is_empty(), "nothing is said without the switch");
        assert!(on.at.iter().all(|at| (326.0..334.0).contains(at)), "{name}: {:?}", on.at);
        for (at, line) in on.lines {
            println!("    {at} s: {line}");
        }
    }
}

/// The runs of 15 to 19 December in which the GPU failed command buffers for want of memory: how many seconds before
/// the first failure memory first counted as short. Where it did before, it still does, 1 to 18 s later: it stood past the
/// ceiling with room for that long.
#[test]
fn memory_that_is_short_still_counts_before_the_gpu_fails() {
    for (name, before, now) in [
        ("1797344160", Some(95.0), Some(92.0)),
        ("1797399860", Some(247.0), Some(234.5)),
        ("1797639100", Some(136.0), Some(135.0)),
        ("1797408468", Some(23.0), Some(5.0)),
        // These two failed with 6,597 and 5,912 MiB in the line before: nothing could tell.
        ("1797392410", None, None),
        ("1797659158", None, None),
    ] {
        let (rows, failed) = run(name);
        let failed = failed.unwrap();
        // The first episode of 1797392410 was over 160 s before the failure.
        let rows: Vec<Row> = if name == "1797392410" { rows.into_iter().filter(|r| r.at > 60.0).collect() } else { rows };
        let first = |limits| told(&rows, limits, failed).at.first().map(|at| failed - at);
        let (off, on) = (first(OFF), first(ON));
        println!("{name}: short {off:?} s before the first failure without the room, {on:?} s with it");
        assert_eq!((off, on), (before, now), "{name}");
    }
}

#[test]
fn what_is_past_the_ceiling_counts_as_far_as_the_phone_is_short() {
    let counts = |wired, available, (ceiling, room)| counted(mem(wired, available), ceiling, room) / MIB;
    assert_eq!(counts(7461, 1504, OFF), 293, "without the switch: all of it");
    assert_eq!(counts(7461, 1504, ON), 0, "the phone has room");
    assert_eq!(counts(7168, 100, ON), 0, "not past the ceiling");
    assert_eq!(counts(7461, 1200, ON), 80, "what is short");
    assert_eq!(counts(7200, 700, ON), 32, "never more than is past the ceiling");
    // Past the bound every byte more counts, and none at once that did not before: no step.
    assert_eq!(counts(8192, 1600, ON), 0);
    assert_eq!(counts(8305, 1600, ON), 113);
    assert_eq!(counts(8305, 1100, ON), 180, "the larger of the two");
    assert_eq!(counts(9107, 773, ON), 915, "1797344160 at its first failure");
    assert_eq!(counts(9107, 5000, (0, ROOM)), 0, "no ceiling: nothing");
    assert_eq!(counts(8300, 5000, (BOUND, ROOM)), 108, "the ceiling a phone has by itself: as ever");
}

#[test]
fn what_was_read_ahead_is_available_once() {
    // light-2 at iOS's warning.
    let read = Reading::of([7182, 158, 90, 1164].map(|n| n * MIB));
    assert_eq!(read, mem(7182, 1232));
}

/// While it is hidden there is neither an excess nor room to bring anything back.
#[test]
fn hidden_memory_is_neither_too_much_nor_room() {
    let mut watch = Watch::default();
    let mut look = |read, limits| {
        watch.look(Duration::ZERO, read, 0, limits, || 0);
        watch.wired
    };
    let hidden = look(Some(mem(7713, 1600)), ON);
    assert_eq!(hidden, Wired { ceiling: CEILING, now: Some(CEILING), hidden: true });
    assert_eq!((hidden.excess(), hidden.room()), (0, 0));
    let short = look(Some(mem(7713, 1200)), ON);
    assert_eq!((short.excess(), short.room(), short.hidden), (80 * MIB, 0, false));
    let off = look(Some(mem(7713, 1600)), OFF);
    assert_eq!((off.now, off.excess(), off.hidden), (Some(7713 * MIB), 545 * MIB, false), "as read");
    let calm = look(Some(mem(5900, 2800)), ON);
    assert_eq!((calm.now, calm.room(), calm.hidden), (Some(5900 * MIB), 1268 * MIB, false));
    assert_eq!(look(None, ON), Wired { ceiling: CEILING, now: None, hidden: false });
}

/// 1797392410 failed 200 command buffers with 1,750 to 1,810 MiB available by its log.
#[test]
fn after_the_gpu_failed_all_of_it_counts_for_a_minute() {
    let mut watch = Watch::default();
    let mut excess = |at, failures| {
        watch.look(secs(at), Some(mem(7735, 1809)), failures, ON, || 0);
        watch.wired.excess() / MIB
    };
    assert_eq!(excess(0.0, 0), 0);
    assert_eq!(excess(1.0, 1), 567);
    assert_eq!(excess(60.5, 1), 567);
    assert_eq!(excess(61.0, 1), 0);
    assert_eq!(excess(62.0, 3), 567, "again");
}

#[test]
fn a_warning_asks_for_what_the_phone_or_the_app_is_short_of() {
    let short = |available, left: Option<u64>| short(mem(7000, available), ROOM, left.map(|l| l * MIB)) / MIB;
    assert_eq!(short(1997, Some(2267)), 0, "iOS wants it for itself");
    assert_eq!(short(1232, Some(1750)), 48, "light-2");
    assert_eq!(short(1840, Some(1279)), 257, "1797572456: the app near its own limit, on a phone with room");
    assert_eq!(short(4165, Some(399)), 1137, "1797639100");
    assert_eq!(short(991, None), 289);
}

/// One line when it begins and one when it is over, whatever a single low look finds in between.
#[test]
fn a_jump_is_told_in_two_lines() {
    let mut watch = Watch::default();
    let mut lines = Vec::new();
    for i in 0..120 {
        let at = f64::from(i) / 2.0;
        let (wired, available) = match at {
            _ if at == 24.0 => (2400, 3000),
            _ if (20.0..29.0).contains(&at) => (7203 + i as u64, 1997 - i as u64),
            _ => (5877, 2900),
        };
        let graphics = if at < 25.0 { 2408 } else { 2412 };
        lines.extend(watch.look(secs(at), Some(mem(wired, available)), 0, ON, || graphics * MIB).map(|line| (at, line)));
    }
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0], (20.0, "foreign memory: the phone's wired memory went from 5877 to 7243 MiB, past the ceiling of 7168, with 1957 MiB still free or in file pages (1280 are to stay): 75 MiB of it do not count as ours. Our own graphics memory is 2408 MiB (BAREMETAL_WIRED_ROOM_MB)".to_owned()));
    assert_eq!(lines[1], (33.5, "foreign memory: over, 1 time(s), 9 s in all: the phone's wired memory was 5877 MiB before, 7260 at the most and is 5877; our own graphics memory was 2408 MiB and is 2412; 1940 MiB were free or in file pages at the least. Without BAREMETAL_WIRED_ROOM_MB up to 92 MiB more would have counted as ours".to_owned()));
}

/// Jumps of 3 s every 15 s: at most one pair a minute, and none is left out of the count.
#[test]
fn the_log_has_one_pair_a_minute_at_most() {
    let mut watch = Watch::default();
    let (mut begun, mut over, mut times) = (Vec::new(), 0, 0);
    for i in 0..1200 {
        let at = f64::from(i) / 2.0;
        let jump = at % 15.0 >= 12.0 && at < 500.0;
        let read = if jump { mem(7500, 1900) } else { mem(5900, 2900) };
        let Some(line) = watch.look(secs(at), Some(read), 0, ON, || 0) else { continue };
        match line.split_once("over, ") {
            Some((_, rest)) => {
                over += 1;
                times += rest.split(' ').next().unwrap().parse::<u32>().unwrap();
            }
            None => begun.push(at),
        }
    }
    assert!(begun.windows(2).all(|w| w[1] - w[0] >= 60.0), "{begun:?}");
    assert!((begun.len()..=begun.len() + 1).contains(&over), "{begun:?} {over}");
    assert!(over <= 10, "{over} in ten minutes");
    assert_eq!(times, 33);
}

#[test]
fn a_switch_is_mib_and_no_number_is_off() {
    assert_eq!(bytes(None, BOUND), 8192 * MIB);
    assert_eq!(bytes(None, 0), 0);
    assert_eq!(bytes(Some(" 7168 "), 0), 7168 * MIB);
    assert_eq!(bytes(Some("0"), BOUND), 0);
    assert_eq!(bytes(Some("lots"), BOUND), 0);
}
