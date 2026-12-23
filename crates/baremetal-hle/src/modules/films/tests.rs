//! Films from a made-up film file, with a made-up library and decoder. The real ones: `tools/film-check`.

use super::picture::Raw;
use super::player::{Decoder, Patience, Picture};
use super::*;
use std::sync::atomic::{AtomicU32, AtomicU64};

const W: u32 = 32;
const H: u32 = 16;
const FRAMES: u32 = 10;
const CLIP: u64 = 0x4000;

/// Two clips of an archive, at `0x4000` and `0x9000`, each `0x4000` long; the second has a matte. A unit is its
/// frame's number, and a key frame every four; the sound clip of clip `i` is 80 bytes of `0xa0 + i`.
fn file() -> Vec<u8> {
    file_with(4)
}

/// The same with a key frame every `keys`.
fn file_with(keys: u8) -> Vec<u8> {
    let mut f = vec![0; 64];
    let mut records = Vec::new();
    let u = |v: u32| v.to_le_bytes();
    let l = |v: u64| v.to_le_bytes();
    for i in 0..2u32 {
        let sound = [0xa0 + i as u8; 80];
        let sound_at = f.len() as u64;
        f.extend(sound);
        let mut places = [(0, 0, 0); 2];
        for place in places.iter_mut().take(1 + i as usize) {
            let mut table = [u(4), [0x81, 1, 2, 3]].concat();
            let units: Vec<u8> = (0..FRAMES as u8).map(|n| n + 1).collect();
            for n in &units {
                let key = u32::from((n - 1) % keys == 0);
                table.extend(u(1 | key << 31));
                table.extend(u(crc32fast::hash(&[*n])));
            }
            *place = (f.len() as u64, table.len() as u32, crc32fast::hash(&table));
            f.extend(table);
            f.extend(units);
        }
        let from = CLIP + 0x5000 * u64::from(i);
        let mut r = [u(0), u(i)].concat();
        r.extend([l(from), l(from + 0x4000), l(0x3ff0), l(sound_at)].concat());
        let second = 0x40 + 8 * i;
        r.extend([80, crc32fast::hash(&sound), W, H, FRAMES, 30, 1, W, H, second].map(u).concat());
        r.extend([l(places[0].0), l(places[1].0)].concat());
        r.extend([places[0].1, places[0].2, places[1].1, places[1].2, 0, 1].map(u).concat());
        let mut crc = 0;
        Flat(3).look(&mut |raw| crc = raw.crc()).unwrap();
        r.extend([crc, crc * i].map(u).concat());
        assert_eq!(r.len(), 128);
        records.extend(r);
    }
    let mut index = vec![0; 64];
    index[..14].copy_from_slice(b"a/some.archive");
    index.extend(records);
    let at = f.len() as u64;
    f.extend(&index);
    let len = f.len() as u64;
    let head = [b"BMFILMS1".to_vec(), u(2).to_vec(), u(2).to_vec(), l(at).to_vec(), l(index.len() as u64).to_vec(), u(crc32fast::hash(&index)).to_vec(), u(1).to_vec(), l(len).to_vec()].concat();
    f[..head.len()].copy_from_slice(&head);
    f
}

