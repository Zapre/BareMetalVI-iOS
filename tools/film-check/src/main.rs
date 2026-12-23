//! `film_check <films.bin> <game folder> <Bink2Scarlett.dll> <ffmpeg.exe> <what> ...`: plays clips by the phone's way
//! (`baremetal-hle`'s `modules/films`, FFmpeg in place of the video hardware) and by the title's own library, both
//! with the calls the title makes, and compares. The last argument but one is what to do:
//!
//! | what | |
//! |---|---|
//! | `clips <n>/<of> [more]` | every clip whose number leaves the rest `n`: shape, frame counter and buffers against the original's while it plays, jumps, ends and begins again, and the pictures at each of those places against the original's own planes and its neighbours |
//! | `title <name> <seconds>` | one clip in real time, by the title's own loop (wait, skip, next, pause): late pictures and times |
//! | `faults <name>` | decoders that fail in the middle, are slow, or cannot be made any more |
//! | `speed` | how long writing one picture into the title's buffers takes |
//!
//! `<name>` is an archive's number and the clip's place in it, `0:0x22d8f000`. Exit status 1 if anything differs.
//! Reads the game's archives, writes nothing.
#![allow(dead_code)]

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

#[path = "../../../crates/baremetal-hle/src/modules"]
mod modules {
    pub mod films;
}
mod bink;
mod ffmpeg;
mod said;

use bink::Bink;
use modules::films::{self, Films, pack::{Clip, FilmPack}};

/// Peak signal to noise of two planes over the part that is seen.
fn psnr(a: (&[u8], usize, usize), b: (&[u8], usize, usize), seen: (usize, usize)) -> f64 {
    let mut sum = 0u64;
    for y in 0..seen.1 {
        let (a, b) = (&a.0[y * a.1..][..seen.0], &b.0[y * b.1..][..seen.0]);
        sum += a.iter().zip(b).map(|(&a, &b)| u64::from(a.abs_diff(b)).pow(2)).sum::<u64>();
    }
    if sum == 0 {
        return 99.0;
    }
    10.0 * (255.0 * 255.0 * (seen.0 * seen.1) as f64 / sum as f64).log10()
}

/// The same of the means of squares of 16 by 16 samples: what is left if the coding's own noise is not counted. As the
/// root of the mean square, in steps of 8 bits.
fn drift(a: (&[u8], usize, usize), b: (&[u8], usize, usize), seen: (usize, usize)) -> f64 {
    let (across, down) = (seen.0 / 16, seen.1 / 16);
    let mean = |p: &(&[u8], usize, usize), x: usize, y: usize| {
        (0..16).map(|r| p.0[(16 * y + r) * p.1 + 16 * x..][..16].iter().map(|&v| f64::from(v)).sum::<f64>()).sum::<f64>() / 256.0
    };
    let sum: f64 = (0..across * down).map(|i| (mean(&a, i % across, i / across) - mean(&b, i % across, i / across)).powi(2)).sum();
    (sum / (across * down) as f64).sqrt()
}

struct Check<'a> {
    bink: &'a Bink,
    films: &'static Films,
}

/// The largest [`drift`] that passes for coding.
const MOST_DRIFT: f64 = 3.0;

/// The planes of the buffer that is shown.
type Shown = [Vec<u8>; 4];

fn shown(f: &bink::Film<'_>) -> Shown {
    [0, 1, 2, 3].map(|i| f.buffers.plane(f.buffers.words[5], i).0.to_vec())
}

