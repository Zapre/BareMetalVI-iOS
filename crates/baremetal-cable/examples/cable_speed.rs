//! How quickly a file gets to a phone and is compared there, and what holds it up. The phone is the made-up one,
//! with a cable as slow and answers as late as one says, so this shows what our side makes of a cable, not what a
//! phone can do.
//!
//! ```text
//! cargo run --release -p baremetal-cable --features made-up --example cable_speed -- [speed 40] [late 7] [busy 0] [size 100] [rounds 1]
//! ```
//!
//! `speed`: MB a second of the cable, both directions together as with USB 2 (0: as fast as it goes). `late`:
//! milliseconds until an answer of the phone is here. `busy`: milliseconds in which the phone does nothing else but
//! one message. `size`: MB of the file. Of several `rounds` the best counts: whatever else this computer does
//! only makes it slower.

use std::io::{self, Read, Seek, SeekFrom};
use std::time::{Duration, Instant};

use baremetal_cable::made_up::{self, Pace, Phone};
use baremetal_cable::{Docs, End, PART};

/// A file that takes no time to be read: the same MiB again and again.
struct Paper {
    piece: Vec<u8>,
    at: u64,
    length: u64,
}

impl Read for Paper {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        let from = (self.at % self.piece.len() as u64) as usize;
        let left = usize::try_from(self.length - self.at).unwrap_or(usize::MAX);
        let count = into.len().min(self.piece.len() - from).min(left);
        into[..count].copy_from_slice(&self.piece[from..from + count]);
        self.at += count as u64;
        Ok(count)
    }
}

impl Seek for Paper {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let SeekFrom::Start(to) = to else {
            return Err(io::ErrorKind::Unsupported.into());
        };
        self.at = to.min(self.length);
        Ok(self.at)
    }
}

/// How the bytes are compared once they are on the phone.
#[derive(Clone, Copy, PartialEq)]
enum Compared {
    /// The phone reads what it has written and says the hash.
    There,
    /// Everything is read back over the cable, on a second line.
    Beside,
    /// On the line that also sends, after each part.
    After,
}

struct Trial<'a> {
    about: &'a str,
    /// Bytes of a message, and how many are on their way: to the phone, and from it.
    piece: usize,
    ahead: usize,
    reads: usize,
    compared: Compared,
}

fn main() {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let number = |name: &str, otherwise: f64| {
        let at = words.iter().position(|w| w == name);
        let value = at.and_then(|at| words.get(at + 1)?.parse().ok());
        value.unwrap_or(otherwise)
    };
    let (speed, late, busy) = (
        number("speed", 40.0),
        number("late", 7.0),
        number("busy", 0.0),
    );
    let (size, rounds) = (number("size", 100.0) * 1e6, number("rounds", 1.0) as u32);
    let millis = |ms: f64| Duration::from_secs_f64(ms / 1e3);

    let folder = std::env::temp_dir().join(format!("cable-speed-{}", std::process::id()));
    let phone = Phone::start(&folder).expect("the made-up phone");
    phone.change(|how| {
        how.speed = (speed > 0.0).then_some((speed * 1e6) as u64);
        (how.delay, how.work) = (millis(late), millis(busy));
    });
    println!(
        "{:.0} MB, a cable of {speed} MB a second, answers {late} ms late, {busy} ms of work a message",
        size / 1e6
    );

    const MIB: usize = 1 << 20;
    use Compared::{After, Beside, There};
    let trial = |about, piece, ahead, reads, compared| Trial {
        about,
        piece,
        ahead,
        reads,
        compared,
    };
    let trials = [
        trial("one at a time, 256 KiB each", MIB / 4, 1, 1, There),
        trial("one at a time, 1 MiB each", MIB, 1, 1, There),
        trial("one at a time, 4 MiB each", 4 * MIB, 1, 1, There),
        trial("two on their way, 1 MiB each", MIB, 2, 1, There),
        trial("four", MIB, 4, 1, There),
        trial("eight (what is used)", MIB, 8, 4, There),
        trial("sixteen", MIB, 16, 4, There),
        trial("as the Python tool does it", MIB, 1, 1, After),
        trial("eight, read back on the same line", MIB, 8, 4, After),
        trial("eight, read back on a second line", MIB, 8, 4, Beside),
    ];
    println!("{:38} {:>10}  {:>9}", "", "MB/s", "of it");
    for trial in trials {
        let best = (0..rounds).map(|_| time(&phone, &trial, size as u64)).min();
        let rate = size / 1e6 / best.expect("one round at least").as_secs_f64();
        let share = match speed > 0.0 {
            true => format!("{:.0} %", 100.0 * rate / speed),
            false => String::new(),
        };
        println!("{:38} {rate:10.1}  {share:>9}", trial.about);
    }
    drop(phone);
    let _ = std::fs::remove_dir_all(&folder);
}

fn time(phone: &Phone, trial: &Trial, size: u64) -> Duration {
    made_up::pace(Some(Pace {
        part: PART.min(size / 2),
        piece: trial.piece,
        ahead: trial.ahead,
        reads: trial.reads,
    }));
    phone.change(|how| {
        how.lines = match trial.compared {
            Compared::After => 1,
            _ => 2,
        };
    });
    let mut docs = Docs::open(&phone.service(), &[made_up::APP]).expect("the folder");
    docs.read_back_over_cable(trial.compared != Compared::There);
    let mut paper = Paper {
        piece: (0..1u32 << 20).map(|n| ((n * 31) >> 7) as u8).collect(),
        at: 0,
        length: size,
    };
    let begun = Instant::now();
    let end = docs.put(&mut paper, size, &|_| None, "paper", &mut |_| true);
    let took = begun.elapsed();
    assert_eq!(end, Ok(End::Done));
    docs.remove("paper", true).expect("away with it");
    took
}
