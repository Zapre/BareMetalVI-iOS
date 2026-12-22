// Movies offline where more goes wrong than a clean hole: tables that do not decode, disks that fail once, clips
// nothing can be made of, several readers at a time, headers of nonsense.
use super::clip_tests::{Frame, archive_of, clip_of, frames_of, load};
use super::gap_tests::{ENDS, KEEPS, PAGE, Title, log_of, open_with};
use super::*;
use crate::modules::gpk::gaps::Policy;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

/// Local files only, over any source.
fn offline<S: Source>(pack: Pack<S>, name: &str, dir: &str, policy: Policy) -> Pack<S> {
    let mut pack = pack.keep_misses(name, scratch(dir).join("a.gpk.more"));
    let more = pack.more.as_mut().unwrap();
    (more.local_only, more.gaps) = (true, policy);
    pack
}

/// The clip's header is there and nothing is known to be missing, but a page of its table does not decode. Zeros in
/// the table make the library ask for a huge buffer and give up, and what waits for the movie waits for good.
#[test]
fn a_table_that_does_not_decode_is_no_table() {
    let clip = clip_of(&[400; 3000], 150, 0, 0x4_0012, 8);
    let (image, at) = archive_of(std::slice::from_ref(&clip));
    for page in [1, 2] {
        let bad = at[0] as usize + page * PAGE;
        let mut data = image.clone();
        data[bad..bad + PAGE].fill(0x5A);
        let row = |(i, page): (usize, &[u8])| {
            let (from, len) = (i * PAGE, page.len() as u32);
            let codec = if from == bad { XZ } else { RAW };
            (len, len, 48 + from as u64, len, codec, 0)
        };
        let rows: Vec<Row> = image.chunks(PAGE).enumerate().map(row).collect();
        for (policy, frames) in [(ENDS, 30), (KEEPS, 3000)] {
            let pack = Pack::open(pack_of(&data, &rows, None)).unwrap();
            let pack = offline(pack, "movies.rpf", "edge-table", policy);
            let mut title = Title::of(&pack);
            let Ok(Some(served)) = load(&mut title, at[0]) else {
                panic!("does not play")
            };
            assert_eq!(title.clock, Duration::ZERO);
            assert_eq!(frames_of(&served, &clip).len(), frames, "page {page}");
        }
    }
}

/// The same for a table from an overlay whose bytes fail their check: found out only by reading it.
#[test]
fn a_table_that_fails_its_check_is_no_table() {
    let clip = clip_of(&[400; 3000], 150, 0, 0x4_0012, 8);
    let (image, at) = archive_of(std::slice::from_ref(&clip));
    let hole = (at[0] + PAGE as u64, at[0] + 2 * PAGE as u64);
    let bytes = image[hole.0 as usize..hole.1 as usize].to_vec();
    let mut torn = overlay_of(image.len() as u64, &[(hole.0, bytes)]);
    *torn.last_mut().unwrap() ^= 1;
    let pack = open_with("movies.rpf", &image, &[hole], ENDS);
    std::fs::write(&pack.more.as_ref().unwrap().path, &torn).unwrap();
    let mut title = Title::of(&pack);
    let Ok(Some(served)) = load(&mut title, at[0]) else {
        panic!("does not play")
    };
    assert_eq!(title.clock, Duration::ZERO);
    assert_eq!(frames_of(&served, &clip), [Frame::Dark; 30]);
}

/// A clip that is known for one, but of a kind no picture was tried for, with a hole in its table: nothing can be
/// made of it and its reads stay as they are. Its pages must not be taken for the first ones of other clips.
#[test]
fn no_clip_starts_inside_another() {
    let clip = clip_of(&[400; 3000], 150, 0, 0x4_0011, 8);
    let (image, at) = archive_of(std::slice::from_ref(&clip));
    let page = |k: u64| at[0] + k * PAGE as u64;
    let holes = [(page(1), page(2)), (page(100), page(101))];
    let pack = open_with("movies.rpf", &image, &holes, ENDS);
    for k in 0..(image.len() as u64 - at[0]) / PAGE as u64 {
        let (from, mut out) = (page(k), vec![0; PAGE]);
        let read = pack.read_file(from, &mut out);
        match holes.contains(&(from, from + PAGE as u64)) {
            true => assert!(read.is_err(), "page {k} is not there: {:?}", &out[..4]),
            false => {
                assert_eq!(read.unwrap(), PAGE);
                assert!(out == image[from as usize..from as usize + PAGE]);
            }
        }
    }
}

