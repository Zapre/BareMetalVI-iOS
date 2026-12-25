//! Bringing the game's files in: the first time, after a stop, and to mend them.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::find::Found;
use crate::record::{CopyLog, Known, Records};
use crate::set::{Set, SetFile};
use crate::sha::hex;
use crate::trouble::{Kind, Trouble};
use crate::work::{Hands, Meter, Reads, check_files, hash, lock, run, threads};
use crate::{End, FLOOR, Places, Progress, RESERVE, Room, Tell, files, needs};

/// Where the files come from.
pub(crate) trait Source: Sync {
    /// The size file `index` of the list has there, if it is there.
    fn size(&self, index: usize) -> Option<u64>;
    fn open(&self, index: usize) -> io::Result<Box<dyn Reads>>;
    /// Whether the source can be reached at all.
    fn there(&self) -> bool;
    /// Makes `to` the same as the file without using room, if the disk can do that.
    fn clone_to(&self, index: usize, to: &Path) -> bool;
}

impl Source for Found {
    fn size(&self, index: usize) -> Option<u64> {
        std::fs::metadata(&self.files[index])
            .ok()
            .filter(|m| m.is_file())
            .map(|m| m.len())
    }

    fn open(&self, index: usize) -> io::Result<Box<dyn Reads>> {
        let file = File::open(&self.files[index])?;
        files::uncached(&file);
        Ok(Box::new(file))
    }

    fn there(&self) -> bool {
        self.list.is_file()
    }

    fn clone_to(&self, index: usize, to: &Path) -> bool {
        files::clone(&self.files[index], to)
    }
}

/// Makes the files on the phone equal to the set in `found`, which is a folder outside the app's `Documents`.
///
/// What is right here stays; what is missing is copied and compared on the way; of a damaged file only the
/// bad parts are fetched. A file that is here and was never compared is read first and copied only where it
/// is wrong. Stopped, killed or left without its drive, the same call goes on from there.
///
/// Damaged or missing files in the source do not hold up the rest: they are named at the end, as trouble.
pub fn bring(places: &Places, found: &Found, tell: Tell) -> Result<End, Trouble> {
    needs::fits(places, found)?;
    let room = || places.room();
    bring_from(places, &found.set, &found.text, found, &room, tell)
}

/// How long a copy waits for iOS to make room.
const PATIENCE: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 30 });
/// Our note that the player was told of too little empty room for a set.
const TOLD: &str = "little-room";

/// One file on its way.
struct Job {
    /// Its place in the list.
    file: usize,
    /// What is written to: the file itself when it is mended where it lies, else its [`crate::COMING`].
    target: PathBuf,
    mends: bool,
    /// The source has it with its whole size.
    source: bool,
    /// Parts to come, and those that are right by now (also from an earlier copy).
    left: AtomicUsize,
    right: Mutex<HashSet<u32>>,
    /// The source has a part that is wrong, or lacks the file.
    lacks: AtomicBool,
    /// Noted as damaged, which has to be before the first write to a file that has its own name.
    noted: Mutex<bool>,
    /// The parts that are not to be done are known to be right, and those to be done to be bad.
    sure: bool,
}

struct Task {
    job: usize,
    part: usize,
    /// The part may be right as it is: read it before fetching it.
    look: bool,
}

struct Plan {
    jobs: Vec<Job>,
    tasks: Vec<Task>,
    /// Of all tasks together.
    bytes: u64,
}

