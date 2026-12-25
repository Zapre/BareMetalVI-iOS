//! Work that takes long: how far it is, how long it will take, and how it is paused and stopped.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::lock;
use crate::trouble::Halt;

/// How far back the speed is measured.
const LOOK_BACK: Duration = Duration::from_secs(30);
/// Before this much was measured nothing is said about the time.
const ENOUGH: Duration = Duration::from_secs(5);

/// What the program is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Makes two files of the many graphics programs.
    Pack,
    /// Reads the files and copies them.
    Copy,
    /// Reads back what was copied.
    Check,
}

/// How far the work is.
#[derive(Clone, Debug, PartialEq)]
pub struct Progress {
    pub step: Step,
    /// The file it is at, by its place in the app.
    pub file: String,
    /// Of this step, in bytes.
    pub done: u64,
    pub of: u64,
    /// Bytes a second, over the last half minute.
    pub speed: u64,
    /// Seconds to go until all steps are done, once that can be said.
    pub left: Option<u64>,
    pub paused: bool,
}

struct Stage {
    step: Step,
    of: u64,
    done: u64,
}

#[derive(Default)]
struct Meter {
    stages: Vec<Stage>,
    now: usize,
    file: String,
    /// What was really moved in this step, for the speed: bytes that were there already are done, but not moved.
    moved: u64,
    seen: VecDeque<(Instant, u64)>,
}

/// What the work and the window share.
#[derive(Default)]
pub struct Control {
    stopped: AtomicBool,
    skipped: AtomicBool,
    paused: Mutex<bool>,
    turned: Condvar,
    meter: Mutex<Meter>,
}

impl Control {
    /// To be asked before every piece: waits while the work is paused, and ends it when it was stopped.
    pub fn go(&self) -> Result<(), Halt> {
        if self.stopped.load(Relaxed) {
            return Err(Halt::Stopped);
        }
        let mut paused = lock(&self.paused);
        while *paused && !self.stopped.load(Relaxed) {
            paused = self
                .turned
                .wait(paused)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        if self.stopped.load(Relaxed) {
            return Err(Halt::Stopped);
        }
        Ok(())
    }

    pub fn stop(&self) {
        self.stopped.store(true, Relaxed);
        drop(lock(&self.paused));
        self.turned.notify_all();
    }

    /// Ends the check, and only that: what is copied counts as it is.
    pub fn skip(&self) {
        let checking = self.progress().is_some_and(|p| p.step == Step::Check);
        if checking {
            self.skipped.store(true, Relaxed);
            self.stop();
        }
    }

    pub fn was_skipped(&self) -> bool {
        self.skipped.load(Relaxed)
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Relaxed)
    }

    /// Neither paused nor stopped.
    pub fn runs(&self) -> bool {
        !self.is_stopped() && !*lock(&self.paused)
    }

    pub fn pause(&self, on: bool) {
        *lock(&self.paused) = on;
        self.turned.notify_all();
        // The time of a pause says nothing about the speed.
        lock(&self.meter).restart();
    }

