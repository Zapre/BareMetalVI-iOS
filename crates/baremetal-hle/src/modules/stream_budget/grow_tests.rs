//! The growth of the budget against what the phone's logs say (`grow_runs.txt`), and its edges.

use super::*;

/// A look of a log. Memory is in MiB.
#[derive(Debug, Clone, Copy)]
struct Row {
    frames: u64,
    draws: u64,
    used: u64,
    budget: u64,
    refused: bool,
    wired: u64,
    left: u64,
    warned: bool,
}

/// The logs write a look every five seconds.
const PERIOD: Duration = Duration::from_secs(5);
/// The ceiling of the wired memory in these runs, and the size of the title's pool.
const CEILING: u64 = 7168;
const POOL: u64 = 3977;
/// What the scene took when only the pool's budget was raised (launch 1797639100: at most 2,278, 2,317 and 2,279).
const SCENE: u64 = 2317;

fn rows(name: &str) -> Vec<Row> {
    let text = include_str!("grow_runs.txt");
    let from = text.find(&format!("\nrun {name}\n")).expect("a run of that name") + 1;
    let lines = text[from..].lines().skip(1).take_while(|l| !l.starts_with("run "));
    lines
        .map(|line| {
            let n: Vec<u64> = line.split(' ').map(|n| n.parse().unwrap()).collect();
            let [frames, draws, used, budget, refused, wired, left, warned] = n[..] else {
                panic!("{name}: {line}");
            };
            Row { frames, draws, used, budget, refused: refused == 1, wired, left, warned: warned == 1 }
        })
        .collect()
}

/// Whether the frames since the row before are those of a world.
fn world(rows: &[Row], at: usize) -> bool {
    at > 0 && {
        let (a, b) = (rows[at - 1], rows[at]);
        b.frames > a.frames && b.draws - a.draws >= WORLD_DRAWS * (b.frames - a.frames)
    }
}

/// A raise or a way back, `at` the row it came after.
#[derive(Debug)]
struct Step {
    at: usize,
    from: u64,
    to: u64,
    line: String,
}

/// A run with the growth in it.
struct Replay {
    steps: Vec<Step>,
    /// At each row: the budget, the use, whether the title refused, the wired memory.
    looks: Vec<(u64, u64, bool, u64)>,
}

/// The run as it would have gone. Until the first raise every number is the log's own. After it the use is what the
/// scene wants, as far as the budget goes: the log's use where the log had room, [`SCENE`] where its 2,048 MiB were
/// full, more than there is where its 3,072 were. For each MiB more or less in use than in the log the phone has 0.6
/// more or less wired and the app 0.27 less or more left, as measured at the raises of these runs.
fn replay(rows: &[Row], most: u64) -> Replay {
    let mut growth = Growth::new(most * MIB);
    let (mut budget, mut warnings) = (2048, 0);
    let mut out = Replay { steps: Vec::new(), looks: Vec::new() };
    for (at, row) in rows.iter().enumerate() {
        let full = row.budget - row.used < 64 || row.refused && row.budget - row.used < 128;
        let need = match (full, row.budget) {
            (false, _) => row.used,
            (true, 2048) => SCENE,
            (true, _) => u64::MAX,
        };
        let (used, refused) = if budget == row.budget { (row.used, row.refused) } else { (need.min(budget), need > budget) };
        let more = used as f64 - row.used as f64;
        let wired = (row.wired as f64 + 0.6 * more) as u64;
        warnings += u64::from(row.warned);
        let look = Look {
            after: PERIOD,
            frame: row.frames,
            draws: row.draws,
            used: used * MIB,
            budget: budget * MIB,
            refused,
            margin: 0,
            pool: POOL * MIB,
            wired: wired * MIB,
            ceiling: CEILING * MIB,
            hidden: false,
            left: (row.left as f64 - 0.27 * more) as u64 * MIB,
            warnings,
            relief: false,
        };
        out.looks.push((budget, used, refused, wired));
        let line = growth.look(&look, ByHand::Nothing);
        let to = if growth.wish() == 0 { 2048 } else { growth.wish() / MIB };
        assert_eq!(line.is_some(), to != budget, "a line for each step and for nothing else: {line:?}");
        if let Some(line) = line {
            out.steps.push(Step { at, from: budget, to, line });
        }
        budget = to;
    }
    out
}

/// What to serve in `BAREMETAL_STREAM_GROW`, and what is more than a phone should be asked to hold.
const SERVED: u64 = 2560;
const MORE: u64 = 3072;

