//! Movies with holes, offline.
//!
//! The title plays its movies (Bink 2 clips, each one page-aligned range of an archive) through
//! loose reads. A hole in one ends neither the movie nor the asking ([`super::gaps`]): the read
//! callback the title gives the movie library (image + 0x92ebc0) returns only with all it was asked
//! for, so the library never learns of the failure, and the movie stands still for good.
//!
//! What other answers do was tried with the library itself, the title's own DLL, on a PC:
//!
//! | at the hole | the library |
//! |---|---|
//! | an error, a short read, the end of the file | a clip that fits its 1 MiB buffer never ends; a longer one ends early and stands on its last picture |
//! | leftovers of the buffer | may crash |
//! | zeros, among the frames | plays on to the end, with the last two pictures in turn |
//! | frames of no bytes, in the table | plays on, but a jump to one of them never ends |
//! | zeros, in the table of frames | asks for a huge buffer and gives up, or plays without a picture |
//! | zeros, in the header | does not open the clip |
//!
//! Refusing the clip when it is opened is no way out. The title takes a movie that failed to open
//! off its list with the next update (image + 0x3a19a90), and the cutscene or script that waits for
//! it (image + 0x237b250, 0x2262730) then finds neither "ready" nor "failed", which it takes for
//! "still loading", for good.
//!
//! So a clip with holes is answered as another clip that has none: the frames that are there, and
//! dark and silent ones in place of the others, up to the next key frame that is there. The title
//! knows a clip's length from the clip's own header alone (one place writes it, image + 0x442ea70),
//! and gives out only the share of it that has played and whether it is over. So where going on is
//! not worth the wait (the dark would last more than [`LONGEST_DARK`] seconds, or longer than what
//! is there behind it), the clip says that it ends there, and what waits for it goes on. A clip of
//! which nothing is there, not even its size, plays as a second of an empty picture. The answers
//! never change while the pack is open: the library reads a clip's table once and the frames much
//! later.
//!
//! Bytes that are there are never changed, except the header and table of a clip with holes.

use super::{ABSENT, Error, More, Pack, REFUSED, Source, u32_at, uncovered};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

/// Clips start at multiples of this, and the title reads an archive in whole pages of it.
const PAGE: u64 = 4096;
/// The archive that holds clips and nothing else (behind its own head): there, a page read by
/// itself, outside every clip known so far, is a clip's first. In another archive it may be
/// anything, unless the movie library itself reads it ([`by_the_library`]).
const ONLY_MOVIES: &str = "movies.rpf";
/// A clip is dark for this many seconds at most before the frames that are there go on. (One page
/// missing somewhere in the title's movies costs 2.3 seconds in the middle, and more than this in
/// one of 21 places: that is how far apart they have key frames.)
const LONGEST_DARK: u32 = 10;
/// Seconds of dark a clip ends with that is cut at a hole.
const ENDING: u32 = 1;
/// `flags` of a clip: it has an alpha plane.
const ALPHA: u32 = 0x10_0000;

/// Movies with holes that were made whole, since the start.
pub(super) static MADE_WHOLE: AtomicU64 = AtomicU64::new(0);

fn made_whole() {
    MADE_WHOLE.fetch_add(1, Relaxed);
    #[cfg(test)]
    MADE_HERE.set(MADE_HERE.get() + 1);
}

/// [`MADE_WHOLE`] by the calling thread alone: tests run side by side.
#[cfg(test)]
pub(super) fn made_here() -> u64 {
    MADE_HERE.get()
}

#[cfg(test)]
thread_local! {
    static MADE_HERE: Cell<u64> = const { Cell::new(0) };
}

thread_local! {
    static READING: Cell<bool> = const { Cell::new(false) };
}

/// Runs `read`, a read of the movie library's (`modules/movie_reads.rs` knows them from others).
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub(crate) fn reading<T>(read: impl FnOnce() -> T) -> T {
    let before = READING.replace(true);
    let done = read();
    READING.set(before);
    done
}

/// Whether the calling thread is in a read of the movie library's.
pub(crate) fn by_the_library() -> bool {
    READING.get()
}

