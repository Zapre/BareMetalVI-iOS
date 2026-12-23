//! The title's films from converted files, decoded by the phone's video hardware (`BAREMETAL_FILMS`).
//!
//! The title plays its films with a library of its own (`Bink2Scarlett.dll`), which decodes them in lifted code on
//! the processor. With `<BAREMETAL_GPK_DIR>/films/films.bin` there ([`pack`], made on the PC), a clip that is in it
//! is played like this:
//!
//! - The library stays. What it reads of the clip is a "sound clip" in its place ([`Films::read`], from `ReadFile`):
//!   the clip's own header, frame table and sound, without the pictures. The library is told to leave the video off,
//!   as its `BinkSetVideoOnOff` does. So the clock, the sound, pauses, jumps, loops and every number the title reads
//!   from its handle are the library's work, as before.
//! - When the title has had a frame done, the picture of that frame is written into the buffers it registered
//!   ([`Films::do_frame`]), in the form the library would have written ([`picture`]). It comes from a decoder that is
//!   a few pictures ahead on a thread of its own ([`player`], [`video_toolbox`]).
//!
//! A clip is played this way only if its first pictures have been decoded before the library reads the first byte of
//! it, and the samples of one of them are exactly those the PC got. Every other clip is the library's as before, and what is decided for a clip holds until the app ends. A
//! picture that fails later leaves the last one up while sound and time go on; the title never waits longer than
//! [`player::Patience`] says.
//!
//! Nothing in here knows whose code the library is: the tests on the PC run the original one (`tools/film-check`).

pub mod pack;
pub mod picture;
pub mod player;
#[cfg(target_vendor = "apple")]
pub mod video_toolbox;

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
mod host;
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub(crate) use host::watch;

use pack::{Clip, FilmPack};
use picture::{Converter, Plane};
use player::{Make, Player, Shown};
use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// A player made ahead and not used for this long is let go.
const SPARE: Duration = Duration::from_secs(10);

/// The library's handle (`HBINK`), as far as it is used here: places of 32-bit numbers, but for the two pointers.
mod handle {
    pub const WIDTH: usize = 0x00;
    pub const HEIGHT: usize = 0x04;
    pub const FRAMES: usize = 0x08;
    /// The frame that was done last, from 1.
    pub const LAST_FRAME: usize = 0x10;
    pub const VIDEO_ON: usize = 0x44;
    pub const BUFFERS: usize = 0xb0;
    /// 64 bits a frame: its place in the clip, and in the lowest bit whether it is a key frame.
    pub const TABLE: usize = 0x1c8;
}

/// `BINKFRAMEBUFFERS`.
mod buffers {
    pub const TOTAL: usize = 0x00;
    pub const LUMA: usize = 0x04;
    pub const CHROMA: usize = 0x0c;
    /// Which of the buffers the last frame is in.
    pub const CURRENT: usize = 0x14;
    pub const FRAMES: usize = 0x18;
    pub const FRAME: usize = 0x50;
    /// Address (64 bits), whether it is wanted, bytes a row.
    pub const PLANE: usize = 0x10;
    pub const PITCH: usize = 0x0c;
}

/// The planes of a frame, in the library's order.
const Y: usize = 0;
const RED: usize = 1;
const BLUE: usize = 2;
const MATTE: usize = 3;

/// The library's functions, and how they are called: lifted code on the phone, its own on the PC.
#[derive(Clone, Copy)]
pub struct Library {
    pub call: unsafe fn(usize, &[u64]) -> u64,
    pub open: usize,
    pub close: usize,
    pub do_frame: usize,
    pub do_async: usize,
    pub wait_async: usize,
}

/// What `BAREMETAL_FILMS` asks for: nothing, or films, and whether any samples will do.
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
fn asked(value: Option<&str>) -> Option<bool> {
    match value?.trim().to_ascii_lowercase().as_str() {
        "1" | "on" => Some(false),
        "any" => Some(true),
        _ => None,
    }
}

