//! A folder that plays the iPhone, with what can go wrong: for the tests, and to look at the pages without a phone.
//! It keeps what the contract with the cable says of `put`, not how the cable does it.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use baremetal_json::Json;
use baremetal_setup::End;

use super::{Cable, Entry, Phone, PhoneInfo, Seen, Source, Trouble, why_not};
use crate::sha::{Digest, Sha, sha256};
use crate::{files, lock};

const PIECE: usize = 1 << 20;

/// How the made-up phone behaves.
#[derive(Clone, Debug)]
pub struct How {
    /// `ready`, or what is in the way: `no-service`, `no-phone`, `locked`, `not-trusted`, `no-app`.
    pub state: String,
    pub total: u64,
    /// What is empty when nothing of ours is on it.
    pub room: u64,
    /// Bytes a second; 0: as fast as it goes.
    pub speed: u64,
    /// After so many more bytes the cable is pulled out.
    pub pulled_after: Option<u64>,
    /// One byte is read back wrong this many times, in the file of this name.
    pub wrong: Option<(String, u32)>,
    /// Nothing is written: large sets that are only looked at.
    pub pretend: bool,
    /// What a hash stands for. The tests make it smaller.
    pub part: u64,
    /// It is not the first iPhone but somebody else's, with the same name and the same storage.
    pub other: bool,
}

impl Default for How {
    fn default() -> How {
        How {
            state: "ready".to_owned(),
            total: 512_000_000_000,
            room: 400_000_000_000,
            speed: 0,
            pulled_after: None,
            wrong: None,
            pretend: false,
            part: super::PART,
            other: false,
        }
    }
}

#[derive(Clone)]
pub struct Folder {
    documents: PathBuf,
    how: Arc<Mutex<How>>,
    /// Files that are only pretended.
    pretended: Arc<Mutex<BTreeMap<String, u64>>>,
    /// Another program can change how it behaves by writing this file.
    told: Option<PathBuf>,
}

impl Folder {
    pub fn new(documents: &Path) -> Folder {
        Folder {
            documents: documents.to_owned(),
            how: Arc::default(),
            pretended: Arc::default(),
            told: None,
        }
    }

    /// Behaves as `file` says, read anew again and again.
    #[cfg(feature = "stand-in")]
    pub fn told_by(documents: &Path, file: &Path) -> Folder {
        Folder {
            told: Some(file.to_owned()),
            ..Folder::new(documents)
        }
    }

    #[cfg(test)]
    pub fn set(&self, change: impl FnOnce(&mut How)) {
        change(&mut lock(&self.how));
    }

    fn how(&self) -> How {
        let mut how = lock(&self.how);
        let told = self
            .told
            .as_ref()
            .and_then(|f| std::fs::read_to_string(f).ok());
        if let Some(told) = told.and_then(|text| Json::parse(&text).ok()) {
            let number = |name: &str| told.get(name).and_then(Json::as_u64);
            if let Some(state) = told.get("state").and_then(Json::as_str) {
                how.state = state.to_owned();
            }
            how.total = number("total").unwrap_or(how.total);
            how.room = number("room").unwrap_or(how.room);
            how.speed = number("speed").unwrap_or(how.speed);
            how.pretend = told.get("pretend").and_then(Json::as_bool) == Some(true);
            how.other = told.get("other").and_then(Json::as_bool) == Some(true);
        }
        how.clone()
    }

    fn info(&self) -> PhoneInfo {
        let how = self.how();
        PhoneInfo {
            name: "iPhone".to_owned(),
            ios: "26.2".to_owned(),
            total: how.total,
            free: self.empty(&how),
            app_build: Some("202612231600".to_owned()),
            bundle: None,
            mark: if how.other { "2" } else { "1" }.to_owned(),
        }
    }

    fn empty(&self, how: &How) -> u64 {
        let used: u64 = crate::pieces::below(&self.documents)
            .iter()
            .map(|(.., meta)| meta.len())
            .sum();
        let pretended: u64 = lock(&self.pretended).values().sum();
        how.room.saturating_sub(used + pretended)
    }

