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

/// What was available at a reading of wired memory alone. The kinds of memory add up to 11,665 to 11,695 MiB in every
/// line of the logs, so what is wired more is available less, but for what programs hold otherwise. That is taken from
/// the lines before and after with our own memory wired ([`OURS`]): the one that leaves less, or more.
#[derive(Clone, Copy, Debug)]
enum Guess {
    Worst,
    Best,
}

/// Wired memory of a line at which our own is wired, in the world.
const OURS: u64 = 5000 * MIB;

/// A run's lines, and the second of the last one before the GPU first failed.
fn run(name: &str, guess: Guess) -> (Vec<Row>, Option<f64>) {
    let text = include_str!("wired_room_runs.txt");
    let from = text.find(&format!("\nrun {name} ")).expect("a run of that name") + 1;
    let mut lines = text[from..].lines();
    let failed = lines.next().unwrap().rsplit(' ').next().unwrap().parse().ok();
    let mut alone = Vec::new();
    let rows = lines.take_while(|l| !l.starts_with("run ")).enumerate().map(|(i, line)| {
        let n: Vec<f64> = line.trim_start_matches("~ ").split(' ').map(|n| n.parse().unwrap()).collect();
        match n[..] {
            [at, wired, free, ahead, files, graphics] => {
                Row { at, read: Reading::of([wired, free, ahead, files].map(|n| n as u64 * MIB)), graphics: graphics as u64 * MIB }
            }
            [at, wired, graphics] => {
                alone.push(i);
                Row { at, read: mem(wired as u64, 0), graphics: graphics as u64 * MIB }
            }
            _ => panic!("{name}: {line}"),
        }
    });
    let mut rows: Vec<Row> = rows.collect();
    for &i in &alone {
        let both = |j: &usize| (!alone.contains(j) && rows[*j].read.wired >= OURS).then(|| rows[*j].read.wired + rows[*j].read.available);
        let (before, after) = ((0..i).rev().find_map(|j| both(&j)).unwrap(), (i + 1..rows.len()).find_map(|j| both(&j)).unwrap());
        let sum = match guess {
            Guess::Worst => before.min(after),
            Guess::Best => before.max(after),
        };
        rows[i].read.available = sum - rows[i].read.wired;
    }
    (rows, failed)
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
/// room, by the best and by the worst guess of what was available. The runs had the old rule: what it gave back is in
/// their numbers, so without that the wired memory would have been some hundred MiB higher.
#[test]
fn foreign_memory_counts_less_and_less_often_in_the_runs_of_the_phone() {
    for (name, before, best, worst) in WHAT_COUNTED {
        for (guess, after) in [(Guess::Best, best), (Guess::Worst, worst)] {
            let (rows, _) = run(name, guess);
            let (off, on) = (told(&rows, OFF, f64::MAX), told(&rows, ON, f64::MAX));
            let of = |told: &Told| (told.times, told.at.len() as f64 / 2.0, told.most);
            println!("{name}, {guess:?}: times, seconds and most MiB: before {:?}, now {:?} at {:?}", of(&off), of(&on), on.at);
            assert_eq!((of(&off), of(&on)), (before, after), "{name}, {guess:?}");
            assert!(off.lines.is_empty(), "nothing is said without the switch");
            for (at, line) in on.lines {
                println!("    {at} s: {line}");
            }
        }
    }
}

/// A run; then how often something counted, for how many seconds and how many MiB at the most: without the room, and with
/// it by the best and by the worst guess.
type Counted = (usize, f64, u64);
const WHAT_COUNTED: [(&str, Counted, Counted, Counted); 4] = [
    ("ownlight-max", (2, 10.5, 467), (0, 0.0, 0), (1, 1.5, 314)),
    ("light-2", (3, 14.0, 389), (1, 4.0, 389), (3, 7.0, 389)),
    ("cuts-1", (1, 1.5, 54), (0, 0.0, 0), (0, 0.0, 0)),
    ("levers-5", (0, 0.0, 0), (0, 0.0, 0), (0, 0.0, 0)),
];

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
        let (rows, failed) = run(name, Guess::Worst);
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

/// 7,500 MiB for 90 s with 1,500 available: more likely ours than iOS's, whose model stayed for 36 s at the most
/// (`levers-5`). One reading in between that finds less changes nothing, five seconds of them do.
#[test]
fn what_stays_past_the_ceiling_counts_after_a_minute() {
    let counted_from = |high: &dyn Fn(f64) -> bool| {
        let mut watch = Watch::default();
        let mut lines = Vec::new();
        let first = (0..180).map(|i| f64::from(i) / 2.0).filter(|&at| {
            let read = if high(at) { mem(7500, 1500) } else { mem(2900, 3400) };
            lines.extend(watch.look(secs(at), Some(read), 0, ON, || 2408 * MIB).map(|line| (at, line)));
            assert!([0, 332].contains(&(watch.wired.excess() / MIB)), "all of it or nothing");
            watch.wired.excess() > 0
        });
        (first.collect::<Vec<f64>>().first().copied(), lines)
    };
    let (first, lines) = counted_from(&|_| true);
    assert_eq!(first, Some(60.0));
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].1.contains("332 MiB of it are not counted as ours, for 60 s at the most"), "{lines:?}");
    assert!(lines[1].0 == 64.5 && lines[1].1.starts_with("foreign memory: over, 1 time(s), 60 s in all: "), "{lines:?}");
    assert!(lines[1].1.ends_with("It is still past the ceiling and counts again: it was past the ceiling for 60 s, longer than another program's was so far"), "{lines:?}");
    assert_eq!(counted_from(&|at| at < 36.0).0, None);
    assert_eq!(counted_from(&|at| at % 15.0 != 7.0).0, Some(60.0), "low readings, one at a time");
    assert_eq!(counted_from(&|at| !(40.0..45.5).contains(&at)).0, None, "it came twice");
}