/// The same where the packs hold no other form of these clips (`films.alone`): on, unless somebody has switched it
/// off by name. A lost settings file must not leave the title with zeros to play.
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
fn wanted(value: Option<&str>, alone: bool) -> Option<bool> {
    match value.map(str::trim) {
        None | Some("") if alone => Some(false),
        value => asked(value),
    }
}

/// What is decided for a clip.
const OPEN: u8 = 0;
const OURS: u8 = 1;
const THEIRS: u8 = 2;

/// A film the title has open.
struct Film {
    clip: usize,
    player: Option<Player>,
    /// Made for the size of the buffers it registered.
    converter: Option<((usize, usize), Converter)>,
    /// The last picture shown, and its frame.
    last: Option<(u32, Shown)>,
    /// The buffer and the library's number of the frame that was written last.
    written: Option<(u32, u32)>,
    done: Done,
}

/// What became of a film, for the log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Done {
    pub shown: u32,
    /// Frames for which the picture was not there: the last one was shown again.
    pub late: u32,
    /// The time in `do_frame` waiting for pictures and writing them, and the longest single wait.
    pub waited: Duration,
    pub longest: Duration,
    pub written: Duration,
}

pub struct Films {
    pub pack: Arc<FilmPack>,
    library: Library,
    make: Arc<Make>,
    /// How long the title waits for pictures.
    pub patience: player::Patience,
    /// Clips whose samples are not the exact ones are played all the same (`BAREMETAL_FILMS=any`, to look at them).
    pub any_samples: bool,
    /// The title's own form of these clips is not on the device any more: one that does not play stays dark, with its
    /// sound, because the library could not read it either.
    pub alone: bool,
    /// Tells the graphics side of bytes that were written.
    wrote: fn(usize, usize),
    choice: Vec<AtomicU8>,
    choosing: Mutex<()>,
    /// A clip by width, height, frames and the place of its second frame.
    known: HashMap<[u32; 4], usize>,
    /// A player that has begun, for the clip the title opens next.
    spare: Mutex<Option<(usize, Player, Instant)>>,
    films: Mutex<HashMap<usize, Arc<Mutex<Film>>>>,
    any: AtomicBool,
}