fn put(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// What a clip says of itself in its first 48 bytes: `KB2` and a revision, its size less 8, its
/// frames, the largest one's size, its frames again, width and height, frames a second (a
/// fraction), flags, sound tracks, and a word the library does not look at. Behind them are 12
/// bytes for each track, then the table: the place of every frame (the lowest bit marks a key
/// frame) and of the clip's end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Head {
    size: u64,
    frames: u32,
    width: u32,
    height: u32,
    rate: u32,
    div: u32,
    flags: u32,
    tracks: u32,
}

impl Head {
    const LEN: usize = 48;

    /// `None`: no clip, or not of the two revisions the title's movies have.
    fn of(b: &[u8]) -> Option<Head> {
        let b = b.get(..Self::LEN)?;
        if &b[..3] != b"KB2" || !matches!(b[3], b'j' | b'n') {
            return None;
        }
        let w = |k: usize| u32_at(b, 4 * k);
        let head = Head {
            size: u64::from(w(1)) + 8,
            frames: w(2),
            width: w(5),
            height: w(6),
            rate: w(7),
            div: w(8),
            flags: w(9),
            tracks: w(10),
        };
        let sane = (1..=1 << 20).contains(&head.frames)
            && (1..=1 << 14).contains(&head.width)
            && (1..=1 << 14).contains(&head.height)
            && head
                .rate
                .checked_div(head.div)
                .is_some_and(|r| (1..=240).contains(&r))
            && head.tracks <= 64
            && head.size <= u64::from(u32::MAX)
            && head.first_frame(head.frames) as u64 + 4 * u64::from(head.frames) <= head.size;
        sane.then_some(head)
    }

    /// The other way round, for a clip nothing is known of.
    fn bytes(&self) -> Vec<u8> {
        let mut b = vec![0; Self::LEN];
        b[..4].copy_from_slice(b"KB2n");
        let words = [
            self.width,
            self.height,
            self.rate,
            self.div,
            self.flags,
            self.tracks,
        ];
        for (k, v) in words.into_iter().enumerate() {
            put(&mut b, 20 + 4 * k, v);
        }
        b
    }

    fn table(&self) -> usize {
        Self::LEN + 12 * self.tracks as usize
    }

    /// Where the first frame is in a clip of `frames`: right behind the table.
    fn first_frame(&self, frames: u32) -> usize {
        self.table() + 4 * (frames as usize + 1)
    }

    /// `None` for a kind of picture nobody has tried.
    fn pictures(&self) -> Option<Pictures> {
        let (dark, again) = pictures(self.width, self.height, self.flags, self.tracks)?;
        Some(Pictures { dark, again })
    }

    fn frames_in(&self, seconds: u32) -> u32 {
        let frames = u64::from(seconds) * u64::from(self.rate) / u64::from(self.div);
        (frames as u32).max(1)
    }
}

/// The frames a clip gets in place of those that are not there, without sound on any track.
#[derive(Debug)]
struct Pictures {
    /// Black, and clear in a clip with an alpha plane. It needs no other frame: a key frame.
    dark: Vec<u8>,
    /// "The same picture again", as the title's own clips have it where nothing moves.
    again: Vec<u8>,
}

/// Bits from the lowest of a word up, in words.
#[derive(Default)]
struct Bits {
    words: Vec<u8>,
    bits: u64,
    have: u32,
}

impl Bits {
    fn put(&mut self, bits: u64, count: u32) {
        self.bits |= bits << self.have;
        self.have += count;
        while self.have >= 32 {
            self.word();
            self.bits >>= 32;
            self.have -= 32;
        }
    }

    fn word(&mut self) {
        let word = self.bits as u32;
        self.words.extend_from_slice(&word.to_le_bytes());
    }
}

