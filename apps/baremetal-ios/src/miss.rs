//! Reads the sparse pack lacks, fetched from the PC while the title runs.
//!
//! The packs on the phone hold what recorded runs read. When the title reads something else, the
//! packed-data reader asks its miss source, and this is one: it gets exactly those bytes of the
//! original file from the PC (`tools/ios/transfer_server.py --originals`, the same keyed and
//! encrypted link as the sync) and the reader keeps them beside the pack.
//!
//! - Connections stay open between requests and a few are opened before the title starts, so a
//!   small miss costs one round trip. Idle ones are kept warm (the server drops a silent one).
//! - Several reads go at once, each on its own connection, up to a limit; a large read is split
//!   into pieces that travel side by side (one connection of this path carries little).
//! - A fetch has a time limit by its size, under the title's own 30 s watchdog; a large read
//!   that outlasts it goes on only while pieces keep arriving ([`Budget`]).
//! - A PC that is away is waited for 10 s at most, then given up on: reads then fail at once, as
//!   without a miss source, until it answers again.
//! - Shader libraries use at most half of the connections, so title reads never wait for all.
//! - Every fetch and every failure is one log line, and what is wrong with the link right now
//!   (the PC not reached, fetches slow, a title started without a source) is on the screen
//!   ([`trouble`]).
//! - A PC that is away for a moment (its server restarted) is waited for: the read does not
//!   fail.
//!
//! The same connections carry shader libraries the phone's cache lacks ([`Fetcher::convert`]): the
//! Metal backend hands over the miss, the PC converts it and answers with its cache file.
//!
//! Plain Rust: tested on the PC against a stand-in server (below) and the real one
//! (`examples/miss_cli.rs`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::sync::{Converted, Link, NO_ANSWER, RangeError};

/// One request's size. A larger read is split: on a long, slightly lossy path a connection
/// carries a few tens of KiB a second, and the total grows with the connections in use.
pub const PIECE: u32 = 64 << 10;
/// Connections at most, all reads together.
pub const CONNECTIONS: usize = 8;
/// Connections opened before the title starts and kept open while it runs.
const WARM: usize = 4;
/// How long a read or write on a connection may stall before the request is tried again.
const IO: Duration = Duration::from_secs(5);
/// What a fetch may take: this, plus a second per 100 KB, [`ALLOWANCE_MAX`] at most (the title's
/// own watchdog is 30 s). See [`Budget`].
const ALLOWANCE: Duration = Duration::from_secs(10);
const ALLOWANCE_MAX: Duration = Duration::from_secs(25);
/// A fetch past its allowance goes on while pieces arrive, and ends when none has for this long.
const STALL: Duration = Duration::from_secs(15);
/// How long a fetch waits for a PC that is away before it is given up on.
const AWAY_LIMIT: Duration = Duration::from_secs(10);
/// After the PC was given up on, fetches fail at once for this long; then each gets one
/// connection attempt until the PC answers again.
const DOWN: Duration = Duration::from_secs(10);
/// The keep-warm thread's round: it looks this often whether the PC is away, and while it is,
/// tries one connection a round. A server restarted on the PC is found within this, not at the
/// end of a read's pause (up to 15 s in the reader) or the fetcher's own [`DOWN`].
const KEEP_ROUND: Duration = Duration::from_secs(3);
/// How often the keep-warm thread refreshes the idle connections while the PC is there.
const KEEP_TICK: Duration = Duration::from_secs(30);
/// How long a fetch waits between connection attempts while the PC is away.
const AWAY_PAUSE: Duration = Duration::from_millis(500);
/// Added to a convert request's time limit: conversions ahead of it on the PC.
const CONVERTING: Duration = Duration::from_secs(10);
/// No shader library is this large (the largest known is 2 MB).
const LIBRARY_MAX: u64 = 256 << 20;
/// An idle connection gets a keep-warm request when it was unused for this long.
const IDLE: Duration = Duration::from_secs(90);

static FETCHED: AtomicU64 = AtomicU64::new(0);
static FETCHED_BYTES: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static LIBRARIES: AtomicU64 = AtomicU64::new(0);

/// Whether the title was given a source: 0 not asked yet, 1 asked and the PC was not there,
/// 2 registered.
static SOURCE: AtomicU8 = AtomicU8::new(0);
/// Since when connection attempts find no PC (cleared by the first answer).
static AWAY: Mutex<Option<Instant>> = Mutex::new(None);
/// Fetches under way: an id and when each began.
static WAITING: Mutex<Vec<(u64, Instant)>> = Mutex::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(0);
/// A fetch that has taken this long shows on screen as slow.
const SLOW: Duration = Duration::from_secs(3);

/// One fetch under way, from `begin` until it is dropped.
struct Waiting(u64);

impl Waiting {
    fn begin() -> Waiting {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        WAITING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((id, Instant::now()));
        Waiting(id)
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        WAITING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(id, _)| *id != self.0);
    }
}

/// Notes whether the PC answered. Returns whether it is back: it answered now and had not before.
fn note_answer(answered: bool) -> bool {
    let mut away = AWAY.lock().unwrap_or_else(|e| e.into_inner());
    match (answered, away.is_some()) {
        (true, true) => {
            *away = None;
            true
        }
        (false, false) => {
            *away = Some(Instant::now());
            false
        }
        _ => false,
    }
}