impl Check<'_> {
    /// Plays a clip by both ways; what differs, and the pictures' qualities (frame, planes).
    fn clip(&self, i: usize, thorough: bool) -> (Vec<String>, Vec<(u32, [f64; 4])>, [f64; 4]) {
        let c: Clip = self.films.pack.clips[i].clone();
        let mut bad = Vec::new();
        let mut quality = Vec::new();
        let size = c.to - c.from;
        // as the title does: open for the size, then to play
        let read = bink::READ.load(Relaxed);
        let shape = {
            let info = self.bink.open(c.archive, c.from, size, true);
            info.shape()
        };
        let mut ours = self.bink.open(c.archive, c.from, size, true);
        let from_archive = bink::READ.load(Relaxed) - read;
        if from_archive != 0 {
            bad.push(format!("{from_archive} bytes were read from the archive"));
        }
        let mut theirs = self.bink.open(c.archive, c.from, size, false);
        if !self.films.plays(ours.at) {
            bad.push("it is not played our way".into());
        }
        let want = theirs.shape();
        if ours.shape() != want || shape != want {
            bad.push(format!("shape {:?} for {want:?}", ours.shape()));
        }
        let half = (c.width.div_ceil(2) as usize, c.height.div_ceil(2) as usize);
        let whole = (c.width as usize, c.height as usize);
        let mut before: Option<Shown> = None;
        let mut drifts = [0.0f64; 4];
        let mut compare = |ours: &bink::Film<'_>, theirs: &bink::Film<'_>, place: &str, near: bool| {
            let (a, b) = (ours.state(), theirs.state());
            if a != b {
                bad.push(format!("{place}: state {a:?} for {b:?}"));
            }
            if std::env::var_os("FILM_CHECK_BUFFERS").is_some() {
                let y = |f: &bink::Film<'_>, b| { let p = f.buffers.plane(b, 0); (p.0.to_vec(), p.1, p.2) };
                for (n, x) in [("ours", ours), ("theirs", theirs)] {
                    for k in 0..x.buffers.words[0] {
                        let (o, t) = (y(ours, a[2]), y(x, k));
                        println!("{place}: our shown one against {n} buffer {k} (shown {}): {:.1}", x.buffers.words[5], psnr((&o.0, o.1, o.2), (&t.0, t.1, t.2), whole));
                    }
                }
            }
            let mut q = [0.0; 4];
            for p in 0..4 {
                let (x, y) = (ours.buffers.plane(a[2], p), theirs.buffers.plane(b[2], p));
                if y.0.is_empty() != x.0.is_empty() {
                    bad.push(format!("{place}: plane {p}"));
                }
                if !y.0.is_empty() && !x.0.is_empty() {
                    let seen = if p == 1 || p == 2 { half } else { whole };
                    q[p] = psnr(x, y, seen);
                    let d = drift(x, y, seen);
                    drifts[p] = drifts[p].max(d);
                    if d > MOST_DRIFT {
                        bad.push(format!("{place}: plane {p} is off by {d:.2} on average"));
                    }
                }
            }
            // the picture is this frame's and not the one's before: it is nearer to it wherever the two differ by
            // more than the conversion has changed them
            let now = shown(theirs);
            if near && let Some(old) = &before {
                let y = ours.buffers.plane(a[2], 0);
                let other = psnr(y, (&old[0], y.1, y.2), whole);
                let moves = psnr((&now[0], y.1, y.2), (&old[0], y.1, y.2), whole);
                if moves + 3.0 < q[0] && other > q[0] {
                    bad.push(format!("{place}: nearer to the frame before ({other:.2} dB) than to its own ({:.2})", q[0]));
                }
            }
            before = Some(now);
            quality.push((b[1], q));
        };
        ours.register();
        theirs.register();
        for f in [&ours, &theirs] {
            f.does("BinkSetWillLoop", &[1]);
            f.frame();
        }
        compare(&ours, &theirs, "first", false);
        for k in 0..4.min(c.frames) {
            for f in [&ours, &theirs] {
                f.next();
                f.frame();
            }
            compare(&ours, &theirs, &format!("frame {}", k + 2), true);
        }
        // jumps, and what the title does after one; the last leads over the end
        let some = 1 + (i as u32).wrapping_mul(7919) % c.frames;
        let jumps = if thorough { vec![c.frames / 2, some, 1, c.frames] } else { vec![some, c.frames] };
        for to in jumps {
            let to = to.clamp(1, c.frames);
            for f in [&ours, &theirs] {
                f.jump(to);
            }
            compare(&ours, &theirs, &format!("jump to {to}"), false);
            for k in 0..2 {
                for f in [&ours, &theirs] {
                    f.next();
                    if k == 0 {
                        f.frame_here();
                    } else {
                        f.frame();
                    }
                }
                compare(&ours, &theirs, &format!("{} after the jump to {to}", k + 1), true);
            }
        }
        let done = self.films.done(ours.at).unwrap_or_default();
        if done.late != 0 {
            bad.push(format!("{} late pictures", done.late));
        }
        drop(theirs);
        drop(ours);
        (bad, quality, drifts)
    }

    /// One clip in real time by the title's own loop (its per-frame routine and its pauses).
    fn title(&self, c: &Clip, seconds: f64, ours: bool) -> (u32, u32, Duration, films::Done) {
        drop(self.bink.open(c.archive, c.from, c.to - c.from, ours));
        let mut f = self.bink.open(c.archive, c.from, c.to - c.from, ours);
        f.does("BinkSetWillLoop", &[1]);
        f.register();
        f.frame();
        let started = Instant::now();
        let (mut frames, mut skipped, mut longest) = (1, 0, Duration::ZERO);
        let mut last = Instant::now();
        let mut each = Vec::new();
        while started.elapsed().as_secs_f64() < seconds {
            if f.does("BinkWait", &[]) as u32 == 0 {
                while f.does("BinkShouldSkip", &[]) as u32 != 0 && skipped < 100_000 {
                    f.next();
                    f.frame();
                    skipped += 1;
                    frames += 1;
                }
                f.next();
                f.frame();
                frames += 1;
                longest = longest.max(last.elapsed());
                last = Instant::now();
            }
            if started.elapsed().as_secs() as usize / 2 > each.len() {
                each.push(frames);
            }
            // (the title comes by once a frame of its own)
            std::thread::sleep(Duration::from_millis(4));
        }
        println!("frames after every 2 s: {each:?}");
        let done = self.films.done(f.at).unwrap_or_default();
        (frames, skipped, longest, done)
    }
}