/// [`Pictures`] of a size: the dark frame, and the one that repeats the one before.
///
/// A frame is the size of each track's sound (none), and a picture: a word of flags, the places of
/// all slices but the first, and the slices, whole rows of 32x32 blocks shared out as evenly as
/// they go, longer ones first. A slice of a picture of one colour is the same start for every size
/// and seven bits more for every further block ("like the one before"). In a picture that repeats
/// the last one, each row is four bits and one more for every further block. (All such pictures in
/// the title's clips are these bytes, and no picture in them is smaller.) The last word of a slice
/// has at least one bit to spare.
///
/// `None` for a number of slices the title's movies do not have, and for a picture with fewer rows
/// of blocks than slices.
pub(super) fn pictures(
    width: u32,
    height: u32,
    flags: u32,
    tracks: u32,
) -> Option<(Vec<u8>, Vec<u8>)> {
    let slices = match flags & 3 {
        0 => 2,
        2 => 4,
        3 => 8,
        _ => return None,
    };
    let (across, down) = (width.div_ceil(32), height.div_ceil(32));
    if down < slices {
        return None;
    }
    let sound = 4 * tracks as usize;
    let frame = |slice: &dyn Fn(&mut Bits, u32)| {
        let mut frame = vec![0; sound + 4 * slices as usize];
        let alpha = if flags & ALPHA != 0 { 0x8_0000 } else { 0 };
        put(&mut frame, sound, 0x6_e000 | alpha);
        let mut left = down;
        for i in 0..slices {
            if i > 0 {
                let place = (frame.len() - sound) as u32;
                put(&mut frame, sound + 4 * i as usize, place);
            }
            let rows = left.div_ceil(slices - i);
            left -= rows;
            let mut bits = Bits::default();
            slice(&mut bits, rows);
            bits.word();
            frame.extend(bits.words);
        }
        frame
    };
    let dark = frame(&|bits, rows| {
        bits.put(0x0030_c000_7f3f_feb0, 57);
        for _ in 1..rows * across {
            bits.put(0x56, 7);
        }
    });
    let again = frame(&|bits, rows| {
        for _ in 0..rows {
            bits.put(0, 4);
            for _ in 1..across {
                bits.put(1, 1);
            }
        }
    });
    Some((dark, again))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum What {
    Dark,
    Again,
    /// Zeros: the library plays over such frames, with the last two pictures by turns.
    Nothing,
}

/// A stretch of a clip that is made here: `[from, to)` holds `count` times the frame `what`, `step`
/// bytes apart from `from` on, and is zero everywhere else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Made {
    from: u64,
    to: u64,
    what: What,
    count: u64,
    step: u64,
}

impl Made {
    /// `frames` frames in the `room` bytes from `from` on, and their entries in the table. They
    /// share the room, or lie one right behind the other (`tight`).
    ///
    /// All of them are dark pictures, so that a jump into them starts at the frame it goes to; or
    /// the first is, and the others repeat it; or, with room for even less (a hole in the last few
    /// bytes of a clip), all repeat the picture `before` them. Only the dark ones are marked as key
    /// frames: the library reads the two kinds differently, and crashes on one with the other's
    /// mark. `None`: that does not fit either.
    fn frames(
        from: u64,
        room: u64,
        frames: u64,
        pictures: &Pictures,
        before: bool,
        tight: bool,
    ) -> Option<(Vec<Made>, Vec<u32>)> {
        let (dark, again) = (pictures.dark.len() as u64, pictures.again.len() as u64);
        let painted = [Some(frames), Some(1), before.then_some(0)]
            .into_iter()
            .flatten()
            .find(|&n| n * dark + (frames - n) * again <= room)?;
        let (mut made, mut table, mut at) = (Vec::new(), Vec::new(), from);
        for (what, count, size) in [
            (What::Dark, painted, dark),
            (What::Again, frames - painted, again),
        ] {
            if count == 0 {
                continue;
            }
            let (to, step) = if tight || table.len() as u64 + count < frames {
                (at + count * size, size)
            } else {
                (from + room, ((from + room - at) / count) & !3)
            };
            let key = u32::from(what == What::Dark);
            table.extend((0..count).map(|i| (at + i * step) as u32 | key));
            made.push(Made {
                from: at,
                to,
                what,
                count,
                step,
            });
            at = to;
        }
        Some((made, table))
    }

