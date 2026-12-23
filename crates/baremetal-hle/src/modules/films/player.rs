//! Pictures of one playing film, decoded a little ahead on a thread of its own.
//!
//! The title asks for the picture of a frame when it wants to show it ([`Player::show`]); the thread keeps the next
//! few decoded and rests. A frame that is not the next one is a jump: the thread starts again at the key frame before
//! it and drops what lies between. Behind the last frame it goes on with the first, so a film that is played in a
//! loop has no gap.
//!
//! Nothing here can stop the title: it waits for a picture no longer than [`Patience`] says, and shows the last one
//! again if there is none. A decoder that fails is made anew, from the key frame on (iOS takes its video hardware
//! away from an app in the background); one that fails for good leaves the last picture up.

use super::pack::{Clip, FilmPack, Stream};
use super::picture::Raw;
use baremetal_core::autorelease::drained;
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A decoded picture. The decoder's memory is held while this lives.
pub trait Picture: Send {
    /// Runs `with` on the samples; an error if they cannot be reached.
    fn look(&self, with: &mut dyn FnMut(&Raw<'_>)) -> Result<(), String>;
}

/// A video decoder for one stream: units go in, pictures come out in the same order, one each.
pub trait Decoder: Send {
    fn decode(&mut self, unit: &[u8]) -> Result<(), String>;
    /// The next picture that is done; `None` if it needs more units first.
    fn picture(&mut self) -> Result<Option<Box<dyn Picture>>, String>;
}

/// Makes a decoder for a stream.
pub type Make = dyn Fn(&Stream) -> Result<Box<dyn Decoder>, String> + Send + Sync;

/// A frame's picture, and its matte if the film has one.
pub struct Shown {
    pub colour: Box<dyn Picture>,
    pub matte: Option<Box<dyn Picture>>,
}

/// Pictures decoded ahead.
const AHEAD: usize = 3;
/// A frame at most this far ahead of the next picture is played up to rather than jumped to.
/// (The tests' clips are ten frames long.)
const NEAR: u32 = if cfg!(test) { 3 } else { 48 };
/// Failures in a row, with no picture for the title between them, after which a film is given up; the same for one
/// that is only tried; and the longest pause between two tries.
const TRIES: u32 = 40;
const TRIES_FIRST: u32 = 2;
const LONGEST_PAUSE: Duration = Duration::from_millis(500);

/// How long the title waits for a picture: the first one of a clip, before the clip is left to the title's library;
/// one that is due; one behind a jump or at the start; and one after a picture that did not come in time, so that a
/// film whose decoder has stopped does not hold the title up.
#[derive(Clone, Copy, Debug)]
pub struct Patience {
    pub first: Duration,
    pub due: Duration,
    pub jump: Duration,
    pub late: Duration,
}

impl Default for Patience {
    fn default() -> Self {
        Patience { first: Duration::from_millis(1500), due: Duration::from_millis(250), jump: Duration::from_millis(1200), late: Duration::from_millis(20) }
    }
}

#[derive(Default)]
struct State {
    /// Decoded and not yet asked for, in the order they are shown.
    ready: VecDeque<(u32, Shown)>,
    /// The next picture that goes into `ready`.
    next: u32,
    /// The thread is to go on with this frame.
    jump: Option<u32>,
    stop: bool,
    failed: Option<String>,
    /// Pictures decoded, and decoders made anew.
    decoded: u64,
    again: u32,
}

struct Shared {
    state: Mutex<State>,
    news: Condvar,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// What a film did, for the log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub decoded: u64,
    pub again: u32,
}

pub struct Player {
    shared: Arc<Shared>,
    frames: u32,
    /// No picture has come since the start or a jump.
    fresh: bool,
    /// The last picture that was asked for did not come in time.
    late: bool,
}

impl Player {
    /// Begins with the first frame. `trial`: a film of which it is not known whether it plays.
    pub fn start(pack: Arc<FilmPack>, clip: Clip, make: Arc<Make>, trial: bool) -> Result<Player, String> {
        let shared = Arc::new(Shared { state: Mutex::default(), news: Condvar::new() });
        let frames = clip.frames;
        let theirs = shared.clone();
        std::thread::Builder::new()
            .name(format!("film {}x{}", clip.width, clip.height))
            .stack_size(1 << 20)
            .spawn(move || {
                super::thread_starts();
                let mut work = Work { shared: theirs, pack, clip, make, unit: Vec::new(), trial };
                if let Err(e) = work.run() {
                    work.shared.state().failed = Some(e);
                }
                work.shared.news.notify_all();
            })
            .map_err(|e| e.to_string())?;
        Ok(Player { shared, frames, fresh: true, late: false })
    }

    /// Waits for the first few pictures: whether this film plays at all. `good` is asked about the samples of one of
    /// them.
    pub fn works(
        &self,
        longest: Duration,
        checked: u32,
        good: impl FnOnce(&Shown) -> Result<(), String>,
    ) -> Result<(), String> {
        let until = Instant::now() + longest;
        let mut state = self.shared.state();
        loop {
            if state.ready.len() >= AHEAD {
                let shown = state.ready.iter().find(|r| r.0 == checked);
                return good(&shown.ok_or("the pictures are out of order")?.1);
            }
            if let Some(e) = &state.failed {
                return Err(e.clone());
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!("{} pictures came in time", state.ready.len()));
            }
            state = self.shared.news.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// How far `to` is ahead of `from` in a film that goes on with its first frame after the last.
    fn ahead(&self, from: u32, to: u32) -> u32 {
        (to + self.frames - from) % self.frames
    }

    /// The picture of `frame` (from 0). `None`: it is not there in time, or never will be. The caller gets each
    /// picture once.
    pub fn show(&mut self, frame: u32, patience: Patience) -> Option<Shown> {
        let frame = frame % self.frames;
        let mut state = self.shared.state();
        // where the thread goes on: pictures up to a little ahead of that come by themselves
        let coming = state.jump.or(state.ready.front().map(|r| r.0)).unwrap_or(state.next);
        if self.ahead(coming, frame) > NEAR {
            state.ready.clear();
            state.jump = Some(frame);
            self.fresh = true;
        }
        let until = Instant::now()
            + match (self.fresh, self.late) {
                (_, true) => patience.late,
                (true, _) => patience.jump,
                _ => patience.due,
            };
        loop {
            let old = state.ready.iter().take_while(|r| r.0 != frame).count();
            if state.ready.drain(..old).count() > 0 {
                self.shared.news.notify_all();
            }
            if let Some((_, shown)) = state.ready.pop_front() {
                self.shared.news.notify_all();
                (self.fresh, self.late) = (false, false);
                return Some(shown);
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() || state.failed.is_some() {
                self.late = true;
                return None;
            }
            self.shared.news.notify_all();
            state = self.shared.news.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    pub fn failed(&self) -> Option<String> {
        self.shared.state().failed.clone()
    }

    pub fn counts(&self) -> Counts {
        let state = self.shared.state();
        Counts { decoded: state.decoded, again: state.again }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let mut state = self.shared.state();
        state.stop = true;
        state.ready.clear();
        drop(state);
        self.shared.news.notify_all();
    }
}

/// The thread's side.
struct Work {
    shared: Arc<Shared>,
    pack: Arc<FilmPack>,
    clip: Clip,
    make: Arc<Make>,
    unit: Vec<u8>,
    /// The film is being tried: somebody waits to hear whether it plays at all.
    trial: bool,
}

/// One stream being decoded.
struct Lane {
    stream: Stream,
    decoder: Box<dyn Decoder>,
    /// The next unit to go in.
    unit: usize,
}

impl Lane {
    fn next(&mut self, pack: &FilmPack, unit: &mut Vec<u8>) -> Result<Box<dyn Picture>, String> {
        // (a decoder may take a few units before it gives the first picture)
        for _ in 0..64 {
            if let Some(picture) = self.decoder.picture()? {
                return Ok(picture);
            }
            pack.unit(&self.stream.units[self.unit], unit)?;
            self.decoder.decode(unit)?;
            self.unit = (self.unit + 1) % self.stream.units.len();
        }
        self.decoder.picture()?.ok_or("the decoder gives no pictures".into())
    }

    fn key_before(&self, frame: u32) -> usize {
        self.stream.units[..=frame as usize].iter().rposition(|u| u.key).unwrap_or(0)
    }
}

impl Work {
    fn lanes(&self) -> Result<Vec<Lane>, String> {
        [false, true][..1 + usize::from(self.clip.has_matte())]
            .iter()
            .map(|&matte| {
                let stream = self.pack.stream(&self.clip, matte)?;
                Ok(Lane { decoder: (self.make)(&stream)?, stream, unit: 0 })
            })
            .collect()
    }

    /// The last frame up to `frame` where all lanes have a key frame.
    fn key(lanes: &[Lane], frame: u32) -> u32 {
        let mut at = frame;
        loop {
            let key = lanes.iter().map(|l| l.key_before(at)).min().unwrap_or(0) as u32;
            if key == at || key == 0 {
                return key;
            }
            at = key;
        }
    }

    /// Starts the lanes at the key frame of `frame`; which one that is.
    fn restart(&self, lanes: &mut [Lane], frame: u32) -> Result<u32, String> {
        let at = Self::key(lanes, frame);
        for lane in lanes {
            lane.decoder = (self.make)(&lane.stream)?;
            lane.unit = at as usize;
        }
        Ok(at)
    }

    fn run(&mut self) -> Result<(), String> {
        let mut lanes = Vec::new();
        // the frame the next picture out of the lanes is of, and the first that is of use
        let (mut at, mut useful) = (0, 0);
        let mut tries = 0;
        let mut anew = true;
        loop {
            {
                let mut state = self.shared.state();
                loop {
                    if state.stop {
                        return Ok(());
                    }
                    if state.jump.is_some() || state.ready.len() < AHEAD {
                        break;
                    }
                    state = self.shared.news.wait(state).unwrap_or_else(|e| e.into_inner());
                }
                if let Some(frame) = state.jump.take() {
                    state.ready.clear();
                    state.next = frame;
                    useful = frame;
                    // Lanes that are between that frame and its key frame go on: beginning again would only repeat
                    // what they have done. (A film that has fallen behind asks for one jump after the other.)
                    anew |= lanes.is_empty() || at > frame || at < Self::key(&lanes, frame);
                }
            }
            // One picture, a decoder made for it and what the system's decoder leaves behind.
            match drained(|| self.step(&mut lanes, &mut anew, &mut at, useful)) {
                Ok(None) => {}
                Ok(Some((frame, shown))) => {
                    at = (frame + 1) % self.clip.frames;
                    let mut state = self.shared.state();
                    state.decoded += 1;
                    if frame == useful {
                        tries = 0;
                        self.trial = false;
                        useful = at;
                        // (asked for another meanwhile: it is not that one)
                        if state.jump.is_none() {
                            state.ready.push_back((frame, shown));
                            state.next = at;
                            drop(state);
                            self.shared.news.notify_all();
                        }
                    }
                }
                Err(e) => {
                    tries += 1;
                    let last = if self.trial { TRIES_FIRST } else { TRIES };
                    if tries >= last {
                        return Err(e);
                    }
                    anew = true;
                    let pause = Duration::from_millis(10 << tries.min(6)).min(LONGEST_PAUSE);
                    let mut state = self.shared.state();
                    state.again += 1;
                    if tries == 1 {
                        tracing::warn!("films: a decoder failed and is made anew: {e}");
                    }
                    let until = Instant::now() + pause;
                    while !state.stop {
                        let left = until.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            break;
                        }
                        state = self.shared.news.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner()).0;
                    }
                }
            }
        }
    }

    /// Decodes one frame.
    fn step(
        &mut self,
        lanes: &mut Vec<Lane>,
        anew: &mut bool,
        at: &mut u32,
        useful: u32,
    ) -> Result<Option<(u32, Shown)>, String> {
        if lanes.is_empty() {
            *lanes = self.lanes()?;
            *at = 0;
            *anew = useful != 0;
        }
        if *anew {
            *at = self.restart(lanes, useful)?;
            *anew = false;
            return Ok(None);
        }
        let mut pictures = Vec::with_capacity(2);
        for lane in lanes {
            pictures.push(lane.next(&self.pack, &mut self.unit)?);
        }
        let matte = if pictures.len() > 1 { pictures.pop() } else { None };
        let colour = pictures.pop().ok_or("a film without a stream")?;
        Ok(Some((*at, Shown { colour, matte })))
    }
}
