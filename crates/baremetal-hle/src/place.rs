//! `BAREMETAL_TRACE_PLACE=1`: where the title's camera is, and what its loading does, in the log, so that what a
//! player saw (a piece of the world gone, a fall through it, things that came late) has a place, a picture's
//! number and the state of the loading beside it.
//!
//! A thread of its own, at the bookkeeping class, looks four times a second. It reads the title's memory and
//! writes nothing:
//!
//! * the camera of the frame the title draws (`modules::camera`): its place every five seconds with the frame's
//!   number, and at once a line when it drops more than 2 m within a second, goes under z = -1 (the sea is at 0)
//!   or comes back over it; at most twelve of those lines in a minute. A cut to another camera drops too: the
//!   line says how far the camera went sideways meanwhile;
//! * the distance factors the title draws with and its story bit (`modules::title_values`, `distances`): a line
//!   when they change, with what stands in the title's data (ours where a value is held);
//! * whether the title has refused a hand-out for its streaming budget since its last frame, as a count of looks,
//!   and every five seconds the processor time its streaming thread got (`thread_class`). That thread never
//!   sleeps while the budget is full, so its share is then what the scheduler gave it.
//!
//! ```text
//! place: camera x=-1721.4 y=3890.2 z=1.9 frame=6400
//! place: the camera dropped 2.6 m in 750 ms to x=-1730.0 y=3902.5 z=-0.7, 14.9 m sideways, frames 6421 to 6424
//! place: the camera is under z=-1 (the sea is at 0): x=-1731.1 y=3904.0 z=-1.8 frame=6425
//! loading: the title's streaming thread had 412 ms of a processor in 5000 ms; the title refused a hand-out for its streaming budget at 3 of 20 looks
//! ```
//!
//! With the switch off no thread is made and nothing is read.

use std::collections::VecDeque;

/// Milliseconds between two looks, and between two lines of the place and of the loading.
#[cfg_attr(not(all(target_vendor = "apple", target_arch = "aarch64")), allow(dead_code))]
const LOOK_MS: u64 = 250;
const LINE_MS: u64 = 5_000;
/// A drop of the camera that is said: this many metres within this long.
const DROP_M: f32 = 2.0;
const DROP_WITHIN_MS: u64 = 1_000;
/// The look before this one counts for a drop up to this long, however long ago the second ended: the app may have
/// stood still between the two (a halt of 6.7 s came with the hole in the sea of 24 December 2026).
const LAST_LOOK_MS: u64 = 15_000;
/// Under this the camera is under the sea, whose level is 0.
const UNDER_Z: f32 = -1.0;
/// Lines about drops and the sea in a minute at the most.
const DROP_LINES: usize = 12;
const MINUTE_MS: u64 = 60_000;

/// At most so many lines in any minute.
#[derive(Debug)]
pub(crate) struct Limit {
    most: usize,
    /// When the lines of the last minute were said.
    said: VecDeque<u64>,
    /// Lines left unsaid since the last one said.
    unsaid: u64,
}

impl Limit {
    pub(crate) fn new(most: usize) -> Limit {
        Limit { most, said: VecDeque::new(), unsaid: 0 }
    }

    /// Whether another line may be said at `now_ms`, without counting it.
    pub(crate) fn open(&mut self, now_ms: u64) -> bool {
        while self.said.front().is_some_and(|&at| now_ms.saturating_sub(at) >= MINUTE_MS) {
            self.said.pop_front();
        }
        self.said.len() < self.most
    }

    /// A line is to be said at `now_ms`: what to put at its end, or `None` when the minute has had its lines
    /// (the line is then counted as unsaid, which the next one says).
    pub(crate) fn take(&mut self, now_ms: u64) -> Option<String> {
        if !self.open(now_ms) {
            self.unsaid += 1;
            return None;
        }
        self.said.push_back(now_ms);
        Some(match std::mem::take(&mut self.unsaid) {
            0 => String::new(),
            n => format!(" ({n} such lines before this one were not said: {} a minute at the most)", self.most),
        })
    }
}