fn find(films: &Films, name: &str) -> usize {
    let (archive, at) = name.split_once(':').expect("<archive>:<place>");
    let (archive, at) = (archive.parse().unwrap(), u64::from_str_radix(at.trim_start_matches("0x"), 16).unwrap());
    films.pack.clips.iter().position(|c| (c.archive, c.from) == (archive, at)).expect("no such clip")
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [file, game, library, ffmpeg, what, more @ ..] = &args[..] else {
        eprintln!("film_check <films.bin> <game folder> <Bink2Scarlett.dll> <ffmpeg.exe> clips|title|faults|speed ...");
        std::process::exit(2);
    };
    said::listen();
    let pack = FilmPack::open(Path::new(file)).expect("the film file");
    let archives = pack.archives.iter().map(|a| File::open(PathBuf::from(game).join(a)).expect("an archive")).collect();
    let bink = Bink::load(Path::new(library), archives);
    let faults: Arc<ffmpeg::Faults> = Arc::default();
    let mut films = Films::new(pack, bink.library, ffmpeg::maker(ffmpeg.clone(), faults.clone()), |_, _| ());
    // The pictures are compared with all the time FFmpeg wants, so "0 late" there says nothing about time. How a clip
    // plays in time (`title`, `faults`) is seen with the app's own waits; only the first picture may take longer.
    let long = Duration::from_secs(60);
    films.patience.first = long;
    if what == "clips" {
        films.patience = films::player::Patience { first: long, due: long, jump: long, late: long };
    }
    if what == "faults" {
        // (the first picture after opening is a jump; starting FFmpeg took up to 1.3 s here, which is not what is tested)
        films.patience.jump = Duration::from_secs(4);
    }
    println!("waits: {:?}", films.patience);
    let films = films::install(films);
    let check = Check { bink: &bink, films };
    let mut failed = 0;
    match what.as_str() {
        "clips" => {
            let (n, of) = more[0].split_once('/').expect("<n>/<of>");
            let (n, of): (usize, usize) = (n.parse().unwrap(), of.parse().unwrap());
            for i in (n..films.pack.clips.len()).step_by(of) {
                let started = Instant::now();
                let (bad, quality, drifts) = check.clip(i, more.len() > 1);
                let c = &films.pack.clips[i];
                let least = |p: usize| quality.iter().map(|q| q.1[p]).fold(f64::MAX, f64::min);
                let mean = |p: usize| quality.iter().map(|q| q.1[p]).sum::<f64>() / quality.len() as f64;
                println!(
                    "{} {}:{:#x} {}x{} from {}x{} frames {} tracks {} least {:.1} {:.1} {:.1} {:.1} mean {:.1} {:.1} {:.1} {:.1} drift {:.2} {:.2} {:.2} {:.2} matrices {} in {:.1} s {}",
                    if bad.is_empty() { "ok" } else { "BAD" },
                    c.archive, c.from, c.width, c.height, c.coded.0, c.coded.1, c.frames, c.tracks,
                    least(0), least(1), least(2), least(3), mean(0), mean(1), mean(2), mean(3),
                    drifts[0], drifts[1], drifts[2], drifts[3], c.matrices,
                    started.elapsed().as_secs_f64(),
                    bad.join("; ")
                );
                if more.len() > 1 {
                    for (place, q) in &quality {
                        println!("    frame {place}: {:.1} {:.1} {:.1} {:.1}", q[0], q[1], q[2], q[3]);
                    }
                }
                failed += usize::from(!bad.is_empty());
            }
        }
        "title" => {
            println!("(no sound system: BinkShouldSkip is always 0 here, so nothing can be skipped)");
            let c = films.pack.clips[find(films, &more[0])].clone();
            let seconds = more.get(1).map_or(10.0, |s| s.parse().unwrap());
            for ours in [false, true] {
                let (frames, skipped, longest, done) = check.title(&c, seconds, ours);
                println!("{}: {frames} frames in {seconds} s, {skipped} skipped, longest pause {longest:?}, {done:?}", if ours { "ours" } else { "theirs" });
            }
        }
        "faults" => failed += faulty(&check, &faults, find(films, &more[0])),
        "speed" => speed(),
        _ => panic!("no such thing to do: {what}"),
    }
    for line in said::take().iter().filter(|l| !l.contains("INFO")).take(40) {
        println!("said: {line}");
    }
    println!("{}", if failed == 0 { "ok" } else { "FAILED" });
    std::process::exit(i32::from(failed != 0));
}