/// `ownlight-max` read 3,776 MiB between 7,119 and 7,713: our own memory was not wired at that moment. The jump is not
/// over, and what was cut does not come back in the middle of it.
#[test]
fn a_low_reading_does_not_end_what_is_hidden() {
    let mut watch = Watch::default();
    let mut look = |at, wired, available, failures| {
        watch.look(secs(at), Some(mem(wired, available)), failures, ON, || 0);
        (watch.wired.hidden, watch.wired.room() / MIB)
    };
    assert_eq!(look(0.0, 5900, 2800, 0), (false, 1268));
    assert_eq!(look(1.0, 7384, 1771, 0), (true, 0));
    assert_eq!(look(1.5, 3776, 3206, 0), (true, 0));
    assert_eq!(look(5.5, 3776, 3206, 0), (true, 0));
    assert_eq!(look(6.0, 5900, 2800, 0), (false, 1268), "five seconds without it");
    assert_eq!(look(7.0, 7384, 1771, 0), (true, 0));
    assert_eq!(look(7.5, 7384, 1200, 0), (false, 0), "short now");
    assert_eq!(look(8.0, 5900, 2800, 0), (false, 1268), "nothing was hidden at the last one past it");
    assert_eq!(look(9.0, 7384, 1771, 0), (true, 0));
    assert_eq!(look(9.5, 5900, 2800, 1), (false, 1268), "the GPU failed: as without the switch");
}

/// A warning goes by the worst of the last five seconds: at a low reading our own memory seems to be available.
#[test]
fn a_warning_at_a_low_reading_goes_by_those_before_it() {
    let mut watch = Watch::default();
    for (at, wired, available) in [(0.0, 7564, 850), (4.0, 7525, 1000), (4.5, 2918, 3300)] {
        watch.look(secs(at), Some(mem(wired, available)), 0, ON, || 0);
    }
    assert_eq!(watch.worst(mem(2918, 3300)), mem(7564, 850));
    watch.look(secs(5.0), Some(mem(2918, 3300)), 0, ON, || 0);
    assert_eq!(watch.worst(mem(2918, 3300)), mem(7525, 1000), "five seconds ago is over");
    assert_eq!(watch.worst(mem(7600, 700)), mem(7600, 700));
}

