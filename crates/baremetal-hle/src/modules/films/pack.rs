//! The file the films are in (`tools/films/pack_films.py` makes it, `docs/films.md` describes it).

use std::fs::File;
use std::io;
use std::path::Path;

const MAGIC: &[u8; 8] = b"BMFILMS1";
const VERSION: u32 = 2;
const HEADER: usize = 64;
const NAME: usize = 64;
const RECORD: usize = 128;
/// The picture whose samples are known (the last one of a shorter film).
const CHECKED: u32 = 2;
/// Sizes past these are nonsense, not films.
const MOST_CLIPS: u32 = 1 << 16;
const MOST_FRAMES: u32 = 1 << 20;
const LARGEST_SIDE: u32 = 1 << 13;
const LARGEST_UNIT: u32 = 1 << 28;

/// A stream of pictures in the file: its description and table, then the units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Place {
    at: u64,
    table: u32,
    crc: u32,
}

/// A film: which bytes of which archive it stands for, and what there is of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clip {
    /// Index into [`FilmPack::archives`].
    pub archive: u32,
    /// The clip's bytes in the archive: `[from, to)`, with the zeros up to the next page.
    pub from: u64,
    pub to: u64,
    /// Its size there without them.
    pub size: u64,
    /// The size the title shows it in.
    pub width: u32,
    pub height: u32,
    pub frames: u32,
    /// Frames a second, a fraction.
    pub rate: u32,
    pub div: u32,
    /// The size of the pictures in the file: this or smaller.
    pub coded: (u32, u32),
    /// How many times its colours were changed from BT.601 to BT.709.
    pub matrices: u32,
    /// Sound tracks.
    pub tracks: u32,
    /// Where the sound clip's second frame starts: with size and length this is no other clip's.
    pub second: u32,
    sound_at: u64,
    /// The bytes of the sound clip.
    pub sound: u32,
    sound_crc: u32,
    /// CRC-32 of the first page of the clip in the archive.
    pub first_page: u32,
    /// CRC-32 of the samples of picture [`Clip::checked`], and of its matte.
    pub samples: [u32; 2],
    colour: Place,
    matte: Option<Place>,
}

impl Clip {
    pub fn has_matte(&self) -> bool {
        self.matte.is_some()
    }

    /// The frame whose samples are known: a decoder that is any good gives exactly these.
    pub fn checked(&self) -> u32 {
        CHECKED.min(self.frames - 1)
    }
}

/// One coded picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unit {
    at: u64,
    len: u32,
    crc: u32,
    /// It needs no other.
    pub key: bool,
}

/// A stream of coded pictures, one a frame.
#[derive(Debug)]
pub struct Stream {
    /// The size of the pictures.
    pub size: (u32, u32),
    /// The samples have the full range (a matte) and not the limited one.
    pub full: bool,
    /// The decoder's configuration (the body of an `av1C` box).
    pub config: Vec<u8>,
    pub units: Vec<Unit>,
}

pub struct FilmPack {
    file: File,
    pub archives: Vec<String>,
    /// By archive, then place.
    pub clips: Vec<Clip>,
}

fn read_at(file: &File, out: &mut [u8], at: u64) -> io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::FileExt::read_exact_at(file, out, at);
    #[cfg(windows)]
    {
        let mut done = 0;
        while done < out.len() {
            match std::os::windows::fs::FileExt::seek_read(file, &mut out[done..], at + done as u64)? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                n => done += n,
            }
        }
        Ok(())
    }
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

fn need(ok: bool, why: &str) -> Result<(), String> {
    if ok { Ok(()) } else { Err(why.to_owned()) }
}

impl FilmPack {
    /// Opens the file and reads its index; every number in it is checked against the file's length.
    pub fn open(path: &Path) -> Result<FilmPack, String> {
        let said = |e: io::Error| e.to_string();
        let file = File::open(path).map_err(said)?;
        let len = file.metadata().map_err(said)?.len();
        let mut head = [0; HEADER];
        read_at(&file, &mut head, 0).map_err(said)?;
        need(&head[..8] == MAGIC, "it is no film file")?;
        need(u32_at(&head, 8) == VERSION, "a film file of another version")?;
        let (clips, at, size) = (u32_at(&head, 12), u64_at(&head, 16), u64_at(&head, 24));
        let (crc, archives) = (u32_at(&head, 32), u32_at(&head, 36));
        need(u64_at(&head, 40) == len, "it is not whole")?;
        need(clips <= MOST_CLIPS && archives <= 256, "its header is damaged")?;
        let names = NAME * archives as usize;
        need(
            size == (names + RECORD * clips as usize) as u64
                && at.checked_add(size).is_some_and(|end| end <= len),
            "its header is damaged",
        )?;
        let mut index = vec![0; size as usize];
        read_at(&file, &mut index, at).map_err(said)?;
        need(crc32fast::hash(&index) == crc, "its index is damaged")?;
        let archives: Vec<String> = index[..names]
            .chunks_exact(NAME)
            .map(|n| {
                let end = n.iter().position(|&b| b == 0).unwrap_or(NAME);
                String::from_utf8_lossy(&n[..end]).into_owned()
            })
            .collect();
        let clips: Vec<Clip> = index[names..].chunks_exact(RECORD).map(clip).collect();
        let held = |at: u64, bytes: u32| at >= HEADER as u64 && at.saturating_add(bytes.into()) <= len;
        for (i, c) in clips.iter().enumerate() {
            let sides = [c.width, c.height, c.coded.0, c.coded.1];
            let good = (c.archive as usize) < archives.len()
                && c.from < c.to
                && c.size <= c.to - c.from
                && u64::from(c.sound) <= c.to - c.from
                && (1..=MOST_FRAMES).contains(&c.frames)
                && sides.iter().all(|s| (2..=LARGEST_SIDE).contains(s))
                && c.div != 0
                && held(c.sound_at, c.sound)
                && held(c.colour.at, c.colour.table)
                && c.matte.is_none_or(|m| held(m.at, m.table));
            let ordered = i == 0 || {
                let p = &clips[i - 1];
                p.archive < c.archive || p.archive == c.archive && p.to <= c.from
            };
            need(good && ordered, "its index makes no sense")?;
        }
        Ok(FilmPack { file, archives, clips })
    }

