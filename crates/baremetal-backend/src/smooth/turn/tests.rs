use super::super::view::tests::camera;
use super::*;

/// A title as the phone runs it: a frame every `interval`, its picture `lead` later, the stick read
/// `read` before a frame is handed over, and a camera that turns by the stick, squared, for the
/// world's step.
struct Title {
    interval: f64,
    lead: f64,
    read: f64,
    /// Radians a second of the world at a full stick; 0: the camera does not listen.
    full: f64,
    /// What the camera turns by itself, radians a frame.
    own: f64,
}

const PHONE: Title = Title {
    interval: 0.215,
    lead: 0.32,
    read: 0.2,
    full: 1.6,
    own: 0.0,
};
const WORLD_STEP: f64 = 0.1;
const SHOWN: f64 = 1.0 / 30.0;

/// What a run shows: for each picture, when, the title's camera heading of the moment shown, the
/// turn it was shown with, and the heading the title ends at for the stick so far.
struct Run {
    shown: Vec<(f64, f64, f64)>,
    turn: Turn,
    /// The title's heading after its last frame, the number of its next, and the time.
    heading: f64,
    next: u64,
    now: f64,
}

impl Title {
    fn answer(&self, stick: f32) -> f64 {
        let s = f64::from(stick);
        let s = if s.abs() < 0.1 { 0.0 } else { s };
        -self.full * s * s.abs() * WORLD_STEP
    }

    /// Plays `seconds` with the stick's x at `stick(time)`.
    fn play(&self, late: Late, seconds: f64, stick: impl Fn(f64) -> f32) -> Run {
        let begin = Run {
            shown: Vec::new(),
            turn: Turn::new(late, WORLD_STEP),
            heading: 0.0,
            next: 0,
            now: 0.0,
        };
        self.play_on(begin, seconds, stick)
    }

    /// Plays on from where `run` ended.
    fn play_on(&self, run: Run, seconds: f64, stick: impl Fn(f64) -> f32) -> Run {
        let (mut turn, from, first) = (run.turn, run.now, run.next);
        let mut frames: Vec<(f64, f64)> = Vec::new();
        let mut heading = run.heading;
        let mut shown = Vec::new();
        let (mut next_frame, mut next_shown, mut number) = (from + 0.05, from + 0.01, first);
        let mut now = from;
        while now < from + seconds {
            now += 1.0 / 120.0;
            turn.stick(now, [stick(now), 0.0]);
            if now >= next_frame {
                heading += self.answer(stick(now - self.read)) + self.own;
                turn.frame(now, number, Some(camera([0.0; 3], heading as f32, 0.0)));
                frames.push((now, heading));
                number += 1;
                next_frame += self.interval;
            }
            if now >= next_shown {
                next_shown += SHOWN;
                // The newest picture there is, and the way to it from the one before.
                let Some(n) = frames.iter().rposition(|f| f.0 + self.lead <= now) else {
                    continue;
                };
                let came = frames[n].0 + self.lead;
                let ahead = (((now - came) / self.interval).min(1.0) - 1.0) as f32;
                let ahead = if n == 0 { 0.0 } else { ahead };
                let was = if n == 0 { frames[0].1 } else { frames[n - 1].1 };
                let camera = frames[n].1 + (frames[n].1 - was) * f64::from(ahead);
                let by = turn
                    .lead(now, first + n as u64, ahead)
                    .map_or(0.0, |l| l.by[0]);
                shown.push((now, camera, f64::from(by)));
            }
        }
        Run {
            shown,
            turn,
            heading,
            next: number,
            now,
        }
    }
}

/// Left and right in turns, as somebody who looks around.
fn looking(t: f64) -> f32 {
    (t * 1.3).sin() as f32 * 0.9
}

#[test]
fn the_words_of_the_switch() {
    assert_eq!(Late::parse("watch"), Some(Late::Watch));
    assert_eq!(Late::parse("turn"), Some(Late::Turn { share: SHARE }));
    assert_eq!(Late::parse("turn15"), Some(Late::Turn { share: 0.15 }));
    for bad in ["", "turn1", "turn60", "turnx", "late", "4"] {
        assert_eq!(Late::parse(bad), None, "{bad}");
    }
}