/// One look at the camera.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Look {
    at_ms: u64,
    eye: [f32; 3],
    frame: u64,
}

/// What is known of the camera from the looks so far.
#[derive(Debug)]
struct Camera {
    /// The looks of the last second, oldest first, and always the last one there was; none from before a drop that
    /// was said.
    looks: VecDeque<Look>,
    /// When the last line of the place was said.
    lined_ms: Option<u64>,
    /// Since when the camera has been under the sea.
    under: Option<u64>,
    /// Looks that found no camera since the last line of the place.
    none: u32,
    limit: Limit,
}

impl Camera {
    fn new() -> Camera {
        Camera { looks: VecDeque::new(), lined_ms: None, under: None, none: 0, limit: Limit::new(DROP_LINES) }
    }

    /// A look at `now_ms`, in the title's frame `frame`: the camera's place (`None`: the title draws with none
    /// now, or its record changed while it was read). The lines that are due go to `lines`.
    fn look(&mut self, now_ms: u64, eye: Option<[f32; 3]>, frame: u64, lines: &mut Vec<String>) {
        if let Some(eye) = eye {
            let [x, y, z] = eye;
            let within = |looks: &VecDeque<Look>| if looks.len() == 1 { LAST_LOOK_MS } else { DROP_WITHIN_MS };
            while self.looks.front().is_some_and(|l| now_ms.saturating_sub(l.at_ms) > within(&self.looks)) {
                self.looks.pop_front();
            }
            let top = self.looks.iter().copied().max_by(|a, b| a.eye[2].total_cmp(&b.eye[2]));
            if let Some(top) = top.filter(|top| top.eye[2] - z > DROP_M) {
                let sideways = (x - top.eye[0]).hypot(y - top.eye[1]);
                if let Some(more) = self.limit.take(now_ms) {
                    lines.push(format!(
                        "place: the camera dropped {:.1} m in {} ms to x={x:.1} y={y:.1} z={z:.1}, {sideways:.1} m sideways, frames {} to {frame}{more}",
                        top.eye[2] - z,
                        now_ms - top.at_ms,
                        top.frame
                    ));
                }
                // The next drop counts from here.
                self.looks.clear();
            }
            self.looks.push_back(Look { at_ms: now_ms, eye, frame });
            match (self.under, z < UNDER_Z) {
                (None, true) => {
                    self.under = Some(now_ms);
                    if let Some(more) = self.limit.take(now_ms) {
                        lines.push(format!("place: the camera is under z={UNDER_Z} (the sea is at 0): x={x:.1} y={y:.1} z={z:.1} frame={frame}{more}"));
                    }
                }
                (Some(since), false) => {
                    self.under = None;
                    if let Some(more) = self.limit.take(now_ms) {
                        lines.push(format!(
                            "place: the camera is over z={UNDER_Z} again after {:.1} s: x={x:.1} y={y:.1} z={z:.1} frame={frame}{more}",
                            (now_ms - since) as f64 / 1e3
                        ));
                    }
                }
                _ => {}
            }
        } else {
            self.none += 1;
        }
        if self.lined_ms.is_none_or(|at| now_ms.saturating_sub(at) >= LINE_MS) {
            self.lined_ms = Some(now_ms);
            let none = std::mem::take(&mut self.none);
            lines.push(match eye {
                Some([x, y, z]) if none == 0 => format!("place: camera x={x:.1} y={y:.1} z={z:.1} frame={frame}"),
                Some([x, y, z]) => format!("place: camera x={x:.1} y={y:.1} z={z:.1} frame={frame} ({none} looks since the last line found none)"),
                None => format!("place: no camera at frame={frame} ({none} looks since the last line found none: a view that is no camera, or its record was being written)"),
            });
        }
    }
}

/// What the looks saw of the title's loading since the last line.
#[derive(Debug, Default)]
struct Loading {
    lined_ms: Option<u64>,
    /// The streaming thread's processor time at the last line, in ns.
    cpu_ns: Option<u64>,
    looks: u32,
    refused: u32,
}

