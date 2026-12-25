//! The file service of the made-up phone. It works on a folder of this computer.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha1::{Digest as _, Sha1};

use super::cable::{Shared, lock};
use super::server::Talk;
use super::{Hash, Several, Who};
use crate::afc::op;

const MARK: &[u8; 8] = b"CFA6LPAA";
const HEAD: usize = 40;
/// No message is longer.
const LONGEST: u64 = 64 << 20;

/// What it can say instead of an answer.
const UNKNOWN: u64 = 6;
const NOT_SO: u64 = 7;
const NOT_THERE: u64 = 8;
const A_FOLDER: u64 = 9;
const NOT_ALLOWED: u64 = 10;
const THERE_ALREADY: u64 = 16;
const NO_ROOM: u64 = 18;
const TOO_MUCH: u64 = 19;
const BROKEN: u64 = 20;
const NOT_EMPTY: u64 = 33;

/// Questions our own client never asks, but others do.
const TRUNCATE: u64 = 0x07;
const TELL: u64 = 0x12;
const TOLD: u64 = 0x13;
const HASH_ALL: u64 = 0x1d;
const SET_TIME: u64 = 0x1e;

type Said = Result<(u64, Vec<u8>), u64>;

struct Open {
    file: File,
    path: PathBuf,
}

/// A path as the phone has it, on this computer.
enum Place {
    /// `/`, in which there is nothing but the folder of the documents.
    Top,
    Here(PathBuf),
}

/// Answers until the computer hangs up.
pub(super) fn serve(shared: &Shared, mut talk: Talk) -> io::Result<()> {
    let mut service = Service {
        shared,
        open: HashMap::new(),
        next: 1,
    };
    let mut came = 0;
    loop {
        let mut head = [0; HEAD];
        talk.read_exact(&mut head)?;
        let numbers = head.as_chunks().0;
        let field = |n: usize| u64::from_le_bytes(numbers[n]);
        let (all, short, number, what) = (field(1), field(2), field(3), field(4));
        if numbers[0] != *MARK || short < HEAD as u64 || short > all || all > LONGEST {
            return Err(ErrorKind::InvalidData.into());
        }
        let mut body = vec![0; all as usize - HEAD];
        talk.read_exact(&mut body)?;
        lock(&shared.asked).insert(match what {
            op::OPEN => format!("open {}", body.first().unwrap_or(&0)),
            _ => format!("{what:#04x}"),
        });
        talk.silence(shared, Who::Files)?;
        let how = lock(&shared.how).clone();
        came += all;
        if how.hang_up_after.is_some_and(|most| came > most) {
            return Err(ErrorKind::ConnectionReset.into());
        }
        if !how.work.is_zero() {
            std::thread::sleep(how.work);
        }
        let mut too_much = false;
        if how.several != Several::Fine {
            // Long enough for whoever does not wait.
            std::thread::sleep(Duration::from_millis(5));
            too_much = talk.more()?;
            if too_much && how.several == Several::HangsUp {
                return Err(ErrorKind::ConnectionReset.into());
            }
            if too_much {
                shared.silence(|how| how.several == Several::Silent, || talk.line().gone())?;
            }
        }
        if matches!(what, op::HASH | HASH_ALL) {
            shared.silence(|how| how.hash == Hash::Silent, || talk.line().gone())?;
            if how.hash == Hash::HangsUp {
                return Err(ErrorKind::ConnectionReset.into());
            }
        }
        let said = match too_much {
            true => Err(TOO_MUCH),
            false => service.answer(what, &body, short as usize - HEAD),
        };
        let (kind, mut answer) = match said {
            Ok(said) => said,
            Err(code) => (op::STATUS, code.to_le_bytes().to_vec()),
        };
        if shared.too_long(Who::Files) {
            answer.resize(answer.len() + (1 << 20), 0x55);
        }
        let all = (HEAD + answer.len()) as u64;
        let mut head = MARK.to_vec();
        for n in [all, HEAD as u64, number, kind] {
            head.extend(n.to_le_bytes());
        }
        // In one go, as small answers are one packet on a real cable too.
        head.append(&mut answer);
        talk.write_all(&head)?;
        talk.flush()?;
    }
}