/// The rows read the title's picture where a camera turned that way sees it.
#[test]
fn a_turned_picture_reads_where_the_turned_camera_looks() {
    let seen = camera([3.0, -2.0, 1.5], 0.4, 0.1);
    let same = rows(&seen, [0.0; 2]);
    for uv in [[0.5, 0.5], [0.1, 0.9], [0.8, 0.2]] {
        let q = read_at(&same, uv).expect("in front");
        assert!((q[0] - uv[0]).abs() < 1e-5 && (q[1] - uv[1]).abs() < 1e-5);
    }
    // Turned left by 5 degrees: its middle is what the title's picture shows 5 degrees left of
    // its own.
    let by = 5.0f32.to_radians();
    let q = read_at(&rows(&seen, [by, 0.0]), [0.5, 0.5]).expect("in front");
    // Level with the middle only for a camera that is level; this one looks up a little.
    let level = camera([0.0; 3], 0.4, 0.0);
    let l = read_at(&rows(&level, [by, 0.0]), [0.5, 0.5]).expect("in front");
    let wide = level.tan_y * level.aspect;
    assert!(
        (l[0] - (0.5 - by.tan() / (2.0 * wide))).abs() < 1e-4,
        "{l:?}"
    );
    assert!((l[1] - 0.5).abs() < 1e-4, "{l:?}");
    assert!(q[0] < 0.5, "{q:?}");
    // And up: the middle reads higher in the picture (v smaller).
    let u = read_at(&rows(&level, [0.0, by]), [0.5, 0.5]).expect("in front");
    assert!(
        (u[1] - (0.5 - by.tan() / (2.0 * level.tan_y))).abs() < 1e-4,
        "{u:?}"
    );
    // The same against the camera itself: a far point, seen by both.
    let far = turned(&level, [by, 0.0]);
    assert!((angles(&far)[0] - angles(&level)[0] - by).abs() < 1e-5);
    assert!(far.is_sound());
    let high = turned(&level, [0.0, by]);
    assert!((angles(&high)[1] - by).abs() < 1e-5 && high.is_sound());
}

/// Round what the camera follows: that stays in its place, and what is far turns as before.
#[test]
fn round_the_player_what_is_followed_stays_and_what_is_far_turns() {
    let seen = camera([3.0, -2.0, 1.5], 0.4, 0.0);
    let (by, follow) = ([4.0f32.to_radians(), 0.0], 2.7);
    let round = rows_round(&seen, by, follow);
    // The player, in the middle of the picture and `follow` away, wherever the search begins.
    let player = read_round(&round, [0.5, 0.5], |_| 1.0 / follow).expect("in front");
    assert!(
        (player[0] - 0.5).abs() < 2e-3 && (player[1] - 0.5).abs() < 2e-3,
        "{player:?}"
    );
    // The sky.
    let far = read_round(&round, [0.3, 0.6], |_| 0.0).expect("in front");
    let plain = read_at(&rows(&seen, by), [0.3, 0.6]).expect("in front");
    assert!((far[0] - plain[0]).abs() < 1e-5 && (far[1] - plain[1]).abs() < 1e-5);
    // And against the cameras themselves: a point of the world, seen by both.
    let to = turned(&seen, by);
    let pivot = seen.point([0.5, 0.5], follow);
    let eye: [f32; 3] = std::array::from_fn(|i| pivot[i] + to.back[i] * follow);
    let to = View { eye, ..to };
    let point = seen.point([0.7, 0.4], 9.0);
    let (uv, distance) = to.project(point);
    let read = read_round(&round, uv, |_| 1.0 / distance).expect("in front");
    assert!(
        (read[0] - 0.7).abs() < 1e-3 && (read[1] - 0.4).abs() < 1e-3,
        "{read:?}"
    );
}

#[test]
fn beyond_the_edge_the_picture_is_mirrored_and_soft() {
    assert_eq!(taps([0.3, 0.7]).1, 1);
    let (places, count) = taps([1.08, 0.5]);
    assert_eq!(count, TAPS);
    // All inside the picture, around the mirror of the point, and spread.
    assert!(
        places
            .iter()
            .all(|p| (0.0..=1.0).contains(&p[0]) && p[1] == 0.5)
    );
    assert!((places[TAPS / 2][0] - 0.92).abs() < 1e-6);
    assert!(places[0][0] != places[TAPS - 1][0]);
    // At the edge itself the readings come together: no line where the strip begins.
    let (near, _) = taps([1.0005, 0.5]);
    assert!(near.iter().all(|p| (p[0] - 1.0).abs() < 1e-3));
    // What lies beyond is counted.
    let seen = camera([0.0; 3], 0.0, 0.0);
    assert_eq!(beyond(&rows(&seen, [0.0; 2])), 0.0);
    let share = beyond(&rows(&seen, [0.1, 0.0]));
    assert!((0.03..0.12).contains(&share), "{share}");
}