    /// Counts bytes that go over the cable, and pulls it out when it is time.
    fn passes(&self, bytes: u64) -> Result<(), Trouble> {
        let mut how = lock(&self.how);
        if let Some(left) = &mut how.pulled_after {
            *left = left.saturating_sub(bytes);
            if *left == 0 {
                how.pulled_after = None;
                how.state = "no-phone".to_owned();
            }
        }
        drop(how);
        self.ready()
    }

    fn ready(&self) -> Result<(), Trouble> {
        match self.look() {
            Seen::Ready(_) => Ok(()),
            other => Err(why_not(&other)),
        }
    }
}

impl Cable for Folder {
    fn look(&self) -> Seen {
        match self.how().state.as_str() {
            "no-service" => Seen::NoService,
            "locked" => Seen::Locked,
            "not-trusted" => Seen::NotTrusted,
            "no-app" => Seen::NoApp(self.info()),
            "ready" => Seen::Ready(self.info()),
            _ => Seen::NoPhone,
        }
    }

    fn open(&self) -> Result<Box<dyn Phone>, Trouble> {
        self.ready()?;
        Ok(Box::new(Line {
            phone: self.clone(),
        }))
    }
}

struct Line {
    phone: Folder,
}

fn odd(e: std::io::Error) -> Trouble {
    Trouble::Other(e.to_string())
}

impl Phone for Line {
    fn mark(&self) -> String {
        self.phone.info().mark
    }

    fn free(&mut self) -> Result<u64, Trouble> {
        self.phone.ready()?;
        Ok(self.phone.empty(&self.phone.how()))
    }

    fn list(&mut self, folder: &str) -> Result<Vec<Entry>, Trouble> {
        self.phone.ready()?;
        let mut out = Vec::new();
        for entry in std::fs::read_dir(self.phone.documents.join(folder))
            .into_iter()
            .flatten()
            .flatten()
        {
            let meta = entry.metadata().map_err(odd)?;
            out.push(Entry {
                name: entry.file_name().to_string_lossy().into_owned(),
                bytes: if meta.is_dir() { 0 } else { meta.len() },
                folder: meta.is_dir(),
                changed: files::changed(&meta),
            });
        }
        let pretended = lock(&self.phone.pretended);
        for (name, bytes) in pretended.iter().filter(|_| folder.is_empty()) {
            out.push(Entry {
                name: name.clone(),
                bytes: *bytes,
                folder: false,
                changed: 1,
            });
        }
        Ok(out)
    }

    fn stat(&mut self, path: &str) -> Result<Option<Entry>, Trouble> {
        self.phone.ready()?;
        let whole = self.phone.documents.join(path);
        let Ok(meta) = std::fs::metadata(&whole) else {
            return Ok(None);
        };
        Ok(Some(Entry {
            name: path.rsplit('/').next().unwrap_or(path).to_owned(),
            bytes: if meta.is_dir() { 0 } else { meta.len() },
            folder: meta.is_dir(),
            changed: files::changed(&meta),
        }))
    }

    fn read(&mut self, path: &str, from: u64, into: &mut [u8]) -> Result<usize, Trouble> {
        self.phone.passes(0)?;
        let file = std::fs::File::open(self.phone.documents.join(path)).map_err(odd)?;
        files::read_up_to(&file, into, from).map_err(odd)
    }

