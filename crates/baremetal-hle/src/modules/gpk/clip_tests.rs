// Movies with holes in the offline files, as the title loads them.
use super::gap_tests::{ENDS, KEEPS, PAGE, Stuck, Title, log_of, open_with};
use super::*;
use crate::modules::gpk::gaps::Policy;
use std::time::Duration;

/// A clip as the title's movies are laid out, with frames of noise: the format around them counts here, not the
/// pictures. Key frames are `every` frames apart; `sizes` gives each frame's size.
pub(super) fn clip_of(sizes: &[u32], every: usize, tracks: u32, flags: u32, seed: u64) -> Vec<u8> {
    let n = sizes.len() as u32;
    let table = 48 + 12 * tracks as usize;
    let first = table + 4 * (sizes.len() + 1);
    let size = first + sizes.iter().sum::<u32>() as usize;
    let mut seed = seed;
    let mut b: Vec<u8> = (0..size).map(|_| step(&mut seed) as u8).collect();
    b[..4].copy_from_slice(b"KB2n");
    let largest = *sizes.iter().max().unwrap();
    for (k, v) in [
        size as u32 - 8,
        n,
        largest,
        n,
        1280,
        720,
        30,
        1,
        flags,
        tracks,
        7,
    ]
    .into_iter()
    .enumerate()
    {
        b[4 + 4 * k..8 + 4 * k].copy_from_slice(&v.to_le_bytes());
    }
    let mut at = first as u32;
    for k in 0..=sizes.len() {
        let key = k < sizes.len() && k % every == 0;
        b[table + 4 * k..table + 4 * k + 4].copy_from_slice(&(at | u32::from(key)).to_le_bytes());
        at += sizes.get(k).copied().unwrap_or(0);
    }
    b
}

/// An archive with the clips one behind the other on pages of their own, behind a page that is no clip. Returns
/// where each clip starts.
pub(super) fn archive_of(clips: &[Vec<u8>]) -> (Vec<u8>, Vec<u64>) {
    let (mut image, mut at) = (vec![0x11; PAGE], Vec::new());
    for clip in clips {
        at.push(image.len() as u64);
        image.extend_from_slice(clip);
        image.resize(image.len().next_multiple_of(PAGE), 0);
    }
    (image, at)
}

