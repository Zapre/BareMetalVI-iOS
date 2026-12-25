//! Bringing one file to the phone, so that it is there whole or not at all.
//!
//! A file is a row of parts of 64 MiB. While it is on its way it has a name of its own (`.coming`), and every part
//! is in one of these states:
//!
//! ```text
//! Missing -> Going -> There -> Asked -> Right
//!    ^                                    |
//!    +------- does not read back so ------+
//! ```
//!
//! What is left of an earlier try is `There`: it is compared before it counts. Only when every part is `Right`
//! does the file get its name. This holds for the first try, for going on after a pause and for mending alike.
//!
//! How it is quick:
//!
//! - Several pieces are on their way before the answer to the first one is here (`ahead`), so the cable never
//!   waits for the phone's word. If a phone does not like that, it is asked one thing at a time.
//! - A part is compared on a second line while the next one is being sent.
//! - Comparing costs the cable nothing where the phone can do it: it reads what it has written and says its
//!   SHA-1. We never tell it what we expect, so the right answer can only come from the right bytes. Where it
//!   cannot, or whenever its answer is another one, the bytes are read back over the cable.

use std::collections::VecDeque;
use std::io::SeekFrom;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use baremetal_setup::Sha256;
use sha1::{Digest as _, Sha1};

use crate::afc::{Afc, Answer, NO_ROOM, TO_MAKE, TO_READ, TO_WRITE, op};
use crate::docs::{About, Docs, PIECE, SHORT, about, allowed, last, place, read, refused};
use crate::notes::note;
use crate::phone::Fault;
use crate::trouble::Trouble;
use crate::wire::{Broken, Patience, quiet};
use crate::{COMING, Digest, End, FLOOR, PART, Source};

/// Pieces of a MiB that are on their way at once. Two would do for a cable of 40 MB a second and an answer
/// that takes 7 ms; eight also bridge a short pause of the phone, and still all arrive within half a second when
/// somebody wants to stop.
const AHEAD: usize = 8;
/// Questions for a MiB that are on their way at once when a file is read back.
const READS: usize = 4;
/// Parts the comparing may lie behind.
const BEHIND: usize = 2;
/// So often a part may arrive damaged, and so often a line may break without a part getting through.
const TRIES: u32 = 3;
/// So often in a row the line may break over comparing in one way. Then it is the way.
const STRIKES: u32 = 2;
/// Parts after which the phone is asked for its room again: a GiB.
const EVERY: u64 = 16;
/// The person hears at most this often how far it is.
const BEAT: Duration = Duration::from_millis(100);

/// How a file is cut up, and how much of it is on its way at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pace {
    /// Bytes of a part, of which each is compared by itself.
    pub part: u64,
    /// Bytes of a message.
    pub piece: usize,
    /// Messages on their way to the phone.
    pub ahead: usize,
    /// Questions on their way when something is read back.
    pub reads: usize,
}

impl Default for Pace {
    fn default() -> Pace {
        Pace {
            part: PART,
            piece: PIECE,
            ahead: AHEAD,
            reads: READS,
        }
    }
}

impl Pace {
    pub(crate) fn at_once(self, single: bool) -> Pace {
        match single {
            true => Pace {
                ahead: 1,
                reads: 1,
                ..self
            },
            false => self,
        }
    }
}

/// How it goes for whoever begins something on this thread. Only tests with the made-up phone have it otherwise.
fn pace() -> Pace {
    #[cfg(feature = "made-up")]
    if let Some(pace) = crate::made_up::paced() {
        return pace;
    }
    Pace::default()
}

/// What is known about the way this phone likes it.
#[derive(Clone, Copy)]
pub(crate) struct Ways {
    pace: Pace,
    /// Whether the phone says hashes itself. `None`: it has not answered yet.
    hash: Option<bool>,
    /// How often in a row the line was lost over comparing a part.
    strikes: u32,
    /// It wants one question at a time.
    pub single: bool,
    /// Somebody wants every byte read back over the cable.
    pub by_cable: bool,
    /// The phone does not want a second line.
    pub alone: bool,
}

impl Default for Ways {
    fn default() -> Ways {
        Ways {
            pace: pace(),
            hash: None,
            strikes: 0,
            single: false,
            by_cable: false,
            alone: false,
        }
    }
}

impl Ways {
    /// Perhaps this phone does not like it otherwise. The daily tools do it so.
    pub fn one_at_a_time(&mut self) {
        note("from here on one question at a time");
        self.single = true;
    }

    fn pace(&self) -> Pace {
        self.pace.at_once(self.single)
    }
}

/// The room on the phone.
#[derive(Default)]
pub(crate) struct Room {
    free: u64,
    /// Written since the phone was asked.
    since: u64,
    asked: Option<Instant>,
}

impl Room {
    /// Whether the phone has to be asked before the next `more` bytes: whenever that makes more than `most` since
    /// it was asked last, every minute, and if it would not be enough by what is known.
    fn is_old(&self, rest: u64, more: u64, most: u64) -> bool {
        let long_ago = |at: Instant| at.elapsed() > Duration::from_secs(60);
        self.asked.is_none_or(long_ago) || self.since + more > most || self.check(rest).is_err()
    }