    fn nothing(from: u64, to: u64) -> Made {
        Made {
            from,
            to,
            what: What::Nothing,
            count: 0,
            step: 1,
        }
    }
}

/// A clip with holes, as it is served: what is made here in place of the archive's bytes. Places are
/// the archive's, from the start of its clip.
#[derive(Debug)]
struct Plan {
    /// Header, tracks and table.
    start: Vec<u8>,
    /// How much closer to the start than in the archive all behind the table is: a clip that ends
    /// early has a shorter table. (The first frame has to be right behind it, as in all the title's
    /// clips: the library takes what is there for the first frame of a clip it reads in one go,
    /// which are those up to 128 KiB. Tried: with a gap of 4 bytes that frame is lost.)
    shift: u64,
    made: Vec<Made>,
    /// `None`: nothing but zeros is made.
    pictures: Option<Pictures>,
    /// Where the clip ends, no later than in the archive.
    end: u64,
    frames: u32,
    dark_frames: u32,
}

impl Plan {
    /// For a clip whose header and table are there: `first` is its bytes up to the first frame,
    /// `holes` what is missing of it, both from its start. `None`: the table is not one.
    fn around(head: &Head, first: &[u8], holes: &[(u64, u64)], keep_length: bool) -> Option<Plan> {
        let n = head.frames as usize;
        let table: Vec<u32> = first
            .get(head.table()..)?
            .chunks_exact(4)
            .take(n + 1)
            .map(|b| u32_at(b, 0))
            .collect();
        let mut place: Vec<u64> = table.iter().map(|t| u64::from(t & !1)).collect();
        *place.last_mut()? = head.size;
        if place.len() != n + 1
            || place[0] != first.len() as u64
            || first.len() != head.first_frame(head.frames)
            || place.windows(2).any(|p| p[0] >= p[1])
        {
            return None;
        }
        let missing = |k: usize| {
            let hole = holes.partition_point(|h| h.1 <= place[k]);
            holes.get(hole).is_some_and(|h| h.0 < place[k + 1])
        };
        // the frames that cannot be shown: from a missing one to the next key frame that is there
        let mut runs: Vec<(usize, usize)> = Vec::new();
        let mut k = 0;
        while let Some(from) = (k..n).find(|&i| missing(i)) {
            let next = (from + 1..n).find(|&i| table[i] & 1 != 0 && !missing(i));
            k = next.unwrap_or(n);
            runs.push((from, k));
        }
        let own = n - runs.iter().map(|r| r.1 - r.0).sum::<usize>();
        let pictures = head.pictures();
        let (longest, second) = (head.frames_in(LONGEST_DARK), head.frames_in(ENDING));
        let (mut made, mut dark_frames) = (Vec::new(), 0);
        let (mut served, mut end) = (table, head.size);
        *served.last_mut()? = head.size as u32; // (it says so in every clip of the title's)
        for (k, next) in runs {
            let (from, room, frames) = (place[k], place[next] - place[k], next - k);
            let behind = own + dark_frames - k;
            let worth_it = frames <= behind && frames <= longest as usize;
            let ends = !keep_length && !worth_it && frames > second as usize;
            let next = if ends { k + second as usize } else { next };
            let frames = (next - k) as u64;
            match pictures
                .as_ref()
                .and_then(|p| Made::frames(from, room, frames, p, k > 0, ends))
            {
                Some((run, places)) => {
                    served.splice(k..next, places);
                    made.extend(run);
                }
                // zeros, in the places of the frames they stand for; a jump starts in front of them
                None => {
                    served[k.max(1)..next].iter_mut().for_each(|t| *t &= !1);
                    made.push(Made::nothing(from, place[next]));
                }
            }
            dark_frames += next - k;
            if ends {
                end = made.last()?.to;
                served.truncate(next);
                served.push(end as u32);
                break;
            }
        }
        let shift = (first.len() - head.first_frame(served.len() as u32 - 1)) as u64;
        Some(Plan {
            start: start(head, first, &served, shift),
            shift,
            made,
            pictures,
            end,
            frames: served.len() as u32 - 1,
            dark_frames: dark_frames as u32,
        })
    }