/// What a budget that grows would have done in the runs of 23 December, in which the live tool raised it (all but
/// `levers-1`). `cargo test -- --nocapture what_it_would` prints the table.
#[test]
fn what_it_would_have_done_in_the_runs_of_the_phone() {
    println!("| run, at most | looks in the world | refused in the log at 2,048 | first raise | raises | ends at | refused after the first raise, log / here | wired at most, log / here |");
    println!("|---|---|---|---|---|---|---|---|");
    for (name, largest) in ["levers-1", "cuts-1", "light-2", "warm-1", "big-1", "levers-5"].into_iter().flat_map(|n| [(n, SERVED), (n, MORE)]) {
        let rows = rows(name);
        let run = replay(&rows, largest);
        let first = (0..rows.len()).find(|&at| world(&rows, at)).expect("a world");
        let raises: Vec<&Step> = run.steps.iter().filter(|s| s.to > s.from).collect();
        let (one, last) = (raises[0], raises[raises.len() - 1]);
        let settled = (one.at + 1 - first) as u64 * PERIOD.as_secs();
        let low = rows[first..].iter().filter(|r| r.budget == 2048);
        let after = |refused: &dyn Fn(usize) -> bool| (one.at + 1..rows.len()).filter(|&at| refused(at)).count();
        let (log, here) = (after(&|at| rows[at].refused), after(&|at| run.looks[at].2));
        let most = |of: &dyn Fn(usize) -> u64| (one.at + 1..rows.len()).map(of).max().unwrap();
        let (wired_log, wired) = (most(&|at| rows[at].wired), most(&|at| run.looks[at].3));
        println!(
            "| {name}, {largest} | {} | {} of {} | after {settled} s | {} in {} s | {} MiB | {log} / {here} of {} | {wired_log} / {wired} MiB |",
            rows.len() - first,
            low.clone().filter(|r| r.refused).count(),
            low.count(),
            raises.len(),
            (last.at - one.at) as u64 * PERIOD.as_secs(),
            run.looks[rows.len() - 1].0,
            rows.len() - one.at - 1,
        );
        for step in &run.steps {
            println!("    {} s: {}", (step.at + 1 - first) as u64 * PERIOD.as_secs(), step.line);
        }
        // Not before the player has been there for 45 s, and soon after.
        assert!((45..=75).contains(&settled), "{name}: {settled}");
        // The first raise goes by the log's own numbers: a full budget, refused, with room on the phone.
        let row = rows[one.at];
        assert!(row.refused && row.budget - row.used < 128 && row.wired + 512 <= CEILING, "{name}: {row:?}");
        for step in &raises {
            assert_eq!(step.to - step.from, 128, "{name}");
            assert!(step.to <= largest && world(&rows, step.at), "{name}: {step:?}");
            assert!(run.looks[step.at].3 + 512 <= CEILING, "{name}: {step:?}");
        }
        assert!(raises.windows(2).all(|w| w[1].at - w[0].at >= 2), "{name}: ten seconds from one to the next");
        // As much as the scene wants, and then no more.
        assert!(run.looks[rows.len() - 1].0 >= 2304, "{name}");
        let end = &run.looks[rows.len() - 12..];
        assert!(end.iter().all(|l| !l.2), "{name}: refused in the last minute: {end:?}");
        assert!(run.looks.iter().all(|l| l.1 <= l.0), "{name}: never below the use");
    }
}

/// The scene that never got room took 92 refusals in 100 looks. With growth they end once there is room for it.
#[test]
fn the_refusals_of_a_scene_end_after_three_raises() {
    let rows = rows("levers-1");
    let run = replay(&rows, SERVED);
    let steps: Vec<(u64, u64)> = run.steps.iter().map(|s| (s.from, s.to)).collect();
    assert_eq!(steps, [(2048, 2176), (2176, 2304), (2304, 2432)]);
    let after = &run.looks[run.steps[2].at + 1..];
    assert!(after.len() > 60 && after.iter().all(|l| !l.2 && l.0 == 2432));
    assert!(rows[run.steps[2].at + 1..].iter().filter(|r| r.refused).count() > 50);
    let line = &run.steps[0].line;
    for part in [
        "pool raised from 2048 to 2176 MiB (at most 2560): the title refused its streaming in ",
        " s in the world; wired ",
        " MiB of 7168, ",
        " MiB left for the app",
    ] {
        assert!(line.contains(part), "{line}");
    }
}

/// `levers-3` stands at one frame for minutes, refused in all of it and with little wired memory: more room moved no
/// such frame. `gpumid-1` waits in the menu and loads: full and refused at the end, but in no world yet.
#[test]
fn a_frame_that_stands_and_a_loading_screen_raise_nothing() {
    for (name, refused) in [("levers-3", 50), ("gpumid-1", 3)] {
        let rows = rows(name);
        assert!(rows.iter().filter(|r| r.refused).count() >= refused, "{name}");
        assert!(replay(&rows, MORE).steps.is_empty(), "{name}");
    }
}

