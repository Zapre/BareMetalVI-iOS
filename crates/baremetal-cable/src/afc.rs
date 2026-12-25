//! The phone's file service (AFC). `house_arrest` hands out lines to it that see one app's `Documents` only.
//!
//! A message is forty bytes: a mark, the length of all of it, the length without what is to be written, a number
//! that comes back with the answer, and what it asks for; all of eight bytes, the lowest first. Then come the
//! numbers and the path it needs, then the bytes to be written.
//!
//! The phone does one after the other and answers each. Nothing says that the next question has to wait for the
//! answer to the last one, and waiting costs: the cable stands still from the last byte of a piece until the
//! answer to it is here. So questions can be sent ahead ([`Afc::ask`]); their answers are taken in the same
//! order ([`Afc::answer`]). Nobody has tried that on a real phone yet. One that does not like it gets one question
//! at a time in everything, as from the daily tools: `Ways::one_at_a_time`.

use std::collections::VecDeque;
use std::time::Duration;

use crate::lockdown::{Lockdown, Talk};
use crate::notes::note;
use crate::phone::{Fault, Phone};
use crate::plist::dict;
use crate::trouble::Trouble;
use crate::wire::{Broken, Patience, Wire};

const MARK: &[u8; 8] = b"CFA6LPAA";
const HEAD: usize = 40;
const HOUSE: &str = "com.apple.mobile.house_arrest";

/// What can be asked for.
pub(crate) mod op {
    pub const STATUS: u64 = 0x01;
    #[cfg(feature = "made-up")]
    pub const DATA: u64 = 0x02;
    pub const LIST: u64 = 0x03;
    pub const REMOVE: u64 = 0x08;
    pub const MAKE_FOLDER: u64 = 0x09;
    pub const ABOUT: u64 = 0x0a;
    pub const DEVICE: u64 = 0x0b;
    pub const OPEN: u64 = 0x0d;
    #[cfg(feature = "made-up")]
    pub const OPENED: u64 = 0x0e;
    pub const READ: u64 = 0x0f;
    pub const WRITE: u64 = 0x10;
    pub const SEEK: u64 = 0x11;
    pub const CLOSE: u64 = 0x14;
    pub const SET_SIZE: u64 = 0x15;
    pub const RENAME: u64 = 0x18;
    /// SHA-1 of a piece of a file, made by the phone.
    pub const HASH: u64 = 0x1f;
}

/// Ways to open a file.
pub(crate) const TO_READ: u64 = 1;
/// To read and write, from the beginning, nothing cut off.
pub(crate) const TO_WRITE: u64 = 2;
/// To write a new one. One that is there would be emptied.
pub(crate) const TO_MAKE: u64 = 3;

/// The phone's word for "no" as a number.
pub(crate) const NO_READING: u64 = 4;
pub(crate) const NOT_THERE: u64 = 8;
pub(crate) const NO_ROOM: u64 = 18;
pub(crate) const NOT_EMPTY: u64 = 33;

/// An answer: what was asked for, or a number that says why not (0: it was done, and there is nothing to say).
pub(crate) type Answer = Result<Vec<u8>, u64>;

struct Asked {
    number: u64,
    /// The longest answer that makes sense, without its head.
    longest: usize,
}

pub(crate) struct Afc {
    wire: Wire,
    next: u64,
    ahead: VecDeque<Asked>,
}

impl Afc {
    /// A line to the folder `Documents` of the app.
    pub fn open(
        phone: &Phone,
        door: &mut Lockdown,
        bundle: &str,
        patience: &mut Patience,
    ) -> Result<Afc, Fault> {
        let mut house = door.start(phone, HOUSE, patience)?;
        let ask = dict([
            ("Command", "VendDocuments".into()),
            ("Identifier", bundle.into()),
        ]);
        let answer = house.ask(&ask, patience)?;
        if let Some(error) = answer.word("Error") {
            note(format!("the phone: no way to the app's folder, {error}"));
            return Err(match error {
                "ApplicationLookupFailed" | "InstallationLookupFailed" => Trouble::NoApp.into(),
                "PasswordProtected" | "DeviceLocked" => Trouble::Locked.into(),
                _ => Trouble::odd().into(),
            });
        }
        let Talk { wire } = house;
        Ok(Afc {
            wire,
            next: 0,
            ahead: VecDeque::new(),
        })
    }