/// Decoders that fail, are slow or cannot be made: the frame counter goes on, no call takes long, a picture stays up.
fn faulty(check: &Check<'_>, faults: &ffmpeg::Faults, i: usize) -> usize {
    let c = check.films.pack.clips[i].clone();
    let mut failed = 0;
    let mut play = |name: &str, frames: u32, longest: Duration, ok: &dyn Fn(films::Done, u64) -> bool| {
        let made = faults.made.load(Relaxed);
        let mut f = check.bink.open(c.archive, c.from, c.to - c.from, true);
        f.register();
        f.does("BinkSetWillLoop", &[1]);
        // (FFmpeg takes its time to start)
        std::thread::sleep(Duration::from_secs(1));
        f.frame();
        let mut most = Duration::ZERO;
        let mut dark = 0;
        for k in 1..frames {
            f.next();
            let started = Instant::now();
            f.frame();
            most = most.max(started.elapsed());
            let y = f.buffers.plane(f.buffers.words[5], 0).0;
            dark += u32::from(y[..64].iter().all(|&v| v == 0x55));
            if f.word(0x10) != k % c.frames + 1 {
                println!("{name}: the counter is at {} for {}", f.word(0x10), k % c.frames + 1);
                failed += 1;
            }
        }
        let (done, made) = (check.films.done(f.at).unwrap(), faults.made.load(Relaxed) - made);
        let good = ok(done, made) && dark == 0 && most <= longest;
        println!("{} {name}: {made} decoders, longest call {most:?}, untouched pictures {dark}, {done:?}", if good { "ok" } else { "BAD" });
        failed += usize::from(!good);
    };
    let s = Duration::from_secs;
    play("nothing wrong", 90, s(3), &|d, _| d.late == 0);
    faults.after.store(25, Relaxed);
    play("a decoder that fails after 25 pictures", 40, s(3), &|d, made| made >= 2 && d.shown == 40 && d.waited < s(8));
    faults.dead.store(true, Relaxed);
    play("and none can be made after that", 60, s(3), &|d, _| d.late > 20 && d.shown == 60);
    faults.dead.store(false, Relaxed);
    faults.after.store(0, Relaxed);
    faults.slow.store(60, Relaxed);
    // (each picture is waited for, so nearly all are there)
    play("a slow decoder", 60, s(3), &|d, _| d.shown == 60 && d.late <= 6);
    faults.slow.store(0, Relaxed);
    play("nothing wrong again", 90, s(3), &|d, _| d.late == 0);
    // a clip whose first picture never comes is the library's: its own bytes are read
    faults.dead.store(true, Relaxed);
    let other = (0..check.films.pack.clips.len()).find(|&j| j != i && check.films.pack.clips[j].frames < 400).unwrap();
    let o = check.films.pack.clips[other].clone();
    let mut a = check.bink.open(o.archive, o.from, o.to - o.from, true);
    let mut b = check.bink.open(o.archive, o.from, o.to - o.from, false);
    a.register();
    b.register();
    let mut same = !check.films.plays(a.at);
    for _ in 0..10 {
        for f in [&a, &b] {
            f.frame();
        }
        same &= shown(&a) == shown(&b) && a.state() == b.state();
        for f in [&a, &b] {
            f.next();
        }
    }
    println!("{} a clip without a first picture is played by the library, to the byte", if same { "ok" } else { "BAD" });
    faults.dead.store(false, Relaxed);
    failed + usize::from(!same)
}