    fn put(
        &mut self,
        source: &mut dyn Source,
        bytes: u64,
        sha: &dyn Fn(usize) -> Option<Digest>,
        to: &str,
        tell: &mut dyn FnMut(u64) -> bool,
    ) -> Result<End, Trouble> {
        self.phone.ready()?;
        let how = self.phone.how();
        if how.pretend {
            return self.pretend(bytes, sha, to, tell);
        }
        let target = self.phone.documents.join(to);
        let coming = files::with_ending(&target, baremetal_setup::COMING);
        if let Ok(file) = std::fs::File::open(&target) {
            let there = files::size(&target).unwrap_or(0);
            let mut right = there == bytes;
            for part in 0..bytes.div_ceil(how.part) {
                let len = how.part.min(bytes - part * how.part);
                right = right
                    && sha(part as usize) == Some(self.hash(&file, part * how.part, len, "")?);
                if right && !tell(part * how.part + len) {
                    return Ok(End::Stopped);
                }
            }
            return match right {
                true => Ok(End::Done),
                false => Err(Trouble::Taken {
                    name: to.to_owned(),
                    bytes: there,
                }),
            };
        }
        let missing = bytes - files::size(&coming).unwrap_or(0).min(bytes);
        let (need, have) = (missing + 4_000_000_000, self.phone.empty(&how));
        if have < need {
            return Err(Trouble::Full { need, have });
        }
        let mut open = OpenOptions::new();
        let open = open.read(true).write(true).create(true).truncate(false);
        let out = open.open(&coming).map_err(odd)?;
        let there = files::size(&coming).unwrap_or(0);
        let started = Instant::now();
        let (mut sent, mut piece) = (0, vec![0; PIECE]);
        for part in 0..bytes.div_ceil(how.part) as usize {
            let begin = part as u64 * how.part;
            let len = how.part.min(bytes - begin);
            // What is there is compared, and sent only if it is wrong.
            if begin + len <= there && sha(part) == Some(self.hash(&out, begin, len, "")?) {
                if !tell(begin + len) {
                    return Ok(End::Stopped);
                }
                continue;
            }
            for again in 0..4 {
                source.seek(SeekFrom::Start(begin)).map_err(odd)?;
                let mut done = 0;
                while done < len {
                    let take = (len - done).min(PIECE as u64) as usize;
                    source.read_exact(&mut piece[..take]).map_err(odd)?;
                    self.phone.passes(take as u64)?;
                    files::write_at(&out, &piece[..take], begin + done).map_err(odd)?;
                    done += take as u64;
                    sent += take as u64;
                    if let Some(ahead) = (sent * 1000).checked_div(how.speed) {
                        let ahead = Duration::from_millis(ahead);
                        std::thread::sleep(ahead.saturating_sub(started.elapsed()));
                    }
                    if !tell(begin + done) {
                        return Ok(End::Stopped);
                    }
                }
                if sha(part).is_none_or(|sha| self.hash(&out, begin, len, to) == Ok(sha)) {
                    break;
                }
                if again == 3 {
                    return Err(Trouble::Damaged(to.to_owned()));
                }
            }
        }
        out.set_len(bytes).map_err(odd)?;
        drop(out);
        std::fs::rename(&coming, &target).map_err(odd)?;
        Ok(End::Done)
    }

    fn remove(&mut self, path: &str, asked: bool) -> Result<(), Trouble> {
        self.phone.ready()?;
        if !asked && !path.ends_with(baremetal_setup::COMING) {
            return Err(Trouble::Other("not asked".to_owned()));
        }
        std::fs::remove_file(self.phone.documents.join(path)).map_err(odd)
    }
}

impl Line {
    fn hash(&self, file: &std::fs::File, at: u64, len: u64, name: &str) -> Result<Digest, Trouble> {
        let (mut sha, mut piece, mut done) = (Sha::default(), vec![0; PIECE], 0);
        while done < len {
            let take = (len - done).min(PIECE as u64) as usize;
            files::read_at(file, &mut piece[..take], at + done).map_err(odd)?;
            sha.update(&piece[..take]);
            done += take as u64;
        }
        let mut how = lock(&self.phone.how);
        match &mut how.wrong {
            Some((which, times)) if which == name && *times > 0 => {
                *times -= 1;
                Ok(sha256(b"something else"))
            }
            _ => Ok(sha.finish()),
        }
    }

    fn pretend(
        &self,
        bytes: u64,
        sha: &dyn Fn(usize) -> Option<Digest>,
        to: &str,
        tell: &mut dyn FnMut(u64) -> bool,
    ) -> Result<End, Trouble> {
        let mut done = 0;
        while done < bytes {
            let speed = self.phone.how().speed.max(1);
            std::thread::sleep(Duration::from_millis(100));
            _ = sha((done / super::PART) as usize);
            done = (done + speed / 10).min(bytes);
            self.phone.passes(speed / 10)?;
            if !tell(done) {
                return Ok(End::Stopped);
            }
        }
        lock(&self.phone.pretended).insert(to.to_owned(), bytes);
        Ok(End::Done)
    }
}
