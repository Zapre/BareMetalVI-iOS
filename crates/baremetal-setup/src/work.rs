//! Long jobs: several parts at once on threads of their own, while the calling thread says how far they are.
//! And the full check, which is the simplest of them.

use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use baremetal_json::{Json, object};

use crate::record::{Journal, Known, Records};
use crate::set::Set;
use crate::sha::Sha256;
use crate::trouble::Trouble;
use crate::{Places, files, look};

/// How a job ended that ran into no trouble.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Done,
    /// Stopped because it was asked to. The same call goes on from there.
    Stopped,
}

/// How far a job is.
#[derive(Clone, Debug, PartialEq)]
pub struct Progress {
    /// `copy` or `check`.
    pub step: &'static str,
    /// Bytes.
    pub done: u64,
    pub of: u64,
    /// Bytes a second over the last seconds; nothing in the first ones.
    pub per_second: Option<f64>,
    pub left_s: Option<u64>,
    /// What it is at, in a player's words: `Streets, buildings and land`.
    pub file: String,
    /// Files found damaged so far.
    pub bad: u32,
}

impl Progress {
    /// The `setup` event for the page.
    pub fn json(&self) -> Json {
        object([
            ("step", self.step.into()),
            ("run", "on".into()),
            ("done", self.done.into()),
            ("of", self.of.into()),
            (
                "perSecond",
                self.per_second.map_or(Json::Null, |v| v.round().into()),
            ),
            ("leftS", self.left_s.map_or(Json::Null, Json::from)),
            ("file", self.file.clone().into()),
            ("bad", u64::from(self.bad).into()),
        ])
    }
}

/// Is called about four times a second with how far the job is; `false` stops it.
pub type Tell<'a> = &'a mut dyn FnMut(&Progress) -> bool;

/// Bytes read or written in one go. Large enough that a slow drive does not spend its time on jumping
/// between the files, small enough that a stop is quick.
pub(crate) const PIECE: usize = 8 << 20;
const TICK: Duration = Duration::from_millis(250);

pub(crate) fn threads(most: usize) -> usize {
    std::thread::available_parallelism()
        .map_or(2, |n| n.get())
        .clamp(1, most)
}

/// A lock whose value stays usable after a panic somewhere else.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the threads of a job share with the one that tells.
#[derive(Default)]
pub(crate) struct Meter {
    pub done: AtomicU64,
    pub bad: AtomicU32,
    pub stop: AtomicBool,
    /// The phone is nearly full: nobody writes for now.
    pub hold: AtomicBool,
    file: Mutex<String>,
}

impl Meter {
    pub fn at(&self, file: &str) {
        let mut now = lock(&self.file);
        if *now != file {
            file.clone_into(&mut now);
        }
    }

