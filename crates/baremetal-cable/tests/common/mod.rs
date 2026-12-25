//! What the tests have in common: a made-up phone with a folder of its own, and files to send.
//!
//! About time: on a computer with much to do, Windows lets a program that takes second place stand still for four
//! seconds and more. So no test here counts on an answer in time. Where nobody is silent the phone may take a
//! minute; where silence is what a test is about it says for how long ([`waiting`]); and what has to be quick gets
//! several tries ([`in_time`]).

#![allow(dead_code, reason = "not every test needs all of it")]

use std::io::Cursor;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use baremetal_cable::made_up::{self, How, Pace, Phone};
use baremetal_cable::{Digest, Docs, End, Trouble};
use baremetal_setup::Sha256;

/// Bytes of a part here. With the real 64 MiB every test would take seconds.
pub const PART: u64 = 256 << 10;
/// How long a phone may say nothing where a test waits for just that.
pub const QUIET: Duration = Duration::from_millis(1500);
const PATIENT: Duration = Duration::from_secs(60);
/// What is longer than this hangs, however busy the computer is.
pub const HANGS: Duration = Duration::from_secs(30);

pub struct Bench {
    /// First, so that it is gone before the folder is.
    pub phone: Phone,
    folder: tempfile::TempDir,
}

impl Bench {
    pub fn new() -> Bench {
        made_up::pace(Some(Pace {
            part: PART,
            piece: PART as usize / 8,
            ..Pace::default()
        }));
        made_up::hurry(Some(PATIENT));
        let folder = tempfile::tempdir().unwrap();
        let phone = Phone::start(&folder.path().join("Documents")).unwrap();
        Bench { phone, folder }
    }

    pub fn with(change: impl FnOnce(&mut How)) -> Bench {
        let bench = Bench::new();
        bench.phone.change(change);
        bench
    }

    pub fn open(&self) -> Result<Docs, Trouble> {
        Docs::open(&self.phone.service(), &[made_up::APP])
    }

    pub fn docs(&self) -> Docs {
        self.open().unwrap()
    }

    /// Where a file of the phone lies on this computer.
    pub fn at(&self, name: &str) -> PathBuf {
        self.folder.path().join("Documents").join(name)
    }

    pub fn has(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.at(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    pub fn lay(&self, name: &str, bytes: &[u8]) {
        std::fs::write(self.at(name), bytes).unwrap();
    }

    /// The names of everything on the phone, in order.
    pub fn names(&self) -> Vec<String> {
        let all = std::fs::read_dir(self.at("")).unwrap();
        let name = |e: std::io::Result<std::fs::DirEntry>| e.unwrap().file_name();
        let mut all: Vec<_> = all.map(|e| name(e).into_string().unwrap()).collect();
        all.sort();
        all
    }
}

/// Does something while a phone that says nothing for so long counts as silent. `None`: as for everybody.
pub fn waiting<T>(quiet: impl Into<Option<Duration>>, act: impl FnOnce() -> T) -> T {
    made_up::hurry(quiet.into());
    let end = act();
    made_up::hurry(Some(PATIENT));
    end
}

/// Does something that has to be done within `limit`. A busy computer gets several tries.
pub fn in_time<T>(limit: Duration, mut act: impl FnMut() -> T) -> T {
    let mut took = Vec::new();
    for _ in 0..6 {
        let begun = Instant::now();
        let end = act();
        took.push(begun.elapsed());
        if took.last() < Some(&limit) {
            return end;
        }
    }
    panic!("it took {took:?}, never less than {limit:?}")
}

/// `count` bytes that repeat nowhere, different for every `seed`.
pub fn bytes(count: u64, seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut out = Vec::with_capacity(count as usize + 8);
    while out.len() < count as usize {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.extend(state.to_le_bytes());
    }
    out.truncate(count as usize);
    out
}

pub fn sha(bytes: &[u8]) -> Digest {
    let mut sha = Sha256::default();
    sha.update(bytes);
    sha.finish()
}

/// What a set's list says about a file: the hash of every part.
pub fn list(bytes: &[u8]) -> impl Fn(usize) -> Option<Digest> + use<> {
    let all: Vec<Digest> = bytes.chunks(PART as usize).map(sha).collect();
    move |part| all.get(part).copied()
}

/// Sends a file and looks on while it goes: what is told must be true.
pub fn send(docs: &mut Docs, bytes: &[u8], to: &str) -> Result<End, Trouble> {
    send_until(docs, bytes, to, |_| true)
}

pub fn send_until(
    docs: &mut Docs,
    bytes: &[u8],
    to: &str,
    mut go_on: impl FnMut(u64) -> bool,
) -> Result<End, Trouble> {
    let (mut last, mut heard) = (0, Instant::now());
    let all = bytes.len() as u64;
    let end = docs.put(
        &mut Cursor::new(bytes),
        all,
        &list(bytes),
        to,
        &mut |done| {
            assert!(done >= last && done <= all, "{done} after {last} of {all}");
            assert!(
                heard.elapsed() < HANGS,
                "nothing was told for {:?}",
                heard.elapsed()
            );
            (last, heard) = (done, Instant::now());
            go_on(done)
        },
    );
    // "All of it" is said when the file is there, and not before.
    assert!(
        end == Ok(End::Done) || last < all.max(1),
        "{end:?} at {last} of {all}"
    );
    if end == Ok(End::Done) {
        assert_eq!(last, all);
    }
    end
}

/// A sentence for the person, and none of the known troubles.
pub fn is_other<T>(end: Result<T, Trouble>, words: &str) -> bool {
    matches!(end, Err(Trouble::Other(text)) if text.contains(words))
}
