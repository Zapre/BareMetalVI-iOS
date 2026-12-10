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
//! - A fetch has a time limit. After one fetch waited it out for a PC that is not there, the PC
//!   is not asked again for some seconds: reads then fail at once, as without a miss source.
//! - Every fetch and every failure is one log line, and what is wrong with the link right now
//!   (the PC not reached, fetches slow, a title started without a source) is on the screen
//!   ([`trouble`]).
//! - A PC that is away for a moment (its server restarted) is waited for, up to a fetch's time
//!   limit: the read does not fail.
//!
//! The same connections carry shader libraries the phone's cache lacks ([`Fetcher::convert`]): the
//! Metal backend hands over the miss, the PC converts it and answers with its cache file.
//!
//! Plain Rust: tested on the PC against a stand-in server (below) and the real one
//! (`examples/miss_cli.rs`).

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
/// How long a read or write on a connection may stall.
const IO: Duration = Duration::from_secs(8);
/// How long a fetch may take in all before the read fails, plus `PER_PIECE` for each piece.
const PATIENCE: Duration = Duration::from_secs(20);
const PER_PIECE: Duration = Duration::from_secs(2);
/// After a fetch waited its whole time limit for a PC that is not there, fetches fail at once for
/// this long.
const DOWN: Duration = Duration::from_secs(10);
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