/// Whether connection attempts find no PC now.
fn is_away() -> bool {
    AWAY.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

/// How long connection attempts have found no PC, if they find none now.
fn away_for() -> Option<Duration> {
    AWAY.lock()
        .unwrap_or_else(|e| e.into_inner())
        .map(|since| since.elapsed())
}

/// Why a shader library is not asked for, when the PC has been away for [`AWAY_LIMIT`] or more:
/// offline, a pipeline is refused at once instead of waiting through the backend's tries for a
/// PC that is not there (a run started offline, or the link lost for good). The backend asks for
/// that key no more in this run; keys first met after the PC answers again are asked as before.
fn offline_refusal(away: Option<Duration>) -> Option<String> {
    let away = away.filter(|a| *a >= AWAY_LIMIT)?;
    Some(format!(
        "the PC has not answered for {} s: refused at once while offline",
        away.as_secs()
    ))
}

/// What the keep-warm thread does in a round.
#[derive(Debug, PartialEq)]
enum Keep {
    /// The PC is away: one connection attempt.
    Probe,
    /// The idle connections are due their refresh.
    Tick,
    Nothing,
}

fn keep_plan(away: bool, since_tick: Duration) -> Keep {
    if away {
        Keep::Probe
    } else if since_tick >= KEEP_TICK {
        Keep::Tick
    } else {
        Keep::Nothing
    }
}

/// Called when the PC answers after it had not ([`on_back`]).
static BACK: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// `hook` is called each time the PC answers again after it had been away, once the fetcher takes
/// requests again: the app gives the reader's `gpk::ask_again`, so reads that wait for the PC ask
/// at that moment and not at the end of their pauses (up to 15 s). Set once.
pub fn on_back(hook: fn()) {
    let _ = BACK.set(hook);
}

/// What is wrong with the link to the PC right now, in a few words for the screen; `None` while
/// nothing is: the PC is not reached, a title runs without a source, or fetches are slow.
pub fn trouble() -> Option<String> {
    let (count, oldest) = {
        let waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
        (
            waiting.len(),
            waiting
                .iter()
                .map(|(_, began)| began.elapsed())
                .max()
                .unwrap_or_default(),
        )
    };
    let away = AWAY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .map(|since| since.elapsed());
    describe(away, SOURCE.load(Ordering::Relaxed), count, oldest)
}

/// [`trouble`] of a given state: how long the PC has not been reached, the source's state, and
/// the fetches under way with the age of the oldest.
fn describe(away: Option<Duration>, source: u8, count: usize, oldest: Duration) -> Option<String> {
    let waits = match count {
        0 => String::new(),
        n => format!(", {n} waiting"),
    };
    if let Some(away) = away {
        return Some(format!("PC NOT REACHED for {} s{waits}", away.as_secs()));
    }
    if source == 1 {
        return Some("NO PC LINK: what the pack lacks will fail".to_owned());
    }
    (oldest >= SLOW).then(|| format!("PC SLOW: {count} waiting, {} s", oldest.as_secs()))
}

/// Whether the title was given the PC as its source (after Boot).
pub fn registered() -> bool {
    SOURCE.load(Ordering::Relaxed) == 2
}

/// Shader libraries fetched from the PC since the app started.
pub fn libraries() -> u64 {
    LIBRARIES.load(Ordering::Relaxed)
}

/// Misses fetched, their bytes, and fetches that failed, since the app started.
pub fn counts() -> (u64, u64, u64) {
    (
        FETCHED.load(Ordering::Relaxed),
        FETCHED_BYTES.load(Ordering::Relaxed),
        FAILED.load(Ordering::Relaxed),
    )
}

/// Asks for one piece on a connection: its offset and length.
type AskPiece<'a> = dyn Fn(&mut Link, u64, u32) -> Result<Vec<u8>, RangeError> + Sync + 'a;

/// Whose request a connection carries. Title reads and shader libraries share the pool, but
/// shader work may hold only part of it, so a burst of libraries never keeps a read waiting for
/// all the connections.
#[derive(Clone, Copy, PartialEq)]
enum Lane {
    Data,
    Shader,
}

/// How a request on a connection ended, for [`Fetcher::give`].
enum Ended<'a> {
    /// Answered with what was asked: the connection is kept.
    Fine,
    /// The PC answered with a refusal: it is there, but the link has dropped the connection.
    Refused,
    /// The link failed, and why.
    Broken(&'a str),
}

struct Conn {
    link: Link,
    used: Instant,
    lane: Lane,
}

struct Pool {
    /// Never connected itself: new connections are forks of it.
    template: Link,
    /// Open connections nobody uses, the last used at the end.
    idle: Vec<Conn>,
    /// Connections in use, and how many of them by shader work.
    out: usize,
    shader_out: usize,
    /// The PC was given up on: until when requests fail at once, and why. Stays set (the time
    /// passes) until the PC answers again; a request after the time gets one connection attempt.
    down: Option<(Instant, String)>,
}

/// How long one fetch may take.
///
/// The reader asked for an answer in time for the title's own 30 s watchdog. So a fetch has an
/// allowance by its size ([`ALLOWANCE`] plus a second per 100 KB, [`ALLOWANCE_MAX`] at most).
/// Past it, it goes on only while pieces keep arriving (a large read on a slow but live link:
/// failing it ends the title for certain, waiting may not), and ends when none has arrived for
/// [`STALL`], or at a hard limit if one is set.
struct Budget {
    started: Instant,
    allowance: Duration,
    hard: Option<Duration>,
    /// When the last piece arrived, in milliseconds after `started`, plus one (0: none yet).
    progress: AtomicU64,
    /// Bytes arrived.
    bytes: AtomicU64,
    /// Whether "still arriving" was logged.
    said: AtomicU8,
}

impl Budget {
    fn new(base: Duration, bytes: u64, hard: Option<Duration>) -> Budget {
        let by_size = base + Duration::from_millis(bytes / 100);
        Budget {
            started: Instant::now(),
            allowance: by_size.min(ALLOWANCE_MAX.max(base)),
            hard,
            progress: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            said: AtomicU8::new(0),
        }
    }

    fn arrived(&self, bytes: u64) {
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
        self.progress.store(
            self.started.elapsed().as_millis() as u64 + 1,
            Ordering::Relaxed,
        );
    }

    /// When the fetch ends if nothing more arrives.
    fn end(&self) -> Instant {
        let mut end = self.started + self.allowance;
        match self.progress.load(Ordering::Relaxed) {
            0 => {}
            ms => end = end.max(self.started + Duration::from_millis(ms - 1) + STALL),
        }
        match self.hard {
            Some(hard) => end.min(self.started + hard),
            None => end,
        }
    }

    fn over(&self) -> bool {
        Instant::now() >= self.end()
    }
}

/// The miss source. One for the app; shared by every thread of the title that reads.
pub struct Fetcher {
    pool: Mutex<Pool>,
    free: Condvar,
    max: usize,
    shader_max: usize,
    base: Duration,
    hard: Option<Duration>,
    report: Box<dyn Fn(&str) + Send + Sync>,
    /// How long fetches fail at once after the PC was given up on ([`DOWN`]).
    down_for: Duration,
    /// The ranges whose fetch failed and that have not arrived since, with how often each failed:
    /// the reader asks again for one the link failed, and a failure is logged and counted once.
    failing: Mutex<HashMap<(String, u64, u32), u32>>,
}

/// Why a shader library did not arrive ([`Fetcher::convert`]).
#[derive(Debug, Clone, PartialEq)]
pub enum ConvertError {
    /// The PC was not reached, or failed on its own account: asking again may work.
    Unreached(String),
    /// The PC cannot convert this one, or refuses the request: asking again will not help.
    Refused(String),
}

impl Fetcher {
    /// `link` is a link to the PC (best one that has just answered); `report` gets the log lines.
    pub fn new(
        mut link: Link,
        connections: usize,
        report: Box<dyn Fn(&str) + Send + Sync>,
    ) -> Fetcher {
        link.set_io_timeout(IO);
        let template = link.fork();
        let max = connections.clamp(1, 64);
        Fetcher {
            pool: Mutex::new(Pool {
                template,
                idle: Vec::new(),
                out: 0,
                shader_out: 0,
                down: None,
            }),
            free: Condvar::new(),
            max,
            shader_max: (max / 2).max(1),
            base: ALLOWANCE,
            hard: None,
            report,
            down_for: DOWN,
            failing: Mutex::new(HashMap::new()),
        }
    }

    /// Another allowance for a fetch than [`ALLOWANCE`] (the tests use a short one).
    pub fn with_patience(mut self, patience: Duration) -> Fetcher {
        self.base = patience;
        self
    }

    /// Another time fetches fail at once after the PC was given up on than [`DOWN`] (tests).
    pub fn with_down(mut self, down: Duration) -> Fetcher {
        self.down_for = down;
        self
    }

    /// A limit no fetch outlives, however much of it keeps arriving (`BAREMETAL_MISS_HARD_S`).
    pub fn with_hard_limit(mut self, limit: Option<Duration>) -> Fetcher {
        self.hard = limit;
        self
    }

    fn pool(&self) -> MutexGuard<'_, Pool> {
        self.pool.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A connection to use: an idle one, else a new one while under the limit, else the first
    /// that comes free before the budget ends. Shader work also waits while it holds its share.
    ///
    /// `patient` (a read of the title): past the budget it goes on waiting for a connection. A
    /// read that fails for want of one ends the title, and every connection in use comes free when
    /// its own fetch ends, as each does. A PC given up on still fails it at once (`pool.down`).
    fn take(&self, budget: &Budget, lane: Lane, patient: bool) -> Result<Conn, String> {
        let mut pool = self.pool();
        loop {
            let now = Instant::now();
            if let Some((until, why)) = &pool.down
                && now < *until
            {
                return Err(format!(
                    "{why} (not asked again for {} s)",
                    self.down_for.as_secs()
                ));
            }
            if lane == Lane::Data || pool.shader_out < self.shader_max {
                let conn = match pool.idle.pop() {
                    Some(conn) => Some(Conn { lane, ..conn }),
                    None if pool.out < self.max => Some(Conn {
                        link: pool.template.fork(),
                        used: now,
                        lane,
                    }),
                    None => None,
                };
                if let Some(conn) = conn {
                    pool.out += 1;
                    pool.shader_out += usize::from(lane == Lane::Shader);
                    return Ok(conn);
                }
            }
            let end = budget.end();
            if now >= end && !patient {
                return Err("every connection to the PC stayed busy".to_owned());
            }
            // A patient wait looks again every second: the PC may have been given up on meanwhile.
            let wait = if now < end {
                end - now
            } else {
                Duration::from_secs(1)
            };
            pool = self
                .free
                .wait_timeout(pool, wait)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Returns a connection after use. Only one whose request was answered as asked is kept.
    fn give(&self, mut conn: Conn, ended: Ended<'_>) {
        // For the screen: whether the PC is there.
        let back = match ended {
            Ended::Fine | Ended::Refused => note_answer(true),
            Ended::Broken(why) if why.starts_with(NO_ANSWER) => note_answer(false),
            Ended::Broken(_) => false,
        };
        let mut pool = self.pool();
        pool.out = pool.out.saturating_sub(1);
        if conn.lane == Lane::Shader {
            pool.shader_out = pool.shader_out.saturating_sub(1);
        }
        match ended {
            Ended::Fine => {
                pool.down = None;
                conn.used = Instant::now();
                pool.idle.push(conn);
            }
            Ended::Refused => pool.down = None,
            // Connections opened before the PC went away are of no use either.
            Ended::Broken(why) if why.starts_with(NO_ANSWER) => pool.idle.clear(),
            Ended::Broken(_) => {}
        }
        drop(pool);
        // All who wait: a connection freed by a read may be one shader work cannot take.
        self.free.notify_all();
        // The PC is back, and requests are taken again (`pool.down` was cleared above): the
        // reads that wait for it need not sit out their pauses.
        if back && let Some(hook) = BACK.get() {
            hook();
        }
    }

    /// One request on a connection of the pool, asked again on a failed link while the budget
    /// allows. A PC that is away (its server restarting, the link down for a moment) is waited
    /// for, [`AWAY_LIMIT`] at most; then it is given up on, and requests fail at once for
    /// [`DOWN`] and after that get a single connection attempt each until the PC answers again.
    fn ask<T>(
        &self,
        budget: &Budget,
        lane: Lane,
        request: &dyn Fn(&mut Link) -> Result<T, RangeError>,
    ) -> Result<T, RangeError> {
        let mut broken = 0;
        let mut away_since: Option<Instant> = None;
        loop {
            let mut conn = self
                .take(budget, lane, lane == Lane::Data)
                .map_err(RangeError::Link)?;
            let result = request(&mut conn.link);
            let ended = match &result {
                Ok(_) => Ended::Fine,
                Err(RangeError::Refused(_)) => Ended::Refused,
                Err(RangeError::Link(e)) => Ended::Broken(e.as_str()),
            };
            self.give(conn, ended);
            let e = match result {
                Err(RangeError::Link(e)) => e,
                other => return other,
            };
            let now = Instant::now();
            if e.starts_with(NO_ANSWER) {
                let since = *away_since.get_or_insert(now);
                let mut pool = self.pool();
                // Given up on before and still not there: no second wait.
                if pool.down.is_some() || now >= since + AWAY_LIMIT || budget.over() {
                    pool.down = Some((now + self.down_for, e.clone()));
                    return Err(RangeError::Link(e));
                }
                drop(pool);
                std::thread::sleep(AWAY_PAUSE);
            } else {
                broken += 1;
                if broken >= 3 || budget.over() {
                    return Err(RangeError::Link(format!("{e} (after {broken} tries)")));
                }
            }
        }
    }

    /// `len` bytes from `start`, in pieces of [`PIECE`] side by side; `piece` asks for one.
    /// `what` names the fetch for the log line of one that outlasts its allowance.
    fn pieces(
        &self,
        start: u64,
        len: u64,
        budget: &Budget,
        lane: Lane,
        what: &str,
        piece: &AskPiece<'_>,
    ) -> Result<Vec<u8>, RangeError> {
        let step = u64::from(PIECE);
        let list: Vec<(u64, u32)> = (0..len.div_ceil(step))
            .map(|i| (start + i * step, step.min(len - i * step) as u32))
            .collect();
        if let [(offset, len)] = list[..] {
            return self.ask(budget, lane, &|link| piece(link, offset, len));
        }
        // Every thread takes the next piece nobody has taken.
        let mut out = vec![0u8; len as usize];
        let slots: Vec<Mutex<&mut [u8]>> = out.chunks_mut(PIECE as usize).map(Mutex::new).collect();
        let next = AtomicUsize::new(0);
        let failed: Mutex<Option<RangeError>> = Mutex::new(None);
        let threads = match lane {
            Lane::Data => self.max,
            Lane::Shader => self.shader_max,
        };
        std::thread::scope(|scope| {
            for _ in 0..list.len().min(threads) {
                scope.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, Ordering::SeqCst);
                        let stop = failed.lock().unwrap_or_else(|e| e.into_inner()).is_some();
                        if i >= list.len() || stop {
                            break;
                        }
                        let (offset, len) = list[i];
                        match self.ask(budget, lane, &|link| piece(link, offset, len)) {
                            Ok(bytes) => {
                                slots[i]
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .copy_from_slice(&bytes);
                                budget.arrived(u64::from(len));
                                self.still_arriving(budget, what, list.len() as u64 * step);
                            }
                            Err(e) => {
                                failed
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .get_or_insert(e);
                                break;
                            }
                        }
                    }
                });
            }
        });
        drop(slots);
        match failed.into_inner().unwrap_or_else(|e| e.into_inner()) {
            Some(e) => Err(e),
            None => Ok(out),
        }
    }

    /// One log line for a fetch that has outlasted its allowance and goes on because pieces
    /// keep arriving.
    fn still_arriving(&self, budget: &Budget, what: &str, about: u64) {
        let elapsed = budget.started.elapsed();
        if elapsed >= budget.allowance && budget.said.swap(1, Ordering::Relaxed) == 0 {
            let bytes = budget.bytes.load(Ordering::Relaxed);
            (self.report)(&format!(
                "{what}: still arriving after {} s ({bytes} of about {about} bytes, {} KB/s); it goes on while pieces arrive",
                elapsed.as_secs(),
                bytes / (elapsed.as_millis() as u64).max(1)
            ));
        }
    }

    /// The original file's bytes at `[offset, offset + len)`. `archive` is the file's path in the
    /// title's folder, forward slashes ("levels.rpf", "pack/story000/story000.rpf").
    ///
    /// An error's kind says whether asking again can help: `NotFound` when the PC answered and
    /// has no such bytes (no such file, past its end), any other kind when the link failed or the
    /// PC refused the app's key (a server started with another key: it may be started again) (the
    /// reader asks again for those, so a range's failure is logged and counted at its first, and
    /// its arrival after failures says how many there were).
    pub fn fetch(&self, archive: &str, offset: u64, len: u32) -> std::io::Result<Vec<u8>> {
        let started = Instant::now();
        let _waiting = Waiting::begin();
        let result = if len == 0 {
            Ok(Vec::new())
        } else {
            self.pieces(
                offset,
                u64::from(len),
                &Budget::new(self.base, u64::from(len), self.hard),
                Lane::Data,
                &format!("miss {archive}, offset {offset:#x}, {len} bytes"),
                &|link, offset, len| link.range(archive, offset, len),
            )
        };
        let ms = started.elapsed().as_millis();
        match result {
            Ok(bytes) => {
                FETCHED.fetch_add(1, Ordering::Relaxed);
                FETCHED_BYTES.fetch_add(u64::from(len), Ordering::Relaxed);
                let failed = self
                    .failing
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&(archive.to_owned(), offset, len));
                let after = match failed {
                    Some(tries) => {
                        // It arrived after all: no longer one of the failed.
                        let _ = FAILED.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                            n.checked_sub(1)
                        });
                        format!(" (after {tries} failed tries)")
                    }
                    None => String::new(),
                };
                (self.report)(&format!(
                    "miss fetched: {archive}, offset {offset:#x}, {len} bytes, {ms} ms{after}"
                ));
                Ok(bytes)
            }
            Err(e) => {
                let (refused, e) = match e {
                    // The PC as it runs now has another key: its state, not the bytes' absence.
                    // A PC started with the right key answers the same read, so the reader may
                    // ask again, as for the link.
                    RangeError::Refused(e) if e.starts_with(crate::sync::KEY_REFUSED) => (false, e),
                    RangeError::Refused(e) => (true, e),
                    RangeError::Link(e) => (false, e),
                };
                let first = {
                    let mut failing = self.failing.lock().unwrap_or_else(|e| e.into_inner());
                    let tries = failing
                        .entry((archive.to_owned(), offset, len))
                        .or_insert(0);
                    *tries += 1;
                    *tries == 1
                };
                if first {
                    FAILED.fetch_add(1, Ordering::Relaxed);
                    (self.report)(&format!(
                        "miss NOT fetched: {archive}, offset {offset:#x}, {len} bytes, after {ms} ms: {e}{}",
                        if refused {
                            " (the PC has no such bytes)"
                        } else {
                            ""
                        }
                    ));
                }
                Err(if refused {
                    std::io::Error::new(std::io::ErrorKind::NotFound, e)
                } else {
                    std::io::Error::other(e)
                })
            }
        }
    }

    fn library(&self, key: &str, record: &str, dxil: &[u8]) -> Result<Vec<u8>, ConvertError> {
        let unreached = |e| match e {
            // The PC's key now, not this library's fault: asking again may work (as in `fetch`).
            RangeError::Refused(e) if e.starts_with(crate::sync::KEY_REFUSED) => {
                ConvertError::Unreached(e)
            }
            RangeError::Refused(e) => ConvertError::Refused(e),
            RangeError::Link(e) => ConvertError::Unreached(e),
        };
        if let Some(why) = offline_refusal(away_for()) {
            return Err(ConvertError::Refused(why));
        }
        if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ConvertError::Refused(
                "the key is not 64 hex digits".to_owned(),
            ));
        }
        // The conversion itself takes a fraction of a second; the allowance is for a queue of
        // them on the PC.
        let answer = self
            .ask(
                &Budget::new(self.base + CONVERTING, 0, self.hard),
                Lane::Shader,
                &|link| link.convert(key, record, dxil),
            )
            .map_err(unreached)?;
        let (size, mut library) = match answer {
            Converted::Cannot(why) => return Err(ConvertError::Refused(why)),
            Converted::Library { size, head } => (size, head),
        };
        if size > LIBRARY_MAX {
            return Err(ConvertError::Refused(format!(
                "the PC's library is {size} bytes: more than any library is"
            )));
        }
        let have = library.len() as u64;
        if have < size {
            let rest = self
                .pieces(
                    have,
                    size - have,
                    &Budget::new(self.base, size - have, self.hard),
                    Lane::Shader,
                    &format!("shader library {}", key.get(..16).unwrap_or(key)),
                    &|link, offset, len| link.converted(key, offset, len),
                )
                .map_err(unreached)?;
            library.extend_from_slice(&rest);
        }
        Ok(library)
    }

    /// The PC's shader library for `key` (64 hex digits), unchanged: the one it has, or one it
    /// converts now from the miss (`record`, the miss record's text; `dxil`, what it is
    /// converted from). Safe from any number of threads; shares the pool's connections.
    pub fn convert(&self, key: &str, record: &str, dxil: &[u8]) -> Result<Vec<u8>, ConvertError> {
        let started = Instant::now();
        let _waiting = Waiting::begin();
        let result = self.library(key, record, dxil);
        let ms = started.elapsed().as_millis();
        let short = key.get(..16).unwrap_or(key);
        match &result {
            Ok(bytes) => {
                LIBRARIES.fetch_add(1, Ordering::Relaxed);
                (self.report)(&format!(
                    "shader library fetched: {short}, {} bytes, {ms} ms",
                    bytes.len()
                ));
            }
            Err(ConvertError::Refused(e)) => (self.report)(&format!(
                "shader library NOT fetched: {short}, after {ms} ms, the PC cannot give it: {e}"
            )),
            Err(ConvertError::Unreached(e)) => (self.report)(&format!(
                "shader library NOT fetched: {short}, after {ms} ms: {e}"
            )),
        }
        result
    }

    /// A budget that is over at once: for work that only uses what is free now.
    fn now_or_never() -> Budget {
        Budget::new(Duration::ZERO, 0, Some(Duration::ZERO))
    }

    /// Opens connections until `count` are open (side by side: each costs a round trip or two).
    /// Returns how many are open and idle afterwards.
    pub fn warm(&self, count: usize) -> usize {
        let lacking = {
            let pool = self.pool();
            count
                .min(self.max)
                .saturating_sub(pool.idle.len() + pool.out)
        };
        std::thread::scope(|scope| {
            for _ in 0..lacking {
                scope.spawn(|| {
                    let Ok(mut conn) = self.take(&Self::now_or_never(), Lane::Data, false) else {
                        return;
                    };
                    let result = conn.link.keep_warm();
                    self.give(
                        conn,
                        match &result {
                            Ok(()) => Ended::Fine,
                            Err(e) => Ended::Broken(e),
                        },
                    );
                });
            }
        });
        self.pool().idle.len()
    }

    /// One connection attempt now, whatever the fail-at-once window says ([`DOWN`] holds reads
    /// back from a PC that is away, not this one asker). An answer ends that window, puts the
    /// connection among the idle ones and, if the PC had been away, calls the hook of [`on_back`]:
    /// the reads that wait ask at once. Returns whether the PC answered.
    pub fn probe(&self) -> bool {
        let mut conn = {
            let mut pool = self.pool();
            if pool.out >= self.max {
                return false;
            }
            pool.out += 1;
            Conn {
                link: pool.template.fork(),
                used: Instant::now(),
                lane: Lane::Data,
            }
        };
        let result = conn.link.keep_warm();
        let answered = result.is_ok();
        self.give(
            conn,
            match &result {
                Ok(()) => Ended::Fine,
                Err(e) => Ended::Broken(e),
            },
        );
        answered
    }

    /// The keep-warm thread's loop body: call it every [`KEEP_ROUND`]. `last_tick` is when the
    /// idle connections were last refreshed (the caller keeps it).
    pub fn keep(&self, last_tick: &mut Instant) {
        match keep_plan(is_away(), last_tick.elapsed()) {
            Keep::Probe => {
                self.probe();
            }
            Keep::Tick => {
                self.tick();
                *last_tick = Instant::now();
            }
            Keep::Nothing => {}
        }
    }

    /// How often to call [`Fetcher::keep`].
    pub fn keep_round() -> Duration {
        KEEP_ROUND
    }

    /// Call every half minute or so: keeps the idle connections from going silent for so long
    /// that the PC drops them, and opens new ones in place of those that broke.
    pub fn tick(&self) {
        loop {
            let conn = {
                let mut pool = self.pool();
                let Some(at) = pool.idle.iter().position(|c| c.used.elapsed() >= IDLE) else {
                    break;
                };
                pool.out += 1;
                let conn = pool.idle.remove(at);
                Conn {
                    lane: Lane::Data,
                    ..conn
                }
            };
            let mut conn = conn;
            let result = conn.link.keep_warm();
            self.give(
                conn,
                match &result {
                    Ok(()) => Ended::Fine,
                    Err(e) => Ended::Broken(e),
                },
            );
        }
        self.warm(WARM);
    }

    /// How many connections the app opens before the title starts.
    pub fn warm_count(&self) -> usize {
        WARM.min(self.max)
    }
}