fn pack(bytes: &[u8]) -> Result<FilmPack, String> {
    static N: AtomicU32 = AtomicU32::new(0);
    let name = format!("films-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
    let path = std::env::temp_dir().join(name);
    std::fs::write(&path, bytes).unwrap();
    let pack = FilmPack::open(&path);
    // (an open file goes once it is closed)
    let _ = std::fs::remove_file(&path);
    pack
}

/// A flat picture: grey, as light as the frame's number says.
struct Flat(u16);

impl Picture for Flat {
    fn look(&self, with: &mut dyn FnMut(&Raw<'_>)) -> Result<(), String> {
        let (w, h) = (W as usize, H as usize);
        let luma = vec![(64 + 40 * self.0) << 6; w * h];
        let chroma = vec![512u16 << 6; w * h / 2];
        with(&Raw { width: w, height: h, luma: &luma, luma_stride: w, chroma: &chroma, chroma_stride: w });
        Ok(())
    }
}

#[derive(Default)]
struct Plan {
    /// The decoder fails at this unit; no decoder can be made.
    bad: AtomicU32,
    none: AtomicBool,
}

struct Fake(Arc<Plan>, std::collections::VecDeque<u16>);

impl Decoder for Fake {
    fn decode(&mut self, unit: &[u8]) -> Result<(), String> {
        if u32::from(unit[0]) == self.0.bad.load(Ordering::Relaxed) {
            return Err("a bad unit".into());
        }
        self.1.push_back(unit[0].into());
        Ok(())
    }

    fn picture(&mut self) -> Result<Option<Box<dyn Picture>>, String> {
        Ok(self.1.pop_front().map(|n| Box::new(Flat(n)) as Box<dyn Picture>))
    }
}

/// What the library's handle and the title's buffers look like.
#[repr(C, align(16))]
struct Handle([u8; 0x200], [u64; 2]);

fn put(h: *mut Handle, at: usize, v: u32) {
    // SAFETY: a field of the handle above.
    unsafe { h.cast::<u8>().add(at).cast::<u32>().write(v) };
}

fn get(h: *mut Handle, at: usize) -> u32 {
    // SAFETY: as above.
    unsafe { h.cast::<u8>().add(at).cast::<u32>().read() }
}

/// 1: open (the argument is where the second frame starts), 2: close, 3: do a frame, 4 and 5: the same by threads.
unsafe fn library(f: usize, args: &[u64]) -> u64 {
    match f {
        1 => {
            let h = Box::into_raw(Box::new(Handle([0; 0x200], [0x31, args[0] | 1])));
            for (at, v) in [(0, W), (4, H), (8, FRAMES), (0x44, 1)] {
                put(h, at, v);
            }
            // SAFETY: the handle just made, and its own table.
            unsafe { h.cast::<u8>().add(0x1c8).cast::<u64>().write(&raw const (*h).1 as u64) };
            h as u64
        }
        2 => {
            // SAFETY: the handle, for the last time.
            drop(unsafe { Box::from_raw(args[0] as *mut Handle) });
            0
        }
        _ => 7 + f as u64,
    }
}

const LIBRARY: Library = Library { call: library, open: 1, close: 2, do_frame: 3, do_async: 4, wait_async: 5 };

static WROTE: AtomicU64 = AtomicU64::new(0);

fn films(plan: &Arc<Plan>) -> Films {
    let plan = plan.clone();
    let make: Arc<Make> = Arc::new(move |_| {
        if plan.none.load(Ordering::Relaxed) {
            return Err("none".into());
        }
        Ok(Box::new(Fake(plan.clone(), Default::default())) as Box<dyn Decoder>)
    });
    let mut films = Films::new(pack(&file()).unwrap(), LIBRARY, make, |_, len| {
        WROTE.fetch_add(len as u64, Ordering::Relaxed);
    });
    let ms = Duration::from_millis;
    films.patience = Patience { first: ms(5000), due: ms(5000), jump: ms(5000), late: ms(1) };
    films
}

/// Reads as the title does, from an archive in which every byte is its place's lowest eight bits.
fn read(films: &Films, at: u64, len: usize) -> Vec<u8> {
    let mut out = vec![0xee; len];
    let n = films.read::<()>(0, at, &mut out, |at, out| {
        for (i, o) in out.iter_mut().enumerate() {
            *o = (at + i as u64) as u8;
        }
        Ok(out.len())
    });
    assert_eq!(n, Ok(len));
    out
}

fn plain(at: u64, len: usize) -> Vec<u8> {
    (0..len as u64).map(|i| (at + i) as u8).collect()
}

#[test]
fn a_clip_that_plays_is_read_from_the_film_file_and_the_rest_is_not() {
    let films = films(&Arc::default());
    // nobody has asked for its start yet: the archive's bytes
    assert_eq!(read(&films, CLIP + 0x100, 8), plain(CLIP + 0x100, 8));
    let got = read(&films, CLIP - 16, 0x4000 + 32);
    assert_eq!(got[..16], plain(CLIP - 16, 16));
    assert_eq!(got[16..96], [0xa0; 80]);
    assert_eq!(got[96..16 + 0x4000], vec![0; 0x4000 - 80]);
    assert_eq!(got[16 + 0x4000..], plain(CLIP + 0x4000, 16));
    assert_eq!(read(&films, CLIP + 76, 8), [0xa0, 0xa0, 0xa0, 0xa0, 0, 0, 0, 0]);
    // both clips, and what lies between them
    let got = read(&films, CLIP, 0x5000 + 80);
    assert_eq!(got[..80], [0xa0; 80]);
    assert_eq!(got[0x4000..0x5000], plain(CLIP + 0x4000, 0x1000));
    assert_eq!(got[0x5000..], [0xa1; 80]);
    // an archive that ends early, and one that is not known
    assert_eq!(films.read::<()>(0, CLIP - 16, &mut [0; 64], |_, _| Ok(5)), Ok(5));
    assert_eq!(films.archive(Path::new("A\\Some.archive")), Some(0));
    assert_eq!(films.archive(Path::new("some.archive")), None);
}

#[test]
fn a_clip_without_a_first_picture_stays_the_librarys() {
    let plan = Arc::<Plan>::default();
    plan.bad.store(1, Ordering::Relaxed);
    let films = films(&plan);
    assert_eq!(read(&films, CLIP, 200), plain(CLIP, 200));
    // what is decided for a clip holds: its bytes do not change under a library that has begun to read it
    plan.bad.store(0, Ordering::Relaxed);
    assert_eq!(read(&films, CLIP, 200), plain(CLIP, 200));
    // SAFETY: the made-up library's calls.
    unsafe {
        let h = films.open(&[0x40]);
        assert!(!films.plays(h as usize));
        assert_eq!(get(h as *mut Handle, 0x44), 1, "its video stays on");
        assert_eq!([films.do_frame(&[h]), films.do_async(&[h, 0, 0]), films.wait_async(&[h, 0])], [10, 11, 12]);
        films.close(&[h]);
    }
}

#[test]
fn a_decoder_that_changes_the_samples_is_not_used() {
    let mut bytes = file();
    // the checksum of the first clip's third picture, and the index's own
    let at = u64::from_le_bytes(bytes[16..24].try_into().unwrap()) as usize;
    bytes[at + 64 + 120] ^= 1;
    let crc = crc32fast::hash(&bytes[at..]);
    bytes[32..36].copy_from_slice(&crc.to_le_bytes());
    let mut films = films(&Arc::default());
    films.pack = Arc::new(pack(&bytes).unwrap());
    assert_eq!(read(&films, CLIP, 200), plain(CLIP, 200));
    assert_eq!(read(&films, CLIP + 0x5000, 80), [0xa1; 80]);
    // but for somebody who wants to see it
    films.any_samples = true;
    films.choice[0].store(OPEN, Ordering::Relaxed);
    assert_eq!(read(&films, CLIP, 80), [0xa0; 80]);
}

#[test]
fn films_are_off_unless_asked_for() {
    assert_eq!([None, Some(""), Some("0"), Some("off"), Some("yes")].map(asked), [None; 5]);
    assert_eq!([Some("1"), Some(" on"), Some("any")].map(asked), [Some(false), Some(false), Some(true)]);
    // where the films have no other form they are on without being asked for
    assert_eq!([None, Some(""), Some("0"), Some("any")].map(|v| wanted(v, true)), [Some(false), Some(false), None, Some(true)]);
    assert_eq!([None, Some("on")].map(|v| wanted(v, false)), [None, Some(false)]);
}

#[test]
fn a_clip_that_is_nowhere_else_is_dark_rather_than_missing() {
    let plan = Arc::<Plan>::default();
    plan.none.store(true, Ordering::Relaxed);
    let mut films = films(&plan);
    films.alone = true;
    // the library reads a clip that is whole, though there is no decoder: it plays, and nobody asks the archive
    assert_eq!(read(&films, CLIP, 80), [0xa0; 80]);
    // SAFETY: the made-up library's calls.
    unsafe {
        let h = films.open(&[0x40]);
        assert!(films.plays(h as usize));
        films.close(&[h]);
    }
}

/// `BINKFRAMEBUFFERS` with three buffers of 32 by 16.
#[repr(C, align(16))]
struct Buffers([u32; 72], [[[u8; 512]; 4]; 3]);

fn buffers() -> Box<Buffers> {
    let mut b = Box::new(Buffers([0; 72], [[[0x55; 512]; 4]; 3]));
    b.0[..5].copy_from_slice(&[3, W, H, W / 2, H / 2]);
    for i in 0..3 {
        for p in 0..4 {
            let at = 6 + 20 * i + 4 * p;
            let address = b.1[i][p].as_ptr() as u64;
            b.0[at..at + 4].copy_from_slice(&[address as u32, (address >> 32) as u32, 1, if p % 3 == 0 { W } else { W / 2 }]);
        }
    }
    b
}

/// The luma of a frame's picture as the title is to have it, and its matte.
fn light(frame: u32) -> (u8, u8) {
    let v = f64::from(40 * (frame + 1));
    ((v * 255.0 / 876.0).round() as u8, ((v + 64.0) * 255.0 / 1023.0).round() as u8)
}

/// All of a plane is one value, `v` or (from rounding) one beside it.
fn flat(plane: &[u8], v: u8) -> bool {
    plane[0].abs_diff(v) <= 1 && plane.iter().all(|&p| p == plane[0])
}

#[test]
fn pictures_go_where_the_library_would_have_put_them() {
    let films = films(&Arc::default());
    read(&films, CLIP + 0x5000, 80);
    let mut b = buffers();
    // SAFETY: the made-up library's calls, and the fields it would write.
    unsafe {
        let h = films.open(&[0x48]);
        let (bink, handle) = (h as usize, h as *mut Handle);
        assert!(films.plays(bink));
        assert_eq!(get(handle, 0x44), 0, "the library's own video is off");
        assert_eq!(films.do_frame(&[h]), 10, "nothing registered: nothing written");
        (bink as *mut u8).add(0xb0).cast::<u64>().write(&raw const *b as u64);
        // on from the first, a jump back, one ahead, over the end; and a jump that ends in the buffer it began in
        for (n, frame) in [0, 1, 2, 7, 3, 4, 9, 0, 1, 6].into_iter().enumerate() {
            let buffer = if n == 9 { 8 % 3 } else { n % 3 };
            put(handle, 0x10, frame + 1);
            b.0[5] = buffer as u32;
            let before = WROTE.load(Ordering::Relaxed);
            assert_eq!(films.do_async(&[h, 0, 0]), 1);
            assert_eq!(films.wait_async(&[h, 0]), 1);
            let (y, a) = light(frame);
            let [luma, red, blue, matte] = &b.1[buffer];
            assert!(flat(luma, y) && flat(matte, a), "frame {frame}: {} {} for {y} {a}", luma[0], matte[0]);
            assert_eq!((red[..128].to_vec(), blue[..128].to_vec()), (vec![128; 128], vec![128; 128]));
            assert!(red[128..].iter().all(|&v| v == 0x55), "written past the plane");
            assert!(WROTE.load(Ordering::Relaxed) >= before + 512 + 128 + 128 + 512, "the graphics side is told");
            // asked for the same frame again, the library does nothing, and nor is anything written here
            b.1[buffer][0][0] = 1;
            films.do_frame(&[h]);
            assert_eq!(b.1[buffer][0][0], 1);
        }
        assert_eq!(films.done(bink).map(|d| (d.shown, d.late)), Some((10, 0)));
        films.close(&[h]);
        assert!(!films.plays(bink));
    }
}

#[test]
fn a_decoder_that_fails_leaves_the_last_picture_and_the_title_goes_on() {
    let plan = Arc::<Plan>::default();
    let mut films = films(&plan);
    let ms = Duration::from_millis;
    films.patience = Patience { due: ms(300), jump: ms(300), late: ms(1), ..films.patience };
    read(&films, CLIP, 80);
    plan.bad.store(6, Ordering::Relaxed);
    let mut b = buffers();
    // SAFETY: as above.
    unsafe {
        let h = films.open(&[0x40]);
        let handle = h as *mut Handle;
        (h as *mut u8).add(0xb0).cast::<u64>().write(&raw const *b as u64);
        let started = Instant::now();
        for frame in 0..8 {
            put(handle, 0x10, frame + 1);
            b.0[5] = frame % 3;
            films.do_frame(&[h]);
            assert!(flat(&b.1[frame as usize % 3][0], light(frame.min(4)).0), "frame {frame}");
        }
        let done = films.done(h as usize).unwrap();
        assert_eq!((done.shown, done.late), (8, 3));
        assert!(started.elapsed() < ms(2000), "the title was held up: {:?}", started.elapsed());
        // it works again: the film goes on
        plan.bad.store(0, Ordering::Relaxed);
        films.patience.late = ms(5000);
        put(handle, 0x10, 9);
        b.0[5] = 2;
        films.do_frame(&[h]);
        assert!(flat(&b.1[2][0], light(8).0));
        films.close(&[h]);
        // no picture at all: black
        plan.none.store(true, Ordering::Relaxed);
        drop(lock(&films.spare).take());
        films.patience.jump = ms(1);
        let h = films.open(&[0x40]);
        (h as *mut u8).add(0xb0).cast::<u64>().write(&raw const *b as u64);
        put(h as *mut Handle, 0x10, 1);
        films.do_frame(&[h]);
        assert_eq!((b.1[2][0], &b.1[2][1][..128]), ([0; 512], &[128; 128][..]));
        films.close(&[h]);
    }
}

#[test]
fn a_file_that_is_damaged_is_refused() {
    let good = file();
    assert!(pack(&good).is_ok());
    let refused = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut bytes = good.clone();
        change(&mut bytes);
        pack(&bytes).err().is_some_and(|e| !e.is_empty())
    };
    assert!(refused(&|b| b[0] = 0));
    assert!(refused(&|b| b[8] = 1));
    assert!(refused(&|b| b.truncate(good.len() - 1)));
    assert!(refused(&|b| b.truncate(20)));
    assert!(refused(&|b| *b.last_mut().unwrap() ^= 1));
    // a sound clip or a picture that is damaged is found when it is read
    let mut bytes = good.clone();
    bytes[64 + 3] ^= 1;
    let p = pack(&bytes).unwrap();
    assert!(p.check_sound(&p.clips[0]).is_err() && p.check_sound(&p.clips[1]).is_ok());
    let stream = p.stream(&p.clips[1], true).unwrap();
    assert!(stream.full && stream.units.iter().filter(|u| u.key).count() == 3);
    assert!(p.stream(&p.clips[0], true).is_err());
    let mut unit = Vec::new();
    p.unit(&stream.units[2], &mut unit).unwrap();
    assert_eq!(unit, [3]);
}

/// A film that has fallen behind is asked for one frame after the other, each too far on for the last: as long as no
/// key frame lies between, the decoder keeps what it has done instead of beginning again at the same key frame.
#[test]
fn a_jump_ahead_goes_on_where_the_decoder_is() {
    let made = Arc::<AtomicU32>::default();
    let count = made.clone();
    let make: Arc<Make> = Arc::new(move |_| {
        count.fetch_add(1, Ordering::Relaxed);
        Ok(Box::new(Fake(Arc::default(), Default::default())) as Box<dyn Decoder>)
    });
    let long = std::time::Duration::from_secs(20);
    let patience = Patience { first: long, due: long, jump: long, late: long };
    let play = |keys: u8, frames: &[u32]| {
        made.store(0, Ordering::Relaxed);
        let pack = Arc::new(pack(&file_with(keys)).unwrap());
        // (the second clip has a matte: two decoders)
        let mut player = super::player::Player::start(pack.clone(), pack.clips[1].clone(), make.clone(), false).unwrap();
        for &frame in frames {
            let shown = player.show(frame, patience).unwrap();
            shown.colour.look(&mut |raw| assert_eq!(raw.luma[0] >> 6, 64 + 40 * (frame as u16 + 1))).unwrap();
        }
        made.load(Ordering::Relaxed)
    };
    assert_eq!(play(FRAMES as u8, &[0, 9]), 2, "no key frame on the way: on it goes");
    assert_eq!(play(4, &[0, 9]), 4, "a key frame on the way is a short cut");
    assert_eq!(play(FRAMES as u8, &[0, 9, 4]), 2, "over the end the decoder is at the start by itself");
    assert_eq!(play(FRAMES as u8, &[0, 5, 3]), 4, "back: from the key frame");
}

/// Any order of frames, asked for as fast as it goes: each picture comes, and it is the right one. The title waits
/// for a lost wake-up as long as `Patience` lets it, so there must be none.
#[test]
fn every_jump_ends_at_its_picture() {
    let plan = Arc::<Plan>::default();
    let made = Arc::<AtomicU32>::default();
    let count = made.clone();
    let make: Arc<Make> = Arc::new(move |_| {
        count.fetch_add(1, Ordering::Relaxed);
        Ok(Box::new(Fake(plan.clone(), Default::default())) as Box<dyn Decoder>)
    });
    let pack = Arc::new(pack(&file()).unwrap());
    let long = std::time::Duration::from_secs(20);
    let patience = Patience { first: long, due: long, jump: long, late: long };
    let mut seed = 0x2545_f491u32;
    let mut next = |n: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed % n
    };
    for clip in &pack.clips {
        let mut player = super::player::Player::start(pack.clone(), clip.clone(), make.clone(), false).unwrap();
        let mut frame = 0;
        for i in 0..5000 {
            // the next one, one a little further on, or any
            frame = (frame + [1, 1, 2, 1 + next(FRAMES)][next(4) as usize]) % FRAMES;
            for _ in 0..next(4) * next(200) {
                std::hint::spin_loop();
            }
            let shown = player.show(frame, patience).unwrap_or_else(|| panic!("step {i}: no picture of {frame}"));
            shown.colour.look(&mut |raw| assert_eq!(raw.luma[0] >> 6, 64 + 40 * (frame as u16 + 1), "step {i}")).unwrap();
            assert_eq!(shown.matte.is_some(), clip.has_matte());
        }
    }
    // (a jump makes a decoder: there were many)
    assert!(made.load(Ordering::Relaxed) > 1000, "{made:?}");
}
