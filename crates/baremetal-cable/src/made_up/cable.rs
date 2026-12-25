//! The cable of the made-up phone: what goes through it, how quickly, and until when.
//!
//! Every line has two threads that carry bytes between the computer's socket and the phone's service. All lines
//! share the time of the cable: while bytes of one go over it, those of the others wait, in either direction.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::{Counts, How, Who};

/// What goes over the cable in one go: small, so that it can break in the middle of anything.
const GULP: usize = 32 << 10;
/// What the phone takes in before it has looked at it.
const ROOM: usize = 1 << 20;
/// What it can have said before it is heard: with answers that take their time, all of them at once.
const SAID: usize = 32 << 20;
/// A sleep is never exact. What was slept too long is made good, up to this.
const SLACK: Duration = Duration::from_millis(4);

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a line is made of: the computer's socket, and the way up and down inside the phone.
type Ends = (TcpStream, Arc<Pipe>, Arc<Pipe>);

/// Everything the threads of a phone have in common.
pub(super) struct Shared {
    pub how: Mutex<How>,
    pub counts: Mutex<Counts>,
    pub changes: Mutex<Vec<String>>,
    pub asked: Mutex<BTreeSet<String>>,
    pub documents: PathBuf,
    /// When a file was made. Windows gives a new file the age of an old one that had its name a moment ago.
    pub born: Mutex<HashMap<PathBuf, u64>>,
    /// Services that were started and wait for their line.
    pub ports: Mutex<HashMap<u16, String>>,
    /// Lines to the app's folder that are open.
    pub houses: Mutex<usize>,
    /// The number the phone has as long as it is on the cable.
    pub device: AtomicU64,
    pub over: AtomicBool,
    /// When the cable is free again.
    free_at: Mutex<Instant>,
    lines: Mutex<Vec<Ends>>,
}

impl Shared {
    pub fn new(documents: &Path) -> Shared {
        Shared {
            how: Mutex::default(),
            counts: Mutex::default(),
            changes: Mutex::default(),
            asked: Mutex::default(),
            documents: documents.to_owned(),
            born: Mutex::default(),
            ports: Mutex::default(),
            houses: Mutex::default(),
            device: AtomicU64::new(3),
            over: AtomicBool::new(false),
            free_at: Mutex::new(Instant::now()),
            lines: Mutex::default(),
        }
    }

    /// Ends every line at once, wherever it is.
    pub fn cut(&self) {
        for (socket, up, down) in lock(&self.lines).drain(..) {
            let _ = socket.shutdown(Shutdown::Both);
            up.cut();
            down.cut();
        }
    }