struct Service<'a> {
    shared: &'a Shared,
    open: HashMap<u64, Open>,
    next: u64,
}

fn done() -> Said {
    Ok((op::STATUS, vec![0; 8]))
}

fn number(body: &[u8], at: usize) -> Result<u64, u64> {
    let bytes = body.get(at * 8..at * 8 + 8).ok_or(NOT_SO)?;
    Ok(u64::from_le_bytes(bytes.try_into().map_err(|_| NOT_SO)?))
}

/// What an error of this computer would be on the phone.
fn code(e: &io::Error) -> u64 {
    match e.kind() {
        ErrorKind::NotFound => NOT_THERE,
        ErrorKind::AlreadyExists => THERE_ALREADY,
        ErrorKind::DirectoryNotEmpty => NOT_EMPTY,
        ErrorKind::PermissionDenied => NOT_ALLOWED,
        ErrorKind::StorageFull => NO_ROOM,
        _ => BROKEN,
    }
}

fn nanos(time: io::Result<SystemTime>) -> u64 {
    let since = time.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok());
    since.map_or(0, |d| d.as_nanos() as u64)
}

/// A name of the phone as this computer can have it: Windows knows fewer letters.
fn escaped(name: &str) -> String {
    let mut out = String::new();
    for (at, c) in name.char_indices() {
        let last = at + c.len_utf8() == name.len();
        match c {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\\' | '%' | '\0'..='\x1f' => {
                out += &format!("%{:02x}", c as u32);
            }
            '.' | ' ' if last => out += &format!("%{:02x}", c as u32),
            _ => out.push(c),
        }
    }
    out
}

fn unescaped(name: &str) -> String {
    let mut parts = name.split('%');
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let (hex, rest) = part.split_at_checked(2).unwrap_or(("", part));
        out.extend(u8::from_str_radix(hex, 16).ok().map(char::from));
        out += rest;
    }
    out
}

