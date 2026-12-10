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
//! - A fetch has a time limit, and a PC that does not answer is not asked again for some seconds:
//!   reads then fail at once, as they do without a miss source.
//! - Every fetch and every failure is one log line.
//!
//! Plain Rust: tested on the PC against a stand-in server (below) and the real one
//! (`examples/miss_cli.rs`).

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::sync::{Link, NO_ANSWER, RangeError};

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
/// After a connection attempt found no PC, fetches fail at once for this long.
const DOWN: Duration = Duration::from_secs(10);
/// An idle connection gets a keep-warm request when it was unused for this long.
const IDLE: Duration = Duration::from_secs(90);

static FETCHED: AtomicU64 = AtomicU64::new(0);
static FETCHED_BYTES: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);

/// Misses fetched, their bytes, and fetches that failed, since the app started.
pub fn counts() -> (u64, u64, u64) {
    (
        FETCHED.load(Ordering::Relaxed),
        FETCHED_BYTES.load(Ordering::Relaxed),
        FAILED.load(Ordering::Relaxed),
    )
}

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
    report: Box<dyn Fn(&str) + Send + Sync>,
}

impl Fetcher {
    /// `link` is a link to the PC (best one that has just answered: its connection is the first
    /// of the pool); `report` gets the log lines.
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
            report,
        }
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
        let mut pool = self.pool();
        pool.out = pool.out.saturating_sub(1);
        match failure {
            None => {
                conn.used = Instant::now();
                pool.idle.push(conn);
            }
            Some(why) if why.starts_with(NO_ANSWER) => {
                pool.down = Some((Instant::now() + DOWN, why.to_owned()));
                // Connections opened before the PC went away are of no use either.
                pool.idle.clear();
            }
            Some(_) => {}
        }
        drop(pool);
        self.free.notify_one();
    }

    /// One request's worth, tried again on a failed link while `deadline` allows.
    fn piece(
        &self,
        archive: &str,
        offset: u64,
        len: u32,
        deadline: Instant,
    ) -> Result<Vec<u8>, String> {
        let mut before = String::new();
        for attempt in 1.. {
            let mut conn = match self.take(deadline) {
                Ok(conn) => conn,
                Err(e) if before.is_empty() => return Err(e),
                Err(e) => return Err(format!("{before}; then: {e}")),
            };
            let result = conn.link.range(archive, offset, len);
            let failure = match &result {
                Ok(_) => None,
                Err(RangeError::Refused(_)) => {
                    // The PC answered: the connection is fine, the request is not.
                    None
                }
                Err(RangeError::Link(e)) => Some(e.as_str()),
            };
            self.give(conn, failure);
            match result {
                Ok(bytes) => return Ok(bytes),
                Err(RangeError::Refused(e)) => return Err(e),
                Err(RangeError::Link(e)) => {
                    if attempt >= 3 || Instant::now() >= deadline {
                        return Err(format!("{e} (after {attempt} tries)"));
                    }
                    before = e;
                }
            }
        }
        unreachable!("the loop returns")
    }

    fn range(&self, archive: &str, offset: u64, len: u32) -> Result<Vec<u8>, String> {
        if len == 0 {
            return Ok(Vec::new());
        }
        let pieces: Vec<(u64, u32)> = (0..len.div_ceil(PIECE))
            .map(|i| {
                (
                    offset + u64::from(i) * u64::from(PIECE),
                    PIECE.min(len - i * PIECE),
                )
            })
            .collect();
        let deadline = Instant::now() + PATIENCE + PER_PIECE * pieces.len() as u32;
        if let [(offset, len)] = pieces[..] {
            return self.piece(archive, offset, len, deadline);
        }
        // Side by side: every thread takes the next piece nobody has taken.
        let mut out = vec![0u8; len as usize];
        let slots: Vec<Mutex<&mut [u8]>> = out.chunks_mut(PIECE as usize).map(Mutex::new).collect();
        let next = AtomicUsize::new(0);
        let failed: Mutex<Option<String>> = Mutex::new(None);
        std::thread::scope(|scope| {
            for _ in 0..pieces.len().min(self.max) {
                scope.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, Ordering::SeqCst);
                        let stop = failed.lock().unwrap_or_else(|e| e.into_inner()).is_some();
                        if i >= pieces.len() || stop {
                            break;
                        }
                        match self.piece(archive, pieces[i].0, pieces[i].1, deadline) {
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

    /// The original file's bytes at `[offset, offset + len)`. `archive` is the file's path in the
    /// title's folder, forward slashes ("levels.rpf", "pack/story000/story000.rpf").
    pub fn fetch(&self, archive: &str, offset: u64, len: u32) -> std::io::Result<Vec<u8>> {
        let started = Instant::now();
        let result = self.range(archive, offset, len);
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
            Err(e) => {
                FAILED.fetch_add(1, Ordering::Relaxed);
                (self.report)(&format!(
                    "miss NOT fetched: {archive}, offset {offset:#x}, {len} bytes, after {ms} ms: {e}"
                ));
                Err(std::io::Error::other(e))
            }
        }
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

/// Makes the link to the PC the packed-data reader's miss source, if the PC answers now. Called
/// before the title starts. Without a PC the reader is left as it is: a read the pack lacks fails.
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
        return;
    };
    link.set_io_timeout(Duration::from_secs(5));
    let started = Instant::now();
    if let Err(e) = link.keep_warm() {
        crate::logln!(
            "miss source: none, the PC is not reachable ({e}): a read the pack lacks fails"
        );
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
        "miss source: the PC answers ({answer} ms); a read the pack lacks is fetched from it ({open} connections open, {} at most)",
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
    gpk::set_miss_source(Box::new(Source(fetcher)));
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
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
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
    fn a_pc_that_is_not_there_fails_the_next_reads_at_once() {
        // A port nobody listens on.
        let addr = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().to_string()
        };
        let (fetcher, _) = fetcher(&addr, 2);
        let e = fetcher.fetch("levels.rpf", 0, 16).unwrap_err().to_string();
        assert!(e.starts_with(NO_ANSWER), "{e}");
        let started = Instant::now();
        for _ in 0..50 {
            assert!(fetcher.fetch("levels.rpf", 0, 16).is_err());
        }
        assert!(started.elapsed() < Duration::from_millis(500));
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
    fn nothing_is_asked_for_an_empty_read() {
        let pc = pc();
        let (fetcher, _) = fetcher(&pc.addr, 2);
        assert!(fetcher.fetch("levels.rpf", 9, 0).unwrap().is_empty());
        assert_eq!(pc.accepted.load(Ordering::SeqCst), 0);
    }
}