/// A file whose `fails`-th read from now on fails, once.
struct Shaky {
    data: Vec<u8>,
    fails: AtomicU64,
}

impl Source for Shaky {
    fn size(&self) -> std::io::Result<u64> {
        self.data.size()
    }
    fn read_at(&self, at: u64, out: &mut [u8]) -> std::io::Result<()> {
        if self.fails.fetch_sub(1, Relaxed) == 1 {
            return Err(std::io::Error::other("once"));
        }
        self.data.read_at(at, out)
    }
}

/// A disk that fails once, wherever that hits: the title asks again, and gets what it would have got.
#[test]
fn a_disk_error_changes_nothing() {
    let clip = clip_of(&[400; 3000], 150, 1, 0x4_0012, 8);
    let (image, at) = archive_of(std::slice::from_ref(&clip));
    let hole = (at[0] + 900_000, at[0] + 900_001);
    let whole = open_with("movies.rpf", &image, &[hole], ENDS);
    let Ok(Some(right)) = load(&mut Title::of(&whole), at[0]) else {
        panic!("does not play")
    };
    let mut hit = 0;
    for nth in 1..60 {
        let source = Shaky {
            data: whole.src.clone(),
            fails: AtomicU64::new(u64::MAX / 2),
        };
        let pack = Pack::open(source).unwrap();
        let pack = offline(pack, "movies.rpf", "edge-shaky", ENDS);
        pack.src.fails.store(nth, Relaxed);
        let mut title = Title::of(&pack);
        let served = load(&mut title, at[0]).ok().flatten();
        assert!(
            served.is_some(),
            "stands still after an error in read {nth}"
        );
        assert!(
            served.as_ref() == Some(&right),
            "other bytes after an error in read {nth}"
        );
        hit += u32::from(!title.clock.is_zero());
    }
    assert!(hit > 10, "{hit} runs met the error");
}

/// The same where the overlay's file cannot be read for a moment: the clip is not given up for that.
#[test]
fn an_overlay_error_changes_nothing() {
    let clip = clip_of(&[400; 3000], 150, 0, 0x4_0012, 8);
    let (image, at) = archive_of(std::slice::from_ref(&clip));
    let hole = (at[0] + PAGE as u64, at[0] + 2 * PAGE as u64);
    let bytes = image[hole.0 as usize..hole.1 as usize].to_vec();
    let overlay = overlay_of(image.len() as u64, &[(hole.0, bytes)]);
    let pack = open_with("movies.rpf", &image, &[hole], ENDS);
    let path = pack.more.as_ref().unwrap().path.clone();
    std::fs::write(&path, &overlay).unwrap();
    let mut page = vec![0; PAGE];
    pack.read_plain(hole.0, &mut page).unwrap(); // (it has passed its check)
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(16).unwrap();
    let error = pack.read_file(at[0], &mut page).unwrap_err().error;
    let why = format!(
        "gpk: offline overlay read failed in movies.rpf at {:#x}",
        hole.0
    );
    assert_eq!(error.to_string(), why);
    write_at(&file, 0, &overlay).unwrap();
    let served = load(&mut Title::of(&pack), at[0]).ok().flatten();
    assert!(served.as_ref() == Some(&clip));
}

/// Many threads open and read the same clips at the same time, beside one that is stuck at another hole.
#[test]
fn many_readers_get_the_same_clips() {
    let clips: Vec<_> = (0..6)
        .map(|k| clip_of(&[2000 + 40 * k; 500], 100, k & 1, 0x4_0013, u64::from(k)))
        .collect();
    let (image, at) = archive_of(&clips);
    let mut holes = Vec::new();
    for (k, &at) in at.iter().enumerate().skip(1) {
        let from = at + 300_000 + 5_000 * k as u64;
        holes.push((from, from + 9_000));
    }
    let alone = open_with("movies.rpf", &image, &holes, ENDS);
    let load_from = |pack: &Pack<Vec<u8>>, at| load(&mut Title::of(pack), at).ok().flatten();
    let right: Vec<_> = at.iter().map(|&a| load_from(&alone, a).unwrap()).collect();
    for _ in 0..20 {
        let pack = open_with("movies.rpf", &image, &holes, ENDS);
        let start = std::sync::Barrier::new(8);
        std::thread::scope(|s| {
            for t in 0..8 {
                let (pack, start, right, at) = (&pack, &start, &right, &at);
                s.spawn(move || {
                    start.wait();
                    for k in 0..6 {
                        let k = if t % 2 == 0 { k } else { 5 - k };
                        assert!(load_from(pack, at[k]).as_ref() == Some(&right[k]));
                    }
                });
            }
        });
    }
}