fn note_answer(answered: bool) {
    let mut away = AWAY.lock().unwrap_or_else(|e| e.into_inner());
    match (answered, away.is_some()) {
        (true, true) => *away = None,
        (false, false) => *away = Some(Instant::now()),
        _ => {}
    }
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

struct Conn {
    link: Link,
    used: Instant,
}

struct Pool {
    /// Never connected itself: new connections are forks of it.
    template: Link,
    /// Open connections nobody uses, the last used at the end.
    idle: Vec<Conn>,
    /// Connections in use.
    out: usize,
    /// The PC did not answer a connection attempt: until when fetches fail at once, and why.
    down: Option<(Instant, String)>,
}

/// The miss source. One for the app; shared by every thread of the title that reads.
pub struct Fetcher {
    pool: Mutex<Pool>,
    free: Condvar,
    max: usize,
    patience: Duration,
    report: Box<dyn Fn(&str) + Send + Sync>,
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
        Fetcher {
            pool: Mutex::new(Pool {
                template,
                idle: Vec::new(),
                out: 0,
                down: None,
            }),
            free: Condvar::new(),
            max: connections.clamp(1, 64),
            patience: PATIENCE,
            report,
        }
    }

    /// Another time limit for a fetch than [`PATIENCE`] (the tests use a short one).
    pub fn with_patience(mut self, patience: Duration) -> Fetcher {
        self.patience = patience;
        self
    }

    fn pool(&self) -> MutexGuard<'_, Pool> {
        self.pool.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A connection to use: an idle one, else a new one while under the limit, else the first
    /// that comes free before `deadline`.
    fn take(&self, deadline: Instant) -> Result<Conn, String> {
        let mut pool = self.pool();
        loop {
            let now = Instant::now();
            if let Some((until, why)) = &pool.down {
                if now < *until {
                    return Err(format!("{why} (not asked again for {} s)", DOWN.as_secs()));
                }
                pool.down = None;
            }
            if let Some(conn) = pool.idle.pop() {
                pool.out += 1;
                return Ok(conn);
            }
            if pool.out < self.max {
                pool.out += 1;
                return Ok(Conn {
                    link: pool.template.fork(),
                    used: now,
                });
            }
            if now >= deadline {
                return Err("every connection to the PC stayed busy".to_owned());
            }
            pool = self
                .free
                .wait_timeout(pool, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Returns a connection after use. One whose request failed is dropped (the next is new).
    fn give(&self, mut conn: Conn, failure: Option<&str>) {
        // For the screen: whether the PC is there.
        match failure {
            None => note_answer(true),
            Some(why) if why.starts_with(NO_ANSWER) => note_answer(false),
            Some(_) => {}
        }
        let mut pool = self.pool();
        pool.out = pool.out.saturating_sub(1);
        match failure {
            None => {
                conn.used = Instant::now();
                pool.idle.push(conn);
            }
            // Connections opened before the PC went away are of no use either.
            Some(why) if why.starts_with(NO_ANSWER) => pool.idle.clear(),
            Some(_) => {}
        }
        drop(pool);
        self.free.notify_one();
    }

    /// One request on a connection of the pool, asked again on a failed link while `deadline`
    /// allows. A PC that is away (its server restarting, the link down for a moment) is waited
    /// for until the deadline; only then do later requests fail at once for [`DOWN`].
    fn ask<T>(
        &self,
        deadline: Instant,
        request: &dyn Fn(&mut Link) -> Result<T, RangeError>,
    ) -> Result<T, RangeError> {
        let mut broken = 0;
        loop {
            let mut conn = self.take(deadline).map_err(RangeError::Link)?;
            let result = request(&mut conn.link);
            let failure = match &result {
                // Ok, or refused: the PC answered, so the connection is fine.
                Ok(_) | Err(RangeError::Refused(_)) => None,
                Err(RangeError::Link(e)) => Some(e.as_str()),
            };
            self.give(conn, failure);
            let e = match result {
                Err(RangeError::Link(e)) => e,
                other => return other,
            };
            let away = e.starts_with(NO_ANSWER);
            if !away {
                broken += 1;
            }
            let now = Instant::now();
            if now >= deadline || broken >= 3 {
                if away {
                    self.pool().down = Some((now + DOWN, e.clone()));
                }
                return Err(RangeError::Link(e));
            }
            if away {
                std::thread::sleep(AWAY_PAUSE.min(deadline - now));
            }
        }
    }

    /// `len` bytes from `start`, in pieces of [`PIECE`] side by side; `piece` asks for one.
    fn pieces(
        &self,
        start: u64,
        len: u64,
        deadline: Instant,
        piece: &AskPiece<'_>,
    ) -> Result<Vec<u8>, RangeError> {
        let step = u64::from(PIECE);
        let list: Vec<(u64, u32)> = (0..len.div_ceil(step))
            .map(|i| (start + i * step, step.min(len - i * step) as u32))
            .collect();
        if let [(offset, len)] = list[..] {
            return self.ask(deadline, &|link| piece(link, offset, len));
        }
        // Every thread takes the next piece nobody has taken.
        let mut out = vec![0u8; len as usize];
        let slots: Vec<Mutex<&mut [u8]>> = out.chunks_mut(PIECE as usize).map(Mutex::new).collect();
        let next = AtomicUsize::new(0);
        let failed: Mutex<Option<RangeError>> = Mutex::new(None);
        std::thread::scope(|scope| {
            for _ in 0..list.len().min(self.max) {
                scope.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, Ordering::SeqCst);
                        let stop = failed.lock().unwrap_or_else(|e| e.into_inner()).is_some();
                        if i >= list.len() || stop {
                            break;
                        }
                        let (offset, len) = list[i];
                        match self.ask(deadline, &|link| piece(link, offset, len)) {
                            Ok(bytes) => slots[i]
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .copy_from_slice(&bytes),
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

    fn deadline(&self, bytes: u64) -> Instant {
        Instant::now() + self.patience + PER_PIECE * bytes.div_ceil(u64::from(PIECE)) as u32
    }

    /// The original file's bytes at `[offset, offset + len)`. `archive` is the file's path in the
    /// title's folder, forward slashes ("levels.rpf", "pack/story000/story000.rpf").
    pub fn fetch(&self, archive: &str, offset: u64, len: u32) -> std::io::Result<Vec<u8>> {
        let started = Instant::now();
        let _waiting = Waiting::begin();
        let result = if len == 0 {
            Ok(Vec::new())
        } else {
            self.pieces(
                offset,
                u64::from(len),
                self.deadline(u64::from(len)),
                &|link, offset, len| link.range(archive, offset, len),
            )
        };
        let ms = started.elapsed().as_millis();
        match result {
            Ok(bytes) => {
                FETCHED.fetch_add(1, Ordering::Relaxed);
                FETCHED_BYTES.fetch_add(u64::from(len), Ordering::Relaxed);
                (self.report)(&format!(
                    "miss fetched: {archive}, offset {offset:#x}, {len} bytes, {ms} ms"
                ));
                Ok(bytes)
            }
            Err(RangeError::Refused(e) | RangeError::Link(e)) => {
                FAILED.fetch_add(1, Ordering::Relaxed);
                (self.report)(&format!(
                    "miss NOT fetched: {archive}, offset {offset:#x}, {len} bytes, after {ms} ms: {e}"
                ));
                Err(std::io::Error::other(e))
            }
        }
    }

    fn library(&self, key: &str, record: &str, dxil: &[u8]) -> Result<Vec<u8>, ConvertError> {
        let unreached = |e| match e {
            RangeError::Refused(e) => ConvertError::Refused(e),
            RangeError::Link(e) => ConvertError::Unreached(e),
        };
        if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ConvertError::Refused(
                "the key is not 64 hex digits".to_owned(),
            ));
        }
        // The conversion itself takes a fraction of a second; the allowance is for a queue of
        // them on the PC.
        let answer = self
            .ask(Instant::now() + self.patience + CONVERTING, &|link| {
                link.convert(key, record, dxil)
            })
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
                    self.deadline(size - have),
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
                    let Ok(mut conn) = self.take(Instant::now()) else {
                        return;
                    };
                    let result = conn.link.keep_warm();
                    self.give(conn, result.as_ref().err().map(String::as_str));
                });
            }
        });
        self.pool().idle.len()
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
                pool.idle.remove(at)
            };
            let mut conn = conn;
            let result = conn.link.keep_warm();
            self.give(conn, result.as_ref().err().map(String::as_str));
        }
        self.warm(WARM);
    }

    /// How many connections the app opens before the title starts.
    pub fn warm_count(&self) -> usize {
        WARM.min(self.max)
    }
}