/// The rule is learned from the title's frames, with when the title reads the stick.
#[test]
fn the_stick_explains_the_camera_after_a_few_seconds_of_looking_around() {
    let run = PHONE.play(Late::Watch, 4.0, looking);
    let mut turn = run.turn;
    let said = turn.said();
    assert!(said.believed, "{said:?}");
    assert!(said.explains > 0.9, "{said:?}");
    assert!((said.read_before_ms - 200.0).abs() <= 100.0, "{said:?}");
    // 1.6 radians a second of the world, of which 0.1 s passes in a frame of 0.215 s.
    let real = (1.6f32 * 0.1 / 0.215).to_degrees();
    assert!(
        (said.full_deg_s - real).abs() < real * 0.2,
        "{said:?} {real}"
    );
    assert!(said.off_deg < 1.0, "{said:?}");
    // Watching turns nothing.
    assert_eq!(said.turned, 0);
    assert!(run.shown.iter().all(|s| s.2 == 0.0));
}

/// What all of this is for: the picture answers the stick at once, not when the title's does.
#[test]
fn the_picture_turns_with_the_stick_within_two_pictures() {
    let learned = PHONE.play(Late::Turn { share: SHARE }, 6.0, looking);
    // Rest, then a push to the right.
    let push = |t: f64| if t > 8.0 { 0.6 } else { 0.0 };
    let run = PHONE.play_on(learned, 4.0, push);
    let first = |moved: &dyn Fn(&(f64, f64, f64)) -> bool| {
        run.shown
            .iter()
            .find(|s| s.0 > 7.5 && moved(s))
            .map(|s| s.0 - 8.0)
    };
    let rest = run.shown.iter().rfind(|s| s.0 < 8.0).expect("pictures").1;
    let half_a_degree = 0.5f64.to_radians();
    let ours = first(&|s| (s.1 + s.2 - rest).abs() > half_a_degree).expect("it turns");
    let titles = first(&|s| (s.1 - rest).abs() > half_a_degree).expect("the title turns");
    // The stick is beyond the title's dead zone at once here, so: the next picture, or the one after.
    assert!(ours <= 2.0 * SHOWN + 0.005, "{ours}");
    assert!(titles > 0.4, "{titles}");
    // And the same way as the title will.
    let at = run.shown.iter().find(|s| s.0 > 8.2).expect("pictures");
    assert!(at.2 * (run.heading - rest) > 0.0, "{at:?}");
}

#[test]
fn a_turn_stays_within_its_share_of_the_picture() {
    for share in [0.05, SHARE, 0.2] {
        let hard = |t: f64| if (t * 0.4).fract() < 0.5 { 1.0 } else { -1.0 };
        let run = PHONE.play(Late::Turn { share }, 12.0, hard);
        let wide = 2.0 * f64::from(0.42f32 * 16.0 / 9.0).atan();
        let most = run.shown.iter().map(|s| s.2.abs()).fold(0.0, f64::max);
        assert!(most <= f64::from(share) * wide + 1e-6, "{share}: {most}");
        // And it is used: a full stick is far ahead of the title's pictures.
        assert!(most > 0.8 * f64::from(share) * wide, "{share}: {most}");
        let mut turn = run.turn;
        assert!(turn.said().beyond <= share + 0.07);
    }
}

/// A film pans, a car's camera swings by itself: with the stick at rest nothing is turned.
#[test]
fn a_camera_that_moves_by_itself_is_left_alone() {
    let learned = PHONE.play(Late::Turn { share: SHARE }, 6.0, looking);
    // The stick is let go of: what the looking around left is taken back.
    let rest = PHONE.play_on(learned, 2.0, |_| 0.0);
    assert!(rest.shown.iter().any(|s| s.2 != 0.0));
    assert!(rest.turn.believed());
    let film = Title { own: 0.05, ..PHONE };
    let run = film.play_on(rest, 5.0, |_| 0.0);
    // The rule still holds, the title's cameras are far ahead of its pictures, and nothing turns.
    assert!(run.turn.believed());
    assert!(run.shown.len() > 100 && run.shown.iter().all(|s| s.2 == 0.0));
}