pub(crate) fn bring_from(
    places: &Places,
    set: &Set,
    text: &str,
    source: &dyn Source,
    free: &dyn Fn() -> Room,
    tell: Tell,
) -> Result<End, Trouble> {
    let notes = places.notes();
    let failed = |e: io::Error| Trouble::phone("the notes of the copy", &e);
    let mut log = CopyLog::read(&notes, &set.id);
    let records = Records::open(&notes);
    let need = room(places, set, source, &mut log)? + RESERVE;
    let now = free();
    let detail = format!("{need} bytes needed, {now:?}");
    if let Some(most) = now.most().filter(|most| *most < need) {
        return Err(Trouble::full(need - most, detail));
    }
    // There is room only if iOS keeps its word. The player hears that once, before hours of copying, and
    // decides.
    if let Some(empty) = now.empty.filter(|empty| *empty < need && !log.open) {
        let (note, id) = (notes.join(TOLD), hex(&set.id));
        if std::fs::read_to_string(&note).ok().as_ref() != Some(&id) {
            files::write_whole(&note, &id).map_err(failed)?;
            return Err(Trouble::little_room(empty, need, detail));
        }
    }
    let Plan { jobs, tasks, bytes } = plan(places, set, source, &mut log, &records)?;
    if jobs.iter().all(|j| !j.source) && !jobs.is_empty() && !source.there() {
        return Err(Trouble::gone("no file of the set can be reached"));
    }
    // A copy that goes on counts from where it was.
    let of = bytes.max(if log.open { log.of } else { 0 });
    log.begin(of).map_err(failed)?;
    put_list(places, set, text)?;

    let meter = Meter::default();
    meter.done.store(of - bytes, Relaxed);
    let work = Work {
        places,
        set,
        source,
        records: Mutex::new(records),
        log: Mutex::new(log),
        jobs: &jobs,
    };
    // Whoever takes the room while the copy runs: nothing is written below the floor. If iOS says it could
    // make room it gets a moment for it, then the copy ends in good order.
    let (mut since, mut full) = (None, None);
    let mut watch = |p: &Progress| {
        let now = free();
        let low = now.least().filter(|least| *least < FLOOR);
        meter.hold.store(low.is_some(), Relaxed);
        since = low.map(|_| since.unwrap_or_else(Instant::now));
        if since.is_some_and(|t| !now.more_is_promised() || t.elapsed() >= PATIENCE) {
            full = low.map(|least| (least, now.more_is_promised()));
        }
        full.is_none() && tell(p)
    };
    let end = run(
        &tasks,
        threads(3),
        &meter,
        ("copy", of),
        &mut watch,
        |t, hands| work.part(t, hands, &meter),
    );

    let mut lacking = Vec::new();
    for job in &jobs {
        let file = &set.files[job.file];
        if job.lacks.load(Relaxed) {
            lacking.push(file);
        }
        // Also after a trouble: what was mended by now is known the next time.
        if job.mends && job.left.load(Relaxed) > 0 {
            work.half_mended(job, file).map_err(failed)?;
        }
    }
    let mut log = lock(&work.log);
    match (end?, full) {
        (End::Stopped, Some((empty, promised))) => {
            let rest = of.saturating_sub(meter.done.load(Relaxed));
            let detail = format!("{empty} bytes empty in the middle of a copy, {rest} to come");
            let more = rest + RESERVE - empty;
            Err(match promised {
                true => Trouble::not_cleared(more, detail),
                false => Trouble::full(more, detail),
            })
        }
        (End::Stopped, None) => Ok(End::Stopped),
        (End::Done, _) if lacking.is_empty() => {
            log.remove();
            _ = std::fs::remove_file(notes.join(TOLD));
            Ok(End::Done)
        }
        (End::Done, _) => {
            log.end().map_err(failed)?;
            Err(lacks(&lacking))
        }
    }
}

/// Makes this the list of the phone. What a stopped copy of another set left half done goes with that set's list if
/// this one has no such file: nobody would ever finish it, and nothing else knows its name.
fn put_list(places: &Places, set: &Set, text: &str) -> Result<(), Trouble> {
    let list = places.list();
    if std::fs::read(&list).ok().as_deref() == Some(text.as_bytes()) {
        return Ok(());
    }
    if let Ok(Some(former)) = crate::look::list(places) {
        let ours: HashSet<PathBuf> = set.files.iter().map(|f| places.coming(f)).collect();
        for coming in former.files.iter().map(|f| places.coming(f)) {
            if !ours.contains(&coming) {
                _ = std::fs::remove_file(coming);
            }
        }
    }
    files::write_whole(&list, text).map_err(|e| Trouble::phone("the list", &e))
}