/// Bytes that look like a clip's header, with nonsense in the header or the table: no read hangs or panics, and what
/// comes back for a place is the same every time.
#[test]
fn nonsense_in_a_header_does_no_harm() {
    let mut seed = 77u64;
    for round in 0..3000 {
        let mut any = |to: u64| step(&mut seed) % to;
        let sizes: Vec<u32> = (0..1 + any(400))
            .map(|_| 4 * (4 + any(300)) as u32)
            .collect();
        let mut clip = clip_of(&sizes, 1 + any(90) as usize, any(3) as u32, 0x4_0012, round);
        let words = (48 + 12 * u32_at(&clip, 40) as u64 + 4 * (sizes.len() as u64 + 1)) / 4;
        for _ in 0..1 + any(3) {
            // (a word of the header, of the table, or its last one)
            let k = match any(3) {
                0 => 1 + any(11),
                1 => 12 + any(words - 12),
                _ => words - 1,
            } as usize;
            let old = u32_at(&clip, 4 * k);
            let new = [
                0,
                1,
                u32::MAX,
                old ^ 1,
                old.wrapping_add(4),
                old / 2,
                any(1 << 33) as u32,
            ];
            let new = new[any(7) as usize];
            clip[4 * k..4 * k + 4].copy_from_slice(&new.to_le_bytes());
        }
        let (image, at) = archive_of(&[clip]);
        let from = at[0] + any(image.len() as u64 - at[0]);
        let hole = (from, (from + 1 + any(9000)).min(image.len() as u64));
        let policy = [ENDS, KEEPS][any(2) as usize];
        let pack = open_with("movies.rpf", &image, &[hole], policy);
        let read = |from: u64, pages: u64| {
            let mut out = vec![0; pages as usize * PAGE];
            let read = pack.read_file(from, &mut out).ok();
            read.map(|n| out[..n].to_vec())
        };
        let first = read(at[0], 1);
        let all: Vec<_> = (1..(image.len() / PAGE) as u64)
            .map(|p| read(p * PAGE as u64, 1))
            .collect();
        assert!(first.is_none() || first == all[0], "round {round}");
        for (p, page) in (1..).zip(&all) {
            assert!(
                page.is_none() || *page == read(p * PAGE as u64, 1),
                "round {round}, page {p}"
            );
        }
        let _ = read(at[0], 64);
    }
}

/// With local files only and the setting left alone: the bytes, errors and lines of a plain read, every time.
#[test]
fn without_the_setting_a_movie_is_read_as_before() {
    let clip = clip_of(&[900; 600], 100, 1, 0x4_0012, 5);
    let (image, at) = archive_of(&[clip]);
    let holes = [(at[0], at[0] + 4096), (at[0] + 200_000, at[0] + 230_000)];
    let pack = open_with("movies.rpf", &image, &holes, Policy::Plain);
    let (before, mut seed, mut refused) = (clips::made_here(), 9, 0);
    for _ in 0..600 {
        let from = step(&mut seed) % image.len() as u64 / PAGE as u64 * PAGE as u64;
        let len = ((1 + step(&mut seed) as usize % 9) * PAGE).min(image.len() - from as usize);
        let (mut a, mut b) = (vec![0xEE; len], vec![0xEE; len]);
        let (mut new, mut old) = (None, None);
        let mut lines = log_of(|| new = Some(pack.read_file(from, &mut a)));
        let expected = log_of(|| old = Some(pack.read_plain(from, &mut b)));
        if let Some(Err(error)) = &old {
            let line = lines.pop().unwrap();
            assert_eq!(
                line,
                format!("ERROR ReadFile on a packed file failed: {error} offset={from} len={len}")
            );
            let new = new.unwrap().unwrap_err();
            assert_eq!(
                (new.pause(), new.error.to_string()),
                (Duration::ZERO, error.to_string())
            );
            refused += 1;
        } else {
            assert_eq!(new.unwrap().unwrap(), len);
        }
        assert!(a == b && lines == expected);
    }
    assert!(refused > 50);
    assert_eq!(clips::made_here(), before);
}