    /// For a clip whose table is not there, so that none of its frames can be found: a second of
    /// dark, or its length (`keep_length`). `first` is the clip up to its table. `None`: there is
    /// no dark frame for its picture, or no room for one.
    fn blank(head: &Head, first: &[u8], keep_length: bool) -> Option<Plan> {
        let pictures = head.pictures()?;
        let frames = match keep_length {
            true => head.frames,
            false => head.frames.min(head.frames_in(ENDING)),
        };
        let from = head.first_frame(frames) as u64;
        let room = head.size.checked_sub(from)?;
        let (made, mut table) = Made::frames(from, room, frames.into(), &pictures, false, true)?;
        let end = made.last()?.to;
        table.push(end as u32);
        Some(Plan {
            start: start(head, first, &table, 0),
            shift: 0,
            made,
            pictures: Some(pictures),
            end,
            frames,
            dark_frames: frames,
        })
    }

    /// The byte at `pos` of the served clip: its place in the archive's clip, or `None` if it is
    /// made here; and up to where that is so.
    fn at(&self, pos: u64) -> (Option<u64>, u64) {
        if pos < self.start.len() as u64 {
            return (None, self.start.len() as u64);
        }
        let place = pos + self.shift;
        match self.made.get(self.made.partition_point(|d| d.to <= place)) {
            Some(d) if d.from <= place => (None, d.to - self.shift),
            Some(d) => (Some(place), d.from - self.shift),
            None if place < self.end => (Some(place), self.end - self.shift),
            None => (None, u64::MAX),
        }
    }

    /// Bytes that are made here, from `pos` on, not across an edge [`Plan::at`] names.
    fn make(&self, pos: u64, out: &mut [u8]) {
        if pos < self.start.len() as u64 {
            let pos = pos as usize;
            out.copy_from_slice(&self.start[pos..pos + out.len()]);
            return;
        }
        out.fill(0);
        let (from, to) = (pos + self.shift, pos + self.shift + out.len() as u64);
        let made = self.made.get(self.made.partition_point(|d| d.to <= from));
        let (Some(made), Some(pictures)) = (made.filter(|d| d.from <= from), &self.pictures) else {
            return;
        };
        let frame = match made.what {
            What::Dark => &pictures.dark,
            What::Again => &pictures.again,
            What::Nothing => return,
        };
        for i in (from - made.from) / made.step..made.count {
            let at = made.from + i * made.step;
            if at >= to {
                break;
            }
            let (a, b) = (at.max(from), (at + frame.len() as u64).min(to));
            if a < b {
                out[(a - from) as usize..(b - from) as usize]
                    .copy_from_slice(&frame[(a - at) as usize..(b - at) as usize]);
            }
        }
    }
}

/// A clip up to its first frame: `first` up to the table, with the numbers that go with `table`,
/// and the table, whose places are `shift` lower than in the archive.
fn start(head: &Head, first: &[u8], table: &[u32], shift: u64) -> Vec<u8> {
    let mut b = first[..head.table()].to_vec();
    let frames = table.len() as u32 - 1;
    let largest = table.windows(2).map(|t| (t[1] & !1) - (t[0] & !1)).max();
    let end = table.last().map_or(0, |t| t & !1) - shift as u32;
    for (at, v) in [
        (4, end - 8),
        (8, frames),
        (12, largest.unwrap_or(0)),
        (16, frames),
    ] {
        put(&mut b, at, v);
    }
    b.extend(table.iter().flat_map(|t| (t - shift as u32).to_le_bytes()));
    b
}

/// A clip the title has opened.
#[derive(Debug)]
struct Clip {
    /// Where it is in the archive, and how long.
    at: u64,
    size: u64,
    /// What is missing of it, from its start, and whether the miss list has it.
    holes: Vec<(u64, u64)>,
    listed: AtomicBool,
    /// `None`: nothing is missing (but the rest of its last page may be).
    plan: Option<Plan>,
    /// Nothing can be made of it: its reads stay as they are, and none of its pages is taken for
    /// another clip's first.
    left: bool,
}