/// Without the switch it is as it was, whatever is read and whenever the GPU fails.
#[test]
fn off_every_byte_past_the_ceiling_counts() {
    let (mut watch, mut x) = (Watch::default(), 88_172_645_463_325_252u64);
    let mut next = |below: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % below
    };
    for i in 0..50_000u32 {
        let read = Reading { wired: next(12 << 30), available: next(8 << 30) };
        let ceiling = [0, CEILING, BOUND, 9000 * MIB][next(4) as usize];
        assert_eq!(watch.look(secs(f64::from(i) / 2.0), Some(read), i / 1000, (ceiling, 0), || 0), None);
        assert_eq!(watch.wired, Wired { ceiling, now: Some(read.wired), hidden: false });
        assert_eq!(watch.wired.excess(), if ceiling == 0 { 0 } else { read.wired.saturating_sub(ceiling) });
    }
}

/// 1797392410 failed 200 command buffers with 1,750 to 1,810 MiB available by its log.
#[test]
fn after_the_gpu_failed_all_of_it_counts_for_a_minute() {
    let mut watch = Watch::default();
    let mut excess = |at, wired, failures| {
        watch.look(secs(at), Some(mem(wired, 1809)), failures, ON, || 0);
        watch.wired.excess() / MIB
    };
    assert_eq!(excess(0.0, 7735, 0), 0);
    assert_eq!(excess(1.0, 7735, 1), 567);
    // Not past it for a while: what comes after that has not stayed for a minute.
    assert_eq!(excess(30.0, 5900, 1), 0);
    assert_eq!(excess(60.5, 7735, 1), 567);
    assert_eq!(excess(61.0, 7735, 1), 0);
    assert_eq!(excess(62.0, 7735, 3), 567, "again");
}

#[test]
fn a_warning_asks_for_what_the_phone_or_the_app_is_short_of() {
    let short = |available, left: Option<u64>| short(mem(7000, available), ROOM, left.map(|l| l * MIB)).unwrap() / MIB;
    assert_eq!(short(1997, Some(2267)), 0, "iOS wants it for itself");
    assert_eq!(short(1232, Some(1750)), 48, "light-2");
    assert_eq!(short(1840, Some(1279)), 257, "1797572456: the app near its own limit, on a phone with room");
    assert_eq!(short(4165, Some(399)), 1137, "1797639100");
    assert_eq!(short(991, None), 289);
}

/// 1797414490 had 8,217 MiB wired at a warning and ended soon after: past the bound everything is asked for.
#[test]
fn a_warning_past_the_bound_asks_for_all_there_is() {
    assert_eq!(short(mem(8217, 1400), ROOM, None), None);
    assert_eq!(short(mem(8192, 1400), ROOM, None), Some(0));
}

/// The GPU fails 20 s into a jump that lasts for two minutes: it counts from then on, and the log says why, not that the
/// jump is gone. What it was before is what it was before, not the high readings that counted.
#[test]
fn the_log_says_why_it_counts_again() {
    let mut watch = Watch::default();
    let mut lines = Vec::new();
    for i in 0..400 {
        let at = f64::from(i) / 2.0;
        let read = if (20.0..150.0).contains(&at) || at >= 155.0 { mem(7700, 1500) } else { mem(5900, 2900) };
        lines.extend(watch.look(secs(at), Some(read), u32::from(at >= 40.0), ON, || 0).map(|line| (at, line)));
    }
    let at: Vec<f64> = lines.iter().map(|l| l.0).collect();
    assert_eq!(at, [20.0, 44.5, 155.0], "{lines:?}");
    assert!(lines[1].1.contains("7700 at the most and is 7700"), "{lines:?}");
    assert!(lines[1].1.ends_with("It is still past the ceiling and counts again: the GPU had no memory for a command buffer"), "{lines:?}");
    assert!(lines[2].1.contains("went from 5900 to 7700 MiB"), "{lines:?}");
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
    assert_eq!(lines[0], (20.0, "foreign memory: the phone's wired memory went from 5877 to 7243 MiB, past the ceiling of 7168, with 1957 MiB still free or in file pages (1280 are to stay): 75 MiB of it are not counted as ours, for 60 s at the most. Whose they are the phone does not say; our own graphics memory is 2408 MiB (BAREMETAL_WIRED_ROOM_MB)".to_owned()));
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