/// The stick is moved in a film, or in a menu the title draws over its world: the camera does not
/// listen, and after a few frames the rule is not believed any more.
#[test]
fn a_camera_that_does_not_listen_ends_the_turning() {
    let learned = PHONE.play(Late::Turn { share: SHARE }, 6.0, looking);
    assert!(learned.turn.believed());
    let deaf = Title { full: 0.0, ..PHONE };
    let run = deaf.play_on(learned, 6.0, looking);
    assert!(!run.turn.believed());
    let last = run
        .shown
        .iter()
        .rposition(|s| s.2.abs() > 1e-3)
        .expect("it turned at first");
    let until = run.shown[last].0 - 6.0;
    assert!(until < 1.5, "{until}");
    // And when the camera listens again it is believed again.
    let run = PHONE.play_on(run, 6.0, looking);
    assert!(run.turn.believed());
}

/// Let go of the stick: the picture comes to rest where the title's camera will, not beyond it.
#[test]
fn the_picture_does_not_turn_past_where_the_title_ends() {
    let learned = PHONE.play(Late::Turn { share: SHARE }, 6.0, looking);
    let short = |t: f64| if (7.0..7.5).contains(&t) { 0.5 } else { 0.0 };
    let run = PHONE.play_on(learned, 5.0, short);
    let from = run.shown.iter().rfind(|s| s.0 < 7.0).expect("pictures").1;
    let way = run.heading - from;
    assert!(way.abs() > 2.0f64.to_radians(), "{way}");
    let past = run.shown.iter().filter(|s| s.0 > 7.0);
    let past = past
        .map(|s| (s.1 + s.2 - run.heading) * way.signum())
        .fold(f64::MIN, f64::max);
    // The title reads the stick five times a second: whether the push was in two of its frames or
    // in three cannot be foreseen. So within a frame's turn (2.3 degrees at this stick), not exactly.
    assert!(past < 1.5f64.to_radians(), "{}", past.to_degrees());
    // It ends there, with nothing left to turn by.
    let end = run.shown.last().expect("pictures");
    assert!(
        (end.1 - run.heading).abs() < 1e-6 && end.2.abs() < 1e-4,
        "{end:?}"
    );
}

/// What the rule got wrong is taken back slowly: the picture never jumps.
#[test]
fn a_wrong_forecast_is_eased_away() {
    let learned = PHONE.play(Late::Turn { share: SHARE }, 6.0, looking);
    // The title now turns three times as fast as it was learned to.
    let other = Title { full: 4.8, ..PHONE };
    let run = other.play_on(learned, 6.0, looking);
    let mut most = 0.0f64;
    for pair in run.shown.windows(2) {
        most = most.max((pair[1].2 - pair[0].2).abs());
    }
    // A full stick turns by 1.3 degrees between two pictures at the new speed.
    assert!(most < 2.5f64.to_radians(), "{}", most.to_degrees());
}

#[test]
fn off_and_before_anything_is_known_nothing_is_turned() {
    let mut off = Turn::new(Late::Off, WORLD_STEP);
    off.frame(0.0, 0, Some(camera([0.0; 3], 0.0, 0.0)));
    assert_eq!(off.lead(0.1, 0, 0.0), None);
    assert_eq!(off.said().pictures, 0);
    // No rule yet: the first frames of a run.
    let run = PHONE.play(Late::Turn { share: SHARE }, 1.0, looking);
    assert!(run.shown.iter().all(|s| s.2 == 0.0));
    // A picture whose frame has no camera.
    let mut turn = PHONE.play(Late::Turn { share: SHARE }, 6.0, looking).turn;
    turn.frame(6.1, 1000, None);
    turn.stick(6.1, [1.0, 0.0]);
    assert_eq!(turn.lead(6.2, 1000, 0.0), None);
}

/// While the title's next picture is late the one shown stands; it is drawn again only if the
/// stick has something to say.
#[test]
fn a_standing_picture_is_drawn_again_only_for_the_stick() {
    let run = PHONE.play(Late::Turn { share: SHARE }, 6.0, looking);
    let run = PHONE.play_on(run, 3.0, |_| 0.0);
    assert!(!run.turn.busy());
    let mut turn = run.turn;
    turn.stick(run.now, [0.5, 0.0]);
    assert!(turn.busy());
    // Let go: busy until the turn is back at none, then not.
    let run = PHONE.play_on(Run { turn, ..run }, 1.0, |_| 0.5);
    let run = PHONE.play_on(run, 0.2, |_| 0.0);
    assert!(run.turn.busy());
    let run = PHONE.play_on(run, 3.0, |_| 0.0);
    assert!(!run.turn.busy());
    // Watching, and before the rule is believed, nothing is drawn for it.
    let mut watch = PHONE.play(Late::Watch, 6.0, looking).turn;
    watch.stick(6.0, [0.5, 0.0]);
    assert!(!watch.busy());
    let mut new = Turn::new(Late::Turn { share: SHARE }, WORLD_STEP);
    new.stick(0.0, [0.5, 0.0]);
    assert!(!new.busy());
}