/// `run`'s looks up to `until` rows into the world, the same way in once more, and its world again: a second load.
/// With `keeps`, the title holds that much of the old world until the new one is there.
fn loaded_twice(run: &str, until: usize, keeps: Option<u64>) -> (Vec<Row>, usize, usize) {
    let once = rows(run);
    let first = (0..once.len()).find(|&at| world(&once, at)).unwrap();
    let mut all = once[..first + until].to_vec();
    let (left, frames, draws) = (all.len(), all[all.len() - 1].frames - once[0].frames, all[all.len() - 1].draws - once[0].draws);
    all.extend(once[1..].iter().enumerate().map(|(at, row)| {
        let (used, refused) = match keeps {
            Some(keeps) if at + 1 < first => (row.used.max(keeps), true),
            _ => (row.used, row.refused),
        };
        // It is held at whatever budget there is: only the title can let go of it.
        let budget = row.budget.max(used);
        Row { frames: row.frames + frames, draws: row.draws + draws, used, budget, refused, ..*row }
    }));
    (all, left, left + first - 1)
}

/// The second world is entered with the budget the first one was, and growth starts anew in it.
#[test]
fn a_second_load_finds_the_budget_the_first_one_had() {
    for run in ["levers-1", "cuts-1", "light-2", "warm-1", "big-1"] {
        let (rows, left, second) = loaded_twice(run, 30, None);
        assert!(!world(&rows, left) && !world(&rows, second - 1) && world(&rows, second), "{run}");
        let replay = replay(&rows, SERVED);
        let (raised, entered) = (replay.looks[left].0, replay.looks[second].0);
        assert!(raised >= 2176, "{run}: raised to {raised} in the first world");
        assert_eq!(entered, 2048, "{run}: the second world is entered with this");
        // Back within the load, and while the title still holds little of the new world.
        let back = replay.steps.iter().find(|s| s.at >= left && s.to < s.from).unwrap();
        assert!(back.at < second && replay.looks[back.at].1 <= 1920, "{run}: {back:?}");
        assert!(back.line.contains("no frame of a world for 20 s"), "{}", back.line);
        println!("{run}: {}", back.line);
        // And no raise until 45 s into the second world.
        let next = replay.steps.iter().find(|s| s.at >= left && s.to > s.from).expect("it grows again");
        assert!((next.at + 1 - second) as u64 * PERIOD.as_secs() >= 45, "{run}: {next:?}");
    }
}

/// A title that lets go of nothing during the load is not refused all of it: the budget stays a step above the use,
/// far under what it was raised to, and does not go up again before the second world has stood for 45 s.
#[test]
fn a_load_that_keeps_the_old_world_has_a_step_of_room() {
    let mut growth = Growth::new(3072 * MIB);
    growth.wish = 3072 * MIB;
    growth.start = 2048 * MIB;
    let mut look = calm();
    look.budget = 3072 * MIB;
    look.used = 2230 * MIB + 5;
    let mut lines = Vec::new();
    for _ in 0..40 {
        look.frame += 60;
        look.draws += 60 * 30;
        lines.extend(growth.look(&look, ByHand::Nothing));
        look.budget = growth.wish().max(growth.start);
    }
    assert_eq!(look.budget, page_up(look.used) + STEP);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with("pool back from 3072 to 2358 MiB: no frame of a world for 20 s"), "{lines:?}");
    // It lets go in the end: the start's budget again, and that is all there is to say.
    look.used = 1900 * MIB;
    look.frame += 60;
    let line = growth.look(&look, ByHand::Nothing).unwrap();
    assert!(line.starts_with("pool back from 2358 to 2048 MiB"), "{line}");
    assert_eq!(growth.wish(), 0);
    look.budget = 2048 * MIB;
    assert_eq!(growth.look(&look, ByHand::Nothing), None);
}

/// A look in the world with a full budget the title refuses more of, and room on the phone: two seconds after the
/// last one, as the thread looks.
fn calm() -> Look {
    Look {
        after: Duration::from_secs(2),
        frame: 5000,
        draws: 1_000_000,
        used: 2047 * MIB,
        budget: 2048 * MIB,
        refused: true,
        margin: 0,
        pool: POOL * MIB,
        wired: 5700 * MIB,
        ceiling: CEILING * MIB,
        hidden: false,
        left: 1800 * MIB,
        warnings: 0,
        relief: false,
    }
}