    /// How many questions are waiting for their answers.
    pub fn ahead(&self) -> usize {
        self.ahead.len()
    }

    /// Sends a question ahead: numbers, a path, bytes to be written. `longest`: how long an answer makes sense.
    pub fn ask(
        &mut self,
        what: u64,
        numbers: &[u64],
        path: &[u8],
        data: &[u8],
        longest: usize,
    ) -> Result<(), Broken> {
        let short = HEAD + 8 * numbers.len() + path.len();
        let number = self.next;
        self.next += 1;
        let mut head = Vec::with_capacity(short);
        head.extend_from_slice(MARK);
        for n in [(short + data.len()) as u64, short as u64, number, what] {
            head.extend_from_slice(&n.to_le_bytes());
        }
        for n in numbers {
            head.extend_from_slice(&n.to_le_bytes());
        }
        head.extend_from_slice(path);
        self.wire.send(&head)?;
        self.wire.send(data)?;
        self.ahead.push_back(Asked { number, longest });
        // So that it is on its way while the caller does something else.
        self.wire.turn()
    }

    /// The head of the next answer, once it is here: the length of the answer and its kind.
    fn head(&self) -> Option<Result<(usize, u64), &'static str>> {
        let head = self.wire.came().first_chunk::<HEAD>()?;
        let numbers = head.as_chunks().0;
        let field = |n: usize| u64::from_le_bytes(numbers[n]);
        let length = usize::try_from(field(1)).unwrap_or(usize::MAX);
        Some(match self.ahead.front() {
            Some(asked) if numbers[0] == *MARK && field(3) == asked.number && length >= HEAD => {
                match length - HEAD > asked.longest {
                    true => Err("an answer that is too long"),
                    false => Ok((length, field(4))),
                }
            }
            _ => Err("an answer to nothing"),
        })
    }

    /// The answer to the oldest question, waited for.
    pub fn answer(&mut self, patience: &mut Patience) -> Result<Answer, Fault> {
        if self.ahead.is_empty() {
            return Err(odd("nothing was asked"));
        }
        self.wire.need(HEAD, patience)?;
        let (length, kind) = self.head().unwrap_or(Err("no head")).map_err(odd)?;
        self.wire.need(length, patience)?;
        self.wire.take(HEAD);
        let body = self.wire.take(length - HEAD);
        self.ahead.pop_front();
        if kind != op::STATUS {
            return Ok(Ok(body));
        }
        match body.first_chunk().map(|code| u64::from_le_bytes(*code)) {
            Some(0) => Ok(Ok(Vec::new())),
            Some(code) => Ok(Err(code)),
            None => Err(odd("a status without a number")),
        }
    }

    /// The answer to the oldest question if it is here by now.
    pub fn answered(&mut self) -> Result<Option<Answer>, Fault> {
        self.wire.turn()?;
        match self.head() {
            None => Ok(None),
            Some(Ok((length, _))) if self.wire.came().len() < length => Ok(None),
            Some(_) => self.answer(&mut Patience::new(Duration::ZERO)).map(Some),
        }
    }

    /// Takes the answers that are still to come, whatever they say.
    pub fn settle(&mut self, patience: &mut Patience) -> Result<(), Fault> {
        while self.ahead() > 0 {
            let _ = self.answer(patience)?;
        }
        Ok(())
    }

    /// One question and its answer. Nothing may be on its way.
    pub fn one(
        &mut self,
        what: u64,
        numbers: &[u64],
        path: &[u8],
        longest: usize,
        patience: &mut Patience,
    ) -> Result<Answer, Fault> {
        debug_assert!(self.ahead.is_empty());
        self.ask(what, numbers, path, &[], longest)?;
        self.answer(patience)
    }

    /// Opens a file; the number is what the phone calls it from now on.
    pub fn open_file(
        &mut self,
        path: &[u8],
        way: u64,
        patience: &mut Patience,
    ) -> Result<Result<u64, u64>, Fault> {
        let answer = self.one(op::OPEN, &[way], path, 64, patience)?;
        match answer {
            Err(code) => Ok(Err(code)),
            Ok(body) => match body.first_chunk() {
                Some(file) => Ok(Ok(u64::from_le_bytes(*file))),
                None => Err(odd("a file without a number")),
            },
        }
    }
}

fn odd(why: &str) -> Fault {
    note(format!("the phone's file service: {why}"));
    Trouble::odd().into()
}