    fn set(&mut self, free: u64) {
        *self = Room {
            free,
            since: 0,
            asked: Some(Instant::now()),
        };
    }

    /// Whether `rest` more bytes leave enough empty.
    fn check(&self, rest: u64) -> Result<(), Trouble> {
        let (need, have) = (rest + FLOOR, self.free.saturating_sub(self.since));
        match have < need {
            true => Err(Trouble::Full { need, have }),
            false => Ok(()),
        }
    }
}

/// What was compared of an unfinished file, for the next call that goes on with it.
pub(crate) struct Known {
    to: String,
    bytes: u64,
    /// Tells this file from another one of the same name.
    born: u64,
    /// The hashes of the parts that are right. They hold for the next call only if its list says the same: the
    /// set may have been made anew meanwhile.
    right: Vec<Option<Digest>>,
}

/// How far it is, for the person.
struct Teller<'a> {
    tell: &'a mut dyn FnMut(u64) -> bool,
    of: u64,
    done: u64,
    told: Option<Instant>,
    stop: bool,
}

impl Teller<'_> {
    /// Never goes back, and says "all of it" only when the file has its name.
    fn reach(&mut self, done: u64) {
        self.done = self.done.max(done.min(self.of.saturating_sub(1)));
    }

    fn go_on(&mut self) -> bool {
        if !self.stop && self.told.is_none_or(|told| told.elapsed() >= BEAT) {
            self.stop = !(self.tell)(self.done);
            self.told = Some(Instant::now());
        }
        !self.stop
    }

    fn check(&mut self) -> Result<(), Fault> {
        match self.go_on() {
            true => Ok(()),
            false => Err(Broken::Stopped.into()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Is {
    /// Not on the phone, or not as it should be.
    Missing,
    /// Sent, but the phone has not said yet that it has all of it.
    Going,
    /// On the phone. Whether it is right nobody knows.
    There,
    /// The second line is comparing it.
    Asked,
    Right,
}

#[derive(Clone, Copy)]
struct Part {
    is: Is,
    /// What this computer has, once it was read.
    sums: Option<Sums>,
    /// How often it was sent and was not right on the phone.
    damaged: u32,
    sent: bool,
}

const NEW: Part = Part {
    is: Is::Missing,
    sums: None,
    damaged: 0,
    sent: false,
};

#[derive(Clone, Copy, PartialEq)]
struct Sums {
    sha1: [u8; 20],
    sha256: Digest,
}

struct Summing {
    sha1: Sha1,
    sha256: Sha256,
}

impl Summing {
    fn new() -> Summing {
        Summing {
            sha1: Sha1::new(),
            sha256: Sha256::default(),
        }
    }

    fn update(&mut self, piece: &[u8]) {
        self.sha1.update(piece);
        self.sha256.update(piece);
    }

    fn finish(self) -> Sums {
        Sums {
            sha1: self.sha1.finalize().into(),
            sha256: self.sha256.finish(),
        }
    }
}

/// A part of the file on the phone, and what it should be.
struct Claim {
    part: usize,
    from: u64,
    length: u64,
    sums: Sums,
}

/// What an answer that is still to come belongs to.
enum Step {
    /// Nothing to be counted: the file was closed, another place in it was gone to.
    Word,
    Piece {
        bytes: u64,
        /// The part this is the last piece of.
        ends: Option<usize>,
    },
}

/// One file on its way.
struct Job<'a> {
    source: &'a mut dyn Source,
    sha: &'a dyn Fn(usize) -> Option<Digest>,
    bytes: u64,
    /// Bytes of a part.
    part: u64,
    /// As the caller said it.
    to: &'a str,
    /// As the phone calls it: with its own name, and until then.
    place: Vec<u8>,
    coming: Vec<u8>,
    parts: Vec<Part>,
    /// How long the unfinished file is on the phone, and when it was made there.
    size: u64,
    born: u64,
    /// The unfinished file, open to be written, and where in it the phone stands.
    file: Option<(u64, u64)>,
    steps: VecDeque<Step>,
    /// Bytes the phone has of the part that is on its way.
    going: u64,
    /// The phone said no to something that was sent ahead.
    refused: bool,
    buffer: Vec<u8>,
}

impl Docs {
    /// Brings a file to the phone.
    ///
    /// `bytes` is its length and `sha` says what the hash of each part of [`PART`] bytes should be, where that is
    /// known: then a file that is damaged on this computer is noticed too. `tell` hears about ten times a second how many
    /// bytes are on the phone, also while nothing moves; all `bytes` it hears only at the very end. When it says
    /// `false`, this ends within a second and the unfinished file stays.
    ///
    /// The file is called `<to>.coming` until the phone has all of it and every byte was compared. If one of that
    /// name is there already, it goes on: what is there is compared first. If `to` itself is there, it is compared
    /// once; if it is right, this is done, and if not, nothing is changed and the trouble is [`Trouble::Taken`].
    pub fn put(
        &mut self,
        source: &mut dyn Source,
        bytes: u64,
        sha: &dyn Fn(usize) -> Option<Digest>,
        to: &str,
        tell: &mut dyn FnMut(u64) -> bool,
    ) -> Result<End, Trouble> {
        allowed(to, true)?;
        let Pace { part, piece, .. } = self.ways.pace;
        let mut job = Job {
            source,
            sha,
            bytes,
            part,
            to,
            place: place(to)?,
            coming: place(&format!("{to}{COMING}"))?,
            parts: vec![NEW; bytes.div_ceil(part) as usize],
            size: 0,
            born: 0,
            file: None,
            steps: VecDeque::new(),
            going: 0,
            refused: false,
            buffer: vec![0; piece],
        };
        if let Some(known) = self.known.take_if(|k| k.to == to && k.bytes == bytes) {
            job.born = known.born;
            for (part, right) in known.right.into_iter().enumerate() {
                if right.is_some() && right == sha(part) {
                    job.parts[part].is = Is::Right;
                }
            }
        }
        let mut teller = Teller {
            tell,
            of: bytes,
            done: 0,
            told: None,
            stop: false,
        };
        let end = self.bring(&mut job, &mut teller);
        match end {
            Ok(End::Done) => {
                (teller.tell)(bytes);
            }
            _ if job.born != 0 => {
                self.known = Some(Known {
                    to: to.to_owned(),
                    bytes,
                    born: job.born,
                    right: (0..job.parts.len())
                        .map(|part| job.compared(part))
                        .collect(),
                });
            }
            _ => {}
        }
        end
    }

    /// Tries again when the line breaks, as long as something gets through.
    fn bring(&mut self, job: &mut Job, teller: &mut Teller) -> Result<End, Trouble> {
        let (mut tries, mut best) = (0, (0, 0));
        loop {
            let broken = match self.attempt(job, teller) {
                Ok(()) => return Ok(End::Done),
                Err(Fault::Broken(Broken::Stopped)) => return Ok(End::Stopped),
                Err(Fault::Is(_)) if job.refused && !self.ways.single => {
                    // Perhaps it was only too much at once.
                    self.ways.one_at_a_time();
                    job.refused = false;
                    continue;
                }
                Err(Fault::Is(trouble)) => return Err(trouble),
                Err(Fault::Broken(broken)) => broken,
            };
            note(format!(
                "the line broke while a file was on its way: {}",
                broken.why()
            ));
            (self.second, self.ways.alone) = (None, false);
            // Neither of the two can grow without end.
            let now = (job.right(), job.there());
            let further = now.0 > best.0 || now.1 > best.1;
            best = (now.0.max(best.0), now.1.max(best.1));
            tries = if further { 1 } else { tries + 1 };
            if tries == TRIES {
                self.ways.single = false;
                return Err(self.desk.why(&broken));
            }
            if tries == TRIES - 1 {
                self.ways.one_at_a_time();
            }
            let pause = Instant::now() + Duration::from_millis(300) * tries;
            while Instant::now() < pause {
                if !teller.go_on() {
                    return Ok(End::Stopped);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }

    fn attempt(&mut self, job: &mut Job, teller: &mut Teller) -> Result<(), Fault> {
        let quiet = quiet();
        let mut line = match self.main.take() {
            Some(line) => line,
            None => {
                let mut go_on = || teller.go_on();
                (self.desk).line(&mut Patience::new(quiet).asking(&mut go_on))?
            }
        };
        (job.file, job.going) = (None, 0);
        job.steps.clear();
        let mut end = self.on_line(&mut line, job, teller);
        // What is on its way still arrives, if it does so quickly; then the line can be used again.
        let moment = Duration::from_millis(500);
        let patience = &mut Patience::new(moment).until(Instant::now() + moment);
        let whole = match &end {
            Ok(()) => true,
            Err(Fault::Broken(Broken::Stopped) | Fault::Is(_)) => {
                line.settle(patience).is_ok()
                    && job.ask_to_close(&mut line).is_ok()
                    && line.settle(patience).is_ok()
            }
            Err(Fault::Broken(_)) => false,
        };
        if whole {
            if let Err(Fault::Is(Trouble::Full { have, .. })) = &mut end {
                // Whoever took the room: the person reads how it is now.
                let patience = &mut Patience::new(quiet / 4);
                *have = self.desk.free(&mut line, patience).unwrap_or(*have);
                self.room = Room::default();
            }
            self.main = Some(line);
        }
        end
    }

    fn on_line(&mut self, line: &mut Afc, job: &mut Job, teller: &mut Teller) -> Result<(), Fault> {
        let quiet = quiet();
        let look = |line: &mut Afc, path: &[u8], teller: &mut Teller| {
            let mut go_on = || teller.go_on();
            about(line, path, &mut Patience::new(quiet).asking(&mut go_on))
        };
        if let Some(there) = look(line, &job.place, teller)? {
            if there.folder || there.link || there.bytes != job.bytes {
                return Err(there.taken(job.to).into());
            }
            if job.born != 0 && there.born == job.born && job.right() == job.parts.len() {
                // It is ours: the line broke when it had just got its name.
                return Ok(());
            }
            return self.is_there(line, job, there, teller);
        }
        match look(line, &job.coming, teller)? {
            Some(there) if there.folder || there.link => {
                return Err(there.taken(&format!("{}{COMING}", job.to)).into());
            }
            half => job.begin(half),
        }
        teller.reach(job.done());
        self.parts(line, job, teller, false)?;

        // An empty file has no parts, and one that was longer once has too many bytes.
        if job.bytes == 0 || look(line, &job.coming, teller)?.is_none_or(|a| a.bytes != job.bytes) {
            let mut go_on = || teller.go_on();
            let patience = &mut Patience::new(quiet).asking(&mut go_on);
            let file = job.open(line, patience)?;
            if job.size != job.bytes {
                line.one(op::SET_SIZE, &[file, job.bytes], &[], SHORT, patience)?
                    .map_err(|code| refused("cut a file to its length", code))?;
            }
            job.close(line, patience)?;
        }
        let right = look(line, &job.coming, teller)?.is_some_and(|a| a.bytes == job.bytes);
        if let Some(other) = look(line, &job.place, teller)? {
            return Err(other.taken(job.to).into());
        }
        if right {
            let mut go_on = || teller.go_on();
            let patience = &mut Patience::new(quiet).asking(&mut go_on);
            let both = [&job.coming[..], &job.place].concat();
            line.one(op::RENAME, &[], &both, SHORT, patience)?
                .map_err(|code| refused("give a file its name", code))?;
            if about(line, &job.place, patience)?.is_some_and(|a| a.bytes == job.bytes) {
                return Ok(());
            }
        }
        note("a file that was whole has another length now");
        Err(Trouble::Damaged(last(job.to).to_owned()).into())
    }

    /// The file is there under its own name, with the right length: every byte is compared once.
    fn is_there(
        &mut self,
        line: &mut Afc,
        job: &mut Job,
        there: About,
        teller: &mut Teller,
    ) -> Result<(), Fault> {
        // The same as for an unfinished one, but nothing of it is ever written.
        let coming = std::mem::replace(&mut job.coming, job.place.clone());
        (job.born, job.size) = (0, there.bytes);
        for part in &mut job.parts {
            part.is = Is::There;
        }
        let end = self.parts(line, job, teller, true);
        job.coming = coming;
        match end {
            Err(Fault::Is(Trouble::Damaged(_))) => Err(there.taken(job.to).into()),
            Ok(()) => {
                // An unfinished one beside it is of no use to anybody any more, and it may be large.
                let mut go_on = || teller.go_on();
                let patience = &mut Patience::new(quiet()).asking(&mut go_on);
                line.one(op::REMOVE, &[], &job.coming, SHORT, patience)
                    .map(drop)
            }
            other => other,
        }
    }

    /// Brings every part to `Right`. `fixed`: nothing is to be written, so one that is not right is the end.
    fn parts(
        &mut self,
        line: &mut Afc,
        job: &mut Job,
        teller: &mut Teller,
        fixed: bool,
    ) -> Result<(), Fault> {
        let (mut lost, mut before) = (0, 0);
        loop {
            let second = match job.parts.len() {
                0 | 1 => None,
                _ => self.second_line(teller)?,
            };
            let had = second.is_some();
            self.with(second, line, job, teller, fixed)?;
            let right = job.right();
            if right == job.parts.len() {
                return Ok(());
            }
            // The second line went away before everything was done.
            lost = if right > before { 1 } else { lost + 1 };
            before = right;
            if lost == TRIES || !had {
                self.ways.alone = true;
            }
        }
    }

    /// The line for comparing, if this phone lets us have one.
    fn second_line(&mut self, teller: &mut Teller) -> Result<Option<Afc>, Fault> {
        if self.second.is_some() || self.ways.alone {
            return Ok(self.second.take());
        }
        let mut go_on = || teller.go_on();
        let patience = &mut Patience::new(quiet() / 2).asking(&mut go_on);
        match self.desk.line(patience) {
            Ok(line) => Ok(Some(line)),
            Err(why @ Fault::Broken(Broken::Stopped)) => Err(why),
            Err(_) => {
                note("no second line to the phone: comparing takes turns with sending");
                self.ways.alone = true;
                Ok(None)
            }
        }
    }

    /// Works until everything is done, or until the second line breaks.
    fn with(
        &mut self,
        second: Option<Afc>,
        line: &mut Afc,
        job: &mut Job,
        teller: &mut Teller,
        fixed: bool,
    ) -> Result<(), Fault> {
        let Some(second) = second else {
            return self.work(line, job, teller, fixed, None);
        };
        let quiet = quiet();
        let stop = AtomicBool::new(false);
        let (path, ways) = (job.coming.clone(), self.ways);
        std::thread::scope(|scope| {
            let (claims, to_do) = channel();
            let (say, said) = channel();
            let (path, stop) = (&path, &stop);
            let thread = scope.spawn(move || help(second, path, ways, quiet, stop, to_do, say));
            let mut helper = Helper {
                claims,
                said,
                behind: 0,
            };
            let end = self.work(line, job, teller, fixed, Some(&mut helper));
            // With nothing more to do it ends by itself.
            stop.store(end.is_err(), Relaxed);
            let Helper { claims, said, .. } = helper;
            drop(claims);
            if let Ok((line, ways)) = thread.join() {
                self.second = line;
                (self.ways.hash, self.ways.strikes) = (ways.hash, ways.strikes);
                self.ways.single |= ways.single;
            }
            // What it found out meanwhile counts, for a pause. The rest has to be compared by somebody else.
            for (part, right) in said {
                if matches!(right, Ok(true)) {
                    job.parts[part].is = Is::Right;
                }
            }
            for part in job.parts.iter_mut().filter(|p| p.is == Is::Asked) {
                part.is = Is::There;
            }
            end
        })
    }

    /// Ends when every part is right, or with parts left when the helper is of no use any more.
    fn work(
        &mut self,
        line: &mut Afc,
        job: &mut Job,
        teller: &mut Teller,
        fixed: bool,
        mut helper: Option<&mut Helper>,
    ) -> Result<(), Fault> {
        let quiet = quiet();
        loop {
            while let Some(answer) = line.answered()? {
                job.answered(answer)?;
            }
            while let Some(one) = &mut helper
                && let Ok(said) = one.said.try_recv()
            {
                one.behind -= 1;
                if !self.heard(job, said)? {
                    return Ok(());
                }
            }
            teller.reach(job.done());
            teller.check()?;

            let next = job.next();
            let full = helper.as_ref().is_some_and(|h| h.behind >= BEHIND);
            if next.is_none() || full {
                // Something is to come, or this is all.
                if line.ahead() > 0 {
                    let mut go_on = || teller.go_on();
                    let answer = line.answer(&mut Patience::new(quiet).asking(&mut go_on))?;
                    job.answered(answer)?;
                } else if let Some(one) = helper.as_mut().filter(|h| h.behind > 0) {
                    let said = match one.said.recv_timeout(BEAT) {
                        Ok(said) => said,
                        Err(RecvTimeoutError::Timeout) => continue,
                        Err(RecvTimeoutError::Disconnected) => return Ok(()),
                    };
                    one.behind -= 1;
                    if !self.heard(job, said)? {
                        return Ok(());
                    }
                } else {
                    break;
                }
                continue;
            }
            let Some(part) = next else { continue };
            if job.parts[part].is == Is::Missing {
                if fixed {
                    return Err(Trouble::Damaged(last(job.to).to_owned()).into());
                }
                self.make_room(line, job, part, teller)?;
                job.send(line, part, self.ways.pace().ahead, quiet, teller)?;
                continue;
            }
            let claim = job.claim(part, teller)?;
            if let Some(one) = &mut helper {
                if one.claims.send(claim).is_err() {
                    return Ok(());
                }
                one.behind += 1;
                job.parts[part].is = Is::Asked;
                continue;
            }
            // Alone: the file is closed while it is read, as the daily tools do it.
            let mut go_on = || teller.go_on();
            let patience = &mut Patience::new(quiet).asking(&mut go_on);
            job.close(line, patience)?;
            let right = compare(line, &job.coming, &claim, &mut self.ways, patience)?;
            job.judged(part, right)?;
        }
        let mut go_on = || teller.go_on();
        job.close(line, &mut Patience::new(quiet).asking(&mut go_on))
    }

    /// What the second line says about a part. `false`: it is of no use any more.
    fn heard(
        &mut self,
        job: &mut Job,
        (part, said): (usize, Result<bool, Fault>),
    ) -> Result<bool, Fault> {
        match said {
            Ok(right) => return job.judged(part, right).map(|()| true),
            Err(Fault::Is(_)) => {
                note("the phone does not let the second line compare");
                self.ways.alone = true;
            }
            Err(Fault::Broken(why)) => note(format!("the second line broke: {}", why.why())),
        }
        Ok(false)
    }

    /// Sees to it that the rest of the file fits, asking the phone anew every GiB.
    fn make_room(
        &mut self,
        line: &mut Afc,
        job: &mut Job,
        part: usize,
        teller: &mut Teller,
    ) -> Result<(), Fault> {
        let (from, length) = job.span(part);
        let grows = (from + length).saturating_sub(job.size);
        if grows == 0 {
            // It is written over what is there.
            return Ok(());
        }
        let rest = job.bytes - job.size;
        if self.room.is_old(rest, grows, EVERY * self.ways.pace.part) {
            let mut go_on = || teller.go_on();
            let patience = &mut Patience::new(quiet()).asking(&mut go_on);
            job.fewer(line, 1, patience)?;
            let free = self.desk.free(line, patience)?;
            self.room.set(free);
        }
        self.room.check(rest)?;
        self.room.since += grows;
        Ok(())
    }
}

impl Job<'_> {
    fn span(&self, part: usize) -> (u64, u64) {
        let from = part as u64 * self.part;
        (from, self.part.min(self.bytes - from))
    }

    fn right(&self) -> usize {
        self.parts.iter().filter(|p| p.is == Is::Right).count()
    }

    /// Parts that are on the phone, right or not.
    fn there(&self) -> usize {
        let there = |p: &&Part| matches!(p.is, Is::There | Is::Asked | Is::Right);
        self.parts.iter().filter(there).count()
    }

    /// The hash of a part that is right.
    fn compared(&self, part: usize) -> Option<Digest> {
        let one = self.parts[part];
        // One that was compared before a pause was not read again since: then it was the list that said so.
        let hash = one.sums.map(|s| s.sha256).or_else(|| (self.sha)(part));
        hash.filter(|_| one.is == Is::Right)
    }

    /// Bytes on the phone, as far as anybody knows.
    fn done(&self) -> u64 {
        let there = |p: &Part| matches!(p.is, Is::There | Is::Asked | Is::Right);
        let parts = self.parts.iter().enumerate().filter(|(_, p)| there(p));
        parts.map(|(i, _)| self.span(i).1).sum::<u64>() + self.going
    }

    /// Takes stock of what an earlier try has left on the phone.
    fn begin(&mut self, half: Option<About>) {
        let half = half.unwrap_or_default();
        // What was compared before still holds if it is the same file: nobody writes to it but us.
        let same = half.born != 0 && half.born == self.born;
        (self.size, self.born) = (half.bytes, half.born);
        for part in 0..self.parts.len() {
            let (from, length) = self.span(part);
            let old = &mut self.parts[part];
            old.is = match (from + length <= half.bytes, old.is) {
                (true, Is::Right) if same => Is::Right,
                (true, _) => Is::There,
                (false, _) => Is::Missing,
            };
        }
    }

    /// The next part something has to be done for: first what is to be compared, then what is to be sent.
    fn next(&self) -> Option<usize> {
        let first = |is| self.parts.iter().position(|p| p.is == is);
        first(Is::There).or_else(|| first(Is::Missing))
    }

    /// Reads the next bytes of the file on this computer.
    fn read(&mut self, count: usize) -> Result<(), Fault> {
        self.source
            .read_exact(&mut self.buffer[..count])
            .map_err(|e| self.unreadable(&e))
    }

    fn unreadable(&self, e: &std::io::Error) -> Fault {
        note(format!(
            "a file on this computer cannot be read: {:?}",
            e.kind()
        ));
        let text = format!(
            "{} cannot be read on this PC. If it is on a drive, plug that in and try again.",
            last(self.to)
        );
        Trouble::Other(text).into()
    }

    fn go_to(&mut self, from: u64) -> Result<(), Fault> {
        let end = self.source.seek(SeekFrom::Start(from));
        end.map(drop).map_err(|e| self.unreadable(&e))
    }

    /// Notes what this computer has, and that it is what it should be.
    fn summed(&mut self, part: usize, sums: Sums) -> Result<(), Fault> {
        let changed = self.parts[part].sums.is_some_and(|old| old != sums);
        if changed || (self.sha)(part).is_some_and(|sha| sha != sums.sha256) {
            note("a file on this computer is not what its list says");
            let text = format!(
                "{} is damaged on this PC. Make the game set again.",
                last(self.to)
            );
            return Err(Trouble::Other(text).into());
        }
        self.parts[part].sums = Some(sums);
        Ok(())
    }

    /// What a part on the phone should be. If this computer has not read it yet, it does so now.
    fn claim(&mut self, part: usize, teller: &mut Teller) -> Result<Claim, Fault> {
        let (from, length) = self.span(part);
        if self.parts[part].sums.is_none() {
            self.go_to(from)?;
            let mut sums = Summing::new();
            let mut left = length;
            while left > 0 {
                teller.check()?;
                let count = left.min(self.buffer.len() as u64) as usize;
                self.read(count)?;
                sums.update(&self.buffer[..count]);
                left -= count as u64;
            }
            self.summed(part, sums.finish())?;
        }
        let sums = self.parts[part].sums.ok_or_else(Trouble::odd)?;
        Ok(Claim {
            part,
            from,
            length,
            sums,
        })
    }

    fn judged(&mut self, part: usize, right: bool) -> Result<(), Fault> {
        let one = &mut self.parts[part];
        one.is = if right { Is::Right } else { Is::Missing };
        if !right {
            note(format!(
                "part {part} is not right on the phone, sent before: {}",
                one.sent
            ));
            one.damaged += u32::from(one.sent);
            if one.damaged == TRIES {
                return Err(Trouble::Damaged(last(self.to).to_owned()).into());
            }
        }
        Ok(())
    }

    /// Opens the unfinished file to be written, if it is not open yet. Nothing may be on its way.
    fn open(&mut self, line: &mut Afc, patience: &mut Patience) -> Result<u64, Fault> {
        if let Some((file, _)) = self.file {
            return Ok(file);
        }
        // A new one is made in the way that is known to work on the phone from daily use.
        let way = match (self.size, self.born) {
            (0, 0) => TO_MAKE,
            _ => TO_WRITE,
        };
        let file = line.open_file(&self.coming, way, patience)?;
        let file = file.map_err(|code| refused("write a file", code))?;
        self.file = Some((file, 0));
        if self.born == 0 {
            self.born = about(line, &self.coming, patience)?.map_or(0, |a| a.born);
        }
        Ok(file)
    }

    /// Waits until fewer than `most` questions are on their way.
    fn fewer(&mut self, line: &mut Afc, most: usize, patience: &mut Patience) -> Result<(), Fault> {
        while line.ahead() >= most {
            let answer = line.answer(patience)?;
            self.answered(answer)?;
        }
        Ok(())
    }

    fn ask_to_close(&mut self, line: &mut Afc) -> Result<(), Broken> {
        if let Some((file, _)) = self.file.take() {
            line.ask(op::CLOSE, &[file], &[], &[], SHORT)?;
            self.steps.push_back(Step::Word);
        }
        Ok(())
    }

    fn close(&mut self, line: &mut Afc, patience: &mut Patience) -> Result<(), Fault> {
        self.fewer(line, 1, patience)?;
        self.ask_to_close(line)?;
        self.fewer(line, 1, patience)
    }

    /// Sends one part. When this returns, the last pieces of it may still be on their way.
    fn send(
        &mut self,
        line: &mut Afc,
        part: usize,
        ahead: usize,
        quiet: Duration,
        teller: &mut Teller,
    ) -> Result<(), Fault> {
        let (from, length) = self.span(part);
        if self.file.is_none() {
            let mut go_on = || teller.go_on();
            self.open(line, &mut Patience::new(quiet).asking(&mut go_on))?;
        }
        let Some((file, at)) = self.file else {
            return Err(Trouble::odd().into());
        };
        let wait = |job: &mut Self, line: &mut Afc, teller: &mut Teller| {
            let mut go_on = || teller.go_on();
            job.fewer(line, ahead, &mut Patience::new(quiet).asking(&mut go_on))
        };
        if at != from {
            wait(self, line, teller)?;
            line.ask(op::SEEK, &[file, 0, from], &[], &[], SHORT)?;
            self.steps.push_back(Step::Word);
        }
        self.file = Some((file, from + length));
        self.go_to(from)?;
        (self.parts[part].is, self.parts[part].sent) = (Is::Going, true);
        let mut sums = Summing::new();
        let mut left = length;
        while left > 0 {
            let count = left.min(self.buffer.len() as u64) as usize;
            self.read(count)?;
            sums.update(&self.buffer[..count]);
            left -= count as u64;
            wait(self, line, teller)?;
            line.ask(op::WRITE, &[file], &[], &self.buffer[..count], SHORT)?;
            self.steps.push_back(Step::Piece {
                bytes: count as u64,
                ends: (left == 0).then_some(part),
            });
            while let Some(answer) = line.answered()? {
                self.answered(answer)?;
            }
            teller.reach(self.done());
            teller.check()?;
        }
        self.size = self.size.max(from + length);
        self.summed(part, sums.finish())
    }

    /// The phone's answer to what was sent first.
    fn answered(&mut self, answer: Answer) -> Result<(), Fault> {
        let step = self.steps.pop_front().unwrap_or(Step::Word);
        match (answer, step) {
            (Err(NO_ROOM), _) => {
                note("the phone is full");
                let need = self.bytes.saturating_sub(self.size) + FLOOR;
                Err(Trouble::Full { need, have: 0 }.into())
            }
            (Err(code), step) => {
                self.refused = true;
                let what = match step {
                    Step::Word => "go on in a file",
                    Step::Piece { .. } => "write a file",
                };
                Err(refused(what, code))
            }
            (Ok(_), Step::Word) => Ok(()),
            (Ok(_), Step::Piece { bytes, ends }) => {
                self.going += bytes;
                if let Some(part) = ends {
                    self.going = 0;
                    self.parts[part].is = Is::There;
                }
                Ok(())
            }
        }
    }
}

/// Whoever has the second line, on a thread of its own.
struct Helper {
    claims: Sender<Claim>,
    said: Receiver<(usize, Result<bool, Fault>)>,
    /// Parts it has not said anything about yet.
    behind: usize,
}

/// Compares what it is told to until there is nothing more, `stop`, or trouble with its line. Gives the line back
/// if it can still be used.
fn help(
    mut line: Afc,
    path: &[u8],
    mut ways: Ways,
    quiet: Duration,
    stop: &AtomicBool,
    to_do: Receiver<Claim>,
    say: Sender<(usize, Result<bool, Fault>)>,
) -> (Option<Afc>, Ways) {
    for claim in to_do {
        let mut go_on = || !stop.load(Relaxed);
        let patience = &mut Patience::new(quiet).asking(&mut go_on);
        let right = compare(&mut line, path, &claim, &mut ways, patience);
        let over = right.is_err();
        if say.send((claim.part, right)).is_err() || over {
            return (None, ways);
        }
    }
    (Some(line), ways)
}

/// Whether a part of the file on the phone is what it should be. If the line breaks over it again and again, the
/// next try goes another way.
fn compare(
    line: &mut Afc,
    path: &[u8],
    claim: &Claim,
    ways: &mut Ways,
    patience: &mut Patience,
) -> Result<bool, Fault> {
    let right = compared(line, path, claim, ways, patience);
    ways.strikes = match &right {
        Err(Fault::Broken(Broken::Stopped)) => ways.strikes,
        Err(Fault::Broken(Broken::Refused)) => STRIKES,
        Err(Fault::Broken(_)) => ways.strikes + 1,
        _ => 0,
    };
    if ways.strikes == STRIKES {
        ways.strikes = 0;
        let refused = matches!(right, Err(Fault::Broken(Broken::Refused)));
        if !ways.by_cable && ways.hash != Some(false) && !refused {
            note("the line breaks over a hash: comparing over the cable from here on");
            ways.hash = Some(false);
        } else {
            ways.one_at_a_time();
        }
    }
    right
}

/// First by the phone's own hash; whenever that is not to be had or says something else, by reading it back over
/// the cable, twice before it counts as damaged.
fn compared(
    line: &mut Afc,
    path: &[u8],
    claim: &Claim,
    ways: &mut Ways,
    patience: &mut Patience,
) -> Result<bool, Fault> {
    let mut by_phone = false;
    if !ways.by_cable && ways.hash != Some(false) {
        match line.one(op::HASH, &[claim.from, claim.length], path, SHORT, patience)? {
            Ok(sha1) if sha1.len() == claim.sums.sha1.len() => {
                ways.hash = Some(true);
                if sha1 == claim.sums.sha1 {
                    return Ok(true);
                }
                note(format!("part {}: the phone has another hash", claim.part));
                by_phone = true;
            }
            _ => {
                note("the phone says no hashes: comparing over the cable");
                ways.hash = Some(false);
            }
        }
    }
    for _ in usize::from(by_phone)..2 {
        let file = match line.open_file(path, TO_READ, patience)? {
            Ok(file) => file,
            Err(code) => return Err(refused("open a file to compare it", code)),
        };
        let mut sha = Sha256::default();
        let came = |bytes: &[u8]| sha.update(bytes);
        let got = read(
            line,
            file,
            claim.from,
            claim.length,
            ways.pace(),
            patience,
            came,
        )?;
        let _ = line.one(op::CLOSE, &[file], &[], SHORT, patience)?;
        if got == Ok(claim.length) && sha.finish() == claim.sums.sha256 {
            if by_phone {
                note("the phone's own hash was wrong: comparing over the cable from here on");
                ways.hash = Some(false);
            }
            return Ok(true);
        }
        note(format!("part {}: something else comes back", claim.part));
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_room_is_asked_for_every_gib_and_four_gb_stay_free() {
        const GIB: u64 = 1 << 30;
        assert_eq!(EVERY * PART, GIB);
        // The app does not begin without it either.
        assert_eq!(FLOOR, baremetal_setup::RESERVE);
        let mut room = Room::default();
        assert!(room.is_old(1, 1, GIB));
        room.set(FLOOR + 3 * GIB);
        assert!(!room.is_old(3 * GIB, PART, GIB));
        assert_eq!(room.check(3 * GIB), Ok(()));
        let full = Trouble::Full {
            need: FLOOR + 3 * GIB + 1,
            have: FLOOR + 3 * GIB,
        };
        assert_eq!(room.check(3 * GIB + 1), Err(full));
        room.since = GIB - PART;
        assert!(!room.is_old(2 * GIB, PART, GIB));
        room.since += 1;
        assert!(room.is_old(GIB, PART, GIB));
    }

    /// The phone makes the same sums with a program of its own.
    #[test]
    fn the_sums_are_the_ones_everybody_makes() {
        let mut sums = Summing::new();
        for piece in ["a", "", "bc"] {
            sums.update(piece.as_bytes());
        }
        let sums = sums.finish();
        let hex = baremetal_setup::hex;
        assert_eq!(hex(&sums.sha1), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            hex(&sums.sha256),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn what_is_told_never_goes_back_and_ends_with_the_file() {
        let mut heard = Vec::new();
        let mut tell = |done| {
            heard.push(done);
            heard.len() < 3
        };
        let mut teller = Teller {
            tell: &mut tell,
            of: 100,
            done: 0,
            told: None,
            stop: false,
        };
        assert!(teller.go_on() && teller.go_on());
        teller.reach(60);
        teller.reach(40);
        std::thread::sleep(BEAT);
        assert!(teller.go_on());
        teller.reach(100);
        std::thread::sleep(BEAT);
        assert!(!teller.go_on() && !teller.go_on());
        assert_eq!(heard, [0, 60, 99]);
    }
}