/// `seconds` of looks like `look`, with frames of `draws` draws; the steps as (second, budget asked for). The first
/// look of a growth only tells it where the counts stand.
fn go(growth: &mut Growth, look: &mut Look, seconds: u64, draws: u64, hand: ByHand) -> Vec<(u64, u64)> {
    let mut steps = Vec::new();
    for at in 1..=seconds / look.after.as_secs() {
        look.frame += 6;
        look.draws += 6 * draws;
        if growth.look(look, hand).is_some() {
            steps.push((at * look.after.as_secs(), growth.wish() / MIB));
        }
        if growth.wish() > 0 {
            look.budget = growth.wish();
            look.used = look.used.max(look.budget - MIB / 2);
        }
    }
    steps
}

#[test]
fn a_raise_comes_every_ten_seconds_after_45_in_the_world_up_to_the_most() {
    let (mut growth, mut look) = (Growth::new(2500 * MIB), calm());
    let steps = go(&mut growth, &mut look, 200, 2500, ByHand::Nothing);
    assert_eq!(steps, [(48, 2176), (58, 2304), (68, 2432), (78, 2500)]);
    // Nor past the title's pool.
    let (mut growth, mut look) = (Growth::new(3072 * MIB), calm());
    look.pool = 2200 * MIB;
    let steps = go(&mut growth, &mut look, 200, 2500, ByHand::Nothing);
    assert_eq!(steps, [(48, 2176), (58, 2200)]);
}

/// The most draws a frame had before a world were 53, the fewest of a world's first frame 2,102.
#[test]
fn only_time_with_frames_of_a_world_counts() {
    let (mut growth, mut look) = (Growth::new(3072 * MIB), calm());
    assert_eq!(go(&mut growth, &mut look, 600, 53, ByHand::Nothing), []);
    assert_eq!(go(&mut growth, &mut look, 40, 2102, ByHand::Nothing), []);
    // A short time without one (a menu over the game, a film) is no load: the time before it stays.
    assert_eq!(go(&mut growth, &mut look, 18, 20, ByHand::Nothing), []);
    assert_eq!(go(&mut growth, &mut look, 12, 2102, ByHand::Nothing), [(6, 2176)]);
    // A load starts the count again.
    go(&mut growth, &mut look, 60, 20, ByHand::Nothing);
    look.budget = 2048 * MIB;
    look.used = 2047 * MIB;
    assert_eq!(go(&mut growth, &mut look, 44, 2102, ByHand::Nothing), []);
    // A frame that stands adds nothing, however long it does.
    for _ in 0..100 {
        assert_eq!(growth.look(&look, ByHand::Nothing), None);
    }
    // Nor does a long sleep of the app count as time in the world.
    let (mut growth, mut look) = (Growth::new(3072 * MIB), calm());
    look.after = Duration::from_secs(3600);
    look.frame += 6;
    look.draws += 6 * 2500;
    for _ in 0..3 {
        assert_eq!(growth.look(&look, ByHand::Nothing), None);
        look.frame += 6;
        look.draws += 6 * 2500;
    }
}

/// The flag of a refusal alone is no need: it stays up for a frame after a raise, and a frame that stands keeps it.
#[test]
fn a_refusal_counts_with_a_full_budget_in_half_of_the_looks() {
    let grow = |refused: &dyn Fn(u64) -> bool, used: u64| {
        let (mut growth, mut look) = (Growth::new(3072 * MIB), calm());
        look.used = used * MIB;
        let mut raised = 0;
        for at in 0..100 {
            look.frame += 6;
            look.draws += 6 * 2500;
            look.refused = refused(at);
            raised += u64::from(growth.look(&look, ByHand::Nothing).is_some());
            look.budget = 2048 * MIB;
            growth.wish = 0;
        }
        raised
    };
    assert!(grow(&|_| true, 2047) > 10);
    assert!(grow(&|at| at % 5 > 1, 2047) > 5);
    assert_eq!(grow(&|at| at % 5 == 0, 2047), 0);
    assert_eq!(grow(&|_| false, 2048), 0);
    assert_eq!(grow(&|_| true, 1920), 0);
}