/// What the movie library reads of the clip at `at`, as it was traced on a PC: 44 bytes, 4 more, the table, the rest
/// of the first 128 KiB, then blocks of 128 KiB, and nothing behind the size the clip gives. `None`: it does not
/// take the bytes for a clip.
pub(super) fn load<S: Source>(title: &mut Title<'_, S>, at: u64) -> Result<Option<Vec<u8>>, Stuck> {
    let mut clip = vec![0; 48];
    title.for_library(at, &mut clip[..44])?;
    title.for_library(at + 44, &mut clip[44..])?;
    let (frames, tracks) = (u32_at(&clip, 8) as usize, u32_at(&clip, 40) as usize);
    if &clip[..3] != b"KB2" || frames == 0 {
        return Ok(None);
    }
    let size = u32_at(&clip, 4) as usize + 8;
    let table = 48 + 12 * tracks + 4 * (frames + 1);
    clip.resize(size, 0);
    let (mut have, blocks) = (48, (128 << 10..size).step_by(128 << 10));
    for to in [table.min(size)].into_iter().chain(blocks).chain([size]) {
        if to > have {
            title.for_library(at + have as u64, &mut clip[have..to])?;
            have = to;
        }
    }
    Ok(Some(clip))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Frame {
    /// The clip's own, byte for byte.
    Own,
    /// One dark picture, a key frame, no sound.
    Dark,
    /// The picture before it once more, no sound.
    Again,
    /// Zeros.
    Nothing,
}
use Frame::{Again, Dark, Nothing, Own};

/// Takes a served clip apart as the library does, and checks all it relies on: the numbers of the header, the
/// places in the table, frames that are the clip's own (`clip`, as it was made) or well-formed dark ones, and that
/// no frame is shown that builds on one that is not there.
pub(super) fn frames_of(served: &[u8], clip: &[u8]) -> Vec<Frame> {
    let word = |b: &[u8], k: usize| u32_at(b, 4 * k);
    let (n, tracks) = (word(served, 2) as usize, word(served, 10) as usize);
    let size = (word(served, 5) as usize, word(served, 6) as usize);
    let (dark, again) = (
        dark_picture(size.0, size.1, word(served, 9)),
        again_picture(size.0, size.1, word(served, 9)),
    );
    assert_eq!(word(served, 4) as usize, n);
    assert_eq!(word(served, 1) as usize + 8, served.len());
    let table = 48 + 12 * tracks;
    let place = |k: usize| u32_at(served, table + 4 * k);
    let first = (place(0) & !1) as usize;
    assert_eq!(
        first,
        table + 4 * (n + 1),
        "the first frame is right behind the table"
    );
    assert_eq!(
        place(n) as usize,
        served.len(),
        "the last place is the clip's end"
    );
    assert!(place(0) & 1 != 0, "starts with a key frame");
    let (own_n, own_table) = (word(clip, 2) as usize, 48 + 12 * word(clip, 10) as usize);
    let shift = ((own_table + 4 * (own_n + 1)) as u32).wrapping_sub(first as u32);
    // the place of a frame of the clip as it was made; the last one is its end
    let own = |k: usize| u32_at(clip, own_table + 4 * k).wrapping_sub(shift);
    let mut kinds: Vec<Frame> = Vec::new();
    for k in 0..n {
        let (from, to) = ((place(k) & !1) as usize, (place(k + 1) & !1) as usize);
        assert!(from < to && to <= served.len(), "frame {k} has no bytes");
        assert!(
            (to - from) as u32 <= word(served, 3),
            "frame {k} is larger than the largest"
        );
        let frame = &served[from..to];
        let same = k < own_n
            && (own(k), own(k + 1) & !1) == (place(k), to as u32)
            && frame == &clip[from + shift as usize..to + shift as usize];
        if same {
            if place(k) & 1 == 0 {
                assert_eq!(
                    kinds.last(),
                    Some(&Own),
                    "frame {k} builds on one that is not there"
                );
            }
            kinds.push(Own);
            continue;
        }
        assert!(
            frame[..4 * tracks].iter().all(|&b| b == 0),
            "frame {k} has sound"
        );
        let picture = &frame[4 * tracks..];
        assert!(picture.len() >= 4, "frame {k} has no picture");
        let is = |whole: &[u8]| {
            picture.starts_with(whole) && picture[whole.len()..].iter().all(|&b| b == 0)
        };
        // The library reads a key frame differently, and a jump starts at the last one in front of where it goes:
        // so a dark one is marked as one, and what builds on it is not.
        let kind = [(Dark, is(&dark)), (Again, is(&again)), (Nothing, is(&[]))]
            .into_iter()
            .find_map(|(kind, is)| is.then_some(kind));
        let kind = kind.unwrap_or_else(|| panic!("frame {k} is not one of these pictures"));
        assert_eq!(
            place(k) & 1 != 0,
            kind == Dark || kind == Nothing && k == 0,
            "frame {k} is {kind:?}"
        );
        if kind == Again {
            assert!(
                matches!(kinds.last(), Some(Own | Dark | Again)),
                "frame {k} repeats nothing"
            );
        }
        kinds.push(kind);
    }
    kinds
}

/// A picture, made another way than the reader makes it: `slice` gives the bits of so many rows of so many blocks.
fn picture_of(
    (width, height): (usize, usize),
    flags: u32,
    slice: impl Fn(usize, usize) -> String,
) -> Vec<u8> {
    let slices = [2, 0, 4, 8][flags as usize & 3];
    let mut rows = height.div_ceil(32);
    let (mut places, mut body) = (vec![], vec![]);
    for left in (1..=slices).rev() {
        let mine = rows.div_ceil(left);
        rows -= mine;
        let mut bits = slice(mine, width.div_ceil(32));
        bits.push('0');
        while bits.len() % 32 != 0 {
            bits.push('0');
        }
        places.push(4 * slices + body.len());
        body.extend(
            bits.as_bytes()
                .chunks(8)
                .map(|b| b.iter().rev().fold(0, |v, &c| v << 1 | (c - b'0'))),
        );
    }
    let head = 0x6e000 | if flags & 0x10_0000 != 0 { 0x8_0000 } else { 0 };
    let mut picture = (head as u32).to_le_bytes().to_vec();
    let places = places.iter().skip(1);
    picture.extend(places.flat_map(|&p| (p as u32).to_le_bytes()));
    picture.extend(body);
    picture
}

fn dark_picture(width: usize, height: usize, flags: u32) -> Vec<u8> {
    picture_of((width, height), flags, |rows, across| {
        let first = "000011010111111111111100111111100000000000000011000011000";
        first.to_string() + &"0110101".repeat(rows * across - 1)
    })
}

fn again_picture(width: usize, height: usize, flags: u32) -> Vec<u8> {
    picture_of((width, height), flags, |rows, across| {
        ("0000".to_string() + &"1".repeat(across - 1)).repeat(rows)
    })
}

/// Both were played with the title's own movie library on a PC, for every kind of picture its movies have (the dark
/// ones for 1,400 other sizes as well): dark from the first to the last, no error, wherever a jump goes. And the
/// ones that repeat are, byte for byte, those in the title's movies. These are the checksums of what was tried.
#[test]
fn the_pictures_are_the_ones_the_library_was_tried_with() {
    let sizes = [
        (1280, 720),
        (1920, 1080),
        (720, 1280),
        (512, 512),
        (1024, 1024),
        (2560, 1440),
        (512, 256),
        (2048, 558),
        (2048, 512),
        (1080, 1080),
        (1024, 512),
        (2048, 468),
        (512, 384),
        (1407, 1600),
        (1635, 720),
        (1376, 725),
        (3408, 1467),
    ];
    let (mut darks, mut agains) = (Vec::new(), Vec::new());
    for (w, h) in sizes {
        for flags in [0x4_0012, 0x4_0013, 0x14_0012, 0x14_0013] {
            let (dark, again) = clips::pictures(w, h, flags, 0).unwrap();
            let (width, height) = (w as usize, h as usize);
            assert_eq!(
                dark,
                dark_picture(width, height, flags),
                "{w}x{h} {flags:#x}"
            );
            assert_eq!(
                again,
                again_picture(width, height, flags),
                "{w}x{h} {flags:#x}"
            );
            darks.extend_from_slice(&crc32(&dark).to_le_bytes());
            agains.extend_from_slice(&crc32(&again).to_le_bytes());
        }
    }
    assert_eq!(crc32(&darks), 0x92b2_751e, "of all checksums");
    assert_eq!(crc32(&agains), 0x039a_c644, "of all checksums");
    // one clip has two slices
    let (dark, again) = clips::pictures(1024, 1024, 0x4_0010, 0).unwrap();
    assert_eq!((crc32(&dark), crc32(&again)), (0x9b54_d76b, 0x83ec_9498));
    // sizes and slice counts nobody tried have none
    assert!(clips::pictures(1280, 64, 0x4_0012, 0).is_none());
    assert!(clips::pictures(1280, 720, 0x4_0011, 0).is_none());
}

/// With the PC as the source of what is missing, or with no local-only mode at all, `read_file` is `read_plain`:
/// the same bytes, the same errors, no pause, and a clip is read like any other data.
#[test]
fn without_local_files_only_nothing_changes() {
    let _one = MISSES.lock().unwrap_or_else(|e| e.into_inner());
    clear_miss_source();
    let clip = clip_of(&[900; 60], 10, 0, 0x4_0012, 5);
    let (image, at) = archive_of(&[clip]);
    let hole = [(at[0] + 20 * 900, at[0] + 24 * 900)];
    let mut pack = open_with("movies.rpf", &image, &hole, Policy::Plain);
    pack.more.as_mut().unwrap().local_only = false;
    let before = clips::made_here();
    let mut seed = 3;
    for _ in 0..400 {
        let from = step(&mut seed) % image.len() as u64;
        let len = (1 + step(&mut seed) % 30_000).min(image.len() as u64 - from) as usize;
        let (mut a, mut b) = (vec![0; len], vec![0; len]);
        match (pack.read_file(from, &mut a), pack.read_plain(from, &mut b)) {
            (Ok(n), Ok(true)) => assert!(n == len && a == b),
            (Err(refused), Err(error)) => {
                assert_eq!(refused.error.to_string(), error.to_string());
                assert_eq!(refused.pause(), Duration::ZERO);
            }
            other => panic!("{from} (+{len}): {other:?}"),
        }
    }
    assert_eq!(clips::made_here(), before);
    assert!(
        More::new(String::new(), "a.gpk.more".into()).gaps == Policy::Plain,
        "the default"
    );

    // and a source is asked, once, for a read that needs it: the read then succeeds
    struct Image(Vec<u8>);
    impl MissSource for Image {
        fn fetch(&self, _: &str, offset: u64, len: u32) -> std::io::Result<Vec<u8>> {
            Ok(self.0[offset as usize..offset as usize + len as usize].to_vec())
        }
    }
    set_miss_source(Box::new(Image(image.clone())));
    let mut served = vec![0; image.len()];
    assert_eq!(pack.read_file(0, &mut served).unwrap(), image.len());
    clear_miss_source();
    assert!(served == image);
    assert_eq!(clips::made_here(), before);
}

/// Loads the clip at `at` as the library does and takes it apart; `clip` is what was put into the archive.
fn plays(pack: &Pack<Vec<u8>>, at: u64, clip: &[u8]) -> Vec<Frame> {
    let mut title = Title::of(pack);
    let Ok(Some(served)) = load(&mut title, at) else {
        panic!("does not play")
    };
    assert_eq!(
        title.clock,
        Duration::ZERO,
        "a read of the clip was refused"
    );
    // the title opens a clip twice (once for its size) and may play it again: the same bytes every time
    let Ok(again) = load(&mut Title::of(pack), at) else {
        panic!("does not play again")
    };
    assert!(again.as_ref() == Some(&served));
    frames_of(&served, clip)
}

fn of_kinds(kinds: &[(Frame, usize)]) -> Vec<Frame> {
    kinds
        .iter()
        .flat_map(|&(kind, n)| std::iter::repeat_n(kind, n))
        .collect()
}

/// What a clip with this hole did before: the movie thread never comes back from the read.
#[test]
fn a_movie_with_a_hole_stood_still() {
    let clip = clip_of(&[3000; 400], 150, 1, 0x4_0013, 1);
    let (image, at) = archive_of(&[clip]);
    let hole = [(at[0] + 700_000, at[0] + 704_096)];
    for policy in [Policy::Plain, Policy::Wait] {
        let pack = open_with("movies.rpf", &image, &hole, policy);
        assert!(load(&mut Title::of(&pack), at[0]).is_err());
    }
}

/// A clip with nothing missing is read as it is, the first page and the table included, and so is the data around
/// it. Only the rest of its last page may be missing (a phone's packs hold clips to their last byte, and the title
/// reads whole pages): it is zeros then, as in the archive.
#[test]
fn a_whole_movie_is_not_touched() {
    let clips = [
        clip_of(&[5000; 90], 30, 2, 0x4_0013, 1),
        clip_of(&[777; 31], 31, 0, 0x14_0012, 2),
    ];
    let (image, at) = archive_of(&clips);
    let ends: Vec<u64> = at
        .iter()
        .zip(&clips)
        .map(|(at, c)| at + c.len() as u64)
        .collect();
    assert!(ends.iter().all(|e| e % PAGE as u64 != 0));
    let padding: Vec<_> = ends
        .iter()
        .map(|&e| (e, e.next_multiple_of(PAGE as u64)))
        .collect();
    for holes in [&[][..], &padding] {
        let pack = open_with("movies.rpf", &image, holes, ENDS);
        let before = clips::made_here();
        for (clip, &at) in clips.iter().zip(&at) {
            let mut title = Title::of(&pack);
            let Ok(Some(served)) = load(&mut title, at) else {
                panic!("does not play")
            };
            assert!(&served == clip && title.clock == Duration::ZERO);
        }
        let mut served = vec![0; image.len()];
        assert_eq!(pack.read_file(0, &mut served).unwrap(), image.len());
        assert!(served == image);
        assert_eq!(clips::made_here(), before);
    }
}

/// The usual case: a clip is there up to some point, where the run that recorded it left it, and missing from
/// there on. It plays to that point and ends a second later, dark; all that waits for its end goes on.
#[test]
fn a_movie_ends_where_its_data_ends() {
    let clip = clip_of(&[4000; 1400], 150, 2, 0x4_0013, 1);
    let (image, at) = archive_of(&[clip.clone(), clip_of(&[900; 40], 10, 0, 0x4_0012, 2)]);
    let data = 48 + 24 + 4 * 1401;
    // the hole starts inside frame 649, and at its first byte, and takes the first frame with it
    for (missing_from, own) in [
        (data + 649 * 4000 + 1234, 649),
        (data + 649 * 4000, 649),
        (data + 8, 0),
    ] {
        let hole = [(at[0] + missing_from as u64, at[0] + clip.len() as u64)];
        let pack = open_with("movies.rpf", &image, &hole, ENDS);
        assert_eq!(
            plays(&pack, at[0], &clip),
            of_kinds(&[(Own, own), (Dark, 30)])
        );
        // to its full length, if that is asked for
        let pack = open_with("movies.rpf", &image, &hole, KEEPS);
        assert_eq!(
            plays(&pack, at[0], &clip),
            of_kinds(&[(Own, own), (Dark, 1400 - own)])
        );
        // the next clip in the archive starts where it did
        let next = &image[at[1] as usize..];
        assert_eq!(
            plays(&pack, at[1], &next[..u32_at(next, 4) as usize + 8]),
            [Own; 40]
        );
    }
}

/// One page missing in the middle: dark from the frame it is in to the next key frame, then on as before, at the
/// right time. Where that is not worth the wait the clip ends.
#[test]
fn a_movie_plays_on_behind_a_short_hole() {
    let clip = clip_of(&[4000; 900], 150, 1, 0x4_0013, 9);
    let (image, at) = archive_of(std::slice::from_ref(&clip));
    let data = (48 + 12 + 4 * 901) as u64;
    // a few bytes in the page behind the start of a frame, and the frame they are in
    let page = |frame: u64| {
        let from = (at[0] + data + frame * 4000).next_multiple_of(PAGE as u64);
        ((from, from + 100), ((from - at[0] - data) / 4000) as usize)
    };
    // the first byte of a key frame
    let key = |k: u64| {
        let from = at[0] + data + k * 150 * 4000;
        (from, from + 1)
    };
    let kinds = |holes: &[(u64, u64)], policy| {
        let pack = open_with("pack/a/a.rpf", &image, holes, policy);
        plays(&pack, at[0], &clip)
    };
    let (hole, frame) = page(200);
    let on = of_kinds(&[(Own, frame), (Dark, 300 - frame), (Own, 600)]);
    assert_eq!(kinds(&[hole], ENDS), on);
    assert_eq!(kinds(&[hole], KEEPS), on);
    // in the last frames: less than a second is not worth a cut
    let (hole, frame) = page(890);
    let short = of_kinds(&[(Own, frame), (Dark, 900 - frame)]);
    assert_eq!(kinds(&[hole], ENDS), short);
    // two stretches, apart from each other
    let ((a, first), (b, second)) = (page(10), page(400));
    let both = [
        (Own, first),
        (Dark, 150 - first),
        (Own, second - 150),
        (Dark, 450 - second),
        (Own, 450),
    ];
    assert_eq!(kinds(&[a, b], ENDS), of_kinds(&both));
    // the next key frame is missing as well: nine seconds, and it goes on
    let (hole, frame) = page(160);
    let nine = of_kinds(&[(Own, frame), (Dark, 450 - frame), (Own, 450)]);
    assert_eq!(kinds(&[hole, key(2)], ENDS), nine);
    // two of them are: 14 seconds without a picture are too many
    let ends = of_kinds(&[(Own, frame), (Dark, 30)]);
    assert_eq!(kinds(&[hole, key(2), key(3)], ENDS), ends);
    let fourteen = of_kinds(&[(Own, frame), (Dark, 600 - frame), (Own, 300)]);
    assert_eq!(kinds(&[hole, key(2), key(3)], KEEPS), fourteen);
    // five seconds of dark for the few frames there are up to the next hole, and none behind that
    let ((a, first), (b, second)) = (page(605), page(760));
    assert_eq!(kinds(&[a, b], ENDS), of_kinds(&[(Own, first), (Dark, 30)]));
    let all = [
        (Own, first),
        (Dark, 750 - first),
        (Own, second - 750),
        (Dark, 900 - second),
    ];
    assert_eq!(kinds(&[a, b], KEEPS), of_kinds(&all));
}

/// Frames smaller than a dark picture (a clip that hardly moves): one dark picture and repeats of it. With no room
/// even for that the clip's last picture stays, and frames smaller than any of the title's are zeros.
#[test]
fn small_frames_go_dark_too() {
    let (dark, again) = (
        dark_picture(1280, 720, 0x4_0012).len() as u32,
        again_picture(1280, 720, 0x4_0012).len() as u32,
    );
    assert_eq!((dark, again), (860, 152));
    let one = [(Dark, 1), (Again, 38)];
    let cases = [
        // the first half: frame 41 of 80 is missing. The second: its first is, and a second of it is left
        (dark, &[(Dark, 39)][..], &[(Dark, 30)][..]),
        (400, &one, &[(Dark, 30)]),
        (180, &one, &[(Dark, 1), (Again, 29)]),
        (again, &[(Again, 39)], &[(Dark, 1), (Again, 29)]),
        (40, &[(Nothing, 39)], &[(Dark, 1), (Again, 29)]),
    ];
    for (size, first, second) in cases {
        let mut sizes = vec![size; 160];
        (sizes[0], sizes[80]) = (5000, 5000);
        let clip = clip_of(&sizes, 80, 0, 0x4_0012, 4);
        let (image, at) = archive_of(std::slice::from_ref(&clip));
        let start = at[0] + (48 + 4 * 161);
        let hole = start + 5000 + 40 * u64::from(size) + 3;
        let pack = open_with("movies.rpf", &image, &[(hole, hole + 1)], ENDS);
        let expected = [&[(Own, 41)], first, &[(Own, 80)]].concat();
        assert_eq!(plays(&pack, at[0], &clip), of_kinds(&expected), "{size}");
        let hole = start + 5000 + 79 * u64::from(size);
        let pack = open_with("movies.rpf", &image, &[(hole, hole + 1)], ENDS);
        let expected = [&[(Own, 80)], second].concat();
        assert_eq!(plays(&pack, at[0], &clip), of_kinds(&expected), "{size}");
    }
}

/// The header is there, the table is not (all of it, or a part): what the clip looks like is known, its frames are
/// not. A second of dark, or its length.
#[test]
fn a_movie_without_its_table_is_dark() {
    for (frames, policy, played) in [(20, ENDS, 20), (1400, ENDS, 30), (1400, KEEPS, 1400)] {
        for tracks in [0, 2] {
            let clip = clip_of(&vec![4000; frames], 150, tracks, 0x14_0012, 6);
            let (image, at) = archive_of(std::slice::from_ref(&clip));
            let (table, end) = (48 + 12 * u64::from(tracks), clip.len() as u64);
            let last = table + 4 * frames as u64;
            // its first word, its last one, all behind a part of it, and the tracks' own words with it
            for hole in [
                (table, table + 4),
                (last, last + 9),
                (table + 40, end),
                (50, end),
            ] {
                let hole = (at[0] + hole.0, at[0] + hole.1);
                let pack = open_with("movies.rpf", &image, &[hole], policy);
                let kinds = plays(&pack, at[0], &clip);
                assert_eq!(kinds, vec![Dark; played], "{frames} {tracks} {hole:?}");
            }
            // no sound at all if it is not known what its tracks are
            if tracks != 0 {
                let hole = (at[0] + 50, at[0] + 60);
                let pack = open_with("movies.rpf", &image, &[hole], policy);
                let mut page = vec![0; PAGE];
                assert_eq!(pack.read_file(at[0], &mut page).unwrap(), PAGE);
                assert_eq!(u32_at(&page, 40), 0);
            }
        }
    }
}

/// Not even the first page is there. If the movie library asks for it, or if it is in the archive that holds nothing
/// but movies, a second of an empty picture plays. Otherwise the page may be anything, and the read stays a failure.
#[test]
fn an_unknown_movie_is_a_second_of_nothing() {
    let clip = clip_of(&[2000; 300], 150, 1, 0x4_0013, 3);
    let (image, at) = archive_of(&[clip.clone(), clip.clone(), clip.clone()]);
    let hole = [(at[1], at[1] + clip.len() as u64)];
    let pack = open_with("movies.rpf", &image, &hole, ENDS);
    let before = clips::made_here();
    assert_eq!(
        plays(&pack, at[1], &clip),
        of_kinds(&[(Dark, 1), (Again, 29)])
    );
    assert_eq!(clips::made_here(), before + 1);
    // the clips on both sides are whole
    assert_eq!(plays(&pack, at[0], &clip), [Own; 300]);
    assert_eq!(plays(&pack, at[2], &clip), [Own; 300]);
    // it is served inside its own page, whatever its size was: nothing else is known to be the clip's
    let mut page = vec![0; PAGE];
    assert_eq!(pack.read_file(at[1], &mut page).unwrap(), PAGE);
    assert!(u32_at(&page, 4) as usize + 8 <= PAGE);

    // elsewhere it takes the movie library itself to ask for the page
    let elsewhere = open_with("pack/story/story.rpf", &image, &hole, ENDS);
    let mut title = Title::of(&elsewhere);
    title.watched = false;
    assert!(load(&mut title, at[1]).is_err());
    assert_eq!(
        plays(&elsewhere, at[1], &clip),
        of_kinds(&[(Dark, 1), (Again, 29)])
    );
    assert_eq!(plays(&elsewhere, at[0], &clip), [Own; 300]);
    // nor is the head of the archive of movies, or a read of more than a page, taken for a clip
    let headless = open_with("movies.rpf", &image, &[(0, PAGE as u64), hole[0]], ENDS);
    assert!(headless.read_file(0, &mut page).is_err());
    assert!(headless.read_file(at[1], &mut vec![0; 2 * PAGE]).is_err());
}

/// What the overlays hold is there, and what fails its check later is not any more: the clip's table is out by
/// then, so its frames keep their places and are zero where data is lost.
#[test]
fn overlays_fill_a_movie_and_a_bad_range_is_played_over() {
    let clip = clip_of(&[4000; 600], 150, 0, 0x4_0012, 8);
    let (image, at) = archive_of(&[clip.clone()]);
    let hole = (at[0] + (1 << 20), at[0] + (1 << 20) + (256 << 10));
    let bytes = |a: u64, b: u64| image[a as usize..b as usize].to_vec();
    let middle = hole.0 + (128 << 10);
    let overlay = overlay_of(
        image.len() as u64,
        &[
            (hole.0, bytes(hole.0, middle)),
            (middle, bytes(middle, hole.1)),
        ],
    );

    let pack = open_with("movies.rpf", &image, &[hole], ENDS);
    std::fs::write(&pack.more.as_ref().unwrap().path, &overlay).unwrap();
    assert_eq!(plays(&pack, at[0], &clip), [Own; 600]);

    let mut torn = overlay.clone();
    let last = torn.len() - 1;
    torn[last] ^= 1;
    let pack = open_with("movies.rpf", &image, &[hole], ENDS);
    std::fs::write(&pack.more.as_ref().unwrap().path, &torn).unwrap();
    let mut title = Title::of(&pack);
    let Ok(Some(served)) = load(&mut title, at[0]) else {
        panic!("does not play")
    };
    assert!(title.clock == Duration::ZERO && served.len() == clip.len());
    let lost = (middle - at[0]) as usize..(hole.1 - at[0]) as usize;
    assert!(served[lost.clone()].iter().all(|&b| b == 0));
    assert!(served[..lost.start] == clip[..lost.start] && served[lost.end..] == clip[lost.end..]);
}

/// A stream of the pack that does not decode is as good as missing, among a clip's frames and at its start.
#[test]
fn a_movie_goes_on_where_the_pack_does_not_decode() {
    let clip = clip_of(&[4000; 600], 150, 0, 0x4_0012, 8);
    let (image, at) = archive_of(std::slice::from_ref(&clip));
    let served = |bad: std::ops::Range<usize>, watched: bool, name: &str| {
        // rows of one page: the header and what is no clip as it is, a stretch of them as streams of nonsense
        let mut data = image.clone();
        data[bad.clone()].fill(0x5A);
        let row = |(i, page): (usize, &[u8])| {
            let (from, len) = (i * PAGE, page.len() as u32);
            let codec = if bad.contains(&from) { XZ } else { RAW };
            (len, len, 48 + from as u64, len, codec, 0)
        };
        let rows: Vec<Row> = image.chunks(PAGE).enumerate().map(row).collect();
        let mut pack = Pack::open(pack_of(&data, &rows, None))
            .unwrap()
            .keep_misses(name, scratch("clip-bad").join("a.gpk.more"));
        let more = pack.more.as_mut().unwrap();
        (more.local_only, more.gaps) = (true, ENDS);
        let mut title = Title::of(&pack);
        title.watched = watched;
        let served = load(&mut title, at[0]).ok().flatten();
        served.map(|s| (s, title.clock))
    };
    let start = at[0] as usize;
    let lost = start + (1 << 20)..start + (1 << 20) + 8 * PAGE;
    let (whole, clock) = served(lost.clone(), false, "movies.rpf").expect("plays");
    assert!(clock == Duration::ZERO && whole.len() == clip.len());
    let lost = lost.start - start..lost.end - start;
    assert!(whole[lost.clone()].iter().all(|&b| b == 0));
    assert!(whole[..lost.start] == clip[..lost.start] && whole[lost.end..] == clip[lost.end..]);
    // the first page: an unknown clip, where a page read alone can only be a clip's
    let (empty, clock) = served(start..start + PAGE, false, "movies.rpf").expect("plays");
    assert!(clock == Duration::ZERO && empty.len() < PAGE);
    assert!(served(start..start + PAGE, true, "pack/any.rpf").is_some());
    assert!(served(start..start + PAGE, false, "pack/any.rpf").is_none());
}

/// What is missing of a clip is said, and listed for the next pack build, when playing reaches it: every hole, whole
/// and once. A clip that is left before that has the line of its opening only.
#[test]
fn the_holes_a_movie_reaches_are_said_and_listed() {
    let _one = MISSES.lock().unwrap_or_else(|e| e.into_inner());
    let list = scratch("clip-list").join("misses.txt");
    set_miss_list(list.clone());
    let clip = clip_of(&[4000; 1400], 150, 0, 0x4_0012, 8);
    let (image, at) = archive_of(std::slice::from_ref(&clip));
    let hole = |from: u64, to: u64| (at[0] + (from << 20), at[0] + (to << 20));
    let holes = [hole(2, 3), hole(4, 5)];
    let pack = open_with("pack/said/movie.rpf", &image, &holes, ENDS);
    let mut title = Title::of(&pack);
    let mut start = vec![0; 1 << 20];
    let opened = log_of(|| {
        assert!(title.for_library(at[0], &mut start[..PAGE]).is_ok());
        assert!(title.for_library(at[0], &mut start).is_ok());
    });
    // 522 frames up to the first hole, and a second of dark
    let line = format!(
        "WARN gpk: a movie has holes offline: it plays dark over them, and ends at a long one \
         archive=pack/said/movie.rpf offset=4096 size={} missing=2097152 frames=1400 plays=552 dark=30",
        clip.len()
    );
    assert_eq!(opened, [line]);
    let listed = || {
        flush_miss_list();
        let text = std::fs::read_to_string(&list).unwrap_or_default();
        let range = |l: &str| l.split(' ').take(4).collect::<Vec<_>>().join(" ");
        // (other tests write to the same list, if they run at the same time)
        let ours = text.lines().filter(|l| l.contains(" pack/said/movie.rpf "));
        ours.map(range).collect::<Vec<_>>()
    };
    assert!(listed().is_empty());
    let refused = miss_use().refused;
    let said = log_of(|| {
        for _ in 0..3 {
            plays(&pack, at[0], &clip);
        }
    });
    assert_eq!(
        said,
        holes.map(|h| {
            format!(
                "ERROR gpk: required range is missing offline archive=pack/said/movie.rpf offset={} bytes={}",
                h.0,
                h.1 - h.0
            )
        })
    );
    let ranges = holes.map(|h| format!("M pack/said/movie.rpf {} {}", h.0, h.1 - h.0));
    assert_eq!(listed(), ranges);
    assert!(miss_use().refused >= refused + 2);
}

/// Any clips, any holes, any order and size of reads: no read of a clip fails, the same position always gives the
/// same byte, and what the library gets is a clip of the frames that are there and dark ones.
#[test]
fn any_hole_gives_a_whole_clip() {
    let mut seed = 42u64;
    let mut dark = 0;
    for round in 0..150u64 {
        let mut any = |from: u64, to: u64| from + step(&mut seed) % (to - from);
        let clips: Vec<Vec<u8>> = (0..3)
            .map(|_| {
                let (n, largest, every) = (any(1, 700), any(80, 6000), any(1, 200) as usize);
                let sizes: Vec<u32> = (0..n).map(|_| 4 * any(16, largest) as u32).collect();
                let flags = [0x4_0012, 0x4_0013, 0x14_0012, 0x10, 0x4_0011][any(0, 5) as usize];
                clip_of(&sizes, every, any(0, 4) as u32, flags, round)
            })
            .collect();
        let (image, at) = archive_of(&clips);
        // holes of pages and of odd ranges, never in the first page of the archive
        let mut holes: Vec<(u64, u64)> = Vec::new();
        for _ in 0..any(0, 6) {
            let from = any(PAGE as u64, image.len() as u64);
            let to = (from + [1, 700, 4096, 65_536, 1 << 20][any(0, 5) as usize])
                .min(image.len() as u64);
            match any(0, 2) {
                0 => holes.push((from, to)),
                _ => holes.push((
                    from / 4096 * 4096,
                    to.next_multiple_of(4096).min(image.len() as u64),
                )),
            }
        }
        holes.sort_unstable();
        let mut apart: Vec<(u64, u64)> = Vec::new();
        for (a, b) in holes {
            match apart.last_mut() {
                Some(last) if a <= last.1 => last.1 = last.1.max(b),
                _ => apart.push((a, b)),
            }
        }
        let policy = [ENDS, KEEPS][any(0, 2) as usize];
        let pack = open_with("movies.rpf", &image, &apart, policy);
        for (clip, &at) in clips.iter().zip(&at) {
            let mut title = Title::of(&pack);
            let served = match load(&mut title, at) {
                Ok(Some(served)) => served,
                other => panic!("round {round}: {at} does not play: {}", other.is_ok()),
            };
            assert_eq!(title.clock, Duration::ZERO, "round {round}");
            let whole = apart
                .iter()
                .all(|h| h.1 <= at || h.0 >= at + clip.len() as u64);
            assert_eq!(served == *clip, whole, "round {round}");
            dark += u64::from(!whole);
            // (a clip of a kind the library was not tried with has no dark picture: its places stay, zeros)
            if u32_at(&served, 36) & 3 != 1 {
                frames_of(&served, clip);
            }
            // its pages in any order, and what is behind its end in its last page
            for _ in 0..20 {
                let a = any(0, served.len() as u64) as usize / PAGE * PAGE;
                let n = ((1 + any(0, 40) as usize) * PAGE)
                    .min((served.len() - a).next_multiple_of(PAGE));
                let mut out = vec![0xEE; n];
                assert_eq!(
                    pack.read_file(at + a as u64, &mut out)
                        .map_err(|r| r.error.to_string()),
                    Ok(n)
                );
                let here = n.min(served.len() - a);
                assert!(
                    out[..here] == served[a..a + here],
                    "round {round}: {a} (+{n})"
                );
                assert!(out[here..].iter().all(|&b| b == 0));
            }
        }
    }
    assert!(dark > 100, "{dark} clips had holes");
}

/// The game's own offline files: loads every movie of a list (a line `<place> <size>` each) as the title does, and
/// writes those with holes to a folder as they are served, to be played with the movie library itself.
#[test]
#[ignore = "reads the game's packs: GPK_MOVIES=<pack>;<overlay .more>;<list>;<folder>;<on|length>"]
fn real_movies_load_without_a_refused_read() {
    let Ok(what) = std::env::var("GPK_MOVIES") else {
        return;
    };
    let [pack, more, list, to, policy] = what.split(';').collect::<Vec<_>>()[..] else {
        panic!("{what}")
    };
    let archive = std::path::Path::new(pack).file_stem().unwrap();
    let archive = archive.to_string_lossy().into_owned();
    let pack = Pack::open(std::fs::File::open(pack).unwrap()).unwrap();
    let mut pack = pack.keep_misses(archive, more.into());
    let more = pack.more.as_mut().unwrap();
    more.local_only = true;
    more.gaps = Policy::Movies {
        keep_length: policy == "length",
    };
    for (i, line) in std::fs::read_to_string(list).unwrap().lines().enumerate() {
        let (at, size) = line.split_once(' ').unwrap();
        let (at, size): (u64, u64) = (at.parse().unwrap(), size.parse().unwrap());
        let (started, before, refused) = (
            std::time::Instant::now(),
            clips::made_here(),
            miss_use().refused,
        );
        let mut title = Title::of(&pack);
        assert!(title.for_library(at, &mut [0; PAGE]).is_ok(), "{at}");
        let (opened, holes) = (started.elapsed(), clips::made_here() != before);
        let mut title = Title::of(&pack);
        let Ok(Some(served)) = load(&mut title, at) else {
            panic!("{at} does not play")
        };
        assert_eq!(title.clock, Duration::ZERO, "a read of {at} was refused");
        println!(
            "movie {i} at {at} of {size}: served {} frames {} holes {holes} (lines {}) opened in {} us, loaded in {} ms",
            served.len(),
            u32_at(&served, 8),
            miss_use().refused - refused,
            opened.as_micros(),
            started.elapsed().as_millis()
        );
        if holes {
            std::fs::write(std::path::Path::new(to).join(format!("{at}.bk2")), &served).unwrap();
        } else {
            assert_eq!(served.len() as u64, size);
        }
    }
}