fn speed() {
    use films::picture::{Converter, Plane, Raw};
    for (from, to) in [((1280u32, 720u32), (1920u32, 1080u32)), ((1280, 720), (1280, 720)), ((1280, 720), (2560, 1440))] {
        let samples: Vec<u16> = (0..from.0 * from.1).map(|i| (i.wrapping_mul(7919) as u16) & 0xffc0).collect();
        let raw = Raw {
            width: from.0 as usize,
            height: from.1 as usize,
            luma: &samples,
            luma_stride: from.0 as usize,
            chroma: &samples,
            chroma_stride: from.0 as usize,
        };
        let room = (to.0.next_multiple_of(32) as usize, to.1.next_multiple_of(16) as usize);
        let half = (room.0 / 2, room.1 / 2);
        let mut c = Converter::new(from, to, room, half, 1);
        let mut planes = [vec![0u8; room.0 * room.1], vec![0; half.0 * half.1], vec![0; half.0 * half.1]];
        let started = Instant::now();
        for _ in 0..100 {
            let [y, r, b] = &mut planes;
            let plane = |bytes, s: (usize, usize)| Plane { bytes, width: s.0, height: s.1, stride: s.0 };
            assert!(c.colour(&raw, &mut plane(y, room), &mut plane(r, half), &mut plane(b, half)));
        }
        println!("{from:?} to {to:?}: {:.2} ms a picture", started.elapsed().as_secs_f64() * 10.0);
    }
}