impl Loading {
    /// A look at `now_ms`: whether the title has refused a hand-out for its streaming budget since its last frame
    /// (`None`: its image is not known). Every [`LINE_MS`] the line, with the processor time its streaming thread
    /// has used so far (`cpu_ns`, asked only then; `None`: the thread is not known).
    fn look(&mut self, now_ms: u64, refused: Option<bool>, cpu_ns: impl FnOnce() -> Option<u64>) -> Option<String> {
        let refused = refused?;
        self.looks += 1;
        self.refused += u32::from(refused);
        let Some(lined) = self.lined_ms else {
            // The first look only notes where the thread's time stands.
            (self.lined_ms, self.cpu_ns, self.looks, self.refused) = (Some(now_ms), cpu_ns(), 0, 0);
            return None;
        };
        let passed = now_ms.saturating_sub(lined);
        if passed < LINE_MS {
            return None;
        }
        let now = cpu_ns();
        let thread = match (std::mem::replace(&mut self.cpu_ns, now), now) {
            (Some(before), Some(now)) => {
                format!("the title's streaming thread had {} ms of a processor in {passed} ms", now.saturating_sub(before) / 1_000_000)
            }
            (None, Some(_)) => "the title's streaming thread is known from now on".to_owned(),
            (_, None) => "the title's streaming thread is not known (not started yet, ended, or another build)".to_owned(),
        };
        let (looks, refused) = (std::mem::take(&mut self.looks), std::mem::take(&mut self.refused));
        self.lined_ms = Some(now_ms);
        Some(format!("loading: {thread}; the title refused a hand-out for its streaming budget at {refused} of {looks} looks"))
    }
}

/// Starts the thread that looks, if the switch asks for it. Call it once the title's image is mapped; a second
/// call does nothing.
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub(crate) fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    if !baremetal_core::switches::TRACE_PLACE.on() {
        return;
    }
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("place".into()).spawn(|| {
            crate::thread_class::bookkeeping();
            watch();
        });
        match spawned {
            Ok(_) => tracing::info!(
                "place: the camera's place every {} s, its drops of more than {DROP_M} m in a second and under z={UNDER_Z}, the title's distance factors when they change, and its loading every {} s (BAREMETAL_TRACE_PLACE)",
                LINE_MS / 1000,
                LINE_MS / 1000
            ),
            Err(e) => tracing::warn!(error = %e, "place: no thread to look from"),
        }
    });
}