/// Makes the link to the PC the packed-data reader's miss source and the Metal backend's source
/// of shader libraries, if the PC answers now. Called before the title starts. Without a PC both
/// are left as they are: a read the pack lacks fails, a shader without a library is refused.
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
        crate::logln!(
            "miss source: none (this build has no link key): a read the pack lacks fails"
        );
        SOURCE.store(1, Ordering::Relaxed);
        return;
    };
    link.set_io_timeout(Duration::from_secs(5));
    let started = Instant::now();
    if let Err(e) = link.keep_warm() {
        crate::logln!(
            "miss source: none, the PC is not reachable ({e}): a read the pack lacks fails"
        );
        SOURCE.store(1, Ordering::Relaxed);
        return;
    }
    let answer = started.elapsed().as_millis();
    let connections = std::env::var("BAREMETAL_MISS_CONNECTIONS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(CONNECTIONS);
    let fetcher = Arc::new(Fetcher::new(
        link,
        connections,
        Box::new(|line| crate::logln!("{line}")),
    ));
    let open = fetcher.warm(fetcher.warm_count());
    crate::logln!(
        "miss source: the PC answers ({answer} ms); a read the pack lacks and a shader library the cache lacks are fetched from it ({open} connections open, {} at most)",
        connections.clamp(1, 64)
    );
    let keeper = Arc::clone(&fetcher);
    let spawned = std::thread::Builder::new()
        .name("miss-keep-warm".to_owned())
        .spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(30));
                keeper.tick();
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
    fn what_the_pc_refuses_is_not_asked_twice() {
        let pc = pc();
        let (fetcher, lines) = fetcher(&pc.addr, 2);
        let e = fetcher.fetch("nothing.rpf", 0, 16).unwrap_err().to_string();
        assert!(e.contains("no such original file"), "{e}");
        let e = fetcher.fetch("short.rpf", 0, 16).unwrap_err().to_string();
        assert!(e.contains("15 bytes where 16"), "{e}");
        assert_eq!(pc.ranges.load(Ordering::SeqCst), 2);
        // The connection is kept: the PC answered.
        assert_eq!(fetcher.fetch("levels.rpf", 5, 5).unwrap(), expected(5, 5));
        assert_eq!(pc.accepted.load(Ordering::SeqCst), 1);
        assert!(
            lines.lock().unwrap()[0]
                .starts_with("miss NOT fetched: nothing.rpf, offset 0x0, 16 bytes, after ")
        );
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
}