/// The source did not have everything.
fn lacks(files: &[&SetFile]) -> Trouble {
    let first = files.first().map_or("", |f| f.what.as_str());
    let named = match files.iter().filter(|f| f.what != first).count() {
        0 => first.to_owned(),
        1 => format!("{first} and one other file"),
        n => format!("{first} and {n} other files"),
    };
    let text =
        format!("Damaged or missing in this set: {named}. Copy the set from the computer again.");
    let names: Vec<String> = files.iter().map(|f| f.key()).collect();
    Trouble::new(Kind::Source, text, names.join(", "))
}

/// The size of a file and when it was changed; `None`: there is no file at this place.
fn size(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    Some((meta.len(), files::changed(&meta)))
}

fn folder_for(file: &Path) -> Result<(), Trouble> {
    let made = file.parent().map_or(Ok(()), std::fs::create_dir_all);
    made.map_err(|e| Trouble::phone(file.display(), &e))
}

/// Bytes the files here will grow by. Files that are not here at all are cloned if the disk can do that, which
/// takes no room; nothing else is touched, so that a phone without the room keeps what it has.
fn room(
    places: &Places,
    set: &Set,
    source: &dyn Source,
    log: &mut CopyLog,
) -> Result<u64, Trouble> {
    let (mut room, mut clones) = (0, true);
    for (index, file) in set.files.iter().enumerate() {
        let coming = places.coming(file);
        let here = size(&places.file(file));
        if here.is_some_and(|(bytes, _)| bytes == file.bytes) {
            continue;
        }
        let mut old = size(&coming);
        if old.is_none() {
            log.forget(index);
            old = here;
        }
        if old.is_none() && clones && source.size(index) == Some(file.bytes) {
            folder_for(&coming)?;
            clones = source.clone_to(index, &coming);
            old = size(&coming);
        }
        room += file.bytes.saturating_sub(old.map_or(0, |(bytes, _)| bytes));
    }
    Ok(room)
}

/// Finds out what is not right here, and puts files aside that have the wrong size. Nothing is read whole.
fn plan(
    places: &Places,
    set: &Set,
    source: &dyn Source,
    log: &mut CopyLog,
    records: &Records,
) -> Result<Plan, Trouble> {
    let mut plan = Plan {
        jobs: Vec::new(),
        tasks: Vec::new(),
        bytes: 0,
    };
    for (index, file) in set.files.iter().enumerate() {
        let (path, coming) = (places.file(file), places.coming(file));
        let has = source.size(index) == Some(file.bytes);
        let all = 0..file.parts.len() as u32;
        // The parts to do: whether each has to be read here first. And the ones that are right already.
        let parts: Vec<(u32, bool)>;
        let mut right = HashSet::new();
        let (mut mends, mut sure) = (false, false);
        match size(&path) {
            Some((bytes, changed)) if bytes == file.bytes => {
                mends = true;
                parts = match records.of(file, bytes, changed) {
                    Known::Right(_) => {
                        // Left over from a copy that a file from elsewhere made superfluous.
                        _ = std::fs::remove_file(&coming);
                        continue;
                    }
                    Known::Bad {
                        parts: bad,
                        sure: true,
                    } => {
                        sure = true;
                        right.extend(all.clone().filter(|p| !bad.contains(p)));
                        all.filter(|p| bad.contains(p))
                            .map(|p| (p, false))
                            .collect()
                    }
                    Known::Bad { .. } | Known::Nothing => all.map(|p| (p, true)).collect(),
                };
            }
            here => {
                folder_for(&coming)?;
                // A file of the wrong size gives up its name; what is right in it is used.
                if here.is_some() && size(&coming).is_none() {
                    std::fs::rename(&path, &coming)
                        .map_err(|e| Trouble::phone(coming.display(), &e))?;
                }
                let bytes = size(&coming).map_or(0, |(bytes, _)| bytes);
                let here = |p: u32| {
                    let (at, len) = file.span(p as usize);
                    at + len <= bytes && len > 0
                };
                right = log.known(index);
                right.retain(|p| here(*p));
                // The last part to come gives the file its name, so there has to be one.
                if right.len() == file.parts.len() {
                    right.remove(&0);
                }
                parts = all
                    .filter(|p| !right.contains(p))
                    .map(|p| (p, here(p)))
                    .collect();
            }
        }
        let job = plan.jobs.len();
        for &(part, look) in &parts {
            plan.bytes += file.span(part as usize).1;
            plan.tasks.push(Task {
                job,
                part: part as usize,
                look,
            });
        }
        plan.jobs.push(Job {
            file: index,
            target: if mends { path } else { coming },
            mends,
            source: has,
            left: AtomicUsize::new(parts.len()),
            right: Mutex::new(right),
            lacks: AtomicBool::new(false),
            noted: Mutex::new(false),
            sure,
        });
    }
    Ok(plan)
}