/// With a margin the title's fit leaves room and nothing is refused: the pool that is full up to it is the need.
#[test]
fn a_pool_filled_up_to_the_margin_grows_without_a_refusal() {
    let grow = |margin: u64, used: u64| {
        let (mut growth, mut look) = (Growth::new(2560 * MIB), calm());
        (look.margin, look.refused) = (margin * MIB, false);
        let mut lines = Vec::new();
        for _ in 0..200 {
            look.frame += 6;
            look.draws += 6 * 2500;
            // The title's fit fills what there is, less the margin, as far as the scene wants it.
            look.used = (used * MIB).min(look.budget - margin * MIB);
            lines.extend(growth.look(&look, ByHand::Nothing));
            look.budget = look.budget.max(growth.wish());
        }
        (look.budget / MIB, lines)
    };
    // A scene that wants more than there is: to the most, as with refusals.
    let (budget, lines) = grow(32, 4000);
    assert_eq!((budget, lines.len()), (2560, 4));
    assert!(lines[0].contains("the title refused its streaming or had filled its pool up to the margin in 5 of the last 5 looks"), "{}", lines[0]);
    // One that wants less than that: only as far as it wants, and one that has room: not at all.
    assert_eq!(grow(32, 2230).0, 2304);
    assert_eq!(grow(32, 1983).1, Vec::<String>::new());
    // Without the margin a full pool alone is no need.
    assert_eq!(grow(0, 4000).1, Vec::<String>::new());
    // The fit rests within half of the margin; a step more is room.
    assert!(full_to_margin(16 * MIB, 32 * MIB) && full_to_margin(48 * MIB, 32 * MIB) && !full_to_margin(65 * MIB, 32 * MIB));
}

/// The host has to read the margin as the lift does (`tools/lift-win/stream_patch.h`, `check/stream_check.c`).
#[test]
fn the_margin_is_read_as_the_lift_reads_it() {
    let read = |raw| margin(raw) / MIB;
    assert_eq!([Some("32"), Some("0"), Some("999"), Some(""), Some("x"), Some("7,3"), None].map(read), [32, 0, 256, 0, 0, 7, 0]);
    assert_eq!(read(Some("99999999999999999999999")), 256);
}

#[test]
fn a_raise_needs_room_for_ten_seconds() {
    let settled = || {
        let (mut growth, mut look) = (Growth::new(3072 * MIB), calm());
        look.refused = false;
        go(&mut growth, &mut look, 60, 2500, ByHand::Nothing);
        look.refused = true;
        (growth, look)
    };
    let (mut growth, mut look) = settled();
    // Exactly the margin is room, a MiB more is none.
    look.wired = (CEILING - 512) * MIB;
    look.left = 1280 * MIB;
    assert_eq!(go(&mut growth, &mut look, 6, 2500, ByHand::Nothing), [(6, 2176)]);
    for (wired, left) in [(CEILING - 511, 1280), (CEILING - 512, 1279)] {
        let (mut growth, mut look) = settled();
        (look.wired, look.left) = (wired * MIB, left * MIB);
        assert_eq!(go(&mut growth, &mut look, 120, 2500, ByHand::Nothing), []);
        // Room again: ten seconds of it first.
        (look.wired, look.left) = (5700 * MIB, 1800 * MIB);
        assert_eq!(go(&mut growth, &mut look, 12, 2500, ByHand::Nothing), [(10, 2176)]);
    }
    // No ceiling set: what the app has left still counts.
    let (mut growth, mut look) = settled();
    (look.wired, look.ceiling) = (9000 * MIB, 0);
    assert_eq!(go(&mut growth, &mut look, 6, 2500, ByHand::Nothing), [(6, 2176)]);
}

/// Memory runs short: what nobody uses goes, what is in use stays, and nothing is raised for a minute.
#[test]
fn a_warning_takes_back_only_what_nobody_uses() {
    let raised = |used: u64| {
        let mut growth = Growth::new(3072 * MIB);
        (growth.wish, growth.start) = (3072 * MIB, 2048 * MIB);
        let mut look = calm();
        (look.budget, look.used, look.refused) = (3072 * MIB, used * MIB, false);
        assert!(go(&mut growth, &mut look.clone(), 60, 2500, ByHand::Nothing).is_empty());
        look.frame += 1000;
        look.draws += 1000 * 2500;
        (growth, look)
    };
    let (mut growth, mut look) = raised(2230);
    growth.wish = 3072 * MIB;
    look.warnings = 1;
    look.frame += 6;
    look.draws += 6 * 2500;
    let line = growth.look(&look, ByHand::Nothing).unwrap();
    assert!(
        line.starts_with("pool lowered from 3072 to 2358 MiB, by what nobody used (2230 MiB in use): the system warned that memory is short"),
        "{line}"
    );
    look.budget = growth.wish();
    // The title wants more now. Not for a minute, and then as ever.
    (look.used, look.refused) = (look.budget, true);
    let steps = go(&mut growth, &mut look, 80, 2500, ByHand::Nothing);
    assert_eq!(steps.first(), Some(&(60, 2486)), "{steps:?}");
    // All of it in use: nothing is taken from the title.
    let (mut growth, mut look) = raised(3000);
    growth.wish = 3072 * MIB;
    look.warnings = 1;
    look.frame += 6;
    look.draws += 6 * 2500;
    assert_eq!(growth.look(&look, ByHand::Nothing), None);
    assert_eq!(growth.wish(), 3072 * MIB);
}