/// A stick that only changes is kept, and for no longer than is of use.
#[test]
fn the_stick_is_kept_while_it_is_of_use() {
    let mut turn = Turn::new(Late::Watch, WORLD_STEP);
    let at = |i: i32| f64::from(i) / 120.0;
    for i in 0..5000 {
        turn.stick(at(i), [0.25, 0.0]);
    }
    assert_eq!(turn.sticks.len(), 1);
    let (sums, most) = turn.over(40.0, 41.0);
    assert!((sums[0][0] - 0.25).abs() < 1e-9 && most == 0.25);
    for i in 5000..10_000 {
        turn.stick(at(i), [(i % 7) as f32 / 7.0, 0.0]);
    }
    assert!(turn.sticks.len() < 500, "{}", turn.sticks.len());
    // What stood before the oldest change kept is still known.
    assert!(turn.over(at(10_000) - 3.9, at(10_000)).1 > 0.8);
    turn.stick(100.0, [f32::NAN, 9.0]);
    assert_eq!(turn.sticks.back().expect("kept").1, [0.0, 1.0]);
}

/// With the stick out somebody looks behind, a film cuts, or the title draws without its own camera.
/// Its frame is known a third of a second before its picture: the pictures until then are not turned
/// towards it, and those of the new shot are turned as before.
#[test]
fn no_picture_is_turned_towards_another_shot() {
    let learned = PHONE.play(Late::Turn { share: SHARE }, 6.0, looking);
    let run = PHONE.play_on(learned, 2.0, |_| 0.0);
    let there = |x: f32, by: f32| Some(camera([x, 0.0, 0.0], run.heading as f32 + by, 0.0));
    for (name, other) in [
        ("behind", there(0.0, std::f32::consts::PI)),
        ("a film", there(20.0, 0.4)),
        ("a menu", None),
    ] {
        let mut turn = run.turn.clone();
        turn.stick(run.now, [0.3, 0.0]);
        // The most the pictures of frame `number` are turned by, in the 0.2 s from `from` on.
        let most = |turn: &mut Turn, from: f64, number: u64| {
            let times = (0..6).map(|i| run.now + from + 0.2 * f64::from(i) / 6.0);
            let turned = times.map(|t| {
                let lead = turn.lead(t, number, 0.0);
                lead.map_or(0.0, |l| l.by[0].abs())
            });
            turned.fold(0.0, f32::max).to_degrees()
        };
        let before = most(&mut turn, 0.0, run.next - 1);
        turn.frame(run.now + 0.2, run.next, other);
        let until = most(&mut turn, 0.2, run.next - 1);
        let last = most(&mut turn, 0.4, run.next - 1);
        assert!(before > 0.3, "{name}: {before}");
        assert!(
            until <= before && last < before * 0.5,
            "{name}: {before}, {until}, {last}"
        );
        // The new shot, once its picture is there.
        let after = most(&mut turn, 0.6, run.next);
        assert_eq!(after > 0.3, other.is_some(), "{name}: {after}");
    }
}

/// Watching says what the plain word would do: within the same limit.
#[test]
fn watching_counts_the_turn_the_word_would_make() {
    let hard = |t: f64| if (t * 0.4).fract() < 0.5 { 1.0 } else { -1.0 };
    let mut watch = PHONE.play(Late::Watch, 12.0, hard).turn;
    let mut turns = PHONE.play(Late::Turn { share: SHARE }, 12.0, hard).turn;
    let (watch, turns) = (watch.said(), turns.said());
    assert_eq!(
        (watch.most_deg, watch.mean_deg),
        (turns.most_deg, turns.mean_deg)
    );
    assert!(watch.turned == 0 && turns.turned > 0);
}

/// The device does not take the shader: nothing is asked of the presenter any more.
#[test]
fn when_nobody_can_turn_a_picture_all_is_as_without_it() {
    let mut turn = PHONE.play(Late::Turn { share: SHARE }, 6.0, looking).turn;
    turn.stick(6.0, [0.5, 0.0]);
    assert!(turn.busy());
    turn.stop();
    assert!(!turn.busy());
    assert_eq!(turn.lead(6.1, 20, 0.0), None);
}