struct Work<'a> {
    places: &'a Places,
    set: &'a Set,
    source: &'a dyn Source,
    records: Mutex<Records>,
    log: Mutex<CopyLog>,
    jobs: &'a [Job],
}

impl Work<'_> {
    /// One part of one file: is it right already, else fetch it and compare on the way.
    fn part(&self, task: &Task, hands: &mut Hands, meter: &Meter) -> Result<(), Trouble> {
        let job = &self.jobs[task.job];
        let file = &self.set.files[job.file];
        let span = file.span(task.part);
        let phone = |e: io::Error| Trouble::phone(job.target.display(), &e);
        meter.at(&file.what);
        if hands.writes.as_ref().is_none_or(|(j, _)| *j != task.job) {
            let mut open = OpenOptions::new();
            let open = open
                .read(true)
                .write(true)
                .create(!job.mends)
                .truncate(false);
            hands.writes = Some((task.job, open.open(&job.target).map_err(phone)?));
        }
        let Hands {
            piece,
            reads,
            writes,
        } = hands;
        let Some((_, target)) = writes else {
            return Ok(());
        };
        if task.look {
            match hash(target, piece, span, meter, |_, _| Ok(()))? {
                Ok(None) => return Ok(()),
                Ok(Some(hash)) if hash == file.parts[task.part] => {
                    meter.add(span.1 as usize);
                    return self.right(job, file, task.part, target);
                }
                _ => {}
            }
        }
        self.note_mending(job, file, task.part)?;
        if !job.source {
            self.lack(job, meter);
            return Ok(());
        }
        for again in [false, true] {
            if reads.as_ref().is_none_or(|(index, _)| *index != job.file) {
                *reads = self.source.open(job.file).ok().map(|from| (job.file, from));
            }
            if let Some((_, from)) = reads {
                let each = |bytes: &[u8], at: u64| {
                    write(target, bytes, at, meter).map_err(phone)?;
                    if !again {
                        meter.add(bytes.len());
                    }
                    Ok(())
                };
                match hash(&**from, piece, span, meter, each)? {
                    Ok(None) => return Ok(()),
                    Ok(Some(hash)) if hash == file.parts[task.part] => {
                        return self.right(job, file, task.part, target);
                    }
                    _ => {}
                }
            }
            // Wrong, or not readable. A drive that was pulled out takes a moment to be gone.
            *reads = None;
            std::thread::sleep(Duration::from_millis(200));
            if !self.source.there() {
                return Err(Trouble::gone(file.key()));
            }
        }
        self.lack(job, meter);
        Ok(())
    }

    fn lack(&self, job: &Job, meter: &Meter) {
        if !job.lacks.swap(true, Relaxed) {
            meter.bad.fetch_add(1, Relaxed);
        }
    }

    /// A file that is mended has its own name all the time: as soon as a part is found wrong, and before it is
    /// written to, it is noted as damaged, so that whatever happens now nobody takes it for a right one.
    fn note_mending(&self, job: &Job, file: &SetFile, part: usize) -> Result<(), Trouble> {
        let mut noted = lock(&job.noted);
        if job.mends && !*noted {
            let failed = |e: io::Error| Trouble::phone("the notes of a repair", &e);
            lock(&self.records)
                .bad(file, &job.target, vec![part as u32], false)
                .map_err(failed)?;
            *noted = true;
        }
        Ok(())
    }

    /// Part `part` is right. With the last one the file is whole: it goes to the disk and gets its name.
    fn right(&self, job: &Job, file: &SetFile, part: usize, target: &File) -> Result<(), Trouble> {
        let path = self.places.file(file);
        lock(&job.right).insert(part as u32);
        if job.left.fetch_sub(1, Relaxed) != 1 {
            if job.mends {
                return Ok(());
            }
            let noted =
                files::settle(target).and_then(|()| lock(&self.log).put(job.file, part as u32));
            return noted.map_err(|e| Trouble::phone(path.display(), &e));
        }
        let done = (|| {
            if target.metadata()?.len() != file.bytes {
                target.set_len(file.bytes)?;
            }
            target.sync_all()?;
            if !job.mends {
                std::fs::rename(&job.target, &path)?;
            }
            lock(&self.records).right(file, &path)
        })();
        done.map_err(|e| Trouble::phone(path.display(), &e))
    }

    /// Writes down which parts of a file that is mended are still to come, after the disk has the others.
    fn half_mended(&self, job: &Job, file: &SetFile) -> io::Result<()> {
        if !*lock(&job.noted) {
            return Ok(());
        }
        let Ok(target) = OpenOptions::new().read(true).write(true).open(&job.target) else {
            return Ok(());
        };
        target.sync_all()?;
        drop(target);
        let right = lock(&job.right);
        let all = 0..file.parts.len() as u32;
        let bad = all.filter(|p| !right.contains(p)).collect();
        lock(&self.records).bad(file, &job.target, bad, job.sure)
    }
}