/// Whether a picture's samples are what every decoder must make of the clip: then nothing between the film file and
/// here has gone wrong, a change of range or format by the system included.
fn exact(clip: &Clip, shown: &Shown) -> Result<(), String> {
    let pictures = [Some(&shown.colour), shown.matte.as_ref()];
    for ((picture, want), name) in pictures.into_iter().zip(clip.samples).zip(["picture", "matte"]) {
        let Some(picture) = picture else { continue };
        let mut got = 0;
        picture.look(&mut |raw| got = raw.crc())?;
        if got != want {
            return Err(format!("the decoder's {name} is not the one it must be ({got:08x} for {want:08x})"));
        }
    }
    Ok(())
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// # Safety
/// `at + place` is a readable, aligned 32-bit number.
unsafe fn word(at: usize, place: usize) -> u32 {
    // SAFETY: as the caller promises.
    unsafe { ((at + place) as *const u32).read_volatile() }
}

/// # Safety
/// `at + place` is a readable 64-bit number.
unsafe fn long(at: usize, place: usize) -> u64 {
    // SAFETY: as the caller promises.
    unsafe { ((at + place) as *const u64).read_unaligned() }
}

impl Films {
    pub fn new(pack: FilmPack, library: Library, make: Arc<Make>, wrote: fn(usize, usize)) -> Films {
        let known = pack
            .clips
            .iter()
            .enumerate()
            .map(|(i, c)| ([c.width, c.height, c.frames, c.second], i))
            .collect();
        Films {
            library,
            make,
            patience: player::Patience::default(),
            any_samples: false,
            alone: false,
            wrote,
            choice: pack.clips.iter().map(|_| AtomicU8::new(OPEN)).collect(),
            choosing: Mutex::new(()),
            known,
            spare: Mutex::new(None),
            films: Mutex::new(HashMap::new()),
            any: AtomicBool::new(false),
            pack: Arc::new(pack),
        }
    }

    /// The archive in the film file that is `path` below the game's folder.
    pub fn archive(&self, path: &Path) -> Option<u32> {
        let path = path.to_str()?.replace('\\', "/");
        self.pack.archives.iter().position(|a| a.eq_ignore_ascii_case(&path)).map(|i| i as u32)
    }

    /// Whether clip `i` is played here. Asked for the first time, with the clip's `first` bytes being read, it is
    /// decided: its first picture is decoded, or it stays the library's.
    fn ours(&self, i: usize, first: bool) -> bool {
        match self.choice[i].load(Ordering::Acquire) {
            OURS => return true,
            THEIRS => return false,
            _ if !first => return false,
            _ => {}
        }
        let _one = lock(&self.choosing);
        let known = self.choice[i].load(Ordering::Acquire);
        if known != OPEN {
            return known == OURS;
        }
        let started = Instant::now();
        let clip = &self.pack.clips[i];
        let player = self
            .pack
            .check_sound(clip)
            .and_then(|()| Player::start(self.pack.clone(), clip.clone(), self.make.clone(), true))
            .and_then(|p| {
                p.works(self.patience.first, clip.checked(), |shown| match exact(clip, shown) {
                    Err(why) if self.any_samples => {
                        tracing::warn!(at = clip.from, "films: played all the same: {why}");
                        Ok(())
                    }
                    result => result,
                })?;
                Ok(p)
            });
        let ms = started.elapsed().as_millis() as u64;
        let (at, size) = (clip.from, format!("{}x{}", clip.width, clip.height));
        let archive = &self.pack.archives[clip.archive as usize];
        match player {
            Ok(player) => {
                tracing::info!(%archive, at, size, frames = clip.frames, ms, "films: the video hardware plays this clip");
                *lock(&self.spare) = Some((i, player, Instant::now()));
                self.choice[i].store(OURS, Ordering::Release);
                true
            }
            Err(why) if self.alone => {
                tracing::error!(%archive, at, size, ms, "films: this clip has no pictures, and its own form is not here: {why}");
                self.choice[i].store(OURS, Ordering::Release);
                true
            }
            Err(why) => {
                tracing::warn!(%archive, at, size, ms, "films: this clip stays with the title's library: {why}");
                self.choice[i].store(THEIRS, Ordering::Release);
                false
            }
        }
    }

    /// A read of the title's from `at` of an archive: the bytes of clips that are played here come from the film
    /// file, those between them from `theirs`, which is given their place and says how many there are.
    pub fn read<E>(
        &self,
        archive: u32,
        at: u64,
        out: &mut [u8],
        mut theirs: impl FnMut(u64, &mut [u8]) -> Result<usize, E>,
    ) -> Result<usize, E> {
        let end = at + out.len() as u64;
        let mine: Vec<Range<u64>> = self
            .pack
            .within(archive, at, end)
            .filter(|&i| {
                let from = self.pack.clips[i].from;
                self.ours(i, (at..end).contains(&from))
            })
            .map(|i| self.pack.clips[i].from.max(at)..self.pack.clips[i].to.min(end))
            .collect();
        let mut done = at;
        for Range { start, end: stop } in mine.into_iter().chain([end..end]) {
            if done < start {
                let part = &mut out[(done - at) as usize..(start - at) as usize];
                let n = theirs(done, part)?;
                done += n as u64;
                if done < start {
                    break;
                }
            }
            if start < stop {
                let part = &mut out[(start - at) as usize..(stop - at) as usize];
                let clip = &self.pack.clips[self.pack.within(archive, start, stop).start];
                if let Err(e) = self.pack.read_sound(clip, start - clip.from, part) {
                    // (it has been read whole once)
                    tracing::error!(at = clip.from, "films: the film file cannot be read: {e}");
                    part.fill(0);
                }
                done = stop;
            }
        }
        Ok((done - at) as usize)
    }

    fn begin(&self, i: usize) -> Option<Player> {
        let mut spare = lock(&self.spare);
        if let Some((_, player, _)) = spare.take_if(|s| s.0 == i) {
            return Some(player);
        }
        drop(spare);
        match Player::start(self.pack.clone(), self.pack.clips[i].clone(), self.make.clone(), false) {
            Ok(player) => Some(player),
            Err(e) => {
                tracing::error!("films: no thread for a film: {e}");
                None
            }
        }
    }

    /// `BinkOpenWithOptions(name, options, flags)`.
    ///
    /// # Safety
    /// The arguments of a call the title makes of the library.
    pub unsafe fn open(&self, args: &[u64]) -> u64 {
        // SAFETY: the library's function with the title's arguments.
        let bink = unsafe { (self.library.call)(self.library.open, args) };
        if bink != 0 {
            // SAFETY: the handle the library just made.
            unsafe { self.opened(bink as usize) };
        }
        bink
    }

    /// # Safety
    /// `bink` is an open handle of the library.
    unsafe fn opened(&self, bink: usize) {
        // SAFETY: fields of the handle, and its table of `frames + 1` places.
        let sign = unsafe {
            let [w, h, frames] = [handle::WIDTH, handle::HEIGHT, handle::FRAMES].map(|p| word(bink, p));
            let table = long(bink, handle::TABLE) as usize;
            if table == 0 || frames == 0 {
                return;
            }
            [w, h, frames, (long(table, 8) & !1) as u32]
        };
        let Some(&i) = self.known.get(&sign) else {
            return;
        };
        if self.choice[i].load(Ordering::Acquire) != OURS {
            return;
        }
        // SAFETY: what `BinkSetVideoOnOff(bink, 0)` does.
        unsafe { ((bink + handle::VIDEO_ON) as *mut u32).write_volatile(0) };
        let film = Film {
            clip: i,
            player: None,
            converter: None,
            last: None,
            written: None,
            done: Done::default(),
        };
        lock(&self.films).insert(bink, Arc::new(Mutex::new(film)));
        self.any.store(true, Ordering::Release);
        // The title opens a clip to ask for its size, and once more to play it: the first picture is wanted soon.
        let mut spare = lock(&self.spare);
        if spare.as_ref().is_none_or(|s| s.0 != i) {
            let player = Player::start(self.pack.clone(), self.pack.clips[i].clone(), self.make.clone(), false);
            *spare = player.ok().map(|p| (i, p, Instant::now()));
        }
    }

    fn film(&self, bink: usize) -> Option<Arc<Mutex<Film>>> {
        if !self.any.load(Ordering::Acquire) {
            return None;
        }
        lock(&self.films).get(&bink).cloned()
    }

    /// Whether the film behind a handle is played here.
    pub fn plays(&self, bink: usize) -> bool {
        self.film(bink).is_some()
    }

    /// `BinkClose(bink)`.
    ///
    /// # Safety
    /// As for [`Self::open`].
    pub unsafe fn close(&self, args: &[u64]) -> u64 {
        let film = lock(&self.films).remove(&(args[0] as usize));
        if let Some(film) = film {
            let film = lock(&film);
            let clip = &self.pack.clips[film.clip];
            if let Some(player) = &film.player {
                let (done, counts) = (film.done, player.counts());
                tracing::info!(
                    at = clip.from,
                    frames = clip.frames,
                    shown = done.shown,
                    late = done.late,
                    decoded = counts.decoded,
                    decoders_made_anew = counts.again,
                    waited_ms = done.waited.as_millis() as u64,
                    longest_wait_ms = done.longest.as_millis() as u64,
                    written_ms = done.written.as_millis() as u64,
                    failed = player.failed(),
                    "films: a film is closed"
                );
            }
        }
        lock(&self.spare).take_if(|s| s.2.elapsed() > SPARE);
        // SAFETY: the library's function with the title's arguments.
        unsafe { (self.library.call)(self.library.close, args) }
    }

    /// `BinkDoFrame(bink)`, and the picture of that frame if the film is played here.
    ///
    /// # Safety
    /// As for [`Self::open`].
    pub unsafe fn do_frame(&self, args: &[u64]) -> u64 {
        let bink = args[0] as usize;
        // SAFETY: the library's function with the title's arguments.
        let done = unsafe { (self.library.call)(self.library.do_frame, args) };
        if let Some(film) = self.film(bink) {
            // SAFETY: an open handle, and the buffers the title registered with it.
            unsafe { self.show(bink, &mut lock(&film)) };
        }
        done
    }

    /// `BinkDoFrameAsyncMulti(bink, threads, count)`: all of the frame at once for a film that is played here.
    ///
    /// # Safety
    /// As for [`Self::open`].
    pub unsafe fn do_async(&self, args: &[u64]) -> u64 {
        // SAFETY: as here.
        unsafe {
            if self.plays(args[0] as usize) {
                self.do_frame(&args[..1]);
                return 1;
            }
            (self.library.call)(self.library.do_async, args)
        }
    }

    /// `BinkDoFrameAsyncWait(bink, microseconds)`: done already for a film that is played here.
    ///
    /// # Safety
    /// As for [`Self::open`].
    pub unsafe fn wait_async(&self, args: &[u64]) -> u64 {
        if self.plays(args[0] as usize) {
            return 1;
        }
        // SAFETY: the library's function with the title's arguments.
        unsafe { (self.library.call)(self.library.wait_async, args) }
    }

    /// Writes the picture of the frame the library has just done, if it has done one.
    ///
    /// # Safety
    /// As for [`Self::do_frame`].
    unsafe fn show(&self, bink: usize, film: &mut Film) {
        // SAFETY: fields of the handle and of the buffers.
        let (frame, at, buffer) = unsafe {
            let at = long(bink, handle::BUFFERS) as usize;
            let frame = word(bink, handle::LAST_FRAME);
            if at == 0 || frame == 0 {
                return;
            }
            let (total, buffer) = (word(at, buffers::TOTAL), word(at, buffers::CURRENT));
            if buffer >= total {
                return;
            }
            // Asked for a frame that is done, the library does nothing. Else it takes the next buffer, and after a
            // jump, for which it does several frames by itself, that may be the one it had: then it is another frame.
            if film.written == Some((buffer, frame)) {
                return;
            }
            (frame - 1, at, buffer)
        };
        film.written = Some((buffer, frame + 1));
        if film.player.is_none() {
            film.player = self.begin(film.clip);
        }
        let started = Instant::now();
        if film.last.as_ref().is_none_or(|l| l.0 != frame) {
            match film.player.as_mut().and_then(|p| p.show(frame, self.patience)) {
                Some(shown) => film.last = Some((frame, shown)),
                None => film.done.late += 1,
            }
        }
        let waited = started.elapsed();
        film.done.shown += 1;
        film.done.waited += waited;
        film.done.longest = film.done.longest.max(waited);
        // SAFETY: as here.
        if let Err(e) = unsafe { self.write(at, buffer, film) } {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                tracing::warn!("films: a picture could not be written: {e}");
            }
        }
        film.done.written += started.elapsed() - waited;
    }

    /// Writes the last picture into the title's planes, or black if there has been none.
    ///
    /// # Safety
    /// `at` is the title's `BINKFRAMEBUFFERS`, `buffer` one of its buffers.
    unsafe fn write(&self, at: usize, buffer: u32, film: &mut Film) -> Result<(), String> {
        // SAFETY: the structure and the planes in it are the title's, registered with the library for writing.
        let (room, half, planes) = unsafe {
            let size = |p| (word(at, p) as usize, word(at, p + 4) as usize);
            let frame = at + buffers::FRAMES + buffers::FRAME * buffer as usize;
            let plane = |i: usize| {
                let p = frame + buffers::PLANE * i;
                (long(p, 0) as usize, word(p, buffers::PITCH) as usize)
            };
            (size(buffers::LUMA), size(buffers::CHROMA), [Y, RED, BLUE, MATTE].map(plane))
        };
        let clip = &self.pack.clips[film.clip];
        let least = (clip.width as usize, clip.height as usize);
        if room.0 < least.0 || room.1 < least.1 || room.0 > 1 << 14 || room.1 > 1 << 14 || half.0 > room.0 || half.1 > room.1 {
            return Err(format!("buffers of {room:?} and {half:?} for a film of {least:?}"));
        }
        let mut used = [false; 4];
        let mut taken = [Y, RED, BLUE, MATTE].map(|i| {
            let (width, height) = if i == Y || i == MATTE { room } else { half };
            let (address, stride) = planes[i];
            if address == 0 || stride < width || width == 0 || height == 0 {
                return None;
            }
            used[i] = true;
            // SAFETY: a plane is `height` rows of `stride` bytes; the last one need not be whole.
            let bytes = unsafe {
                std::slice::from_raw_parts_mut(address as *mut u8, stride * (height - 1) + width)
            };
            Some(Plane { bytes, width, height, stride })
        });
        let [Some(luma), Some(red), Some(blue), matte] = &mut taken else {
            return Err("a plane is missing".into());
        };
        let mut result = Ok(());
        if let Some((_, shown)) = &film.last {
            if film.converter.as_ref().is_none_or(|c| c.0 != room) {
                let to = (clip.width, clip.height);
                film.converter = Some((room, Converter::new(clip.coded, to, room, half, clip.matrices)));
            }
            let (_, converter) = film.converter.as_mut().expect("just made");
            let mut good = true;
            result = shown.colour.look(&mut |raw| good &= converter.colour(raw, luma, red, blue));
            if let (Some(to), Some(picture)) = (matte, &shown.matte) {
                result = result.and(picture.look(&mut |raw| good &= converter.matte(raw, to)));
            }
            if !good {
                result = result.and(Err("the picture is of another size than the film".into()));
            }
        } else {
            luma.fill(0);
            red.fill(128);
            blue.fill(128);
            if let Some(matte) = matte {
                matte.fill(0);
            }
        }
        drop(taken);
        for i in [Y, RED, BLUE, MATTE].into_iter().filter(|&i| used[i]) {
            let (height, width) = if i == Y || i == MATTE { (room.1, room.0) } else { (half.1, half.0) };
            (self.wrote)(planes[i].0, planes[i].1 * (height - 1) + width);
        }
        result
    }

    /// What became of an open film so far.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn done(&self, bink: usize) -> Option<Done> {
        self.film(bink).map(|f| lock(&f).done)
    }
}

/// The films in use, once [`install`] was called.
static FILMS: OnceLock<Films> = OnceLock::new();

pub fn installed() -> Option<&'static Films> {
    FILMS.get()
}

/// Makes `films` the ones the title's reads and its library's calls go to; the first one stays.
pub fn install(films: Films) -> &'static Films {
    FILMS.get_or_init(|| films)
}

/// The decoding thread's place among the others: it hands bytes to the hardware and waits, a few pictures ahead.
fn thread_starts() {
    #[cfg(target_vendor = "apple")]
    baremetal_platform::thread::set_qos(baremetal_platform::thread::QOS_CLASS_USER_INITIATED, 0);
}

#[cfg(test)]
mod tests;