/// Makes the link to the PC the packed-data reader's miss source and the Metal backend's source
/// of shader libraries. Called before the title starts. A read whose fetch fails for the link does
/// not fail: the reader asks again until it arrives (`gpk`: only `NotFound` from
/// [`Fetcher::fetch`] fails a read). A PC that does not answer now is taken as away from the start
/// (since 2026-12-19; before, no source was made and such a read failed): a read the pack lacks
/// waits for it (switching Tailscale on brings it), and a shader library the cache lacks is
/// refused at once ([`offline_refusal`]). An explicit offline launch never creates either source.
#[cfg(target_os = "ios")]
pub fn register() {
    use baremetal_hle::modules::gpk;
    use std::sync::Arc;

    struct Source(Arc<Fetcher>);
    impl gpk::MissSource for Source {
        fn fetch(&self, archive: &str, offset: u64, len: u32) -> std::io::Result<Vec<u8>> {
            self.0.fetch(archive, offset, len)
        }
    }

    let Some(mut link) = crate::data::link() else {
        if crate::data::offline() {
            crate::logln!(
                "OFFLINE. Missing ranges fail immediately and missing libraries are logged locally. No PC waits."
            );
            return;
        }
        crate::logln!(
            "miss source: none (this build has no link key): a read the pack lacks fails"
        );
        SOURCE.store(1, Ordering::Relaxed);
        return;
    };
    link.set_io_timeout(Duration::from_secs(5));
    let started = Instant::now();
    let offline = link.keep_warm().err();
    if offline.is_some() {
        let since = Instant::now()
            .checked_sub(AWAY_LIMIT)
            .unwrap_or_else(Instant::now);
        *AWAY.lock().unwrap_or_else(|e| e.into_inner()) = Some(since);
    }
    let answer = started.elapsed().as_millis();
    let connections = std::env::var("BAREMETAL_MISS_CONNECTIONS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(CONNECTIONS);
    // BAREMETAL_MISS_HARD_S=<seconds>: no fetch outlives this, however much of it keeps arriving.
    let hard = std::env::var("BAREMETAL_MISS_HARD_S")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .filter(|s| *s > 0)
        .map(Duration::from_secs);
    let fetcher = Arc::new(
        Fetcher::new(link, connections, Box::new(|line| crate::logln!("{line}")))
            .with_hard_limit(hard),
    );
    if let Some(e) = &offline {
        crate::logln!(
            "miss source: OFFLINE, the PC is not reachable ({e}): a read the pack lacks WAITS for the PC (the log names its archive; switch Tailscale on to bring it), and a shader library the cache lacks is refused at once"
        );
    } else {
        let open = fetcher.warm(fetcher.warm_count());
        crate::logln!(
            "miss source: the PC answers ({answer} ms); a read the pack lacks and a shader library the cache lacks are fetched from it ({open} connections open, {} at most)",
            connections.clamp(1, 64)
        );
    }
    let keeper = Arc::clone(&fetcher);
    let spawned = std::thread::Builder::new()
        .name("miss-keep-warm".to_owned())
        .spawn(move || {
            // Every few seconds: a PC that is away gets one connection attempt (its first
            // answer brings the waiting reads back at once); every half minute the idle
            // connections are refreshed.
            let mut last_tick = Instant::now();
            loop {
                std::thread::sleep(Fetcher::keep_round());
                keeper.keep(&mut last_tick);
            }
        });
    if let Err(e) = spawned {
        crate::logln!(
            "miss source: no keep-warm thread ({e}); a long pause costs a new connection"
        );
    }
    // Shader libraries the phone's cache lacks come over the same connections: the PC converts
    // the miss and answers with its cache file, which the backend checks and stores.
    let shaders = Arc::clone(&fetcher);
    baremetal_metal::live_source::set_source(Box::new(move |request| {
        use baremetal_metal::live_source::Fault;
        shaders
            .convert(request.key, request.record, request.dxil)
            .map_err(|e| match e {
                ConvertError::Unreached(why) => Fault::Unreached(why),
                ConvertError::Refused(why) => Fault::Refused(why),
            })
    }));
    gpk::set_miss_source(Box::new(Source(fetcher)));
    // When the PC answers again after it was away (the keep-warm thread tries it every few
    // seconds while it is), the reads that wait for it ask at once.
    on_back(gpk::ask_again);
    SOURCE.store(2, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::{hex, sha256};
    use chacha20poly1305::aead::{Aead, KeyInit, Payload};
    use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;

    const KEY: [u8; 32] = [7; 32];

    /// What the stand-in PC holds at `at` of any file: no period that a piece size divides.
    fn byte(at: u64) -> u8 {
        (at ^ (at >> 8) ^ (at >> 16)).wrapping_mul(31) as u8
    }

    fn expected(offset: u64, len: u32) -> Vec<u8> {
        (offset..offset + u64::from(len)).map(byte).collect()
    }

    /// A stand-in for the PC's server: the same header check and sealing, files made of `byte`.
    struct Pc {
        addr: String,
        accepted: Arc<AtomicUsize>,
        ranges: Arc<AtomicUsize>,
    }

    /// Shader requests the stand-in PC is answering now, and the most there were at once.
    static SHADER_NOW: AtomicUsize = AtomicUsize::new(0);
    static SHADER_PEAK: AtomicUsize = AtomicUsize::new(0);

    fn pc() -> Pc {
        pc_on(TcpListener::bind("127.0.0.1:0").unwrap())
    }

    fn pc_on(listener: TcpListener) -> Pc {
        let addr = listener.local_addr().unwrap().to_string();
        let accepted = Arc::new(AtomicUsize::new(0));
        let ranges = Arc::new(AtomicUsize::new(0));
        let (a, r) = (Arc::clone(&accepted), Arc::clone(&ranges));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                a.fetch_add(1, Ordering::SeqCst);
                let r = Arc::clone(&r);
                std::thread::spawn(move || serve(stream, &r));
            }
        });
        Pc {
            addr,
            accepted,
            ranges,
        }
    }

    fn serve(mut stream: std::net::TcpStream, ranges: &AtomicUsize) {
        let token = hex(&sha256(&[b"baremetal-transfer-auth-v1", &KEY]))[..32].to_owned();
        let cipher = ChaCha20Poly1305::new(Key::from_slice(&sha256(&[
            b"baremetal-transfer-enc-v1",
            &KEY,
        ])));
        let mut seen = Vec::new();
        let mut buf = [0u8; 4096];
        let mut count = 0u64;
        loop {
            let end = loop {
                if let Some(at) = seen.windows(4).position(|w| w == b"\r\n\r\n") {
                    break at + 4;
                }
                match stream.read(&mut buf) {
                    Ok(n) if n > 0 => seen.extend_from_slice(&buf[..n]),
                    _ => return,
                }
            };
            let head = String::from_utf8_lossy(&seen[..end]).into_owned();
            seen.drain(..end);
            let length: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("Content-Length: "))
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0);
            while seen.len() < length {
                match stream.read(&mut buf) {
                    Ok(n) if n > 0 => seen.extend_from_slice(&buf[..n]),
                    _ => return,
                }
            }
            let sealed: Vec<u8> = seen.drain(..length).collect();
            let path = head.split_whitespace().nth(1).unwrap_or("").to_owned();
            let (status, plain) = if !head.contains(&format!("X-BM-Auth: {token}")) {
                (401, Vec::new())
            } else if let Some(query) = path.strip_prefix("/v1/range?") {
                ranges.fetch_add(1, Ordering::SeqCst);
                let field = |name: &str| {
                    query
                        .split('&')
                        .find_map(|f| f.strip_prefix(name))
                        .unwrap_or("")
                };
                let (offset, len): (u64, u32) =
                    (field("o=").parse().unwrap(), field("n=").parse().unwrap());
                match field("a=") {
                    "nothing.rpf" => (404, Vec::new()),
                    "short.rpf" => (200, expected(offset, len - 1)),
                    _ => (200, expected(offset, len)),
                }
            } else if let Some(key) = path.strip_prefix("/v1/convert?key=") {
                ranges.fetch_add(1, Ordering::SeqCst);
                let aad = format!("req:{path}");
                let plain = cipher
                    .decrypt(
                        Nonce::from_slice(&sealed[..12]),
                        Payload {
                            msg: &sealed[12..],
                            aad: aad.as_bytes(),
                        },
                    )
                    .unwrap();
                let text = u32::from_le_bytes(plain[..4].try_into().unwrap()) as usize;
                let (record, dxil) = plain[4..].split_at(text);
                if record != format!("record of {key}").as_bytes() || dxil != expected(7, 900) {
                    (400, Vec::new())
                } else {
                    match &key[..2] {
                        "cc" => (200, [&[1u8][..], b"no entry point"].concat()),
                        "ee" => (500, Vec::new()),
                        _ => {
                            let size = library_size(key);
                            let head = expected(0, size.min(PIECE));
                            (
                                200,
                                [&[0u8][..], &u64::from(size).to_le_bytes(), &head].concat(),
                            )
                        }
                    }
                }
            } else if let Some(query) = path.strip_prefix("/v1/converted?") {
                ranges.fetch_add(1, Ordering::SeqCst);
                // Slow enough for requests to overlap, and counted while they do.
                let now = SHADER_NOW.fetch_add(1, Ordering::SeqCst) + 1;
                SHADER_PEAK.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(15));
                SHADER_NOW.fetch_sub(1, Ordering::SeqCst);
                let field = |name: &str| {
                    query
                        .split('&')
                        .find_map(|f| f.strip_prefix(name))
                        .unwrap_or("")
                };
                let (offset, len): (u64, u32) =
                    (field("o=").parse().unwrap(), field("n=").parse().unwrap());
                if offset + u64::from(len) > u64::from(library_size(field("key="))) {
                    (416, Vec::new())
                } else {
                    (200, expected(offset, len))
                }
            } else {
                (200, b"ok 0 test".to_vec())
            };
            let body = if status == 200 {
                count += 1;
                let mut nonce = [0u8; 12];
                nonce[..8].copy_from_slice(&count.to_le_bytes());
                let aad = format!("resp:{path}");
                let sealed = cipher
                    .encrypt(
                        Nonce::from_slice(&nonce),
                        Payload {
                            msg: &plain,
                            aad: aad.as_bytes(),
                        },
                    )
                    .unwrap();
                [nonce.to_vec(), sealed].concat()
            } else {
                Vec::new()
            };
            let answer = format!(
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            if stream.write_all(answer.as_bytes()).is_err() || stream.write_all(&body).is_err() {
                return;
            }
            if status == 404 {
                // As a server that refused without reading a request's body: a second, stray
                // answer on the same connection, then the connection is closed.
                let _ = stream.write_all(b"HTTP/1.1 400 X\r\nContent-Length: 0\r\n\r\n");
                return;
            }
        }
    }

    /// The stand-in PC's library for a key: large for keys that start "aa", else small.
    fn library_size(key: &str) -> u32 {
        if key.starts_with("aa") {
            5 * PIECE + 77
        } else {
            100
        }
    }

    fn key(start: &str) -> String {
        format!("{start}{}", "0".repeat(64 - start.len()))
    }

    fn convert(fetcher: &Fetcher, key: &str) -> Result<Vec<u8>, ConvertError> {
        fetcher.convert(key, &format!("record of {key}"), &expected(7, 900))
    }

    fn fetcher(addr: &str, connections: usize) -> (Fetcher, Arc<Mutex<Vec<String>>>) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&lines);
        let fetcher = Fetcher::new(
            Link::new(&KEY, addr, &[]),
            connections,
            Box::new(move |line| sink.lock().unwrap().push(line.to_owned())),
        );
        (fetcher, lines)
    }

    #[test]
    fn offline_a_shader_library_is_refused_at_once_after_the_away_limit() {
        assert_eq!(offline_refusal(None), None);
        assert_eq!(
            offline_refusal(Some(AWAY_LIMIT - Duration::from_millis(1))),
            None
        );
        let why = offline_refusal(Some(AWAY_LIMIT + Duration::from_secs(2))).unwrap();
        assert!(why.contains("12 s") && why.contains("offline"), "{why}");
    }

    #[test]
    fn a_small_miss_arrives_and_the_next_uses_the_same_connection() {
        let pc = pc();
        let (fetcher, lines) = fetcher(&pc.addr, 4);
        let (fetched, bytes, _) = counts();
        assert_eq!(
            fetcher.fetch("levels.rpf", 0xf97b_2670, 507).unwrap(),
            expected(0xf97b_2670, 507)
        );
        assert_eq!(
            fetcher.fetch("pack/story000/story000.rpf", 12, 3).unwrap(),
            expected(12, 3)
        );
        assert_eq!(pc.accepted.load(Ordering::SeqCst), 1);
        assert_eq!(pc.ranges.load(Ordering::SeqCst), 2);
        let (fetched_now, bytes_now, _) = counts();
        assert!(fetched_now >= fetched + 2 && bytes_now >= bytes + 510);
        let lines = lines.lock().unwrap();
        assert!(
            lines[0].starts_with("miss fetched: levels.rpf, offset 0xf97b2670, 507 bytes, "),
            "{lines:?}"
        );
    }

    #[test]
    fn a_large_read_is_split_and_put_together_in_order() {
        let pc = pc();
        let (fetcher, _) = fetcher(&pc.addr, 3);
        let len = 5 * PIECE + 1234;
        assert_eq!(
            fetcher.fetch("anim.rpf", 1_000_003, len).unwrap(),
            expected(1_000_003, len)
        );
        assert_eq!(pc.ranges.load(Ordering::SeqCst), 6);
        assert!(pc.accepted.load(Ordering::SeqCst) <= 3);
    }

    #[test]
    fn reads_at_once_share_the_connections_and_stay_under_the_limit() {
        let pc = pc();
        let (fetcher, _) = fetcher(&pc.addr, 4);
        std::thread::scope(|scope| {
            for t in 0..16u64 {
                let fetcher = &fetcher;
                scope.spawn(move || {
                    for i in 0..8u64 {
                        let (offset, len) = (t * 100_000 + i * 977, 300 + i as u32);
                        assert_eq!(
                            fetcher.fetch("data.rpf", offset, len).unwrap(),
                            expected(offset, len)
                        );
                    }
                });
            }
        });
        assert_eq!(pc.ranges.load(Ordering::SeqCst), 128);
        assert!(pc.accepted.load(Ordering::SeqCst) <= 4);
    }

    #[test]
    fn what_the_pc_refuses_is_not_asked_twice_and_its_connection_is_not_used_again() {
        let pc = pc();
        let (fetcher, lines) = fetcher(&pc.addr, 2);
        let e = fetcher.fetch("nothing.rpf", 0, 16).unwrap_err().to_string();
        assert!(e.contains("no such original file"), "{e}");
        let e = fetcher.fetch("short.rpf", 0, 16).unwrap_err().to_string();
        assert!(e.contains("15 bytes where 16"), "{e}");
        assert_eq!(pc.ranges.load(Ordering::SeqCst), 2);
        // The stand-in left a stray answer on the refused connection: a read that used it again
        // would take that answer for its own and fail.
        for i in 0..4 {
            assert_eq!(fetcher.fetch("levels.rpf", i, 5).unwrap(), expected(i, 5));
        }
        assert_eq!(pc.accepted.load(Ordering::SeqCst), 3);
        assert!(
            lines.lock().unwrap()[0]
                .starts_with("miss NOT fetched: nothing.rpf, offset 0x0, 16 bytes, after ")
        );
    }

    #[test]
    fn shader_libraries_hold_at_most_half_of_the_connections() {
        let pc = pc();
        let (fetcher, _) = fetcher(&pc.addr, 4);
        SHADER_PEAK.store(0, Ordering::SeqCst);
        std::thread::scope(|scope| {
            for t in 0..4 {
                let fetcher = &fetcher;
                scope.spawn(move || {
                    let key = key(&format!("aa{t}"));
                    assert_eq!(convert(fetcher, &key).unwrap(), expected(0, 5 * PIECE + 77));
                });
            }
            // Title reads meanwhile are served.
            for i in 0..20 {
                assert_eq!(fetcher.fetch("data.rpf", i, 64).unwrap(), expected(i, 64));
            }
        });
        let peak = SHADER_PEAK.load(Ordering::SeqCst);
        assert!((1..=2).contains(&peak), "{peak} shader requests at once");
    }

    #[test]
    fn a_fetch_has_an_allowance_by_its_size_and_goes_on_only_while_pieces_arrive() {
        let s = Duration::from_secs;
        assert_eq!(Budget::new(ALLOWANCE, 4096, None).allowance.as_secs(), 10);
        assert_eq!(Budget::new(ALLOWANCE, 500_000, None).allowance, s(15));
        assert_eq!(Budget::new(ALLOWANCE, 4 << 20, None).allowance, s(25));
        assert_eq!(Budget::new(ALLOWANCE, 27 << 20, None).allowance, s(25));
        // Past its allowance with nothing arrived: over. A piece arrives: it goes on.
        let budget = Budget::new(Duration::from_millis(10), 0, None);
        std::thread::sleep(Duration::from_millis(20));
        assert!(budget.over());
        budget.arrived(65536);
        assert!(!budget.over());
        assert!(budget.end() >= Instant::now() + STALL - s(1));
        // A hard limit ends it whatever arrives.
        let budget = Budget::new(
            Duration::from_millis(10),
            0,
            Some(Duration::from_millis(15)),
        );
        std::thread::sleep(Duration::from_millis(20));
        budget.arrived(65536);
        assert!(budget.over());
    }

    #[test]
    fn a_pc_that_is_not_there_is_waited_for_once_then_reads_fail_at_once() {
        // A port nobody listens on.
        let addr = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().to_string()
        };
        let (fetcher, _) = fetcher(&addr, 2);
        let fetcher = fetcher.with_patience(Duration::from_secs(1));
        let started = Instant::now();
        let e = fetcher.fetch("levels.rpf", 0, 16).unwrap_err().to_string();
        assert!(e.starts_with(NO_ANSWER), "{e}");
        assert!(started.elapsed() >= Duration::from_secs(1));
        let started = Instant::now();
        for _ in 0..50 {
            assert!(fetcher.fetch("levels.rpf", 0, 16).is_err());
        }
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn a_pc_that_is_away_for_a_moment_does_not_fail_the_read() {
        // The PC's server is restarted: nobody listens for a while, then it is back.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let back = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            pc_on(TcpListener::bind(addr).unwrap())
        });
        let (fetcher, _) = fetcher(&addr.to_string(), 2);
        assert_eq!(fetcher.fetch("levels.rpf", 3, 40).unwrap(), expected(3, 40));
        assert_eq!(back.join().unwrap().ranges.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_small_library_arrives_in_one_request() {
        let pc = pc();
        let (fetcher, lines) = fetcher(&pc.addr, 4);
        let key = key("bb");
        assert_eq!(convert(&fetcher, &key).unwrap(), expected(0, 100));
        assert_eq!(pc.ranges.load(Ordering::SeqCst), 1);
        assert_eq!(pc.accepted.load(Ordering::SeqCst), 1);
        assert!(
            lines.lock().unwrap()[0]
                .starts_with("shader library fetched: bb00000000000000, 100 bytes, ")
        );
    }

    #[test]
    fn a_large_library_has_its_rest_fetched_in_pieces() {
        let pc = pc();
        let (fetcher, _) = fetcher(&pc.addr, 3);
        let size = 5 * PIECE + 77;
        assert_eq!(convert(&fetcher, &key("aa")).unwrap(), expected(0, size));
        // The convert request with the first piece, then five for the rest.
        assert_eq!(pc.ranges.load(Ordering::SeqCst), 6);
        assert!(pc.accepted.load(Ordering::SeqCst) <= 3);
    }

    #[test]
    fn a_library_the_pc_cannot_convert_is_refused_and_a_fault_is_not() {
        let pc = pc();
        let (fetcher, _) = fetcher(&pc.addr, 2);
        assert_eq!(
            convert(&fetcher, &key("cc")),
            Err(ConvertError::Refused("no entry point".to_owned()))
        );
        assert_eq!(pc.ranges.load(Ordering::SeqCst), 1);
        // A fault of the PC's own is asked about three times, then left to the caller to retry.
        match convert(&fetcher, &key("ee")) {
            Err(ConvertError::Unreached(e)) => assert!(e.contains("500"), "{e}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(pc.ranges.load(Ordering::SeqCst), 4);
        // Not a key: nothing is sent.
        assert!(matches!(
            convert(&fetcher, "../x"),
            Err(ConvertError::Refused(_))
        ));
        assert_eq!(pc.ranges.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn connections_are_opened_ahead_and_kept() {
        let pc = pc();
        let (fetcher, _) = fetcher(&pc.addr, 8);
        assert_eq!(fetcher.warm(fetcher.warm_count()), WARM);
        assert_eq!(pc.accepted.load(Ordering::SeqCst), WARM);
        fetcher.tick();
        assert_eq!(fetcher.fetch("levels.rpf", 1, 9).unwrap(), expected(1, 9));
        assert_eq!(pc.accepted.load(Ordering::SeqCst), WARM);
    }

    #[test]
    fn the_screen_says_what_is_wrong_with_the_link() {
        let s = Duration::from_secs;
        // Nothing wrong: no fetch, or fetches that have just begun.
        assert_eq!(describe(None, 2, 0, s(0)), None);
        assert_eq!(describe(None, 2, 5, s(2)), None);
        assert_eq!(describe(None, 0, 0, s(0)), None);
        assert_eq!(
            describe(None, 2, 3, s(7)).as_deref(),
            Some("PC SLOW: 3 waiting, 7 s")
        );
        assert_eq!(
            describe(Some(s(12)), 2, 2, s(12)).as_deref(),
            Some("PC NOT REACHED for 12 s, 2 waiting")
        );
        assert_eq!(
            describe(Some(s(40)), 2, 0, s(0)).as_deref(),
            Some("PC NOT REACHED for 40 s")
        );
        assert_eq!(
            describe(None, 1, 0, s(0)).as_deref(),
            Some("NO PC LINK: what the pack lacks will fail")
        );
    }

    #[test]
    fn a_fetch_under_way_is_counted_until_it_ends() {
        let before = WAITING.lock().unwrap().len();
        let one = Waiting::begin();
        let id = one.0;
        assert!(WAITING.lock().unwrap().iter().any(|(i, _)| *i == id));
        drop(one);
        assert!(!WAITING.lock().unwrap().iter().any(|(i, _)| *i == id));
        let _ = before;
    }

    #[test]
    fn nothing_is_asked_for_an_empty_read() {
        let pc = pc();
        let (fetcher, _) = fetcher(&pc.addr, 2);
        assert!(fetcher.fetch("levels.rpf", 9, 0).unwrap().is_empty());
        assert_eq!(pc.accepted.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_refusal_is_not_found_and_a_link_failure_is_not_and_each_range_is_logged_once() {
        // The PC answers and has no such bytes: NotFound, so the reader does not ask again.
        let pc = pc();
        let (refusing, lines) = fetcher(&pc.addr, 2);
        for _ in 0..3 {
            let e = refusing.fetch("nothing.rpf", 0, 16).unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::NotFound, "{e}");
            assert!(e.to_string().contains("no such original file"), "{e}");
        }
        let said = lines.lock().unwrap().clone();
        assert_eq!(
            said.len(),
            1,
            "one line for the three failures of one range: {said:#?}"
        );
        assert!(
            said[0].starts_with("miss NOT fetched: nothing.rpf, offset 0x0, 16 bytes, after "),
            "{said:#?}"
        );
        assert!(said[0].ends_with("(the PC has no such bytes)"), "{said:#?}");

        // Nobody listens: another kind, so the reader asks again; one line for all its tries, and
        // when the PC is back the range arrives and says how often it had failed.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let (fetcher, lines) = fetcher(&addr.to_string(), 2);
        let fetcher = fetcher
            .with_patience(Duration::from_millis(300))
            .with_down(Duration::from_millis(400));
        for _ in 0..4 {
            let e = fetcher.fetch("levels.rpf", 7, 40).unwrap_err();
            assert_ne!(e.kind(), std::io::ErrorKind::NotFound, "{e}");
        }
        // Another range that fails has a line of its own.
        assert!(fetcher.fetch("levels.rpf", 900, 8).is_err());
        let _pc = pc_on(TcpListener::bind(addr).unwrap());
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(fetcher.fetch("levels.rpf", 7, 40).unwrap(), expected(7, 40));
        let said = lines.lock().unwrap().clone();
        let not: Vec<&String> = said
            .iter()
            .filter(|l| l.starts_with("miss NOT fetched"))
            .collect();
        assert_eq!(not.len(), 2, "{said:#?}");
        assert!(
            not[0].contains("levels.rpf, offset 0x7, 40 bytes")
                && !not[0].contains("no such bytes"),
            "{said:#?}"
        );
        let last = said.last().unwrap();
        assert!(
            last.starts_with("miss fetched: levels.rpf, offset 0x7, 40 bytes, ")
                && last.ends_with("(after 4 failed tries)"),
            "{said:#?}"
        );
        // A range that never failed says nothing of tries.
        assert_eq!(fetcher.fetch("levels.rpf", 50, 5).unwrap(), expected(50, 5));
        assert!(
            !lines
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .contains("failed tries")
        );
    }

    #[test]
    fn a_read_of_the_title_waits_for_a_connection_and_other_work_does_not() {
        let pc = pc();
        let (fetcher, _) = fetcher(&pc.addr, 1);
        // The only connection is out.
        let held = fetcher
            .take(&Fetcher::now_or_never(), Lane::Data, false)
            .unwrap();
        // Not patient (keeping connections warm): no connection, at once.
        let started = Instant::now();
        let e = fetcher
            .take(&Fetcher::now_or_never(), Lane::Data, false)
            .err()
            .unwrap();
        assert_eq!(e, "every connection to the PC stayed busy");
        assert!(started.elapsed() < Duration::from_millis(200));
        // Patient (a read of the title), its budget long over: it waits until the connection
        // comes back, however long that takes.
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(1300));
                fetcher.give(held, Ended::Fine);
            });
            let started = Instant::now();
            let conn = fetcher
                .take(&Fetcher::now_or_never(), Lane::Data, true)
                .unwrap();
            assert!(
                started.elapsed() >= Duration::from_millis(1200),
                "{:?}",
                started.elapsed()
            );
            fetcher.give(conn, Ended::Fine);
        });
        // And through a whole fetch: two reads at once over one connection both arrive.
        std::thread::scope(|scope| {
            let a = scope.spawn(|| fetcher.fetch("levels.rpf", 1, 30));
            let b = scope.spawn(|| fetcher.fetch("levels.rpf", 2, 30));
            assert_eq!(a.join().unwrap().unwrap(), expected(1, 30));
            assert_eq!(b.join().unwrap().unwrap(), expected(2, 30));
        });
    }

    #[test]
    fn a_key_the_pc_refuses_is_waited_for_like_the_link_not_taken_for_missing_bytes() {
        let pc = pc();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&lines);
        // A build with another key than the server's.
        let other = Fetcher::new(
            Link::new(&[8; 32], &pc.addr, &[]),
            2,
            Box::new(move |line| sink.lock().unwrap().push(line.to_owned())),
        );
        for _ in 0..2 {
            let e = other.fetch("levels.rpf", 0, 16).unwrap_err();
            assert_ne!(e.kind(), std::io::ErrorKind::NotFound, "{e}");
            assert!(e.to_string().starts_with(crate::sync::KEY_REFUSED), "{e}");
        }
        let said = lines.lock().unwrap().clone();
        assert_eq!(said.len(), 1, "{said:#?}");
        assert!(
            said[0].contains("the PC refused the app's key") && !said[0].contains("no such bytes"),
            "{said:#?}"
        );
        // The right key against the same PC: the same read arrives.
        let (right, _) = fetcher(&pc.addr, 2);
        assert_eq!(right.fetch("levels.rpf", 0, 16).unwrap(), expected(0, 16));
    }

    static BACK_CALLS: AtomicUsize = AtomicUsize::new(0);

    #[test]
    fn the_hook_is_called_when_the_pc_answers_again_after_it_was_away() {
        on_back(|| {
            BACK_CALLS.fetch_add(1, Ordering::SeqCst);
        });
        // Counted from here: the app has one record of the PC being away, which other tests'
        // fetchers share, so the call may come from one of theirs answering after this one failed.
        let before = BACK_CALLS.load(Ordering::SeqCst);
        // Nobody listens, a read fails; then the PC is there and a read arrives.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let (fetcher, _) = fetcher(&addr.to_string(), 2);
        let fetcher = fetcher
            .with_patience(Duration::from_millis(300))
            .with_down(Duration::from_millis(300));
        assert!(fetcher.fetch("levels.rpf", 3, 20).is_err());
        let _pc = pc_on(TcpListener::bind(addr).unwrap());
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(fetcher.fetch("levels.rpf", 3, 20).unwrap(), expected(3, 20));
        assert!(BACK_CALLS.load(Ordering::SeqCst) > before);
    }

    #[test]
    fn a_probe_finds_the_pc_back_inside_the_fail_at_once_window_and_reads_go_again() {
        assert_eq!(keep_plan(true, Duration::ZERO), Keep::Probe);
        assert_eq!(keep_plan(true, Duration::from_secs(99)), Keep::Probe);
        assert_eq!(keep_plan(false, Duration::from_secs(29)), Keep::Nothing);
        assert_eq!(keep_plan(false, Duration::from_secs(30)), Keep::Tick);
        assert!(Fetcher::keep_round() <= Duration::from_secs(5));

        // Nobody listens: a read fails, and for the next minute reads fail without an attempt.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let (fetcher, _) = fetcher(&addr.to_string(), 2);
        let fetcher = fetcher
            .with_patience(Duration::from_millis(300))
            .with_down(Duration::from_secs(60));
        assert!(fetcher.fetch("levels.rpf", 3, 20).is_err());
        // A probe while nobody listens: no answer, and nothing changes.
        assert!(!fetcher.probe());
        let pc = pc_on(TcpListener::bind(addr).unwrap());
        // The PC is there, but reads still fail at once: the window stands, the PC is not asked.
        let started = Instant::now();
        let e = fetcher.fetch("levels.rpf", 3, 20).unwrap_err().to_string();
        assert!(e.contains("not asked again"), "{e}");
        assert!(started.elapsed() < Duration::from_millis(200));
        assert_eq!(pc.ranges.load(Ordering::SeqCst), 0);
        // The probe asks whatever the window says, and its answer ends the window.
        assert!(fetcher.probe());
        assert_eq!(fetcher.fetch("levels.rpf", 3, 20).unwrap(), expected(3, 20));
        // The probe's connection was kept: the read used it.
        assert_eq!(pc.accepted.load(Ordering::SeqCst), 1);
    }
}