/// Writes, but not while the phone is nearly full; and waits a moment if it is full all the same. Of a job
/// that was ended meanwhile this piece is still written: with it a part may count as right.
fn write(target: &File, bytes: &[u8], at: u64, meter: &Meter) -> io::Result<()> {
    meter.wait_for_room();
    let begun = Instant::now();
    loop {
        match files::write_at(target, bytes, at) {
            Err(e)
                if e.kind() == io::ErrorKind::StorageFull
                    && begun.elapsed() < PATIENCE
                    && !meter.stopped() =>
            {
                std::thread::sleep(Duration::from_millis(500));
            }
            done => return done,
        }
    }
}

/// Moves a set that lies in the app's `Documents` ([`crate::dropped`]) to its place, which needs no room, and
/// then reads and compares every file that was not compared before. What is not whole yet stays where it is.
pub fn take(places: &Places, found: &Found, tell: Tell) -> Result<End, Trouble> {
    needs::fits(places, found)?;
    put_list(places, &found.set, &found.text)?;
    let mut emptied = HashSet::new();
    for (file, from) in found.set.files.iter().zip(&found.files) {
        let to = places.file(file);
        if from == &to
            || !std::fs::metadata(from).is_ok_and(|m| m.is_file() && m.len() == file.bytes)
        {
            continue;
        }
        let failed = |e: io::Error| Trouble::phone(from.display(), &e);
        if let Some(folder) = to.parent() {
            std::fs::create_dir_all(folder).map_err(failed)?;
        }
        std::fs::rename(from, &to).map_err(failed)?;
        // An earlier copy of the same file that was never finished.
        _ = std::fs::remove_file(places.coming(file));
        emptied.extend(from.parent().map(Path::to_owned));
    }
    let whole =
        |file: &SetFile| std::fs::metadata(places.file(file)).is_ok_and(|m| m.len() == file.bytes);
    if found.set.files.iter().all(whole) {
        CopyLog::read(&places.notes(), &found.set.id).remove();
        _ = std::fs::remove_file(&found.list);
        emptied.extend(found.list.parent().map(Path::to_owned));
        remove_empty(emptied, places.documents());
    }
    check_files(
        places,
        &found.set,
        &|_, known| !matches!(known, Known::Right(_)),
        tell,
    )
}

/// Removes `folders` and those above them as long as they are empty, up to `Documents`.
fn remove_empty(folders: HashSet<PathBuf>, documents: &Path) {
    let mut folders: Vec<PathBuf> = folders.into_iter().collect();
    // The deepest first.
    folders.sort_by_key(|f| std::cmp::Reverse(f.components().count()));
    for folder in folders {
        let mut at = folder.as_path();
        while at != documents && at.starts_with(documents) && std::fs::remove_dir(at).is_ok() {
            let Some(above) = at.parent() else { break };
            at = above;
        }
    }
}