/// The longest time past the ceiling in these runs was ten seconds, and it went by itself.
#[test]
fn wired_memory_past_its_ceiling_counts_when_it_stays_there() {
    let mut growth = Growth::new(3072 * MIB);
    (growth.wish, growth.start) = (2816 * MIB, 2048 * MIB);
    let mut look = calm();
    (look.budget, look.refused, look.wired) = (2816 * MIB, false, (CEILING + 1) * MIB);
    look.used = 2100 * MIB;
    let mut lowered = None;
    for at in 1..=40u64 {
        look.frame += 6;
        look.draws += 6 * 2500;
        if let Some(line) = growth.look(&look, ByHand::Nothing) {
            assert!(lowered.is_none(), "once: {line}");
            assert!(line.contains("to 2228 MiB") && line.contains("wired memory was past its ceiling for 30 of the last 40 s"), "{line}");
            lowered = Some(at * 2);
            look.budget = growth.wish();
        }
    }
    assert_eq!(lowered, Some(30));
}

/// A budget of [`SERVED`] that started at 2,048 MiB, and a look at it in the world.
fn grown(used: u64) -> (Growth, Look) {
    let mut growth = Growth::new(SERVED * MIB);
    (growth.wish, growth.start) = (SERVED * MIB, 2048 * MIB);
    let mut look = calm();
    (look.budget, look.used, look.refused) = (SERVED * MIB, used * MIB, false);
    (growth, look)
}

/// The phone reads low now and then while its memory is past the ceiling for good: that is short of memory all the
/// same, up to one look in four.
#[test]
fn low_looks_in_between_do_not_hide_that_memory_is_short() {
    for (every, wanted) in [(20, Some(30)), (10, Some(32)), (5, Some(36)), (4, Some(38)), (3, None)] {
        let (mut growth, mut look) = grown(2100);
        let mut lowered = None;
        for n in 1..=150u64 {
            look.frame += 6;
            look.draws += 6 * 2500;
            look.wired = if n % every == 0 { 1700 * MIB } else { 7300 * MIB };
            if let Some(line) = growth.look(&look, ByHand::Nothing) {
                assert!(line.contains("to 2228 MiB") && line.contains("for 30 of the last 40 s"), "{line}");
                lowered.get_or_insert(n * 2);
            }
            look.budget = growth.wish();
        }
        assert_eq!(lowered, wanted, "one look in {every} is low");
    }
}

/// A raise the title has filled cannot be taken back. So one look past the ceiling puts off the next for a minute,
/// whatever room there is after it.
#[test]
fn a_look_past_the_ceiling_puts_off_the_next_raise_for_a_minute() {
    for (past, first) in [(0, 2), (1, 60)] {
        let (mut growth, mut look) = (Growth::new(SERVED * MIB), calm());
        // In the world for long, with a full budget and no refusal in the last look.
        look.refused = false;
        assert_eq!(go(&mut growth, &mut look, 60, 2500, ByHand::Nothing), []);
        look.refused = true;
        // At the ceiling, or a MiB past it.
        look.wired = (CEILING + past) * MIB;
        assert_eq!(go(&mut growth, &mut look, 2, 2500, ByHand::Nothing), []);
        look.wired = 5700 * MIB;
        let steps = go(&mut growth, &mut look, 100, 2500, ByHand::Nothing);
        assert!(steps[0].0 >= first && steps[0].0 <= first + 8, "{past} MiB past it: {steps:?}");
        assert_eq!(steps[0].1, 2176);
    }
}

/// What the title has filled stays, for all that memory runs short: the most to grow to is the only limit.
#[test]
fn a_full_pool_never_goes_past_the_most_and_never_comes_down() {
    let (mut growth, mut look) = grown(2550);
    (look.wired, look.refused) = (7300 * MIB, true);
    assert_eq!(go(&mut growth, &mut look, 600, 2500, ByHand::Nothing), []);
    look.wired = 5700 * MIB;
    assert_eq!(go(&mut growth, &mut look, 600, 2500, ByHand::Nothing), []);
    assert_eq!(growth.wish(), SERVED * MIB);
}