impl Clip {
    /// The end of the clip's last page.
    fn end(&self) -> u64 {
        self.at + self.size.next_multiple_of(PAGE)
    }

    /// Playing has reached a hole: all of the clip's holes are said to be missing and go into the
    /// miss list, whole. (The title does not ask for them any more.)
    fn list(&self, more: &More) {
        if self.listed.swap(true, Relaxed) {
            return;
        }
        for &(a, b) in &self.holes {
            super::gaps::say_missing(&more.archive, self.at + a, b - a);
            more.note(self.at + a, (b - a) as usize, "absent", 0, 0);
        }
        REFUSED.fetch_add(self.holes.len() as u64, Relaxed);
    }
}

/// Whether a read that failed so fails the next time too: all but the file system's own errors.
fn lasts(error: &Error) -> bool {
    !matches!(error, Error::Io(_))
}

/// `None` for a failure that lasts, and the failure itself if the next try may succeed: the title
/// asks again, and what a clip is must not be settled by an error of the moment.
fn settled<T>(read: Result<T, Error>) -> Result<Option<T>, Error> {
    match read {
        Ok(read) => Ok(Some(read)),
        Err(error) if lasts(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The clips opened so far, by where they start.
#[derive(Default)]
pub(super) struct Clips(Mutex<BTreeMap<u64, Arc<Clip>>>);

impl Clips {
    /// The clip `pos` lies in, or where the next one known starts.
    fn at(&self, pos: u64) -> Result<Arc<Clip>, u64> {
        let clips = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, clip)) = clips.range(..=pos).next_back()
            && pos < clip.end()
        {
            return Ok(clip.clone());
        }
        Err(clips.range(pos..).next().map_or(u64::MAX, |(&at, _)| at))
    }

    /// (Two threads may open one clip at the same time: the first counts.)
    fn add(&self, clip: Clip) {
        let mut clips = self.0.lock().unwrap_or_else(|e| e.into_inner());
        clips.entry(clip.at).or_insert_with(|| Arc::new(clip));
    }
}

impl More {
    /// The parts of `[from, to)` no overlay holds.
    fn lacks(&self, original_size: u64, from: u64, to: u64) -> Vec<(u64, u64)> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.load(&mut st, original_size);
        uncovered(&st.pieces, from, to)
    }
}

impl<S: Source> Pack<S> {
    /// The parts of `[from, to)` that neither the pack nor its overlays hold.
    fn missing(&self, from: u64, to: u64) -> Result<Vec<(u64, u64)>, Error> {
        let Some((mut i, _)) = self.row_before(from)? else {
            return Err(Error::OutOfRange { offset: from });
        };
        let mut holes: Vec<(u64, u64)> = Vec::new();
        let mut at = from;
        while at < to {
            let Some(row) = self.row(i)? else {
                return Err(Error::OutOfRange { offset: at });
            };
            let end = to.min(row.orig + u64::from(row.osz));
            if row.codec == ABSENT && at < end {
                let here = match &self.more {
                    Some(more) => more.lacks(self.original_size, at, end),
                    None => vec![(at, end)],
                };
                for hole in here {
                    match holes.last_mut() {
                        Some(last) if last.1 == hole.0 => last.1 = hole.1,
                        _ => holes.push(hole),
                    }
                }
            }
            at = at.max(end);
            i += 1;
        }
        Ok(holes)
    }