    /// Waits up to `time`, less if the work is stopped.
    pub fn wait(&self, time: Duration) -> Result<(), Halt> {
        let end = Instant::now() + time;
        while !self.is_stopped() {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(Duration::from_millis(100)));
        }
        Err(Halt::Stopped)
    }

    /// What there is to do, step by step, in bytes.
    pub fn begin(&self, steps: &[(Step, u64)]) {
        let mut meter = lock(&self.meter);
        *meter = Meter {
            stages: steps
                .iter()
                .map(|&(step, of)| Stage { step, of, done: 0 })
                .collect(),
            ..Meter::default()
        };
        meter.restart();
    }

    /// The next step begins; what is left of the one before counts as done.
    pub fn next(&self) {
        let mut meter = lock(&self.meter);
        let now = meter.now;
        if let Some(stage) = meter.stages.get_mut(now) {
            stage.done = stage.of;
        }
        if now + 1 < meter.stages.len() {
            meter.now += 1;
        }
        meter.moved = 0;
        meter.seen.clear();
        meter.restart();
    }

    /// This step and those after it have other work than was thought.
    pub fn of(&self, of: u64) {
        let mut meter = lock(&self.meter);
        let now = meter.now;
        for stage in meter.stages.iter_mut().skip(now) {
            stage.of = of;
        }
    }

    /// The step at hand begins once more.
    pub fn over_again(&self) {
        let mut meter = lock(&self.meter);
        let now = meter.now;
        if let Some(stage) = meter.stages.get_mut(now) {
            stage.done = 0;
        }
        meter.restart();
    }

    pub fn at(&self, file: &str) {
        let mut meter = lock(&self.meter);
        if meter.file != file {
            meter.file = file.to_owned();
        }
    }

    /// Bytes that were read, written or sent just now.
    pub fn moved(&self, bytes: u64) {
        let mut meter = lock(&self.meter);
        meter.moved += bytes;
        meter.add(bytes);
        let (now, moved) = (Instant::now(), meter.moved);
        if meter
            .seen
            .back()
            .is_none_or(|(at, _)| now - *at > Duration::from_millis(250))
        {
            meter.seen.push_back((now, moved));
        }
        while meter.seen.len() > 2 && now - meter.seen[1].0 > LOOK_BACK {
            meter.seen.pop_front();
        }
    }

    /// Bytes that need not be done again.
    pub fn there(&self, bytes: u64) {
        lock(&self.meter).add(bytes);
    }

    /// Bytes that have to be done once more.
    pub fn again(&self, bytes: u64) {
        let mut meter = lock(&self.meter);
        let now = meter.now;
        if let Some(stage) = meter.stages.get_mut(now) {
            stage.done = stage.done.saturating_sub(bytes);
        }
    }

    /// What this step really moved.
    #[cfg(test)]
    pub fn moved_so_far(&self) -> u64 {
        lock(&self.meter).moved
    }

    pub fn progress(&self) -> Option<Progress> {
        let paused = *lock(&self.paused);
        let meter = lock(&self.meter);
        let stage = meter.stages.get(meter.now)?;
        let (since, before) = meter.seen.front().copied()?;
        let measured = since.elapsed();
        let speed = (meter.moved - before) as f64 / measured.as_secs_f64().max(0.001);
        let sum = |f: fn(&Stage) -> u64| meter.stages.iter().map(f).sum::<u64>();
        // A set that is copied and then compared is not twice as large: each step counts by itself.
        let (done, of) = (stage.done, stage.of);
        let to_do = sum(|s| s.of) - sum(|s| s.done);
        // A later step is taken to be as fast as this one until it has begun. Only packing says nothing about what
        // comes after it.
        let known = !paused
            && measured >= ENOUGH
            && speed > 50_000.0
            && to_do > 0
            && stage.step != Step::Pack;
        Some(Progress {
            step: stage.step,
            file: meter.file.clone(),
            done,
            of,
            speed: if paused { 0 } else { speed as u64 },
            left: known.then(|| (to_do as f64 / speed).ceil() as u64),
            paused,
        })
    }
}

impl Meter {
    fn add(&mut self, bytes: u64) {
        let now = self.now;
        if let Some(stage) = self.stages.get_mut(now) {
            stage.done = (stage.done + bytes).min(stage.of);
        }
    }

    fn restart(&mut self) {
        self.seen.clear();
        self.seen.push_back((Instant::now(), self.moved));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_step_counts_by_itself() {
        let control = Control::default();
        control.begin(&[(Step::Copy, 100), (Step::Check, 100)]);
        control.at("bootpack/levels.rpf.gpk");
        control.moved(30);
        control.there(20);
        let now = control.progress().unwrap();
        assert_eq!((now.done, now.of, now.step), (50, 100, Step::Copy));
        assert_eq!(now.left, None, "nothing was measured yet");
        control.next();
        control.moved(10);
        let now = control.progress().unwrap();
        assert_eq!((now.done, now.of, now.step), (10, 100, Step::Check));
        control.again(10);
        assert_eq!(control.progress().unwrap().done, 0);
        // Never more than all of it.
        control.there(1000);
        assert_eq!(control.progress().unwrap().done, 100);
    }

    #[test]
    fn only_a_check_can_be_skipped() {
        let control = Control::default();
        control.begin(&[(Step::Pack, 10), (Step::Copy, 100), (Step::Check, 100)]);
        control.next();
        control.of(80);
        control.moved(80);
        control.skip();
        assert_eq!((control.go(), control.was_skipped()), (Ok(()), false));
        control.next();
        control.moved(5);
        assert_eq!(control.progress().map(|p| (p.done, p.of)), Some((5, 80)));
        control.over_again();
        assert_eq!(control.progress().unwrap().done, 0);
        control.skip();
        assert_eq!(
            (control.go(), control.was_skipped()),
            (Err(Halt::Stopped), true)
        );
    }

    #[test]
    fn a_pause_holds_the_work_and_a_stop_ends_it() {
        let control = Control::default();
        assert_eq!(control.go(), Ok(()));
        control.pause(true);
        std::thread::scope(|scope| {
            let work = scope.spawn(|| control.go());
            std::thread::sleep(Duration::from_millis(60));
            assert!(!work.is_finished());
            control.pause(false);
            assert_eq!(work.join().unwrap(), Ok(()));
            control.pause(true);
            let work = scope.spawn(|| control.go());
            std::thread::sleep(Duration::from_millis(30));
            control.stop();
            assert_eq!(work.join().unwrap(), Err(Halt::Stopped));
        });
        assert_eq!(control.go(), Err(Halt::Stopped));
    }
}