/// A load in which the title's frame stands. The old world is gone once less than half of the budget is in use, and the
/// next one is entered with the budget the first one was. A frame that stands with its world says nothing.
#[test]
fn a_load_whose_frame_stands_gives_the_room_back() {
    let stands = |used: u64| {
        let (mut growth, mut look) = grown(2300);
        assert_eq!(go(&mut growth, &mut look, 60, 2500, ByHand::Nothing), []);
        look.used = used * MIB;
        let mut lines = Vec::new();
        for _ in 0..150 {
            lines.extend(growth.look(&look, ByHand::Nothing));
            look.budget = growth.wish().max(growth.start);
        }
        (growth, look, lines)
    };
    let (mut growth, mut look, lines) = stands(600);
    assert_eq!((lines.len(), look.budget), (1, 2048 * MIB), "{lines:?}");
    assert!(lines[0].starts_with("pool back from 2560 to 2048 MiB: no frame of a world for 20 s"), "{lines:?}");
    // The new world: 45 s before the first raise, as in the first.
    (look.used, look.refused) = (2047 * MIB, true);
    let steps = go(&mut growth, &mut look, 60, 2500, ByHand::Nothing);
    assert_eq!(steps.first(), Some(&(46, 2176)), "{steps:?}");
    let (growth, _, lines) = stands(1280);
    assert_eq!((lines.len(), growth.wish()), (0, SERVED * MIB));
}

/// The budget comes down by a whole step or stays; back to where it started it comes from anywhere.
#[test]
fn a_budget_comes_down_by_a_whole_step_or_stays() {
    let lowered = |budget: u64, used: u64| {
        let (mut growth, mut look) = grown(used);
        (growth.wish, look.budget, look.warnings) = (budget * MIB, budget * MIB, 1);
        growth.look(&look, ByHand::Nothing).map(|_| growth.wish().max(growth.start) / MIB)
    };
    assert_eq!(lowered(2560, 2304), Some(2432));
    assert_eq!(lowered(2560, 2305), None, "127 MiB less");
    assert_eq!(lowered(2560, 1500), Some(2048));
    assert_eq!(lowered(2100, 1500), Some(2048));
}

/// A frame that stands keeps the flag of its refusal. It counts at the looks that find new frames of a world only.
#[test]
fn a_refusal_counts_only_with_new_frames() {
    for (every, raised) in [(1, true), (2, true), (3, false)] {
        let (mut growth, mut look) = (Growth::new(SERVED * MIB), calm());
        look.refused = false;
        assert_eq!(go(&mut growth, &mut look, 60, 2500, ByHand::Nothing), []);
        look.refused = true;
        let mut steps = 0;
        for n in 0..90 {
            if n % every == 0 {
                look.frame += 6;
                look.draws += 6 * 2500;
            }
            steps += usize::from(growth.look(&look, ByHand::Nothing).is_some());
        }
        assert_eq!(steps > 0, raised, "new frames at one look in {every}");
    }
}

/// `tex_budget` in the switch or the file: the larger counts, to any size; `title` and `off` end the growth.
#[test]
fn what_is_asked_for_by_hand_comes_first() {
    let (mut growth, mut look) = (Growth::new(3072 * MIB), calm());
    // The release's own raise is there after 45 s: growth goes on from it.
    look.budget = 2560 * MIB;
    look.used = 2560 * MIB;
    let hand = ByHand::AtLeast(2560 * MIB);
    assert_eq!(go(&mut growth, &mut look, 60, 2500, hand), [(48, 2688), (58, 2816)]);
    // A larger one by hand takes the place of ours, past the most we would go to.
    let hand = ByHand::AtLeast(3500 * MIB);
    look.budget = 3500 * MIB;
    look.used = 3500 * MIB;
    assert_eq!(go(&mut growth, &mut look, 60, 2500, hand), []);
    assert_eq!(growth.wish(), 0);
    // The title's own by hand: nothing is asked for from the next look on, and nothing is said.
    let (mut growth, mut look) = (Growth::new(3072 * MIB), calm());
    assert_eq!(go(&mut growth, &mut look, 48, 2500, ByHand::Nothing), [(48, 2176)]);
    assert_eq!(go(&mut growth, &mut look, 60, 2500, ByHand::Leave), []);
    assert_eq!(growth.wish(), 0);
}

/// Relief raises for a frame that stands, and lowers again: no raise of ours comes on top.
#[test]
fn growth_waits_for_relief() {
    let (mut growth, mut look) = (Growth::new(3072 * MIB), calm());
    look.relief = true;
    look.budget = 2560 * MIB;
    look.used = 2560 * MIB;
    assert_eq!(go(&mut growth, &mut look, 120, 2500, ByHand::Nothing), []);
    look.relief = false;
    look.budget = 2048 * MIB;
    look.used = 2048 * MIB;
    assert_eq!(go(&mut growth, &mut look, 10, 2500, ByHand::Nothing), [(10, 2176)]);
    assert_eq!(growth.start, 2048 * MIB);
}