/// The looks, for as long as the title runs.
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
fn watch() {
    use crate::modules::{camera, stream_budget, title_values};
    let began = std::time::Instant::now();
    let (mut place, mut loading) = (Camera::new(), Loading::default());
    let mut distances = title_values::Distances::default();
    let mut lines = Vec::new();
    loop {
        std::thread::sleep(std::time::Duration::from_millis(LOOK_MS));
        // Not before the title's image is mapped: the camera's reader settles on the image it first finds.
        if stream_budget::image().is_none() {
            continue;
        }
        let now_ms = began.elapsed().as_millis() as u64;
        let frame = baremetal_gpu::frame::current();
        place.look(now_ms, camera::drawing().map(|view| view.eye), frame, &mut lines);
        lines.extend(title_values::distances_now().and_then(|now| distances.look(now_ms, now, frame)));
        let refused = stream_budget::figures().map(|(_, refused)| refused);
        lines.extend(loading.look(now_ms, refused, crate::thread_class::streaming_cpu_ns));
        for line in lines.drain(..) {
            tracing::info!("{line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lines of looks at `places`, one every 250 ms from `from_ms`, the frame going up by one each.
    fn looks(camera: &mut Camera, from_ms: u64, places: &[Option<[f32; 3]>]) -> Vec<String> {
        let mut lines = Vec::new();
        for (i, &eye) in places.iter().enumerate() {
            camera.look(from_ms + 250 * i as u64, eye, 100 + from_ms / 250 + i as u64, &mut lines);
        }
        lines
    }

    #[test]
    fn the_place_is_said_every_five_seconds_with_the_frame() {
        let mut camera = Camera::new();
        let at = Some([-1721.44, 3890.21, 1.94]);
        let lines = looks(&mut camera, 0, &[at; 41]);
        assert_eq!(
            lines,
            [
                "place: camera x=-1721.4 y=3890.2 z=1.9 frame=100",
                "place: camera x=-1721.4 y=3890.2 z=1.9 frame=120",
                "place: camera x=-1721.4 y=3890.2 z=1.9 frame=140",
            ]
        );
        // A view that is no camera, for a while: the line says so, and how many looks.
        let lines = looks(&mut camera, 10_250, &[None; 20]);
        assert_eq!(lines, ["place: no camera at frame=160 (20 looks since the last line found none: a view that is no camera, or its record was being written)"]);
        let mut gap = vec![None; 3];
        gap.extend([at; 17]);
        let lines = looks(&mut camera, 15_250, &gap);
        assert_eq!(lines, ["place: camera x=-1721.4 y=3890.2 z=1.9 frame=180 (3 looks since the last line found none)"]);
    }

    /// A drop of more than two metres within a second is said at once, with how far the camera went sideways
    /// and between which frames; a slower one is not, nor is a rise.
    #[test]
    fn a_drop_of_the_camera_is_said_at_once() {
        let mut camera = Camera::new();
        let z = |z: f32| Some([10.0, 20.0, z]);
        // The boat rocks, then the water is gone.
        let lines = looks(&mut camera, 250, &[z(2.0), z(2.2), z(1.9), z(2.1), z(1.2), z(0.1), z(-0.7), z(-2.5)]);
        assert_eq!(
            lines[1..],
            [
                "place: the camera dropped 2.1 m in 1000 ms to x=10.0 y=20.0 z=0.1, 0.0 m sideways, frames 102 to 106",
                "place: the camera dropped 2.6 m in 500 ms to x=10.0 y=20.0 z=-2.5, 0.0 m sideways, frames 106 to 108",
                "place: the camera is under z=-1 (the sea is at 0): x=10.0 y=20.0 z=-2.5 frame=108",
            ],
            "{lines:?}"
        );
        // It lies on the sea bed, then comes up: no drop, and a line when it is over the sea again.
        let lines = looks(&mut camera, 2_250, &[z(-2.5), z(-2.4), z(0.5), z(3.0)]);
        assert_eq!(lines, ["place: the camera is over z=-1 again after 0.8 s: x=10.0 y=20.0 z=0.5 frame=111"]);
        // Two metres in more than a second: a slope, not a drop.
        let mut camera = Camera::new();
        let slope: Vec<_> = (0..40).map(|i| z(50.0 - 0.45 * i as f32)).collect();
        assert_eq!(looks(&mut camera, 250, &slope).len(), 2, "only the lines of the place");
        // A cut to a camera elsewhere drops too: the line says how far away.
        let mut camera = Camera::new();
        let lines = looks(&mut camera, 250, &[Some([0.0, 0.0, 30.0]), Some([300.0, 400.0, 5.0])]);
        assert_eq!(lines[1], "place: the camera dropped 25.0 m in 250 ms to x=300.0 y=400.0 z=5.0, 500.0 m sideways, frames 101 to 102");
    }

    /// The app stood still while the camera fell (a halt, a long wait for a core): the look before the halt is the
    /// one the drop is told by, though it is more than a second old. One from long ago is not, as after a load.
    #[test]
    fn a_drop_over_a_halt_is_said() {
        let z = |z: f32| Some([10.0, 20.0, z]);
        let mut camera = Camera::new();
        looks(&mut camera, 250, &[z(1.5), z(1.6), z(1.4)]);
        let lines = looks(&mut camera, 750 + 6_650, &[z(-4.9)]);
        assert_eq!(lines[0], "place: the camera dropped 6.3 m in 6650 ms to x=10.0 y=20.0 z=-4.9, 0.0 m sideways, frames 103 to 129");
        assert!(lines[1].starts_with("place: the camera is under z=-1"), "{lines:?}");
        // A slope of under two metres between two looks far apart is none, nor is a place long after the last.
        let mut camera = Camera::new();
        looks(&mut camera, 250, &[z(30.0)]);
        assert_eq!(looks(&mut camera, 2_250, &[z(28.5)]).len(), 0);
        let lines = looks(&mut camera, 2_250 + LAST_LOOK_MS + 250, &[z(5.0)]);
        assert!(lines.iter().all(|l| !l.contains("dropped")), "{lines:?}");
    }

    /// A long fall says twelve lines in a minute and no more, and the first line after says how many were left
    /// out; the lines of the place go on.
    #[test]
    fn a_minute_has_twelve_lines_about_drops_at_the_most() {
        let mut camera = Camera::new();
        let fall: Vec<_> = (0..40).map(|i| Some([0.0, 0.0, 100.0 - 3.0 * i as f32])).collect();
        let lines = looks(&mut camera, 0, &fall);
        let drops = lines.iter().filter(|l| l.contains("dropped")).count();
        let sea = lines.iter().filter(|l| l.contains("under z=-1")).count();
        assert_eq!((drops, sea), (DROP_LINES, 0), "39 drops and the sea's line were due: {lines:?}");
        assert_eq!(lines.iter().filter(|l| l.starts_with("place: camera x=")).count(), 2);
        // A minute after the first of them the next may be said: it tells of those that were not.
        let lines = looks(&mut camera, 60_250, &[Some([0.0, 0.0, -17.0]), Some([0.0, 0.0, -20.0])]);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[1].starts_with("place: the camera dropped 3.0 m in 250 ms to x=0.0 y=0.0 z=-20.0"), "{lines:?}");
        assert!(lines[1].ends_with("(28 such lines before this one were not said: 12 a minute at the most)"), "{lines:?}");
    }

    #[test]
    fn a_limit_counts_a_minute() {
        let mut limit = Limit::new(2);
        assert_eq!(limit.take(1_000), Some(String::new()));
        assert_eq!(limit.take(2_000), Some(String::new()));
        assert!(!limit.open(60_999));
        assert_eq!(limit.take(60_999), None);
        assert_eq!(limit.take(61_000).as_deref(), Some(" (1 such lines before this one were not said: 2 a minute at the most)"));
        assert_eq!(limit.take(61_500), None);
        assert_eq!(limit.take(62_000).as_deref(), Some(" (1 such lines before this one were not said: 2 a minute at the most)"));
    }

    /// The loading's line: the streaming thread's processor time since the last line, and at how many looks the
    /// title had refused a hand-out.
    #[test]
    fn the_loading_line_has_the_streaming_threads_time_and_the_refusals() {
        let mut loading = Loading::default();
        let asked = std::cell::Cell::new(0);
        let cpu = |ns: u64| {
            let asked = &asked;
            move || {
                asked.set(asked.get() + 1);
                Some(ns)
            }
        };
        assert_eq!(loading.look(0, None, cpu(0)), None, "the title's image is not known yet");
        assert_eq!((loading.look(250, Some(true), cpu(1_000_000_000)), asked.get()), (None, 1), "the first look notes the time");
        for i in 2..21 {
            assert_eq!(loading.look(250 * i, Some(i % 4 == 0), cpu(u64::MAX)), None);
        }
        assert_eq!(asked.get(), 1, "the thread's time is asked for a line only");
        assert_eq!(
            loading.look(5_250, Some(false), cpu(1_412_600_000)).as_deref(),
            Some("loading: the title's streaming thread had 412 ms of a processor in 5000 ms; the title refused a hand-out for its streaming budget at 5 of 20 looks")
        );
        for i in 22..41 {
            assert_eq!(loading.look(250 * i, Some(false), cpu(0)), None);
        }
        assert_eq!(
            loading.look(10_250, Some(false), || None).as_deref(),
            Some("loading: the title's streaming thread is not known (not started yet, ended, or another build); the title refused a hand-out for its streaming budget at 0 of 20 looks")
        );
        for i in 42..61 {
            loading.look(250 * i, Some(false), || None);
        }
        assert_eq!(
            loading.look(15_250, Some(false), cpu(7)).as_deref(),
            Some("loading: the title's streaming thread is known from now on; the title refused a hand-out for its streaming budget at 0 of 20 looks")
        );
    }
}