    /// A loose read offline: [`Pack::read_plain`], with the holes of movies filled.
    pub(super) fn read_movies(
        &self,
        offset: u64,
        out: &mut [u8],
        keep_length: bool,
    ) -> Result<(), Error> {
        let mut done = 0;
        while done < out.len() {
            let at = offset + done as u64;
            let left = (out.len() - done) as u64;
            let next = match self.clips.at(at) {
                Ok(clip) => {
                    let n = left.min(clip.end() - at) as usize;
                    self.read_clip(&clip, at - clip.at, &mut out[done..done + n])?;
                    done += n;
                    continue;
                }
                Err(next) => next,
            };
            let n = left.min(next - at) as usize;
            let part = &mut out[done..done + n];
            let read = self.read_plain(at, part);
            // Every play of a clip starts with a read of its first page.
            if at.is_multiple_of(PAGE) {
                let clip = match &read {
                    Ok(_) => match Head::of(part) {
                        Some(head) => self.clip(at, &head, keep_length)?,
                        None => None,
                    },
                    Err(e) if lasts(e) => self.clip_without_its_page(at, n, keep_length)?,
                    Err(_) => None,
                };
                if let Some(clip) = clip {
                    let made = clip.plan.is_some();
                    self.clips.add(clip);
                    if made {
                        continue; // from the plan: its first page is not the archive's
                    }
                }
            }
            read?;
            done += n;
        }
        Ok(())
    }

    /// The clip that starts at `at`, with a way around its holes if it has any. `None`: it is no
    /// clip of this archive after all. An error is one that may be gone the next time.
    fn clip(&self, at: u64, head: &Head, keep_length: bool) -> Result<Option<Clip>, Error> {
        let Some(more) = self.more.as_ref() else {
            return Ok(None);
        };
        let Some(end) = at
            .checked_add(head.size)
            .filter(|&end| end <= self.original_size)
        else {
            return Ok(None);
        };
        let mut clip = Clip {
            at,
            size: head.size,
            holes: Vec::new(),
            listed: AtomicBool::new(false),
            plan: None,
            left: false,
        };
        // The table is read whether something is missing or not: that a range fails its check or
        // does not decode shows only then, and a clip with zeros for a table is never played.
        let mut first = vec![0; head.first_frame(head.frames)];
        let table = settled(self.read_whole(at, &mut first))?.is_some();
        let Some(holes) = settled(self.missing(at, end))? else {
            clip.left = true;
            return Ok(Some(clip));
        };
        clip.holes = holes.iter().map(|h| (h.0 - at, h.1 - at)).collect();
        if table && clip.holes.is_empty() {
            return Ok(Some(clip));
        }
        let around = table
            .then(|| Plan::around(head, &first, &clip.holes, keep_length))
            .flatten();
        let plan = match around {
            Some(plan) => Some(plan),
            None if settled(self.read_whole(at, &mut first[..head.table()]))?.is_some() => {
                Plan::blank(head, &first[..head.table()], keep_length)
            }
            // what its tracks are is missing too: it goes without sound
            None => {
                let first = &mut first[..Head::LEN];
                settled(self.read_whole(at, first))?.and_then(|()| {
                    put(first, 40, 0);
                    Plan::blank(&Head { tracks: 0, ..*head }, first, keep_length)
                })
            }
        };
        let Some(plan) = plan else {
            clip.left = true;
            return Ok(Some(clip));
        };
        made_whole();
        tracing::warn!(
            archive = %more.archive,
            offset = at,
            size = head.size,
            missing = clip.holes.iter().map(|h| h.1 - h.0).sum::<u64>(),
            frames = head.frames,
            plays = plan.frames,
            dark = plan.dark_frames,
            "gpk: a movie has holes offline: it plays dark over them, and ends at a long one"
        );
        clip.plan = Some(plan);
        Ok(Some(clip))
    }

    /// [`Pack::read_plain`], but quiet about ranges that are known to be missing.
    fn read_whole(&self, at: u64, out: &mut [u8]) -> Result<(), Error> {
        match self.missing(at, at + out.len() as u64)?.first() {
            Some(hole) => Err(Error::Absent { offset: hole.0 }),
            None => self.read_plain(at, out).map(|_| ()),
        }
    }

    /// The clip that starts at `at`, whose first page is missing, if a read of `len` bytes there can
    /// only be a clip's first: its header may still be there, else it is an unknown one.
    fn clip_without_its_page(
        &self,
        at: u64,
        len: usize,
        keep_length: bool,
    ) -> Result<Option<Clip>, Error> {
        let mut first = [0; Head::LEN];
        if settled(self.read_whole(at, &mut first))?.is_some() {
            return match Head::of(&first) {
                Some(head) => self.clip(at, &head, keep_length),
                None => Ok(None),
            };
        }
        if at == 0 || len as u64 != PAGE {
            return Ok(None);
        }
        Ok(self.unknown_clip(at))
    }