/// A raise the title does not have yet is not asked for twice.
#[test]
fn a_raise_that_is_not_there_yet_is_waited_for() {
    let (mut growth, mut look) = (Growth::new(3072 * MIB), calm());
    let mut lines = 0;
    for _ in 0..100 {
        look.frame += 6;
        look.draws += 6 * 2500;
        lines += u64::from(growth.look(&look, ByHand::Nothing).is_some());
    }
    assert_eq!((lines, growth.wish()), (1, 2176 * MIB));
}

#[test]
fn the_switch_is_a_number_of_mib_or_off() {
    for off in [None, Some(""), Some(" "), Some("0"), Some("off")] {
        assert_eq!(parse(off), Ok(None), "{off:?}");
    }
    assert_eq!(parse(Some(" 3072 ")), Ok(Some(3072 * MIB)));
    assert_eq!(parse(Some("3977")), Ok(Some(3977 * MIB)));
    for bad in ["2047", "3978", "on", "3072,128", "-1"] {
        assert!(parse(Some(bad)).is_err_and(|why| why.contains(bad)), "{bad}");
    }
}

/// A start says that the budget is to grow and how far: a run without a raise is not one without the switch. The
/// line is not one of a raise, which the tools count by "pool raised from".
#[test]
fn a_start_says_how_far_the_budget_is_to_grow() {
    let most = parse(Some("2560")).unwrap().unwrap();
    let line = Growth::new(most).begins();
    assert!(line.contains("2560 MiB at most (BAREMETAL_STREAM_GROW)"), "{line}");
    assert!(!line.contains(" from "), "{line}");
}

/// iOS takes 1.3 GB for its own model for half a minute, warns in the middle of it, and the phone has room for it
/// (`BAREMETAL_WIRED_ROOM_MB`: the wired memory reads as the ceiling, `hidden`). The budget goes neither up nor down in
/// that time, and grows on ten seconds after it. Without the switch it is cut back, and a raise waits for 70 s.
#[test]
fn memory_that_is_not_ours_neither_raises_nor_lowers_the_budget() {
    let after = |hidden: bool| {
        let mut growth = Growth::new(3072 * MIB);
        (growth.wish, growth.start) = (2560 * MIB, 2048 * MIB);
        let mut look = calm();
        (look.budget, look.used, look.refused) = (2560 * MIB, 2300 * MIB, false);
        assert_eq!(go(&mut growth, &mut look.clone(), 60, 2500, ByHand::Nothing), []);
        growth.wish = 2560 * MIB;
        (look.frame, look.draws) = (look.frame + 1000, look.draws + 1000 * 2500);
        // `go` fills the budget: the looks of the jump are made one by one.
        (look.hidden, look.wired) = (hidden, if hidden { CEILING } else { 7713 } * MIB);
        for at in 0..15 {
            look.warnings = u64::from(at >= 7);
            (look.frame, look.draws) = (look.frame + 6, look.draws + 6 * 2500);
            growth.look(&look, ByHand::Nothing);
            look.budget = growth.wish();
        }
        let kept = growth.wish() / MIB;
        (look.hidden, look.wired) = (false, 5700 * MIB);
        (look.used, look.refused) = (look.budget, true);
        (kept, go(&mut growth, &mut look, 100, 2500, ByHand::Nothing)[0].0)
    };
    assert_eq!(after(true), (2560, 10));
    assert_eq!(after(false), (2428, 70), "30 of the last 40 s are past it for ten more seconds");
}

/// A warning in such a jump while the app has 1,300 MiB left of its own limit: that is about us, whoever has the rest of
/// the phone. With 1,536 MiB or more left it is not.
#[test]
fn a_warning_about_the_app_itself_counts_in_a_jump_too() {
    let after = |left: u64| {
        let (mut growth, mut look) = grown(2300);
        assert_eq!(go(&mut growth, &mut look.clone(), 60, 2500, ByHand::Nothing), []);
        growth.wish = SERVED * MIB;
        (look.frame, look.draws) = (look.frame + 1000, look.draws + 1000 * 2500);
        (look.hidden, look.wired, look.left, look.warnings) = (true, CEILING * MIB, left * MIB, 1);
        let line = growth.look(&look, ByHand::Nothing);
        (growth.wish() / MIB, line.is_some_and(|line| line.contains("the system warned that memory is short")))
    };
    assert_eq!(after(1300), (2428, true));
    assert_eq!(after(1536), (SERVED, false));
}