    /// The clips that have bytes in `[from, to)` of an archive.
    pub fn within(&self, archive: u32, from: u64, to: u64) -> std::ops::Range<usize> {
        let first = self
            .clips
            .partition_point(|c| (c.archive, c.to) <= (archive, from));
        let end = self
            .clips
            .partition_point(|c| (c.archive, c.from) < (archive, to));
        first..end.max(first)
    }

    /// Bytes of a clip as the title's library is to see it, from `at` of its start on: the sound clip, then zeros.
    pub fn read_sound(&self, clip: &Clip, at: u64, out: &mut [u8]) -> io::Result<()> {
        let held = u64::from(clip.sound).saturating_sub(at).min(out.len() as u64) as usize;
        let (sound, rest) = out.split_at_mut(held);
        rest.fill(0);
        if held == 0 {
            return Ok(());
        }
        read_at(&self.file, sound, clip.sound_at + at)
    }

    /// Reads the whole sound clip once, to know that it is good.
    pub fn check_sound(&self, clip: &Clip) -> Result<(), String> {
        let mut sum = crc32fast::Hasher::new();
        let mut part = vec![0; 1 << 18];
        let (mut at, end) = (clip.sound_at, clip.sound_at + u64::from(clip.sound));
        while at < end {
            let part = &mut part[..(end - at).min(1 << 18) as usize];
            read_at(&self.file, part, at).map_err(|e| e.to_string())?;
            sum.update(part);
            at += part.len() as u64;
        }
        need(sum.finalize() == clip.sound_crc, "the sound clip is damaged")
    }

    /// The stream of a clip's pictures, or of its matte.
    pub fn stream(&self, clip: &Clip, matte: bool) -> Result<Stream, String> {
        let place = if matte {
            clip.matte.ok_or("it has no matte")?
        } else {
            clip.colour
        };
        let mut table = vec![0; place.table as usize];
        read_at(&self.file, &mut table, place.at).map_err(|e| e.to_string())?;
        need(crc32fast::hash(&table) == place.crc, "the table of its pictures is damaged")?;
        let config = table.get(..4).map_or(0, |b| u32_at(b, 0) as usize);
        let units = 4 + config.next_multiple_of(4);
        need(
            (4..4096).contains(&config) && table.len() == units + 8 * clip.frames as usize,
            "the table of its pictures makes no sense",
        )?;
        let mut at = place.at + u64::from(place.table);
        let units: Vec<Unit> = table[units..]
            .chunks_exact(8)
            .map(|b| {
                let len = u32_at(b, 0);
                let unit = Unit { at, len: len & !(1 << 31), crc: u32_at(b, 4), key: len >> 31 != 0 };
                at += u64::from(unit.len);
                unit
            })
            .collect();
        need(
            units[0].key && units.iter().all(|u| u.len < LARGEST_UNIT),
            "the table of its pictures makes no sense",
        )?;
        Ok(Stream { size: clip.coded, full: matte, config: table[4..4 + config].to_vec(), units })
    }

    /// Reads a unit into `out`, which is as long as the unit then.
    pub fn unit(&self, unit: &Unit, out: &mut Vec<u8>) -> Result<(), String> {
        out.resize(unit.len as usize, 0);
        read_at(&self.file, out, unit.at).map_err(|e| e.to_string())?;
        need(crc32fast::hash(out) == unit.crc, "a picture is damaged")
    }
}

fn clip(b: &[u8]) -> Clip {
    let w = |at| u32_at(b, at);
    let matte = Place { at: u64_at(b, 88), table: w(104), crc: w(108) };
    Clip {
        archive: w(0),
        from: u64_at(b, 8),
        to: u64_at(b, 16),
        size: u64_at(b, 24),
        width: w(48),
        height: w(52),
        frames: w(56),
        rate: w(60),
        div: w(64),
        coded: (w(68), w(72)),
        matrices: w(4) >> 1 & 3,
        tracks: w(116),
        second: w(76),
        sound_at: u64_at(b, 32),
        sound: w(40),
        sound_crc: w(44),
        first_page: w(112),
        samples: [w(120), w(124)],
        colour: Place { at: u64_at(b, 80), table: w(96), crc: w(100) },
        matte: (w(4) & 1 != 0).then_some(matte),
    }
}