impl Service<'_> {
    fn answer(&mut self, what: u64, body: &[u8], short: usize) -> Said {
        match what {
            op::LIST => self.list(body),
            op::ABOUT => self.about(body),
            op::DEVICE => Ok((op::DATA, self.device())),
            op::OPEN => self.open_file(number(body, 0)?, &body[8..]),
            op::READ => self.read(number(body, 0)?, number(body, 1)?),
            op::WRITE => self.write(number(body, 0)?, body.get(short..).ok_or(NOT_SO)?),
            op::SEEK => {
                let (way, by) = (number(body, 1)?, number(body, 2)? as i64);
                let to = match way {
                    0 => SeekFrom::Start(by as u64),
                    1 => SeekFrom::Current(by),
                    2 => SeekFrom::End(by),
                    _ => return Err(NOT_SO),
                };
                let end = self.file(number(body, 0)?)?.file.seek(to);
                end.map_err(|e| code(&e)).and_then(|_| done())
            }
            TELL => {
                let at = self.file(number(body, 0)?)?.file.stream_position();
                let at = at.map_err(|e| code(&e))?;
                Ok((TOLD, at.to_le_bytes().to_vec()))
            }
            op::CLOSE => {
                self.open.remove(&number(body, 0)?).ok_or(NOT_SO)?;
                done()
            }
            op::SET_SIZE => {
                let path = self.file(number(body, 0)?)?.path.clone();
                self.set_size(&path, number(body, 1)?)
            }
            TRUNCATE => {
                let path = self.here(&body[8..])?;
                self.set_size(&path, number(body, 0)?)
            }
            op::REMOVE => self.remove(body),
            op::MAKE_FOLDER => {
                let path = self.here(body)?;
                std::fs::create_dir_all(&path).map_err(|e| code(&e))?;
                self.note(format!("folder {}", self.name(&path)));
                done()
            }
            op::RENAME => self.rename(body),
            op::HASH => {
                let path = self.here(body.get(16..).ok_or(NOT_SO)?)?;
                self.hash(&path, number(body, 0)?, number(body, 1)?)
            }
            HASH_ALL => {
                let path = self.here(body)?;
                let length = std::fs::metadata(&path).map_err(|e| code(&e))?.len();
                self.hash(&path, 0, length)
            }
            SET_TIME => {
                let time = UNIX_EPOCH + Duration::from_nanos(number(body, 0)?);
                let path = self.here(&body[8..])?;
                let file = OpenOptions::new().write(true).open(path);
                let end = file.and_then(|f| f.set_modified(time));
                end.map_err(|e| code(&e)).and_then(|()| done())
            }
            _ => Err(UNKNOWN),
        }
    }

    /// What was changed, for whoever wants to know afterwards.
    fn note(&self, line: String) {
        let mut changes = lock(&self.shared.changes);
        if changes.last() != Some(&line) {
            changes.push(line);
        }
    }

    /// A path of this computer as the phone calls it, from the documents on.
    fn name(&self, path: &std::path::Path) -> String {
        let below = path.strip_prefix(&self.shared.documents).unwrap_or(path);
        let pieces = below
            .components()
            .map(|c| unescaped(&c.as_os_str().to_string_lossy()));
        pieces.collect::<Vec<_>>().join("/")
    }

    fn place(&self, path: &[u8]) -> Result<Place, u64> {
        let path = path.split(|b| *b == 0).next().unwrap_or_default();
        let path = std::str::from_utf8(path).map_err(|_| NOT_SO)?;
        let mut pieces = path.split('/').filter(|p| !p.is_empty() && *p != ".");
        match pieces.next() {
            None => return Ok(Place::Top),
            Some("Documents") => {}
            Some("..") => return Err(NOT_ALLOWED),
            // The rest of the app's container is not for us.
            Some(_) => return Err(NOT_THERE),
        }
        let mut out = self.shared.documents.clone();
        for piece in pieces {
            if piece == ".." {
                return Err(NOT_ALLOWED);
            }
            out.push(escaped(piece));
        }
        Ok(Place::Here(out))
    }

    fn here(&self, path: &[u8]) -> Result<PathBuf, u64> {
        match self.place(path)? {
            Place::Here(path) => Ok(path),
            Place::Top => Err(NOT_ALLOWED),
        }
    }

    fn file(&mut self, number: u64) -> Result<&mut Open, u64> {
        self.open.get_mut(&number).ok_or(NOT_SO)
    }

    fn list(&self, path: &[u8]) -> Said {
        let mut names = vec![".".to_owned(), "..".to_owned()];
        match self.place(path)? {
            Place::Top => names.push("Documents".to_owned()),
            Place::Here(path) => {
                for entry in std::fs::read_dir(path).map_err(|e| code(&e))? {
                    let name = entry.map_err(|e| code(&e))?.file_name();
                    names.push(unescaped(&name.to_string_lossy()));
                }
            }
        }
        Ok((op::DATA, (names.join("\0") + "\0").into_bytes()))
    }

    fn about(&self, path: &[u8]) -> Said {
        let path = match self.place(path)? {
            Place::Top => self.shared.documents.clone(),
            Place::Here(path) => path,
        };
        let about = std::fs::symlink_metadata(&path).map_err(|e| code(&e))?;
        let kind = match (about.is_dir(), about.is_file()) {
            (true, _) => "S_IFDIR",
            (_, true) => "S_IFREG",
            _ => "S_IFLNK",
        };
        let born = lock(&self.shared.born).get(&path).copied();
        let words = [
            ("st_size", about.len().to_string()),
            ("st_blocks", about.len().div_ceil(512).to_string()),
            ("st_nlink", "1".to_owned()),
            ("st_ifmt", kind.to_owned()),
            ("st_mtime", nanos(about.modified()).to_string()),
            (
                "st_birthtime",
                born.unwrap_or_else(|| nanos(about.created())).to_string(),
            ),
        ];
        let words = words.map(|(key, value)| format!("{key}\0{value}\0"));
        Ok((op::DATA, words.concat().into_bytes()))
    }

    fn device(&self) -> Vec<u8> {
        let how = lock(&self.shared.how);
        let words = [
            ("Model", "iPhone0,0".to_owned()),
            ("FSTotalBytes", how.total.to_string()),
            (
                "FSFreeBytes",
                how.free
                    .saturating_add_signed(how.free_by_files)
                    .to_string(),
            ),
            ("FSBlockSize", "4096".to_owned()),
        ];
        let words = words.map(|(key, value)| format!("{key}\0{value}\0"));
        words.concat().into_bytes()
    }

    fn open_file(&mut self, way: u64, path: &[u8]) -> Said {
        let path = self.here(path)?;
        if path.is_dir() {
            return Err(A_FOLDER);
        }
        let there = path.exists();
        let mut options = OpenOptions::new();
        match way {
            1 => options.read(true),
            // It is said that this makes a file too, but nobody has seen it on the phone.
            2 => options.read(true).write(true),
            3 => options.write(true).create(true).truncate(true),
            4 => options.read(true).write(true).create(true).truncate(true),
            5 => options.append(true).create(true),
            6 => options.read(true).append(true).create(true),
            _ => return Err(NOT_SO),
        };
        if matches!(way, 3 | 4) && there {
            self.set_size(&path, 0)?;
        }
        let file = options.open(&path).map_err(|e| code(&e))?;
        if !there {
            let now = nanos(Ok(SystemTime::now()));
            lock(&self.shared.born).insert(path.clone(), now);
            self.note(format!("write {}", self.name(&path)));
        }
        let number = self.next;
        self.next += 1;
        self.open.insert(number, Open { file, path });
        Ok((op::OPENED, number.to_le_bytes().to_vec()))
    }

    fn read(&mut self, file: u64, count: u64) -> Said {
        let count = match lock(&self.shared.how).short_reads && count > 1 {
            true => count / 2,
            false => count.min(LONGEST),
        };
        let mut bytes = Vec::new();
        let end = (&mut self.file(file)?.file)
            .take(count)
            .read_to_end(&mut bytes);
        end.map_err(|e| code(&e))?;
        if !bytes.is_empty() {
            let mut how = lock(&self.shared.how);
            if how.wrong_reads > 0 {
                how.wrong_reads -= 1;
                let middle = bytes.len() / 2;
                bytes[middle] ^= 1;
            }
        }
        lock(&self.shared.counts).read += bytes.len() as u64;
        Ok((op::DATA, bytes))
    }

    fn write(&mut self, file: u64, bytes: &[u8]) -> Said {
        let shared = self.shared;
        let open = self.file(file)?;
        let at = open.file.stream_position().map_err(|e| code(&e))?;
        let old = open.file.metadata().map_err(|e| code(&e))?.len();
        let grows = (at + bytes.len() as u64).saturating_sub(old);
        let mut wrong = false;
        {
            let mut how = lock(&shared.how);
            if grows > how.free || how.full_after.is_some_and(|left| bytes.len() as u64 > left) {
                return Err(NO_ROOM);
            }
            how.free -= grows;
            if let Some(left) = &mut how.full_after {
                *left -= bytes.len() as u64;
            }
            if how.wrong_writes > 0 && !bytes.is_empty() {
                how.wrong_writes -= 1;
                wrong = true;
            }
        }
        let end = match wrong {
            true => {
                let mut other = bytes.to_vec();
                other[bytes.len() / 2] ^= 1;
                open.file.write_all(&other)
            }
            false => open.file.write_all(bytes),
        };
        end.map_err(|e| code(&e))?;
        let path = open.path.clone();
        self.note(format!("write {}", self.name(&path)));
        lock(&shared.counts).written += bytes.len() as u64;
        done()
    }

    fn set_size(&self, path: &std::path::Path, size: u64) -> Said {
        let file = OpenOptions::new().write(true).open(path);
        let file = file.map_err(|e| code(&e))?;
        let old = file.metadata().map_err(|e| code(&e))?.len();
        if old == size {
            return done();
        }
        {
            let mut how = lock(&self.shared.how);
            how.free = (how.free + old).checked_sub(size).ok_or(NO_ROOM)?;
        }
        file.set_len(size).map_err(|e| code(&e))?;
        self.note(format!("cut {}", self.name(path)));
        done()
    }

    fn remove(&self, path: &[u8]) -> Said {
        let path = self.here(path)?;
        let about = std::fs::symlink_metadata(&path).map_err(|e| code(&e))?;
        match about.is_dir() {
            true => std::fs::remove_dir(&path),
            false => std::fs::remove_file(&path),
        }
        .map_err(|e| code(&e))?;
        if about.is_file() {
            lock(&self.shared.how).free += about.len();
        }
        lock(&self.shared.born).remove(&path);
        self.note(format!("remove {}", self.name(&path)));
        done()
    }

    fn rename(&self, both: &[u8]) -> Said {
        let mut paths = both.split(|b| *b == 0);
        let from = self.here(paths.next().unwrap_or_default())?;
        let to = self.here(paths.next().unwrap_or_default())?;
        // Like the real one, it takes the place of a file that is there without a word.
        let replaced = std::fs::metadata(&to).ok().filter(|m| m.is_file());
        std::fs::rename(&from, &to).map_err(|e| code(&e))?;
        lock(&self.shared.how).free += replaced.map_or(0, |m| m.len());
        {
            let mut born = lock(&self.shared.born);
            if let Some(time) = born.remove(&from) {
                born.insert(to.clone(), time);
            }
        }
        self.note(format!("rename {} to {}", self.name(&from), self.name(&to)));
        done()
    }

    fn hash(&self, path: &std::path::Path, from: u64, length: u64) -> Said {
        let how = lock(&self.shared.how).hash;
        if how == Hash::Refused {
            return Err(UNKNOWN);
        }
        let mut file = File::open(path).map_err(|e| code(&e))?;
        let all = file.metadata().map_err(|e| code(&e))?.len();
        if length == 0 || from.checked_add(length).is_none_or(|end| end > all) {
            return Err(NOT_SO);
        }
        file.seek(SeekFrom::Start(from)).map_err(|e| code(&e))?;
        let mut sum = Sha1::new();
        let (mut left, mut piece) = (length, vec![0; 1 << 20]);
        while left > 0 {
            let count = left.min(piece.len() as u64) as usize;
            file.read_exact(&mut piece[..count]).map_err(|e| code(&e))?;
            sum.update(&piece[..count]);
            left -= count as u64;
        }
        lock(&self.shared.counts).hashed += length;
        let mut sha1 = sum.finalize().to_vec();
        if how == Hash::Wrong {
            sha1[0] ^= 1;
        }
        Ok((op::DATA, sha1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_windows_does_not_know_go_there_and_back() {
        for name in [
            "a b.gpk",
            "what?.gpk",
            "a:b|c",
            "100%",
            "end.",
            " x ",
            "B\u{fc}cher",
        ] {
            let here = escaped(name);
            assert!(
                !here.contains(['?', ':', '|']) && !here.ends_with(['.', ' ']),
                "{here}"
            );
            assert_eq!(unescaped(&here), name);
        }
        assert_eq!(escaped("game+x.exe"), "game+x.exe");
    }
}