    pub fn add(&self, bytes: usize) {
        self.done.fetch_add(bytes as u64, Relaxed);
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Relaxed)
    }

    /// Waits until there is room again, or the job ends.
    pub fn wait_for_room(&self) {
        while self.hold.load(Relaxed) && !self.stopped() {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// The speed over the last seconds.
struct Pace {
    seen: VecDeque<(Instant, u64)>,
}

impl Pace {
    fn say(&mut self, step: &'static str, meter: &Meter, of: u64) -> Progress {
        let (now, done) = (Instant::now(), meter.done.load(Relaxed).min(of));
        self.seen.push_back((now, done));
        while self.seen.len() > 2 && now - self.seen[1].0 > Duration::from_secs(8) {
            self.seen.pop_front();
        }
        let (since, from) = self.seen[0];
        let seconds = (now - since).as_secs_f64();
        let per_second = (seconds >= 1.0).then(|| done.saturating_sub(from) as f64 / seconds);
        let left_s = per_second
            .filter(|v| *v > 1e5)
            .map(|v| ((of - done) as f64 / v).ceil() as u64);
        let (file, bad) = (lock(&meter.file).clone(), meter.bad.load(Relaxed));
        Progress {
            step,
            done,
            of,
            per_second,
            left_s,
            file,
            bad,
        }
    }
}

/// Does `work` for each of `tasks`, in their order, on `threads` threads. The calling thread tells how far
/// it is. Ends when all is done, when `tell` says so, or at the first trouble.
pub(crate) fn run<T: Sync>(
    tasks: &[T],
    threads: usize,
    meter: &Meter,
    (step, of): (&'static str, u64),
    tell: Tell,
    work: impl Fn(&T, &mut Hands) -> Result<(), Trouble> + Sync,
) -> Result<End, Trouble> {
    let mut pace = Pace {
        seen: VecDeque::new(),
    };
    if !tell(&pace.say(step, meter, of)) {
        return Ok(End::Stopped);
    }
    let next = AtomicUsize::new(0);
    let trouble = Mutex::new(None);
    let running = (Mutex::new(threads.max(1)), Condvar::new());

    /// Counts a thread out however it ends, so that nobody waits for one that panicked.
    struct Out<'a>(&'a (Mutex<usize>, Condvar));
    impl Drop for Out<'_> {
        fn drop(&mut self) {
            *lock(&self.0.0) -= 1;
            self.0.1.notify_all();
        }
    }

    std::thread::scope(|scope| {
        for _ in 0..threads.max(1) {
            scope.spawn(|| {
                let _out = Out(&running);
                let mut hands = Hands {
                    piece: vec![0; PIECE],
                    reads: None,
                    writes: None,
                };
                while !meter.stopped() {
                    let Some(task) = tasks.get(next.fetch_add(1, Relaxed)) else {
                        break;
                    };
                    if let Err(why) = work(task, &mut hands) {
                        lock(&trouble).get_or_insert(why);
                        meter.stop.store(true, Relaxed);
                    }
                }
            });
        }
        let mut left = lock(&running.0);
        while *left > 0 {
            left = running
                .1
                .wait_timeout(left, TICK)
                .unwrap_or_else(|e| e.into_inner())
                .0;
            if *left > 0 && !meter.stopped() {
                drop(left);
                if !tell(&pace.say(step, meter, of)) {
                    meter.stop.store(true, Relaxed);
                }
                left = lock(&running.0);
            }
        }
    });
    if let Some(why) = trouble.into_inner().unwrap_or_else(|e| e.into_inner()) {
        return Err(why);
    }
    if meter.stopped() {
        return Ok(End::Stopped);
    }
    tell(&pace.say(step, meter, of));
    Ok(End::Done)
}

/// What one thread keeps from task to task: a buffer and the files it had open last.
pub(crate) struct Hands {
    pub piece: Vec<u8>,
    pub reads: Option<(usize, Box<dyn Reads>)>,
    pub writes: Option<(usize, File)>,
}

/// Something that can be read at any place.
pub(crate) trait Reads: Send {
    fn read(&self, buf: &mut [u8], at: u64) -> std::io::Result<()>;
}

impl Reads for File {
    fn read(&self, buf: &mut [u8], at: u64) -> std::io::Result<()> {
        files::read_at(self, buf, at)
    }
}

/// The hash of `len` bytes from `at` on; `None`: stopped on the way. `each` gets every piece.
pub(crate) fn hash(
    from: &dyn Reads,
    piece: &mut [u8],
    (at, len): (u64, u64),
    meter: &Meter,
    mut each: impl FnMut(&[u8], u64) -> Result<(), Trouble>,
) -> Result<Result<Option<crate::Digest>, std::io::Error>, Trouble> {
    let (mut hash, mut done) = (Sha256::default(), 0);
    while done < len {
        if meter.stopped() {
            return Ok(Ok(None));
        }
        let n = (len - done).min(piece.len() as u64) as usize;
        if let Err(e) = from.read(&mut piece[..n], at + done) {
            return Ok(Err(e));
        }
        hash.update(&piece[..n]);
        each(&piece[..n], at + done)?;
        done += n as u64;
    }
    Ok(Ok(Some(hash.finish())))
}

/// Reads every byte of the game's files and compares it with the list. Files that are missing or have the
/// wrong size are passed over: the look names them. A check that was stopped, or was killed with the app,
/// goes on where it was if that is less than twelve hours ago; one that came to its end starts anew.
///
/// `Ok(End::Done)` says that everything was read, not that everything was right: [`look()`] says what it is.
pub fn check(places: &Places, tell: Tell) -> Result<End, Trouble> {
    let set = look::list(places)?.ok_or_else(Trouble::no_list)?;
    check_files(places, &set, &|_, _| true, tell)
}

/// The check for the files `wanted` names (by its place in the list and what is known of it).
pub(crate) fn check_files(
    places: &Places,
    set: &Set,
    wanted: &dyn Fn(usize, &Known) -> bool,
    tell: Tell,
) -> Result<End, Trouble> {
    struct Task {
        file: usize,
        part: usize,
        was: (u64, u64),
    }
    let notes = places.notes();
    let failed = |e: std::io::Error| Trouble::phone("the notes of the check", &e);
    let records = Mutex::new(Records::open(&notes));
    let journal = Journal::open(&notes, set).map_err(failed)?;
    let meter = Meter::default();
    let (mut tasks, mut of) = (Vec::new(), 0);
    // By file: the parts still to come and those that were wrong.
    let mut open: BTreeMap<usize, (usize, Vec<u32>)> = BTreeMap::new();
    for (index, file) in set.files.iter().enumerate() {
        let Ok(meta) = std::fs::metadata(places.file(file)) else {
            continue;
        };
        let was = (meta.len(), files::changed(&meta));
        let known = lock(&records).of(file, was.0, was.1);
        if was.0 != file.bytes || !meta.is_file() || !wanted(index, &known) {
            continue;
        }
        of += file.bytes;
        let entry = open.entry(index).or_default();
        for part in 0..file.parts.len() {
            match journal.part(index, was, part as u32) {
                Some(right) => {
                    meter.add(file.span(part).1 as usize);
                    if !right {
                        entry.1.push(part as u32);
                    }
                }
                None => {
                    entry.0 += 1;
                    tasks.push(Task {
                        file: index,
                        part,
                        was,
                    });
                }
            }
        }
    }
    let bad = open.values().filter(|(_, bad)| !bad.is_empty()).count();
    meter.bad.store(bad as u32, Relaxed);
    // Whole files that a stopped check had compared before it could write that down.
    let whole: Vec<usize> = open
        .iter()
        .filter(|(_, f)| f.0 == 0)
        .map(|(i, _)| *i)
        .collect();
    // `sure`: the file is through, so its other parts are right.
    let note = |index: usize, bad: &[u32], sure: bool| {
        let file = &set.files[index];
        let (path, mut bad) = (places.file(file), bad.to_vec());
        bad.sort_unstable();
        let mut records = lock(&records);
        let done = match bad.is_empty() {
            true => records.right(file, &path),
            false => records.bad(file, &path, bad, sure),
        };
        done.map_err(failed)
    };
    for index in whole {
        note(index, &open[&index].1, true)?;
    }
    let state = Mutex::new((journal, open));

    let end = run(
        &tasks,
        threads(4),
        &meter,
        ("check", of),
        tell,
        |task, hands| {
            let file = &set.files[task.file];
            meter.at(&file.what);
            let path = places.file(file);
            if hands
                .reads
                .as_ref()
                .is_none_or(|(index, _)| *index != task.file)
            {
                hands.reads = File::open(&path).ok().map(|f| {
                    files::uncached(&f);
                    (task.file, Box::new(f) as Box<dyn Reads>)
                });
            }
            // A file that cannot be opened or read is as good as damaged.
            let right = match &hands.reads {
                None => false,
                Some((_, from)) => {
                    let each = |bytes: &[u8], _| {
                        meter.add(bytes.len());
                        Ok(())
                    };
                    match hash(
                        &**from,
                        &mut hands.piece,
                        file.span(task.part),
                        &meter,
                        each,
                    )? {
                        Ok(None) => return Ok(()),
                        Ok(Some(hash)) => hash == file.parts[task.part],
                        Err(_) => false,
                    }
                }
            };
            let mut state = lock(&state);
            let (journal, open) = &mut *state;
            journal
                .put(task.file, task.was, task.part as u32, right)
                .map_err(failed)?;
            let Some((left, bad)) = open.get_mut(&task.file) else {
                return Ok(());
            };
            *left -= 1;
            if !right {
                bad.push(task.part as u32);
                if bad.len() == 1 {
                    meter.bad.fetch_add(1, Relaxed);
                }
            }
            // Damage is written down as soon as it is seen, the rest when the file is through.
            if *left == 0 || !right {
                note(task.file, bad, *left == 0)
            } else {
                Ok(())
            }
        },
    )?;
    if end == End::Done {
        state
            .into_inner()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .finish();
    }
    Ok(end)
}