    /// A clip of which nothing is known, not even its size. It plays as a second of an empty
    /// picture, clear rather than black where the title draws a movie over something else, and
    /// small enough for the one page that is known to be the clip's: the library reads no further
    /// than the header says. `None` where the page may be something else.
    fn unknown_clip(&self, at: u64) -> Option<Clip> {
        let more = self
            .more
            .as_ref()
            .filter(|m| by_the_library() || m.archive.eq_ignore_ascii_case(ONLY_MOVIES))?;
        let head = Head {
            size: PAGE,
            frames: 30,
            width: 512,
            height: 512,
            rate: 30,
            div: 1,
            flags: 0x4_0012 | ALPHA,
            tracks: 0,
        };
        let plan = Plan::blank(&head, &head.bytes(), true)?;
        made_whole();
        tracing::warn!(
            archive = %more.archive,
            offset = at,
            "gpk: a movie's start is missing offline: a second of an empty picture plays instead"
        );
        let holes = vec![(0, PAGE)];
        Some(Clip {
            at,
            size: plan.end,
            holes,
            listed: AtomicBool::new(false),
            plan: Some(plan),
            left: false,
        })
    }

    /// The bytes of `clip` from `pos` on, as it is served.
    fn read_clip(&self, clip: &Clip, pos: u64, out: &mut [u8]) -> Result<(), Error> {
        if clip.left {
            return self.read_plain(clip.at + pos, out).map(|_| ());
        }
        let mut done = 0;
        while done < out.len() {
            let pos = pos + done as u64;
            let (place, until) = match &clip.plan {
                Some(plan) => plan.at(pos),
                None if pos < clip.size => (Some(pos), clip.size),
                None => (None, u64::MAX),
            };
            let n = ((out.len() - done) as u64).min(until - pos) as usize;
            let part = &mut out[done..done + n];
            match (place, &clip.plan) {
                (Some(place), _) => self.read_held(clip.at + place, part)?,
                (None, None) => self.read_padding(clip.at + pos, part),
                (None, Some(plan)) => {
                    plan.make(pos, part);
                    if pos >= plan.start.len() as u64
                        && let Some(more) = &self.more
                    {
                        clip.list(more);
                    }
                }
            }
            done += n;
        }
        Ok(())
    }

    /// The rest of a whole clip's last page, which is read with the clip and which nobody uses:
    /// zeros (as in the title's archives) if it is not there.
    fn read_padding(&self, at: u64, out: &mut [u8]) {
        let there = self
            .missing(at, at + out.len() as u64)
            .is_ok_and(|holes| holes.is_empty());
        if !there || self.read_plain(at, out).is_err() {
            out.fill(0);
        }
    }

    /// Bytes of a clip that were there when it was opened. A range that has failed its check since
    /// is not there any more, and one that does not decode never will be; its pages are zero then,
    /// which the library plays over: the clip's table is out already, so there is no better answer.
    fn read_held(&self, at: u64, out: &mut [u8]) -> Result<(), Error> {
        match self.read_plain(at, out) {
            Err(error) if lasts(&error) => {}
            other => return other.map(|_| ()),
        }
        let mut done = 0;
        while done < out.len() {
            let at = at + done as u64;
            let n = ((out.len() - done) as u64).min(PAGE - at % PAGE) as usize;
            match self.read_plain(at, &mut out[done..done + n]) {
                Ok(_) => {}
                Err(error) if lasts(&error) => {
                    // (a missing range has had its line)
                    if !matches!(error, Error::Absent { .. }) {
                        tracing::error!(
                            offset = at,
                            "gpk: a movie goes on without a page: {error}"
                        );
                    }
                    out[done..done + n].fill(0);
                }
                Err(error) => return Err(error),
            }
            done += n;
        }
        Ok(())
    }
}