    /// Holds whoever asks for as long as this is to say nothing. `Err`: the computer has hung up meanwhile.
    pub fn silence(
        &self,
        silent: impl Fn(&How) -> bool,
        gone: impl Fn() -> bool,
    ) -> io::Result<()> {
        let mut waited = false;
        while silent(&lock(&self.how)) {
            waited = true;
            if gone() || self.over.load(Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        match waited && gone() {
            true => Err(ErrorKind::ConnectionAborted.into()),
            false => Ok(()),
        }
    }

    pub fn too_long(&self, who: Who) -> bool {
        lock(&self.how).too_long == Some(who)
    }

    /// Bytes go over the cable. Says how many of them, before it is pulled out.
    fn pass(&self, count: usize, to_phone: bool) -> usize {
        let (speed, fine) = {
            let mut how = lock(&self.how);
            if !how.plugged && !how.over_network {
                return 0;
            }
            let mut fine = count;
            if let Some(left) = &mut how.unplug_after {
                fine = count.min(usize::try_from(*left).unwrap_or(count));
                *left -= fine as u64;
            }
            (how.speed, fine)
        };
        {
            let mut counts = lock(&self.counts);
            match to_phone {
                true => counts.to_phone += fine as u64,
                false => counts.from_phone += fine as u64,
            }
        }
        if let Some(speed) = speed {
            let time = Duration::from_secs_f64(fine as f64 / speed as f64);
            let until = {
                let mut free_at = lock(&self.free_at);
                let now = Instant::now();
                let begin = now.checked_sub(SLACK).map_or(*free_at, |t| t.max(*free_at));
                *free_at = begin + time;
                *free_at
            };
            std::thread::sleep(until.saturating_duration_since(Instant::now()));
        }
        fine
    }

    fn unplug(&self) {
        {
            let mut how = lock(&self.how);
            how.plugged = false;
            how.unplug_after = None;
        }
        self.cut();
    }

    /// Lays a line from the computer's socket to a service of the phone.
    pub fn line(self: &Arc<Self>, socket: TcpStream) -> io::Result<Line> {
        let (up, down) = (Arc::new(Pipe::new(ROOM)), Arc::new(Pipe::new(SAID)));
        let (mut from, mut to) = (socket.try_clone()?, socket.try_clone()?);
        {
            let mut lines = lock(&self.lines);
            lines.retain(|(_, up, down)| !(up.is_closed() && down.is_closed()));
            lines.push((socket, up.clone(), down.clone()));
        }
        let (shared, pipe) = (self.clone(), up.clone());
        std::thread::spawn(move || {
            let mut bytes = vec![0; GULP];
            while let Ok(count @ 1..) = from.read(&mut bytes) {
                let fine = shared.pass(count, true);
                // When the service has hung up already, the bytes go nowhere, but the line stays until the
                // computer has heard what was said last.
                pipe.push(Instant::now(), &bytes[..fine]);
                if fine < count {
                    shared.unplug();
                }
            }
            pipe.close();
        });
        let (shared, pipe) = (self.clone(), down.clone());
        std::thread::spawn(move || {
            let mut bytes = vec![0; GULP];
            loop {
                let count = pipe.pop(&mut bytes);
                let fine = shared.pass(count, false);
                let went = to.write_all(&bytes[..fine]);
                if fine < count {
                    shared.unplug();
                }
                if fine == 0 || went.is_err() {
                    break;
                }
            }
            let _ = to.shutdown(Shutdown::Write);
            pipe.close();
        });
        Ok(Line {
            shared: self.clone(),
            up,
            down,
        })
    }
}

/// One direction of a line inside the phone.
struct Pipe {
    /// So many bytes wait in it at the most.
    room: usize,
    inside: Mutex<Inside>,
    change: Condvar,
}

#[derive(Default)]
struct Inside {
    /// Bytes, and when they are there.
    chunks: VecDeque<(Instant, Vec<u8>)>,
    /// How much of the first is gone already.
    gone: usize,
    held: usize,
    closed: bool,
}

impl Pipe {
    fn new(room: usize) -> Pipe {
        Pipe {
            room,
            inside: Mutex::default(),
            change: Condvar::new(),
        }
    }

    /// `false`: nobody listens any more.
    fn push(&self, from: Instant, bytes: &[u8]) -> bool {
        let mut inside = lock(&self.inside);
        while inside.held > self.room && !inside.closed {
            inside = self
                .change
                .wait(inside)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if inside.closed || bytes.is_empty() {
            return !inside.closed;
        }
        inside.held += bytes.len();
        inside.chunks.push_back((from, bytes.to_vec()));
        self.change.notify_all();
        true
    }

    /// Waits for bytes. None: nothing more will come.
    fn pop(&self, into: &mut [u8]) -> usize {
        let mut inside = lock(&self.inside);
        loop {
            let Some((from, chunk)) = inside.chunks.front() else {
                if inside.closed {
                    return 0;
                }
                inside = self
                    .change
                    .wait(inside)
                    .unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            let early = from.saturating_duration_since(Instant::now());
            if !early.is_zero() {
                drop(inside);
                std::thread::sleep(early);
                inside = lock(&self.inside);
                continue;
            }
            let rest = &chunk[inside.gone..];
            let (count, all) = (rest.len().min(into.len()), rest.len() <= into.len());
            into[..count].copy_from_slice(&rest[..count]);
            inside.held -= count;
            inside.gone += count;
            if all {
                inside.gone = 0;
                inside.chunks.pop_front();
            }
            self.change.notify_all();
            return count;
        }
    }

    fn close(&self) {
        lock(&self.inside).closed = true;
        self.change.notify_all();
    }

    /// Closes it and loses what is in it.
    fn cut(&self) {
        {
            let mut inside = lock(&self.inside);
            (inside.closed, inside.held, inside.gone) = (true, 0, 0);
            inside.chunks.clear();
        }
        self.change.notify_all();
    }

    fn is_closed(&self) -> bool {
        lock(&self.inside).closed
    }
}

/// The phone's end of a line.
pub(super) struct Line {
    shared: Arc<Shared>,
    up: Arc<Pipe>,
    down: Arc<Pipe>,
}

impl Line {
    /// Whether more has come than was read so far.
    pub fn more(&self) -> bool {
        lock(&self.up.inside).held > 0
    }

    /// Whether the computer has hung up.
    pub fn gone(&self) -> bool {
        self.up.is_closed()
    }
}

impl Read for Line {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        Ok(self.up.pop(into))
    }
}

impl Write for Line {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let delay = lock(&self.shared.how).delay;
        match self.down.push(Instant::now() + delay, bytes) {
            true => Ok(bytes.len()),
            false => Err(ErrorKind::BrokenPipe.into()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        self.up.close();
        self.down.close();
    }
}
