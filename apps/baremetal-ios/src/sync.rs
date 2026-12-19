//! The network link to the PC (`tools/ios/transfer_server.py`): the app pulls its data (packs,
//! shader libraries, settings) into `Documents` and pushes its logs and shader misses back. The
//! phone and the PC share a private network; this is plain HTTP/1.1 over it, with every request
//! carrying a token derived from a key baked into the build, and every body encrypted and
//! authenticated with ChaCha20-Poly1305 under a key derived from the same secret. Nothing here is
//! specific to iOS: the same code runs against the server on the PC (`examples/sync_cli.rs`).
//!
//! Protocol version 1 (see the server's header comment for the wire format):
//! `GET /v1/hello`, `GET /v1/manifest`, `GET /v1/file?i=&o=&n=&m=`, `GET /v1/pack?i=&m=` (several
//! small files in one answer), `POST /v1/upload?build=&run=&name=&o=`.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chacha20poly1305::aead::{Aead, AeadCore, KeyInit, OsRng, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use sha2::{Digest, Sha256};

/// Bytes per request, both ways.
pub const CHUNK: usize = 4 << 20;
/// The longest manifest taken (other answers: two pieces at most).
const MANIFEST_MOST: usize = 64 << 20;
pub const DEFAULT_PORT: u16 = 8765;
const CONNECT: Duration = Duration::from_secs(5);
const IO: Duration = Duration::from_secs(60);
/// Files up to this size travel several to a request (a shader library cache is thousands of
/// small files, and a request costs a round trip on a slow link).
const SMALL: u64 = 1 << 20;
const PACK_FILES: usize = 128;
/// How long one request of a pull should take on its connection: what it asks for is sized to
/// what that connection carried last. A request cut short is lost whole (its answer is sealed as
/// one), so on a slow link a request must be small: sixteen answers of megabytes each, all under
/// way at once, showed nothing arriving for minutes and were all lost when the app was left.
const AIM: Duration = Duration::from_secs(4);
/// What a connection asks for first, before it has a speed of its own, and the least and most
/// it asks for later (one file larger than that still travels alone).
const BUDGET_FIRST: u64 = 128 << 10;
const BUDGET_MIN: u64 = 32 << 10;
const BUDGET_MAX: u64 = CHUNK as u64;
/// A piece of a large file is a multiple of this.
const GRAIN: u64 = 64 << 10;
/// How long a connection of a pull waits for the next bytes of an answer before it starts again
/// on a new connection (it loses one small request by that).
const PULL_IO: Duration = Duration::from_secs(20);
/// How often a pull reports, and how long nothing may arrive before it says so and asks the PC
/// whether it is still there (with this much patience).
const PROGRESS: Duration = Duration::from_secs(2);
const QUIET: Duration = Duration::from_secs(5);
const PROBE_IO: Duration = Duration::from_secs(4);
/// Checking this many bytes of files that are here from another source is announced.
const CHECK_SAID: u64 = 64 << 20;
/// Files of the data root that hold the link's own state.
/// One request's worth of an upload: small, so that it gets through a slow path within the
/// timeout (64 KiB takes under 2 s at 0.04 MB/s).
const UP_PIECE: usize = 64 << 10;
const UP_PIECE_MIN: usize = 4 << 10;
/// A log first seen larger than this is sent from this far before its end.
const UP_KEEP: u64 = 1 << 20;
/// With more than this still to send, a log's newest lines go first, as `<name>.tail`.
const UP_TAIL: u64 = 48 << 10;
/// How long one round spends on one file's backlog before the next file, and the next tail.
const UP_ROUND: Duration = Duration::from_secs(4);
const INDEX: &str = ".sync-index";
/// The reader's miss list, under the data root (`gpk::miss_list` beside the packs).
const MISS_LIST: &str = "bootpack/gpk-misses.txt";
const PUSHED: &str = ".sync-pushed";
/// The PC's list as last fetched (`pull` asks only whether it changed).
const MANIFEST_KEPT: &str = ".sync-manifest";
/// A file of `logs/` this large or larger that is not a log (a pool trace, up to 512 MiB) is
/// resumed after a relaunch, into the folder of the launch that began to send it, and gets a
/// `<name>.sha256` beside it once it is whole and still.
const UP_RESUME: u64 = 4 << 20;
/// How long such a file must be unchanged before its hash is sent.
const UP_STILL: Duration = Duration::from_secs(30);
/// Where the uploads of such files stand, across launches.
const UPLOADS: &str = ".sync-uploads";
/// The pipeline archives a pull brought from the PC (a name a line): the upload lane leaves them
/// alone, as the PC had them already.
const ARCHIVES_PULLED: &str = ".sync-archives-pulled";
/// Where the Metal pipeline archives are, under the data root.
const ARCHIVE_DIR: &str = "library-cache";

/// A Metal pipeline archive a run wrote, relative to the data root:
/// `library-cache/pipelines-<8 hex>-<secs>-<pid>-<seq>[-<write>].metalarchive`
/// (`baremetal_metal::archive`). Each is written once, whole, and named by the run and the write,
/// so the PC keeps them across installs (each install's container starts empty): they go up by
/// the lane and come back with a pull. Not the old shared `pipelines-<gpu>.metalarchive`.
pub fn is_pipeline_archive(name: &str) -> bool {
    archive_secs(name).is_some()
}

/// The `<secs>` of a pipeline archive's name (when its run began), or `None` for another name.
fn archive_secs(name: &str) -> Option<u64> {
    let rest = name
        .strip_prefix(ARCHIVE_DIR)?
        .strip_prefix("/pipelines-")?
        .strip_suffix(".metalarchive")?;
    let mut parts = rest.split('-');
    let gpu = parts.next()?;
    if gpu.len() != 8 || !gpu.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let numbers: Vec<&str> = parts.collect();
    let digits = |p: &&str| !p.is_empty() && p.len() <= 20 && p.bytes().all(|b| b.is_ascii_digit());
    if !(3..=4).contains(&numbers.len()) || !numbers.iter().all(digits) {
        return None;
    }
    numbers[0].parse().ok()
}

/// A pipeline archive just pulled: dated when its run began, as the phone's own would be (the
/// archive loader keeps the newest by their dates, and the PC by their names), and listed in
/// [`ARCHIVES_PULLED`] so the lane does not send it back.
fn settle_pulled_archives(root: &Path, changed: &[String]) {
    let mut new = Vec::new();
    for name in changed {
        let Some(secs) = archive_secs(name) else {
            continue;
        };
        let at = std::time::UNIX_EPOCH + Duration::from_secs(secs);
        if let Ok(f) = std::fs::File::options().write(true).open(root.join(name)) {
            let _ = f.set_modified(at);
        }
        new.push(name.as_str());
    }
    if new.is_empty() {
        return;
    }
    // Those the archive loader has deleted since are dropped from the list.
    let list = root.join(ARCHIVES_PULLED);
    let old = std::fs::read_to_string(&list).unwrap_or_default();
    let mut names: std::collections::BTreeSet<&str> =
        old.lines().filter(|n| root.join(n).is_file()).collect();
    names.extend(new);
    let _ = std::fs::write(
        &list,
        names.iter().map(|n| format!("{n}\n")).collect::<String>(),
    );
}
/// The big-file lane ([`Lane`]): connections at once, the first piece, the least and the most a
/// piece may be (sized to the link: a piece faster than a quarter of [`LANE_AIM`] doubles the next,
/// one slower than it halves them), and how long one call sends before it looks again.
const LANE_CONNECTIONS: usize = 6;
const LANE_PIECE_FIRST: usize = 256 << 10;
const LANE_PIECE_MIN: usize = 64 << 10;
const LANE_PIECE_MAX: usize = 1 << 20;
const LANE_AIM: Duration = Duration::from_secs(4);
const LANE_BURST: Duration = Duration::from_secs(20);
/// The lane sends a file only up to a length it saw this long ago: what was being appended then
/// has been written since (a read of bytes still being written gave zeros on the phone).
const LANE_SETTLE: Duration = Duration::from_secs(2);
/// The PC's translations, a folder per translator build: only the app's own is fetched.
const TRANSLATIONS: &str = "translations/";

/// The 32-byte key from its 64 hex digits.
pub fn key_from_hex(hex: &str) -> Option<[u8; 32]> {
    let hex = hex.trim();
    if hex.len() != 64 {
        return None;
    }
    let mut key = [0u8; 32];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(key)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().into()
}

/// A path the server may name and the app may write under its data root: relative, forward
/// slashes, no `.` or `..` parts.
fn safe_relative(name: &str) -> bool {
    !name.is_empty()
        && name.len() < 512
        && !name.starts_with('/')
        && !name.contains('\\')
        && !name.contains(':')
        && name
            .split('/')
            .all(|p| !p.is_empty() && p != "." && p != "..")
}

fn percent(name: &str) -> String {
    name.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-' | b'/' => {
                (b as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

/// One file of the manifest.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub hash: String,
    pub size: u64,
    pub path: String,
}

/// The manifest's id and entries; lines that are not `hash size path` or name an unsafe path are dropped.
pub fn parse_manifest(text: &str) -> (String, Vec<Entry>) {
    let mut id = String::new();
    let mut entries = Vec::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("# manifest v1 ") {
            id = rest.trim().to_owned();
            continue;
        }
        let mut parts = line.splitn(3, ' ');
        let (Some(hash), Some(size), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let Ok(size) = size.parse() else { continue };
        if hash.len() == 64 && safe_relative(path) {
            entries.push(Entry {
                hash: hash.to_owned(),
                size,
                path: path.to_owned(),
            });
        }
    }
    (id, entries)
}

/// The id on a list's first line (`# manifest v1 <id>`).
fn parse_manifest_id(text: &str) -> Option<String> {
    let first = text.lines().next()?;
    let id = first.strip_prefix("# manifest v1 ")?.trim();
    (!id.is_empty()).then(|| id.to_owned())
}

/// What a pull did.
#[derive(Debug, Default)]
pub struct Pulled {
    pub files: usize,
    pub fetched: usize,
    pub fetched_bytes: u64,
    /// Paths fetched in this pull (settings among them tell the app to read them again).
    pub changed: Vec<String>,
    /// Bytes each connection of the last pull carried.
    pub per_connection: Vec<u64>,
}

/// How the error of a request the PC refused for its key begins: the PC as it runs now has another
/// key than this build. Not the absence of what was asked for: a PC started with the right key
/// answers the same request.
pub const KEY_REFUSED: &str = "the PC refused the app's key";

/// Why a range of an original file did not arrive.
#[derive(Debug, Clone, PartialEq)]
pub enum RangeError {
    /// The PC answered, and would answer the same again (no such file, past its end, another key).
    Refused(String),
    /// The link failed: another try may work.
    Link(String),
}

/// The PC's answer to a convert request.
#[derive(Debug, Clone, PartialEq)]
pub enum Converted {
    /// The library: its size, and its first bytes (all of it when `head.len() == size`).
    Library { size: u64, head: Vec<u8> },
    /// The PC's converter cannot convert this one, and why.
    Cannot(String),
}

/// What a failed convert request means: a refusal that asking again will not change, or a fault
/// (of the link, or of the PC's server on its own account) that it may.
fn convert_error(e: String) -> RangeError {
    match e.as_str() {
        "the PC answered 404" => RangeError::Refused(
            "the PC converts no shader libraries (its server runs without --convert-cache), or has no such library"
                .into(),
        ),
        "the PC answered 400" | "the PC answered 413" | "the PC answered 416" => {
            RangeError::Refused("the PC refused the request as malformed".into())
        }
        _ if e.starts_with(KEY_REFUSED) => RangeError::Refused(e),
        _ => RangeError::Link(e),
    }
}

/// How a failed connection attempt's message starts (`crate::miss` reads it to stop asking a PC
/// that is not there).
pub const NO_ANSWER: &str = "the PC does not answer";

/// The link to one server.
pub struct Link {
    hosts: Vec<String>,
    port: u16,
    token: String,
    cipher: ChaCha20Poly1305,
    /// The host that answered last.
    reached: Option<String>,
    /// The open connection, kept between requests.
    stream: Option<TcpStream>,
    /// How long a read or a write may stall before the request counts as failed.
    io_timeout: Duration,
    /// Counts the bytes of answers as they are read (a pull's connections have one each).
    meter: Option<std::sync::Arc<Meter>>,
    /// How often a pull reports, and how long nothing may arrive before it says so.
    pace: (Duration, Duration),
    /// The app's own build folder of translations (`translations/<this>/`): the only one under
    /// [`TRANSLATIONS`] a pull fetches. `None`: none of them.
    translations: Option<String>,
    /// A pull fetches (and checks) only that folder: the sync's second pass, after the first
    /// checked the rest.
    translations_only: bool,
}

/// What one connection of a pull has read: the progress line is made from these while requests
/// are under way, so that a slow link is seen as slow and not as stuck.
#[derive(Default)]
struct Meter {
    /// Bytes read of the answer under way, not yet stored (0 between requests).
    flight: std::sync::atomic::AtomicU64,
    /// Every byte of every answer this connection has read.
    wire: std::sync::atomic::AtomicU64,
}

impl Link {
    /// `setting` is what the owner entered (`host` or `host:port`); `fallbacks` are tried after it.
    pub fn new(key: &[u8; 32], setting: &str, fallbacks: &[&str]) -> Link {
        let setting = setting.trim();
        let (host, port) = match setting.rsplit_once(':') {
            Some((h, p)) if p.parse::<u16>().is_ok() => (h, p.parse().unwrap_or(DEFAULT_PORT)),
            _ => (setting, DEFAULT_PORT),
        };
        let mut hosts: Vec<String> = Vec::new();
        for h in std::iter::once(host).chain(fallbacks.iter().copied()) {
            if !h.is_empty() && !hosts.iter().any(|x| x == h) {
                hosts.push(h.to_owned());
            }
        }
        let enc = sha256(&[b"baremetal-transfer-enc-v1", key]);
        Link {
            hosts,
            port,
            token: hex(&sha256(&[b"baremetal-transfer-auth-v1", key]))[..32].to_owned(),
            cipher: ChaCha20Poly1305::new(Key::from_slice(&enc)),
            reached: None,
            stream: None,
            io_timeout: IO,
            meter: None,
            pace: (PROGRESS, QUIET),
            translations: None,
            translations_only: false,
        }
    }

    /// Another link to the same server with a connection of its own (the pull uses several at once).
    pub fn fork(&self) -> Link {
        Link {
            hosts: self.hosts.clone(),
            port: self.port,
            token: self.token.clone(),
            cipher: self.cipher.clone(),
            reached: self.reached.clone(),
            stream: None,
            io_timeout: self.io_timeout,
            meter: None,
            pace: self.pace,
            translations: self.translations.clone(),
            translations_only: self.translations_only,
        }
    }

    /// The build folder of translations this app reads (`baremetal_gpu::shader_cache::
    /// build_folder`): a pull fetches `translations/<build>/` and no other build's folder.
    pub fn set_translations(&mut self, build: Option<&str>) {
        self.translations = build
            .filter(|b| safe_relative(b) && !b.contains('/'))
            .map(str::to_owned);
    }

    /// A pull fetches only the translations folder set with [`Link::set_translations`].
    pub fn set_translations_only(&mut self, only: bool) {
        self.translations_only = only;
    }

    /// Whether a pull fetches the server's file `path`: everything but the other builds' folders
    /// of translations (each some hundreds of megabytes, and the phone reads only its own).
    fn wanted(&self, path: &str) -> bool {
        match path.strip_prefix(TRANSLATIONS) {
            None => !self.translations_only,
            Some(rest) => self
                .translations
                .as_deref()
                .and_then(|build| rest.strip_prefix(build))
                .is_some_and(|r| r.starts_with('/')),
        }
    }

    /// Another pace for a pull's reports (tests: a quiet link is noticed sooner).
    #[cfg(test)]
    fn set_pace(&mut self, progress: Duration, quiet: Duration) {
        self.pace = (progress, quiet);
    }

    /// A shorter patience for small requests (the uploader's), so that one stalled request does
    /// not hold up the next for a minute.
    pub fn set_io_timeout(&mut self, timeout: Duration) {
        self.io_timeout = timeout;
        self.stream = None;
    }

    pub fn reached(&self) -> Option<&str> {
        self.reached.as_deref()
    }

    fn connect(&mut self) -> Result<TcpStream, String> {
        // The host that worked last first.
        let mut order = self.hosts.clone();
        if let Some(r) = &self.reached {
            order.retain(|h| h != r);
            order.insert(0, r.clone());
        }
        let mut why = Vec::new();
        for host in order {
            let addrs = match (host.as_str(), self.port).to_socket_addrs() {
                Ok(a) => a.collect::<Vec<_>>(),
                Err(e) => {
                    why.push(format!("{host}: name not found ({e})"));
                    continue;
                }
            };
            for addr in addrs {
                match TcpStream::connect_timeout(&addr, CONNECT) {
                    Ok(stream) => {
                        let _ = stream.set_read_timeout(Some(self.io_timeout));
                        let _ = stream.set_write_timeout(Some(self.io_timeout));
                        let _ = stream.set_nodelay(true);
                        self.reached = Some(host);
                        return Ok(stream);
                    }
                    Err(e) => why.push(format!("{host} ({addr}): {e}")),
                }
            }
        }
        self.reached = None;
        Err(format!("{NO_ANSWER}: {}", why.join("; ")))
    }

    /// One request. `path` includes the query. Returns the decrypted body of a 200 answer.
    fn request(
        &mut self,
        method: &str,
        path: &str,
        plain: Option<&[u8]>,
    ) -> Result<Vec<u8>, String> {
        let body = match plain {
            Some(plain) => {
                let nonce = ChaCha20Poly1305::generate_nonce(&mut OsRng);
                let aad = format!("req:{path}");
                let sealed = self
                    .cipher
                    .encrypt(
                        &nonce,
                        Payload {
                            msg: plain,
                            aad: aad.as_bytes(),
                        },
                    )
                    .map_err(|_| "encryption failed".to_owned())?;
                let mut body = nonce.to_vec();
                body.extend_from_slice(&sealed);
                body
            }
            None => Vec::new(),
        };
        // One connection for the whole exchange: on a slow link a new connection for every piece
        // would start from a cold congestion window each time. A connection the PC has closed
        // meanwhile shows as an error on its first reuse: then one fresh connection is tried.
        let reused = self.stream.is_some();
        let (status, sealed) = match self.exchange(method, path, &body) {
            Ok(answer) => answer,
            Err(_) if reused => {
                self.stream = None;
                self.exchange(method, path, &body)?
            }
            Err(e) => return Err(e),
        };
        let sealed = sealed.as_slice();
        if status != 200 {
            // A server that refuses may not have read what was sent (a request's body), and what
            // follows on this connection is then not an answer to the next request.
            self.stream = None;
        }
        match status {
            200 => {}
            401 => {
                return Err(format!(
                    "{KEY_REFUSED} (this build and the server have different keys)"
                ));
            }
            409 => return Err("stale".into()),
            other => return Err(format!("the PC answered {other}")),
        }
        if sealed.len() < 12 + 16 {
            return Err("the answer is too short to be genuine".into());
        }
        let aad = format!("resp:{path}");
        self.cipher
            .decrypt(
                Nonce::from_slice(&sealed[..12]),
                Payload {
                    msg: &sealed[12..],
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| "the answer does not decrypt with this build's key".to_owned())
    }

    /// Sends one request on the open connection (opening one if there is none) and reads the
    /// answer: its status and body.
    fn exchange(
        &mut self,
        method: &str,
        path: &str,
        body: &[u8],
    ) -> Result<(u16, Vec<u8>), String> {
        if self.stream.is_none() {
            self.stream = Some(self.connect()?);
        }
        let host = self.reached.clone().unwrap_or_default();
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {host}:{}\r\nX-BM-Auth: {}\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
            self.port,
            self.token,
            body.len()
        );
        let meter = self.meter.clone();
        let result = (|| {
            use std::sync::atomic::Ordering::SeqCst;
            let stream = self.stream.as_mut().ok_or("no connection")?;
            let io = |e: std::io::Error| format!("the link broke: {e}");
            stream.write_all(head.as_bytes()).map_err(io)?;
            stream.write_all(body).map_err(io)?;
            // The header, then exactly the body it announces.
            let mut answer = Vec::with_capacity(8192);
            let mut buf = [0u8; 8192];
            let split = loop {
                if let Some(at) = answer.windows(4).position(|w| w == b"\r\n\r\n") {
                    break at;
                }
                if answer.len() > 64 * 1024 {
                    return Err(
                        "the answer is not HTTP (is something else listening on that port?)"
                            .to_owned(),
                    );
                }
                let n = stream.read(&mut buf).map_err(io)?;
                if n == 0 {
                    return Err("the link broke: the PC closed the connection".to_owned());
                }
                answer.extend_from_slice(&buf[..n]);
            };
            let head = String::from_utf8_lossy(&answer[..split]).into_owned();
            let status: u16 = head
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            let length: usize = head
                .lines()
                .find_map(|l| {
                    let (name, value) = l.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse().ok())?
                })
                .ok_or("the answer has no length")?;
            // A manifest lists every file on offer, some 150 bytes a file: with the translation
            // map it outgrew the most a piece may be (13 MB for 85,000 files).
            let most = if path.starts_with("/v1/manifest") {
                MANIFEST_MOST
            } else {
                CHUNK * 2 + 1024
            };
            if length > most {
                return Err("the answer is larger than any this app asks for".to_owned());
            }
            let mut body = answer.split_off(split + 4);
            let have = body.len();
            if have > length {
                return Err("the answer is longer than it says".to_owned());
            }
            body.resize(length, 0);
            // Counted as it arrives, not when it is whole.
            let arrived = |now: usize, more: usize| {
                if let Some(m) = &meter {
                    m.flight.store(now as u64, SeqCst);
                    m.wire.fetch_add(more as u64, SeqCst);
                }
            };
            let mut have = have;
            arrived(have, have);
            while have < length {
                let end = length.min(have + (64 << 10));
                let n = stream.read(&mut body[have..end]).map_err(io)?;
                if n == 0 {
                    return Err("the link broke: the PC closed the connection".to_owned());
                }
                have += n;
                arrived(have, n);
            }
            Ok((status, body))
        })();
        if result.is_err() {
            self.stream = None;
        }
        result
    }

    /// Is the server there, with our key? Returns its manifest id.
    pub fn hello(&mut self) -> Result<String, String> {
        let answer = self.request("GET", "/v1/hello", None)?;
        let text = String::from_utf8_lossy(&answer).into_owned();
        let mut parts = text.split_whitespace();
        match (parts.next(), parts.next(), parts.next()) {
            (Some("ok"), Some(_), Some(id)) => Ok(id.to_owned()),
            _ => Err("unexpected answer to hello".into()),
        }
    }

    /// Bytes `[offset, offset + len)` of one of the title's original files on the PC (`archive`
    /// is its path under the server's `--originals` folder, forward slashes). For what a sparse
    /// pack lacks: see `crate::miss`.
    pub fn range(&mut self, archive: &str, offset: u64, len: u32) -> Result<Vec<u8>, RangeError> {
        let path = format!("/v1/range?a={}&o={offset}&n={len}", percent(archive));
        match self.request("GET", &path, None) {
            Ok(bytes) if bytes.len() == len as usize => Ok(bytes),
            Ok(bytes) => Err(RangeError::Refused(format!(
                "the PC sent {} bytes where {len} were asked for",
                bytes.len()
            ))),
            Err(e) => Err(match e.as_str() {
                "the PC answered 404" => RangeError::Refused(
                    "the PC has no such original file (or its server runs without --originals)"
                        .into(),
                ),
                "the PC answered 416" => {
                    RangeError::Refused("the range is past the end of the PC's file".into())
                }
                "the PC answered 400" => RangeError::Refused(
                    "the PC refused the request (a length of 0 or above 8 MiB)".into(),
                ),
                _ if e.starts_with(KEY_REFUSED) => RangeError::Refused(e),
                _ => RangeError::Link(e),
            }),
        }
    }

    /// Asks the PC for the shader library of `key` (64 hex digits), sending the miss: its record
    /// text and the DXIL it is converted from. The PC answers with the library it has or converts
    /// one (`tools/ios/transfer_server.py --convert-cache`). See `crate::miss`.
    pub fn convert(
        &mut self,
        key: &str,
        record: &str,
        dxil: &[u8],
    ) -> Result<Converted, RangeError> {
        if 4 + record.len() + dxil.len() > CHUNK * 2 {
            return Err(RangeError::Refused(
                "the miss is larger than one request may be (8 MiB)".into(),
            ));
        }
        let mut body = Vec::with_capacity(4 + record.len() + dxil.len());
        body.extend_from_slice(&(record.len() as u32).to_le_bytes());
        body.extend_from_slice(record.as_bytes());
        body.extend_from_slice(dxil);
        let path = format!("/v1/convert?key={}", percent(key));
        let answer = self
            .request("POST", &path, Some(&body))
            .map_err(convert_error)?;
        match answer.split_first() {
            Some((0, rest)) if rest.len() >= 8 => {
                let (size, head) = rest.split_at(8);
                let size = u64::from_le_bytes(size.try_into().unwrap_or_default());
                if head.len() as u64 > size {
                    return Err(RangeError::Link(
                        "the PC's answer is longer than the library it describes".into(),
                    ));
                }
                Ok(Converted::Library {
                    size,
                    head: head.to_vec(),
                })
            }
            Some((1, why)) => Ok(Converted::Cannot(String::from_utf8_lossy(why).into_owned())),
            _ => Err(RangeError::Link(
                "the PC's answer to a convert request is not one this app knows".into(),
            )),
        }
    }

    /// Bytes `[offset, offset + len)` of the converted library of `key` (what `convert`'s answer
    /// did not carry).
    pub fn converted(&mut self, key: &str, offset: u64, len: u32) -> Result<Vec<u8>, RangeError> {
        let path = format!("/v1/converted?key={}&o={offset}&n={len}", percent(key));
        match self.request("GET", &path, None) {
            Ok(bytes) if bytes.len() == len as usize => Ok(bytes),
            Ok(bytes) => Err(RangeError::Link(format!(
                "the PC sent {} bytes where {len} were asked for",
                bytes.len()
            ))),
            Err(e) => Err(convert_error(e)),
        }
    }

    /// The PC's list `id`, `len` bytes, in pieces on `connections` connections at once. `Err("stale")`
    /// if it changed meanwhile.
    fn list_in_parts(&mut self, id: &str, len: u64, connections: usize) -> Result<Vec<u8>, String> {
        const PIECE: u64 = 256 << 10;
        let count = len.div_ceil(PIECE) as usize;
        let next = std::sync::atomic::AtomicUsize::new(0);
        let pieces: std::sync::Mutex<Vec<Option<Vec<u8>>>> =
            std::sync::Mutex::new(vec![None; count]);
        let failed: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
        std::thread::scope(|s| {
            for _ in 0..connections.min(count).max(1) {
                let mut link = self.fork();
                let (next, pieces, failed) = (&next, &pieces, &failed);
                s.spawn(move || {
                    loop {
                        if failed.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
                            return;
                        }
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if i >= count {
                            return;
                        }
                        let o = i as u64 * PIECE;
                        let n = PIECE.min(len - o);
                        let path = format!("/v1/manifest-part?m={}&o={o}&n={n}", percent(id));
                        // A piece that fails is asked for again, twice, on this connection.
                        let mut got = Err(String::new());
                        for _ in 0..3 {
                            got = link.request("GET", &path, None);
                            if got.is_ok() || got.as_ref().is_err_and(|e| e == "stale") {
                                break;
                            }
                        }
                        match got {
                            Ok(bytes) if bytes.len() as u64 == n => {
                                pieces.lock().unwrap_or_else(|e| e.into_inner())[i] = Some(bytes);
                            }
                            Ok(bytes) => {
                                *failed.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!(
                                    "a piece of the PC's list: {} bytes where {n} were asked",
                                    bytes.len()
                                ));
                            }
                            Err(e) => *failed.lock().unwrap_or_else(|e| e.into_inner()) = Some(e),
                        }
                    }
                });
            }
        });
        if let Some(e) = failed.into_inner().unwrap_or_else(|e| e.into_inner()) {
            return Err(e);
        }
        let mut list = Vec::with_capacity(len as usize);
        for piece in pieces.into_inner().unwrap_or_else(|e| e.into_inner()) {
            list.extend(piece.ok_or("a piece of the PC's list is missing")?);
        }
        Ok(list)
    }

    /// The current bytes of one of the PC's settings files (`--file` entries), for a Boot that
    /// takes changed settings without a Sync. `None`: the PC does not offer it (or is a server
    /// without `/v1/named`).
    pub fn named(&mut self, name: &str) -> Result<Option<Vec<u8>>, String> {
        match self.request("GET", &format!("/v1/named?name={}", percent(name)), None) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e == "the PC answered 404" => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// A request that only keeps this connection open and warm (the server drops one that was
    /// silent for three minutes); it leaves no line on the PC.
    pub fn keep_warm(&mut self) -> Result<(), String> {
        self.request("GET", "/v1/hello?quiet=1", None).map(|_| ())
    }

    /// Fetches what `root` lacks of the server's files over `connections` connections at once
    /// (a long, slightly lossy path carries little per connection, and the total grows with their
    /// number). `report` gets progress lines; `pulled` counts what arrived, also when the pull ends
    /// in an error (a later pull goes on from there).
    pub fn pull(
        &mut self,
        root: &Path,
        connections: usize,
        pulled: &mut Pulled,
        report: &mut dyn FnMut(&str),
    ) -> Result<(), String> {
        for attempt in 0..3 {
            // The list as last fetched: the PC sends it again only if it changed (`since`; a PC that
            // does not know `since` sends it whole). A long list on a slow path took minutes, twice
            // a sync.
            let kept = root.join(MANIFEST_KEPT);
            let had = std::fs::read(&kept).unwrap_or_default();
            let had_id = parse_manifest_id(&String::from_utf8_lossy(&had));
            // `parts`: a changed list comes in pieces on several connections (one connection
            // carried it at some 30 KB/s); a PC that does not know `parts` sends it whole.
            let path = match &had_id {
                Some(id) => format!("/v1/manifest?since={}&parts=1", percent(id)),
                None => "/v1/manifest?parts=1".to_owned(),
            };
            let started = Instant::now();
            let answer = self.request("GET", &path, None)?;
            let unchanged = String::from_utf8_lossy(&answer)
                .strip_prefix("# unchanged ")
                .map(|rest| rest.trim().to_owned());
            let parts = String::from_utf8_lossy(&answer)
                .strip_prefix("# parts ")
                .and_then(|rest| {
                    let mut f = rest.split_whitespace();
                    Some((f.next()?.to_owned(), f.next()?.parse::<u64>().ok()?))
                });
            let answer = match &parts {
                None => answer,
                Some((id, len)) => match self.list_in_parts(id, *len, connections.clamp(1, 64)) {
                    Ok(list)
                        if parse_manifest_id(&String::from_utf8_lossy(&list)).as_deref()
                            == Some(id.as_str()) =>
                    {
                        list
                    }
                    Ok(_) => {
                        return Err("the PC's list came in parts that do not make it up".into());
                    }
                    Err(e) if e == "stale" && attempt < 2 => {
                        report("sync: the PC's file list changed, starting over");
                        continue;
                    }
                    Err(e) => return Err(e),
                },
            };
            let text = match unchanged {
                Some(rest) if had_id.as_deref() == Some(rest.as_str()) => {
                    report(&format!(
                        "sync: the PC's list is unchanged ({} KB kept here, not fetched again)",
                        had.len() >> 10
                    ));
                    had
                }
                _ => {
                    report(&format!(
                        "sync: the PC's list: {} KB in {:.1} s{}",
                        answer.len() >> 10,
                        started.elapsed().as_secs_f64(),
                        if parts.is_some() {
                            " (in parts, several at once)"
                        } else {
                            ""
                        }
                    ));
                    // A first pull into a folder not made yet would keep nothing.
                    let _ = std::fs::create_dir_all(root);
                    let tmp = root.join(format!("{MANIFEST_KEPT}.{}.tmp", std::process::id()));
                    if std::fs::write(&tmp, &answer).is_ok() {
                        let _ = std::fs::rename(&tmp, &kept);
                    }
                    answer
                }
            };
            let (id, entries) = parse_manifest(&String::from_utf8_lossy(&text));
            pulled.files = entries.iter().filter(|e| self.wanted(&e.path)).count();
            match self.pull_entries(
                root,
                &id,
                &entries,
                connections.clamp(1, 64),
                pulled,
                report,
            ) {
                // The server's files changed under us: take the new manifest.
                Err(e) if e == "stale" && attempt < 2 => {
                    report("sync: the PC's file list changed, starting over")
                }
                other => return other,
            }
        }
        Ok(())
    }

    fn pull_entries(
        &mut self,
        root: &Path,
        manifest: &str,
        entries: &[Entry],
        connections: usize,
        pulled: &mut Pulled,
        report: &mut dyn FnMut(&str),
    ) -> Result<(), String> {
        let checking = Instant::now();
        let mut index = read_index(&root.join(INDEX));
        // The manifest's line numbers name the files in requests: lines not wanted are skipped,
        // never taken out.
        let wanted = entries.iter().filter(|e| self.wanted(&e.path));
        let (listed, total) = wanted.fold((0usize, 0u64), |(n, b), e| (n + 1, b + e.size));
        let mut needed = Vec::new();
        // There with the right size, from another source (the bundle, a zip the owner unpacked,
        // an earlier build): kept if it is the same file, which its hash tells, once.
        let mut unknown = Vec::new();
        for (i, entry) in entries.iter().enumerate() {
            if !self.wanted(&entry.path) {
                continue;
            }
            let target = root.join(&entry.path);
            let on_disk = std::fs::metadata(&target)
                .ok()
                .filter(|m| m.is_file())
                .map(|m| m.len());
            if on_disk.is_some() && is_pipeline_archive(&entry.path) {
                // A pipeline archive here is never replaced: named by its run and write, it is
                // the PC's copy of this one, which the phone made or fetched before.
                continue;
            }
            if on_disk != Some(entry.size) {
                needed.push(i);
            } else if index
                .get(&entry.path)
                .is_some_and(|(size, hash)| *size == entry.size && *hash == entry.hash)
            {
                // What an interrupted download of it left behind.
                let _ = std::fs::remove_file(part_path(&target));
                let _ = std::fs::remove_file(chunks_path(&target));
            } else {
                unknown.push(i);
            }
        }
        // Hashing gigabytes takes a while: say so, so that it is not taken for a hang.
        let unknown_bytes: u64 = unknown.iter().map(|&i| entries[i].size).sum();
        if unknown_bytes >= CHECK_SAID {
            report(&format!(
                "sync: checking {} files ({} MB) that are here but were not fetched by this app (once; nothing is fetched meanwhile)",
                unknown.len(),
                unknown_bytes >> 20
            ));
        }
        let mut said = (Instant::now(), 0u64);
        for i in unknown {
            let entry = &entries[i];
            let target = root.join(&entry.path);
            if hash_file(&target).is_ok_and(|h| h == entry.hash) {
                index.insert(entry.path.clone(), (entry.size, entry.hash.clone()));
                let _ = std::fs::remove_file(part_path(&target));
                let _ = std::fs::remove_file(chunks_path(&target));
            } else {
                needed.push(i);
            }
            said.1 += entry.size;
            if unknown_bytes >= CHECK_SAID && said.0.elapsed() >= self.pace.0 * 2 {
                report(&format!(
                    "sync: checked {} of {} MB",
                    said.1 >> 20,
                    unknown_bytes >> 20
                ));
                said.0 = Instant::now();
                write_index(&root.join(INDEX), &index);
            }
        }
        needed.sort_unstable();
        write_index(&root.join(INDEX), &index);
        report(&format!(
            "sync: checked {listed} files here in {:.1} s",
            checking.elapsed().as_secs_f64()
        ));
        let need_bytes: u64 = needed.iter().map(|&i| entries[i].size).sum();
        report(&format!(
            "sync: {listed} files on the PC for this app ({} MB); {} to fetch ({} MB) over {connections} connections",
            total >> 20,
            needed.len(),
            need_bytes >> 20
        ));

        // The work: small files many to a request, large files in pieces that any connection
        // may take in any order. How much one request asks for is decided when a connection
        // takes it, from the speed of that connection (`AIM`). A large file is written in place
        // into `<name>.part`, with the pieces that arrived noted in `<name>.part.chunks`, so
        // that a later pull fetches only the rest; its hash is checked when it is whole.
        let small: std::collections::VecDeque<usize> = needed
            .iter()
            .copied()
            .filter(|&i| entries[i].size <= SMALL)
            .collect();
        let large: Vec<usize> = needed
            .iter()
            .copied()
            .filter(|&i| entries[i].size > SMALL)
            .collect();
        let mut ranges = std::collections::VecDeque::new();
        let mut already = 0u64;
        for &i in &large {
            let entry = &entries[i];
            let target = root.join(&entry.path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", entry.path))?;
            }
            let part = part_path(&target);
            // Pieces noted as arrived count only if the part file has its full size.
            let notes = if std::fs::metadata(&part).is_ok_and(|m| m.len() == entry.size) {
                std::fs::read_to_string(chunks_path(&target)).unwrap_or_default()
            } else {
                let _ = std::fs::remove_file(chunks_path(&target));
                let file =
                    std::fs::File::create(&part).map_err(|e| format!("{}: {e}", entry.path))?;
                file.set_len(entry.size)
                    .map_err(|e| format!("{}: {e}", entry.path))?;
                String::new()
            };
            let gaps = missing(entry.size, &notes);
            already += entry.size - gaps.iter().map(|g| g.1).sum::<u64>();
            ranges.extend(gaps.into_iter().map(|(offset, len)| Range {
                file: i,
                offset,
                len,
            }));
        }
        if already > 0 {
            report(&format!(
                "sync: {} MB of the large files are already here from an earlier sync",
                already >> 20
            ));
        }

        use std::sync::atomic::Ordering::SeqCst;
        let meters: Vec<std::sync::Arc<Meter>> =
            (0..connections).map(|_| Default::default()).collect();
        let shared = Shared {
            work: std::sync::Mutex::new(Work { small, ranges }),
            index: std::sync::Mutex::new(index),
            changed: std::sync::Mutex::new(Vec::new()),
            error: std::sync::Mutex::new(None),
            stale: std::sync::atomic::AtomicBool::new(false),
            bytes: (0..connections)
                .map(|_| std::sync::atomic::AtomicU64::new(0))
                .collect(),
            files: std::sync::atomic::AtomicU64::new(0),
            active: std::sync::atomic::AtomicUsize::new(connections),
        };
        let started = Instant::now();
        let to_fetch = need_bytes - already;
        let (progress, quiet) = self.pace;
        // Asks the PC whether it is still there when nothing arrives.
        let mut probe = self.fork();
        probe.set_io_timeout(PROBE_IO);
        std::thread::scope(|scope| {
            for (n, meter) in meters.iter().enumerate() {
                let mut link = self.fork();
                link.set_io_timeout(PULL_IO);
                link.meter = Some(std::sync::Arc::clone(meter));
                let shared = &shared;
                scope.spawn(move || {
                    link.work(root, manifest, entries, n, shared);
                    shared.active.fetch_sub(1, SeqCst);
                });
            }
            // Progress while they work, from what the connections have read: the bytes stored
            // and the bytes of the answers under way.
            let wire = || meters.iter().map(|m| m.wire.load(SeqCst)).sum::<u64>();
            let mut last = (Instant::now(), 0u64);
            let mut heard = (Instant::now(), 0u64);
            let mut said_quiet: Option<Instant> = None;
            while shared.active.load(SeqCst) > 0 {
                std::thread::sleep(Duration::from_millis(250));
                let now = wire();
                if now != heard.1 {
                    heard = (Instant::now(), now);
                    said_quiet = None;
                }
                let shown = (shared.total()
                    + meters.iter().map(|m| m.flight.load(SeqCst)).sum::<u64>())
                .min(to_fetch);
                if heard.0.elapsed() >= quiet {
                    // Nothing arrives: say so, and whether the PC still answers.
                    if said_quiet.is_none_or(|at| at.elapsed() >= quiet) {
                        let asked = Instant::now();
                        let answer = probe.keep_warm().map(|()| asked.elapsed());
                        report(&quiet_line(shown, to_fetch, heard.0.elapsed(), answer));
                        said_quiet = Some(Instant::now());
                        write_index(
                            &root.join(INDEX),
                            &shared.index.lock().unwrap_or_else(|e| e.into_inner()),
                        );
                    }
                    last = (Instant::now(), wire());
                    continue;
                }
                if last.0.elapsed() >= progress {
                    let now_rate =
                        (now - last.1) as f64 / 1048576.0 / last.0.elapsed().as_secs_f64();
                    let left = (to_fetch - shown) as f64 / 1048576.0;
                    report(&format!(
                        "sync: {:.1} of {} MB, {} of {} files, {now_rate:.2} MB/s now ({:.2} average, {} connections working){}",
                        shown as f64 / 1048576.0,
                        to_fetch >> 20,
                        shared.files.load(SeqCst),
                        needed.len(),
                        now as f64 / 1048576.0 / started.elapsed().as_secs_f64().max(0.001),
                        shared.active.load(SeqCst),
                        if now_rate > 0.01 {
                            format!(", about {:.0} min left", left / now_rate / 60.0)
                        } else {
                            String::new()
                        }
                    ));
                    last = (Instant::now(), now);
                    write_index(
                        &root.join(INDEX),
                        &shared.index.lock().unwrap_or_else(|e| e.into_inner()),
                    );
                }
            }
        });
        let mut index = shared.index.into_inner().unwrap_or_else(|e| e.into_inner());
        pulled.fetched += shared.files.load(SeqCst) as usize;
        pulled.fetched_bytes += shared.bytes.iter().map(|b| b.load(SeqCst)).sum::<u64>();
        pulled.changed.extend(
            shared
                .changed
                .into_inner()
                .unwrap_or_else(|e| e.into_inner()),
        );
        pulled.per_connection = shared.bytes.iter().map(|b| b.load(SeqCst)).collect();
        write_index(&root.join(INDEX), &index);
        if shared.stale.load(SeqCst) {
            return Err("stale".into());
        }
        let work = shared.work.into_inner().unwrap_or_else(|e| e.into_inner());
        if !work.small.is_empty() || !work.ranges.is_empty() {
            let why = shared
                .error
                .into_inner()
                .unwrap_or_else(|e| e.into_inner())
                .unwrap_or_else(|| "the link broke".into());
            return Err(format!(
                "{why} ({} small files and {} MB of large files still to fetch; the sync resumes where it stopped)",
                work.small.len(),
                work.ranges.iter().map(|r| r.len).sum::<u64>() >> 20
            ));
        }
        // Every piece of every large file is here: check each whole file, then give it its name.
        for &i in &large {
            let entry = &entries[i];
            let target = root.join(&entry.path);
            let part = part_path(&target);
            if hash_file(&part).map_err(|e| format!("{}: {e}", entry.path))? != entry.hash {
                let _ = std::fs::remove_file(&part);
                let _ = std::fs::remove_file(chunks_path(&target));
                return Err(format!(
                    "{}: the file arrived damaged (hash differs); it will be fetched again",
                    entry.path
                ));
            }
            let _ = std::fs::remove_file(&target);
            std::fs::rename(&part, &target).map_err(|e| format!("{}: {e}", entry.path))?;
            let _ = std::fs::remove_file(chunks_path(&target));
            index.insert(entry.path.clone(), (entry.size, entry.hash.clone()));
            pulled.fetched += 1;
            pulled.changed.push(entry.path.clone());
        }
        write_index(&root.join(INDEX), &index);
        settle_pulled_archives(root, &pulled.changed);
        Ok(())
    }

    /// One connection's share of a pull: takes work until none is left, the manifest turns out
    /// stale, or this connection has failed too often in a row (its work goes back for the
    /// others). Each request asks for about what this connection carries in `AIM`.
    fn work(&mut self, root: &Path, manifest: &str, entries: &[Entry], n: usize, shared: &Shared) {
        use std::sync::atomic::Ordering::SeqCst;
        let mut failures = 0u64;
        let mut budget = BUDGET_FIRST;
        loop {
            if shared.stale.load(SeqCst) {
                return;
            }
            let Some(job) = shared
                .work
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take(entries, budget)
            else {
                return;
            };
            let asked = Instant::now();
            let outcome = self.run(root, manifest, entries, &job, shared);
            if let Ok(bytes) = outcome {
                shared.bytes[n].fetch_add(bytes, SeqCst);
            }
            // The answer is stored, or lost: either way no longer under way.
            if let Some(meter) = &self.meter {
                meter.flight.store(0, SeqCst);
            }
            match outcome {
                Ok(bytes) => {
                    failures = 0;
                    budget = next_budget(budget, bytes, asked.elapsed());
                }
                Err(e) => {
                    shared
                        .work
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .give_back(job);
                    if e == "stale" {
                        shared.stale.store(true, SeqCst);
                        return;
                    }
                    *shared.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
                    failures += 1;
                    if failures >= 6 {
                        return;
                    }
                    budget = (budget / 2).max(BUDGET_MIN);
                    std::thread::sleep(Duration::from_secs((2 * failures).min(10)));
                }
            }
        }
    }

    /// Fetches and stores one job. Returns the bytes it brought.
    fn run(
        &mut self,
        root: &Path,
        manifest: &str,
        entries: &[Entry],
        job: &Job,
        shared: &Shared,
    ) -> Result<u64, String> {
        use std::sync::atomic::Ordering::SeqCst;
        match job {
            Job::Pack(batch) => {
                let list: Vec<String> = batch.iter().map(usize::to_string).collect();
                let answer = self.request(
                    "GET",
                    &format!("/v1/pack?i={}&m={manifest}", list.join(",")),
                    None,
                )?;
                let mut rest = answer.as_slice();
                let mut bytes = 0;
                for &i in batch {
                    let entry = &entries[i];
                    let damaged = || {
                        format!(
                            "{}: the file arrived damaged; it will be fetched again",
                            entry.path
                        )
                    };
                    if rest.len() < 4 {
                        return Err(damaged());
                    }
                    let len = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
                    if len as u64 != entry.size || rest.len() < 4 + len {
                        return Err(damaged());
                    }
                    let data = &rest[4..4 + len];
                    rest = &rest[4 + len..];
                    if hex(&sha256(&[data])) != entry.hash {
                        return Err(damaged());
                    }
                    let target = root.join(&entry.path);
                    if let Some(parent) = target.parent() {
                        std::fs::create_dir_all(parent)
                            .map_err(|e| format!("{}: {e}", entry.path))?;
                    }
                    std::fs::write(&target, data).map_err(|e| format!("{}: {e}", entry.path))?;
                    shared
                        .index
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(entry.path.clone(), (entry.size, entry.hash.clone()));
                    shared
                        .changed
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(entry.path.clone());
                    shared.files.fetch_add(1, SeqCst);
                    bytes += entry.size;
                }
                Ok(bytes)
            }
            Job::Piece(Range { file, offset, len }) => {
                use std::io::Seek;
                let entry = &entries[*file];
                let piece = self.request(
                    "GET",
                    &format!("/v1/file?i={file}&o={offset}&n={len}&m={manifest}"),
                    None,
                )?;
                if piece.len() as u64 != *len {
                    return Err(format!(
                        "{}: a piece of {} bytes where {len} were asked",
                        entry.path,
                        piece.len()
                    ));
                }
                let target = root.join(&entry.path);
                let io = |e: std::io::Error| format!("{}: {e}", entry.path);
                let mut part = std::fs::OpenOptions::new()
                    .write(true)
                    .open(part_path(&target))
                    .map_err(io)?;
                part.seek(std::io::SeekFrom::Start(*offset)).map_err(io)?;
                part.write_all(&piece).map_err(io)?;
                drop(part);
                // Noted only once the bytes are written: one short line, appended in one write.
                let mut note = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(chunks_path(&target))
                    .map_err(io)?;
                note.write_all(format!("p {offset} {len}\n").as_bytes())
                    .map_err(io)?;
                Ok(*len)
            }
        }
    }

    /// Sends `file` from `from` on to the PC as `name` of this run, in pieces small enough for a
    /// slow path, until its end or `deadline`. The PC's copy starts at `base` of the phone's file.
    /// Returns the new offset. The piece size in `piece` halves after a failed request and grows
    /// back after a good one.
    #[allow(clippy::too_many_arguments)]
    fn push_range(
        &mut self,
        build: &str,
        run: &str,
        name: &str,
        file: &Path,
        base: u64,
        from: u64,
        deadline: Option<Instant>,
        piece: &mut usize,
    ) -> Result<u64, String> {
        use std::io::Seek;
        let mut f = std::fs::File::open(file).map_err(|e| format!("{name}: {e}"))?;
        let len = f.metadata().map_err(|e| format!("{name}: {e}"))?.len();
        let mut offset = from.clamp(base, len.max(base));
        f.seek(std::io::SeekFrom::Start(offset))
            .map_err(|e| format!("{name}: {e}"))?;
        let mut buf = vec![0u8; UP_PIECE];
        while offset < len {
            let want = (*piece).min((len - offset) as usize);
            let n = f
                .read(&mut buf[..want])
                .map_err(|e| format!("{name}: {e}"))?;
            if n == 0 {
                break;
            }
            let path = format!(
                "/v1/upload?build={build}&run={run}&name={}&o={}",
                percent(name),
                offset - base
            );
            match self.request("POST", &path, Some(&buf[..n])) {
                Ok(_) => *piece = (*piece * 2).min(UP_PIECE),
                Err(e) => {
                    if e != "stale" {
                        *piece = (*piece / 2).max(UP_PIECE_MIN);
                    }
                    return Err(e);
                }
            }
            offset += n as u64;
            if deadline.is_some_and(|d| Instant::now() >= d) {
                break;
            }
        }
        Ok(offset)
    }

    /// Sends the newest lines of a log that is far from sent, as `<name>.tail` (replaced each
    /// time), so that the PC always has the latest lines however far behind the log itself is.
    fn push_tail(
        &mut self,
        build: &str,
        run: &str,
        name: &str,
        file: &Path,
        pc_has: u64,
        piece: usize,
    ) -> Result<(), String> {
        use std::io::Seek;
        let mut f = std::fs::File::open(file).map_err(|e| format!("{name}: {e}"))?;
        let len = f.metadata().map_err(|e| format!("{name}: {e}"))?.len();
        let start = len.saturating_sub(UP_TAIL.min(piece as u64));
        f.seek(std::io::SeekFrom::Start(start))
            .map_err(|e| format!("{name}: {e}"))?;
        let mut bytes = Vec::new();
        f.read_to_end(&mut bytes)
            .map_err(|e| format!("{name}: {e}"))?;
        // From the first whole line.
        let skip = bytes
            .iter()
            .position(|&b| b == b'\n')
            .map_or(0, |at| at + 1);
        let mut body = format!(
            "--- the newest lines of {name}: bytes {} to {} of the phone's file; the copy beside this file holds it up to byte {pc_has} and is catching up ---\n",
            start + skip as u64,
            start + bytes.len() as u64,
        )
        .into_bytes();
        body.extend_from_slice(&bytes[skip..]);
        let path = format!(
            "/v1/upload?build={build}&run={run}&name={}&o=0",
            percent(&format!("{name}.tail"))
        );
        self.request("POST", &path, Some(&body)).map(|_| ())
    }

    /// The big-file lane's round ([`Lane`]): each large file of `logs/` goes on from where the PC
    /// has it (into the folder of the launch that began it, as `push_reports` resumes), for up to
    /// the lane's time per call, then gets its hash once whole and still. Returns files and bytes.
    pub fn push_big(
        &mut self,
        root: &Path,
        build: &str,
        run: &str,
        lane: &mut Lane,
    ) -> Result<(usize, u64), String> {
        let uploads_path = root.join(UPLOADS);
        if !lane.loaded {
            lane.big = read_uploads(&uploads_path);
            lane.loaded = true;
        }
        let mut found = Vec::new();
        walk(&root.join("logs"), &mut found);
        // The pipeline archives this phone wrote (`is_pipeline_archive`), not those a pull brought.
        let pulled = std::fs::read_to_string(root.join(ARCHIVES_PULLED)).unwrap_or_default();
        let pulled: std::collections::HashSet<&str> = pulled.lines().collect();
        if let Ok(listing) = std::fs::read_dir(root.join(ARCHIVE_DIR)) {
            found.extend(listing.flatten().map(|e| e.path()).filter(|p| {
                p.is_file()
                    && relative(root, p)
                        .is_some_and(|n| is_pipeline_archive(&n) && !pulled.contains(n.as_str()))
            }));
        }
        found.sort();
        let (mut files, mut bytes) = (0usize, 0u64);
        for path in found {
            let Some(name) = relative(root, &path) else {
                continue;
            };
            if name.ends_with(".log")
                || upload_rank(&name) == UpRank::Report
                || name.ends_with("keys.txt")
                || name.ends_with("alive.txt")
            {
                continue;
            }
            let len = std::fs::metadata(&path).map_or(0, |m| m.len());
            if len < lane.resume_min
                && !lane.big.contains_key(&name)
                && !is_dump(&name)
                && !is_pipeline_archive(&name)
            {
                continue;
            }
            if lane.seen.insert(name.clone())
                && lane
                    .big
                    .get(&name)
                    .is_some_and(|b| !(b.sent <= len && tail_check(&path, b.sent) == b.check))
            {
                // Not the bytes an earlier launch sent: whole again, in this launch's folder.
                lane.big.remove(&name);
                lane.ahead.remove(&name);
            }
            let fresh = || Big {
                run: run.to_owned(),
                sent: 0,
                check: String::new(),
                hashed: 0,
            };
            let durable = lane.durable(&name, len);
            let b = lane.big.entry(name.clone()).or_insert_with(fresh);
            if len < b.sent {
                *b = fresh();
                lane.ahead.remove(&name);
            }
            if b.sent < durable {
                let target = b.run.clone();
                let mut from = b.sent;
                let mut ahead = lane.ahead.remove(&name).unwrap_or_default();
                let mut sent = self.burst(
                    build, &target, &name, &path, from, durable, &mut ahead, lane,
                );
                let lost = from > 0 && matches!(sent, Ok(0));
                if lost {
                    // The PC had lost it (its folder was cleared): again from its start, now.
                    from = 0;
                    sent = self.burst(build, &target, &name, &path, 0, durable, &mut ahead, lane);
                }
                lane.ahead.insert(name.clone(), ahead);
                let to = sent?;
                let b = lane.big.get_mut(&name).expect("the record made above");
                if lost {
                    b.hashed = 0;
                }
                if to > from {
                    files += 1;
                    bytes += to - from;
                }
                b.sent = to;
                b.check = tail_check(&path, to);
                save_uploads(&uploads_path, root, &lane.big);
            }
            let still = lane.still;
            if let Some(b) = lane.big.get_mut(&name)
                && self.send_hash(build, &name, &path, len, b, still)?
            {
                if lane.big.get(&name).is_some_and(|b| b.sent == 0) {
                    // The PC's copy did not match: whole again, from 0.
                    lane.ahead.remove(&name);
                    lane.notes.push(format!(
                        "upload: hash mismatch: the PC's copy of {name} ({len} bytes) is not this file; it set it aside, and the file goes again from 0"
                    ));
                }
                save_uploads(&uploads_path, root, &lane.big);
            }
            // On the PC whole, and the PC checked it against its hash: a trace or dump no run
            // of this launch can still be writing is removed here (`Lane::remove_verified`).
            if let Some(before) = lane.remove_before
                && crate::storage::is_trace_or_dump(&name)
                && len > 0
                && lane
                    .big
                    .get(&name)
                    .is_some_and(|b| b.sent == len && b.hashed == len)
                && std::fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .is_ok_and(|at| at < before)
                && std::fs::metadata(&path).is_ok_and(|m| m.len() == len)
                && std::fs::remove_file(&path).is_ok()
            {
                lane.big.remove(&name);
                lane.ahead.remove(&name);
                lane.lengths.remove(&name);
                lane.notes.push(format!(
                    "upload: {name} ({:.1} MB) is on the PC and checked there by its hash: removed from the phone",
                    len as f64 / 1048576.0
                ));
                save_uploads(&uploads_path, root, &lane.big);
            }
        }
        Ok((files, bytes))
    }

    /// Sends `[from, len)` of `path` as `name` into `run`'s folder for up to the lane's time per
    /// call. The piece at `from` goes first, alone and in order: a 409 says the PC has less than
    /// that (its folder was cleared), and the file goes again from 0. The rest go on several
    /// connections at once with `gap=1`, skipping the pieces of `ahead`. Returns the new
    /// contiguous prefix on the PC; pieces past it join `ahead`.
    #[allow(clippy::too_many_arguments)]
    fn burst(
        &mut self,
        build: &str,
        run: &str,
        name: &str,
        path: &Path,
        from: u64,
        len: u64,
        ahead: &mut Vec<(u64, u64)>,
        lane: &mut Lane,
    ) -> Result<u64, String> {
        let deadline = Instant::now() + lane.burst;
        let url = |at: u64, gap: bool| {
            format!(
                "/v1/upload?build={build}&run={run}&name={}&o={at}{}",
                percent(name),
                if gap { "&gap=1" } else { "" }
            )
        };
        let mut prefix = from;
        // In order: the first piece always, all of them on a PC that takes no gaps. Without
        // `gap` the PC cuts its copy off after the piece (and answers 409 if it has less than
        // `prefix`): so with pieces already past it on the PC, it goes with `gap`.
        loop {
            let n = (lane.piece as u64).min(len - prefix);
            let started = Instant::now();
            match self.request(
                "POST",
                &url(prefix, !ahead.is_empty()),
                Some(&read_at(path, prefix, n)?),
            ) {
                Ok(_) => {}
                Err(e) if e == "stale" => {
                    ahead.clear();
                    return Ok(0);
                }
                Err(e) => {
                    lane.piece = (lane.piece / 2).max(LANE_PIECE_MIN);
                    return Err(e);
                }
            }
            lane.piece = sized(lane.piece, started.elapsed());
            prefix = advance(prefix + n, ahead);
            if lane.gaps || prefix >= len || Instant::now() >= deadline {
                break;
            }
        }
        if prefix >= len || !lane.gaps || Instant::now() >= deadline {
            return Ok(prefix);
        }
        // The rest: the stretches `ahead` does not cover, in pieces, several at once.
        let piece = lane.piece as u64;
        let mut work = std::collections::VecDeque::new();
        let mut chop = |mut a: u64, b: u64| {
            while a < b {
                let n = piece.min(b - a);
                work.push_back((a, n));
                a += n;
            }
        };
        let mut cursor = prefix;
        for &(start, end) in ahead.iter() {
            if start > cursor {
                chop(cursor, start);
            }
            cursor = cursor.max(end);
        }
        chop(cursor, len);
        struct Shared {
            work: std::collections::VecDeque<(u64, u64)>,
            done: Vec<(u64, u64)>,
            failures: usize,
            refused: bool,
            slowest: Duration,
        }
        let workers = lane.connections.min(work.len()).max(1);
        let shared = std::sync::Mutex::new(Shared {
            work,
            done: Vec::new(),
            failures: 0,
            refused: false,
            slowest: Duration::ZERO,
        });
        std::thread::scope(|s| {
            for _ in 0..workers {
                let mut link = self.fork();
                let (shared, url) = (&shared, &url);
                s.spawn(move || {
                    let lock = || shared.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if Instant::now() >= deadline {
                            break;
                        }
                        let next = {
                            let mut g = lock();
                            if g.refused || g.failures > 2 * workers {
                                None
                            } else {
                                g.work.pop_front()
                            }
                        };
                        let Some((at, n)) = next else {
                            break;
                        };
                        let started = Instant::now();
                        let sent = read_at(path, at, n)
                            .and_then(|bytes| link.request("POST", &url(at, true), Some(&bytes)));
                        let mut g = lock();
                        match sent {
                            Ok(_) => {
                                g.done.push((at, at + n));
                                g.slowest = g.slowest.max(started.elapsed());
                            }
                            Err(e) if e == "stale" => {
                                // No gaps on this PC.
                                g.refused = true;
                                g.work.push_front((at, n));
                            }
                            Err(_) => {
                                g.failures += 1;
                                g.work.push_back((at, n));
                            }
                        }
                    }
                });
            }
        });
        let shared = shared.into_inner().unwrap_or_else(|e| e.into_inner());
        ahead.extend(shared.done);
        if shared.refused {
            lane.gaps = false;
        }
        lane.piece = if shared.failures > 0 {
            (lane.piece / 2).max(LANE_PIECE_MIN)
        } else {
            sized(lane.piece, shared.slowest)
        };
        Ok(advance(prefix, ahead))
    }

    /// Sends `<name>.sha256` (`sha256 <hex>  size <bytes>`) beside a large file that went whole
    /// and has not changed for a while, into the folder that holds it, once per length. The PC
    /// checks it against its copy: on a 409 (they differ) the record starts over, so the file goes
    /// again from 0. Returns whether the record changed.
    fn send_hash(
        &mut self,
        build: &str,
        name: &str,
        path: &Path,
        len: u64,
        b: &mut Big,
        still: Duration,
    ) -> Result<bool, String> {
        if b.hashed == len || b.sent != len {
            return Ok(false);
        }
        let unchanged = std::fs::metadata(path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age >= still);
        if !unchanged {
            return Ok(false);
        }
        let Ok(digest) = hash_file(path) else {
            return Ok(false);
        };
        // Grown while it was read: the next round says.
        if std::fs::metadata(path).map_or(0, |m| m.len()) != len {
            return Ok(false);
        }
        let body = format!("sha256 {digest}  size {len}\n");
        let url = format!(
            "/v1/upload?build={build}&run={}&name={}&o=0",
            b.run,
            percent(&format!("{name}.sha256"))
        );
        match self.request("POST", &url, Some(body.as_bytes())) {
            Ok(_) => b.hashed = len,
            // The PC hashed its copy and it differs (it set it aside): the file goes again,
            // whole, from 0. Returns true: the record changed.
            Err(e) if e == "stale" => {
                b.sent = 0;
                b.check.clear();
                b.hashed = 0;
            }
            Err(e) => return Err(e),
        }
        Ok(true)
    }

    /// Sends what a run leaves behind: `logs/` (only what was added since the last push of this
    /// launch), the seeds file, the list of reads the packs lacked, and shader misses not sent
    /// before. Returns files and bytes sent.
    ///
    /// The newest lines come first. A log with more to send than fits in a round has its tail
    /// sent as `<name>.tail` before the round's share of the backlog, so a flood of lines or a
    /// slow path delays the middle of the log, never its end. A log that is already large when
    /// first seen (earlier runs' lines) is sent from its last megabyte on: that still holds the
    /// last words of the run before.
    ///
    /// Each round goes in this order: this run's log, the other logs, the small files that
    /// change. MetricKit's reports come last, newest first, one piece a round in all: a launch
    /// with dozens of them (megabytes each) must not hold the live log back. A report is written
    /// once and named by its contents, so each goes to the PC once, ever: `.sync-pushed` lists
    /// the ones sent, by name and size.
    pub fn push_reports(
        &mut self,
        root: &Path,
        build: &str,
        run: &str,
        pushed: &mut Pushed,
    ) -> Result<(usize, u64), String> {
        let (mut files, mut bytes) = (0usize, 0u64);
        let pushed_path = root.join(PUSHED);
        let mut done: std::collections::BTreeSet<String> = std::fs::read_to_string(&pushed_path)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        let uploads_path = root.join(UPLOADS);
        if !pushed.loaded {
            pushed.big = read_uploads(&uploads_path);
            pushed.loaded = true;
        }
        let mut big_changed = false;
        let still = pushed.still;
        let mut found = Vec::new();
        walk(&root.join("logs"), &mut found);
        // The seeds file, and the packed-data reader's list of what the packs lacked (a line per
        // miss, appended; the next pack build is made from it).
        for name in ["runtime-seeds.txt", MISS_LIST] {
            let path = root.join(name);
            if path.is_file() {
                found.push(path);
            }
        }
        let mut live: Vec<(
            u8,
            std::cmp::Reverse<std::time::SystemTime>,
            String,
            PathBuf,
        )> = found
            .into_iter()
            .filter_map(|path| {
                let name = relative(root, &path)?;
                let rank = upload_rank(&name);
                // Reports newest first: the latest crash is the one being looked for.
                let newest = match rank {
                    UpRank::Report => std::fs::metadata(&path)
                        .and_then(|m| m.modified())
                        .unwrap_or(std::time::UNIX_EPOCH),
                    _ => std::time::UNIX_EPOCH,
                };
                Some((rank as u8, std::cmp::Reverse(newest), name, path))
            })
            .collect();
        live.sort();
        // Whether this round's piece of the reports has gone.
        let mut report_piece = false;
        for (rank, _, name, path) in live {
            if name.ends_with("keys.txt") || name.ends_with("alive.txt") {
                continue;
            }
            let len = std::fs::metadata(&path).map_or(0, |m| m.len());
            let report = rank == UpRank::Report as u8;
            let report_key = format!("{name} {len}");
            if report && (report_piece || done.contains(&report_key)) {
                continue;
            }
            let is_log = name.ends_with(".log");
            let first = !pushed.files.contains_key(&name);
            let big = !is_log
                && !report
                && (len >= pushed.resume_min || pushed.big.contains_key(&name) || is_dump(&name));
            if big && pushed.lane {
                // The lane sends it (`push_big`).
                continue;
            }
            let mut state = pushed.files.get(&name).copied().unwrap_or_else(|| {
                let base = if is_log && len > UP_KEEP {
                    line_start(&path, len - UP_KEEP)
                } else {
                    0
                };
                Sent {
                    base,
                    sent: base,
                    tail: false,
                }
            });
            if big && first {
                // A file an earlier launch began to send (a run killed while it wrote its trace)
                // goes on where it stopped, into that launch's folder, if its bytes up to there are
                // still the ones sent; otherwise it goes again, whole, in this launch's.
                match pushed.big.get(&name) {
                    Some(b) if b.sent <= len && tail_check(&path, b.sent) == b.check => {
                        state.sent = b.sent;
                    }
                    Some(_) => {
                        pushed.big.remove(&name);
                        big_changed = true;
                    }
                    None => {}
                }
            }
            if len < state.sent {
                // The file shrank (the log was rotated): it goes again from its start.
                state = Sent {
                    base: 0,
                    sent: 0,
                    tail: false,
                };
                if pushed.big.remove(&name).is_some() {
                    big_changed = true;
                }
            }
            let target = match pushed.big.get(&name) {
                Some(b) if big => b.run.clone(),
                _ => run.to_owned(),
            };
            if len == state.sent {
                if big
                    && let Some(b) = pushed.big.get_mut(&name)
                    && self.send_hash(build, &name, &path, len, b, still)?
                {
                    big_changed = true;
                    if pushed.big.get(&name).is_some_and(|b| b.sent == 0) {
                        // The PC's copy did not match: whole again, from 0.
                        pushed.files.remove(&name);
                    }
                }
                continue;
            }
            if is_log && len - state.sent > UP_TAIL {
                self.push_tail(
                    build,
                    run,
                    &name,
                    &path,
                    state.sent - state.base,
                    pushed.piece,
                )?;
                state.tail = true;
                pushed.files.insert(name.clone(), state);
            }
            // A report gets one piece (the deadline is already past when it has gone).
            let deadline =
                Some(Instant::now() + if report { Duration::ZERO } else { pushed.round });
            if report {
                report_piece = true;
            }
            let from = state.sent;
            let to = match self.push_range(
                build,
                &target,
                &name,
                &path,
                state.base,
                from,
                deadline,
                &mut pushed.piece,
            ) {
                // The PC has less of the file than we sent (its folder was cleared, or the server
                // restarted into another one): send it again from where its copy starts.
                Err(e) if e == "stale" => self.push_range(
                    build,
                    &target,
                    &name,
                    &path,
                    state.base,
                    state.base,
                    deadline,
                    &mut pushed.piece,
                )?,
                other => other?,
            };
            state.sent = to;
            if state.tail && to >= len {
                // Caught up: the tail file must not look newer than the log.
                let note = format!(
                    "--- {name} beside this file is complete to byte {}; no newer lines here ---\n",
                    to - state.base
                );
                let path = format!(
                    "/v1/upload?build={build}&run={run}&name={}&o=0",
                    percent(&format!("{name}.tail"))
                );
                if self.request("POST", &path, Some(note.as_bytes())).is_ok() {
                    state.tail = false;
                }
            }
            if big {
                let b = pushed.big.entry(name.clone()).or_insert_with(|| Big {
                    run: target.clone(),
                    sent: 0,
                    check: String::new(),
                    hashed: 0,
                });
                b.run = target.clone();
                b.sent = to;
                b.check = tail_check(&path, to);
                big_changed = true;
                if to >= len {
                    self.send_hash(build, &name, &path, len, b, still)?;
                    if b.sent == 0 {
                        // The PC's copy did not match: whole again, from 0.
                        state.sent = 0;
                    }
                }
            }
            pushed.files.insert(name, state);
            if to != from {
                files += 1;
                bytes += to.saturating_sub(from);
            }
            if report && to >= len {
                done.insert(report_key);
                save_pushed(&pushed_path, &done);
            }
        }
        if big_changed {
            save_uploads(&uploads_path, root, &pushed.big);
        }
        // Misses are written once and never change: each goes to the PC once, ever. A note the PC
        // has taken (now, or at an earlier sync) is of no more use here once its library is in the
        // library cache: it is removed (before 2026-12-19 they were kept, 124 MB in 3,200 files).
        let library_cache = root.join("library-cache");
        let mut misses = Vec::new();
        walk(&library_cache.join("missing"), &mut misses);
        misses.sort();
        for path in misses {
            let Some(name) = relative(root, &path) else {
                continue;
            };
            if !done.contains(&name) {
                let to =
                    self.push_range(build, run, &name, &path, 0, 0, None, &mut pushed.piece)?;
                files += 1;
                bytes += to;
                done.insert(name);
                if files % 64 == 0 {
                    save_pushed(&pushed_path, &done);
                }
            }
            if let Some(key) = path.file_stem().and_then(|s| s.to_str())
                && library_cache.join(key).is_file()
            {
                let _ = std::fs::remove_file(&path);
            }
        }
        // The title's own account of each crash: `<title>-<date>-<time>-<pid>.crash.log` in its
        // temp drive, some kilobytes of text, written once. Each goes to the PC once, by name and
        // length, into this run's folder; the app removes the older ones only after that
        // (`storage::title_temp_over_cap`). Never the title's crash dump beside them.
        for path in title_crash_logs(root) {
            let Some(name) = relative(root, &path) else {
                continue;
            };
            let len = std::fs::metadata(&path).map_or(0, |m| m.len());
            let key = format!("{name} {len}");
            if len > CRASH_LOG_MOST || done.contains(&key) {
                continue;
            }
            if len > 0 {
                let to =
                    self.push_range(build, run, &name, &path, 0, 0, None, &mut pushed.piece)?;
                files += 1;
                bytes += to;
            }
            done.insert(key);
        }
        save_pushed(&pushed_path, &done);
        Ok((files, bytes))
    }
}

/// A crash log of the title larger than this is not one (they are under 3 KB).
const CRASH_LOG_MOST: u64 = 1 << 20;

/// The crash logs in the titles' temp drives under the data root: `baremetal/data/<title>/temp/
/// *.crash.log`, the files of that folder itself.
fn title_crash_logs(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(titles) = std::fs::read_dir(root.join("baremetal").join("data")) else {
        return out;
    };
    for title in titles.flatten() {
        let Ok(files) = std::fs::read_dir(title.path().join("temp")) else {
            continue;
        };
        out.extend(
            files
                .flatten()
                .map(|f| f.path())
                .filter(|p| p.is_file() && p.to_string_lossy().ends_with(".crash.log")),
        );
    }
    out.sort();
    out
}

/// This run's log: first in every round of uploads.
const LIVE_LOG: &str = "logs/baremetal.log";

/// Which files of an upload round go first (the lowest).
#[derive(Clone, Copy, PartialEq)]
enum UpRank {
    LiveLog = 0,
    Log = 1,
    Small = 2,
    /// MetricKit's reports (`lastrun.rs`), a piece a round.
    Report = 3,
}

fn upload_rank(name: &str) -> UpRank {
    if name == LIVE_LOG {
        UpRank::LiveLog
    } else if name.ends_with(".log") {
        UpRank::Log
    } else if name.starts_with("logs/metrickit-") && name.ends_with(".json") {
        UpRank::Report
    } else {
        UpRank::Small
    }
}

/// Writes the list of files sent once, ever (`.sync-pushed`).
fn save_pushed(path: &Path, done: &std::collections::BTreeSet<String>) {
    let _ = std::fs::write(
        path,
        done.iter().map(|n| format!("{n}\n")).collect::<String>(),
    );
}

/// How far one file has gone to the PC.
#[derive(Clone, Copy)]
struct Sent {
    /// Where the PC's copy starts in the phone's file.
    base: u64,
    /// The phone's file is on the PC up to here.
    sent: u64,
    /// A `.tail` file stands in for the newest lines.
    tail: bool,
}

/// What `push_reports` has sent in this launch.
pub struct Pushed {
    files: HashMap<String, Sent>,
    piece: usize,
    round: Duration,
    /// Large files' uploads, across launches ([`UPLOADS`]), read at the first push.
    big: HashMap<String, Big>,
    loaded: bool,
    resume_min: u64,
    still: Duration,
    /// The big files go by the lane (`Link::push_big`): `push_reports` leaves them alone.
    lane: bool,
}

impl Default for Pushed {
    fn default() -> Self {
        Self {
            files: HashMap::new(),
            piece: UP_PIECE,
            round: UP_ROUND,
            big: HashMap::new(),
            loaded: false,
            resume_min: UP_RESUME,
            still: UP_STILL,
            lane: false,
        }
    }
}

impl Pushed {
    /// With another time budget per file and round (tests: zero sends one piece a round).
    pub fn with_round(mut self, round: Duration) -> Self {
        self.round = round;
        self
    }

    /// With another size from which a file is resumed across launches, and another time it must be
    /// unchanged before its hash goes (tests).
    pub fn with_resume(mut self, min: u64, still: Duration) -> Self {
        self.resume_min = min;
        self.still = still;
        self
    }

    /// The big files are the lane's (`Link::push_big`, on a thread of its own).
    pub fn with_lane(mut self) -> Self {
        self.lane = true;
        self
    }
}

/// The big-file lane: the files of `logs/` that are resumed across launches ([`UP_RESUME`]; a
/// pool trace, up to 512 MiB), sent by `Link::push_big` on a thread of its own, in pieces sized to
/// the link, several at once (`gap=1`: a piece may land past the PC's end of the file). The log
/// uploader (`push_reports` with `Pushed::with_lane`) leaves them alone, so the live log still goes
/// first. A PC that does not take `gap` gets the pieces one at a time, in order.
pub struct Lane {
    big: HashMap<String, Big>,
    loaded: bool,
    seen: std::collections::HashSet<String>,
    /// Pieces past a file's contiguous prefix that went in this launch: `[start, end)`.
    ahead: HashMap<String, Vec<(u64, u64)>>,
    piece: usize,
    connections: usize,
    /// Whether the PC takes `gap`; false once it refused it.
    gaps: bool,
    resume_min: u64,
    still: Duration,
    burst: Duration,
    /// Each file's lengths as seen, with when each was first seen ([`Lane::durable`]).
    lengths: HashMap<String, Vec<(u64, Instant)>>,
    settle: Duration,
    /// Lines for the app's log ([`Lane::notes`]).
    notes: Vec<String>,
    /// A trace or dump the PC has verified is removed if it was last written before this
    /// ([`Lane::remove_verified`]); `None`: nothing is removed.
    remove_before: Option<std::time::SystemTime>,
}

impl Default for Lane {
    fn default() -> Self {
        Self {
            big: HashMap::new(),
            loaded: false,
            seen: std::collections::HashSet::new(),
            ahead: HashMap::new(),
            piece: LANE_PIECE_FIRST,
            connections: LANE_CONNECTIONS,
            gaps: true,
            resume_min: UP_RESUME,
            still: UP_STILL,
            burst: LANE_BURST,
            lengths: HashMap::new(),
            settle: LANE_SETTLE,
            notes: Vec::new(),
            remove_before: None,
        }
    }
}

impl Lane {
    /// With another number of connections, first piece and time per call (tests, `sync_cli`).
    pub fn with(mut self, connections: usize, piece: usize, burst: Duration) -> Self {
        self.connections = connections.max(1);
        self.piece = piece.clamp(1, LANE_PIECE_MAX);
        self.burst = burst;
        self
    }

    /// As [`Pushed::with_resume`].
    pub fn with_resume(mut self, min: u64, still: Duration) -> Self {
        self.resume_min = min;
        self.still = still;
        self
    }

    /// Traces and dumps (`storage::is_trace_or_dump`) are removed from the phone once the PC has
    /// them whole and has checked them against their hash, if they were last written before
    /// `before`: the app gives the time it started, so a file a run of this launch may still be
    /// writing stays until the next launch. Without this, `logs/` only grows.
    pub fn remove_verified(mut self, before: std::time::SystemTime) -> Self {
        self.remove_before = Some(before);
        self
    }

    /// What the lane has to say since the last call, for the app's log: a file whose copy on the PC
    /// did not match its hash and goes again, a file removed here once the PC verified it.
    pub fn notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }

    /// With another time a length must have been seen before its bytes go (tests).
    pub fn with_settle(mut self, settle: Duration) -> Self {
        self.settle = settle;
        self
    }

    /// How much of `name` (now `len` long) may go: the longest length seen at least the settle
    /// time ago. A file is appended to (a pool trace, in drains of 64 KiB or more), so its bytes
    /// up to a length seen then were written by now; a read of the newest bytes could find them
    /// not yet written.
    fn durable(&mut self, name: &str, len: u64) -> u64 {
        let now = Instant::now();
        let seen = self.lengths.entry(name.to_owned()).or_default();
        if seen.last().is_some_and(|&(l, _)| len < l) {
            // Shorter: another file of that name.
            seen.clear();
        }
        if seen.last().is_none_or(|&(l, _)| l != len) {
            seen.push((len, now));
        }
        let settle = self.settle;
        let old = |&(_, t): &(u64, Instant)| now.duration_since(t) >= settle;
        let durable = seen.iter().rev().find(|s| old(s)).map_or(0, |&(l, _)| l);
        // The newest settled length is all that is needed of the older ones.
        if let Some(i) = seen.iter().rposition(old) {
            seen.drain(..i);
        }
        durable.min(len)
    }
}

/// The new contiguous prefix: `prefix` moved past the pieces of `ahead` that join it; those left
/// in `ahead` are the ones still past it.
fn advance(mut prefix: u64, ahead: &mut Vec<(u64, u64)>) -> u64 {
    ahead.sort_unstable();
    let mut past = Vec::new();
    for &(start, end) in ahead.iter() {
        if start <= prefix {
            prefix = prefix.max(end);
        } else {
            past.push((start, end));
        }
    }
    past.retain(|&(_, end)| end > prefix);
    *ahead = past;
    prefix
}

/// The next piece size after a piece took `took`.
fn sized(piece: usize, took: Duration) -> usize {
    if took < LANE_AIM / 4 {
        (piece * 2).min(LANE_PIECE_MAX)
    } else if took > LANE_AIM {
        (piece / 2).max(LANE_PIECE_MIN)
    } else {
        piece
    }
}

/// `n` bytes of `path` from `at`.
fn read_at(path: &Path, at: u64, n: u64) -> Result<Vec<u8>, String> {
    use std::io::Seek;
    let mut bytes = vec![0u8; n as usize];
    std::fs::File::open(path)
        .and_then(|mut f| {
            f.seek(std::io::SeekFrom::Start(at))?;
            f.read_exact(&mut bytes)
        })
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(bytes)
}

/// Where a large file's upload stands: the launch whose folder on the PC holds it, the bytes sent,
/// a check of the last bytes sent (`tail_check`), and the length its hash was sent for.
#[derive(Clone, Debug, PartialEq)]
struct Big {
    run: String,
    sent: u64,
    check: String,
    hashed: u64,
}

/// A present dump (`present_<frame>...ppm`, `.pgm`): the lane's whatever its size, so it is checked
/// by hash on the PC and sent once, not at every launch.
fn is_dump(name: &str) -> bool {
    let file = name.rsplit('/').next().unwrap_or(name);
    file.starts_with("present_") && crate::storage::is_trace_or_dump(name)
}

/// The paths on the PC's list as last fetched (relative to `root`, the data folder), for the
/// app's 'Clean': `None` if no list is kept.
pub fn kept_paths(root: &Path) -> Option<std::collections::HashSet<String>> {
    let text = std::fs::read(root.join(MANIFEST_KEPT)).ok()?;
    let text = String::from_utf8_lossy(&text);
    parse_manifest_id(&text)?;
    Some(
        parse_manifest(&text)
            .1
            .into_iter()
            .map(|e| e.path)
            .collect(),
    )
}

/// The large files of `logs/` the PC has whole and has checked by hash: name relative to `root`
/// and the length checked.
pub fn verified_uploads(root: &Path) -> HashMap<String, u64> {
    read_uploads(&root.join(UPLOADS))
        .into_iter()
        .filter(|(_, b)| b.hashed > 0 && b.hashed == b.sent)
        .map(|(name, b)| (name, b.hashed))
        .collect()
}

/// The files sent to the PC once, ever (`.sync-pushed`): `<name> <length>` for a MetricKit report,
/// the name for a shader miss note.
pub fn pushed_once(root: &Path) -> std::collections::HashSet<String> {
    std::fs::read_to_string(root.join(PUSHED))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// The SHA-256 of the up to 4 KiB of `path` before `at`: a resumed upload goes on only if those
/// bytes are still the ones that were sent.
fn tail_check(path: &Path, at: u64) -> String {
    use std::io::Seek;
    let from = at.saturating_sub(4096);
    let mut bytes = vec![0u8; (at - from) as usize];
    let read = std::fs::File::open(path).and_then(|mut f| {
        f.seek(std::io::SeekFrom::Start(from))?;
        f.read_exact(&mut bytes)
    });
    match read {
        Ok(()) => hex(&sha256(&[&bytes])),
        Err(_) => String::new(),
    }
}

/// [`UPLOADS`]: a line per file, `sent hashed run check name`, tab-separated, the name last.
fn read_uploads(path: &Path) -> HashMap<String, Big> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let mut f = line.splitn(5, '\t');
            let sent = f.next()?.parse().ok()?;
            let hashed = f.next()?.parse().ok()?;
            let run = f.next()?.to_owned();
            let check = f.next()?.to_owned();
            let name = f.next()?.to_owned();
            Some((
                name,
                Big {
                    run,
                    sent,
                    check,
                    hashed,
                },
            ))
        })
        .collect()
}

fn save_uploads(path: &Path, root: &Path, big: &HashMap<String, Big>) {
    let mut lines: Vec<String> = big
        .iter()
        .filter(|(name, _)| root.join(name.as_str()).is_file())
        .map(|(name, b)| format!("{}\t{}\t{}\t{}\t{name}\n", b.sent, b.hashed, b.run, b.check))
        .collect();
    lines.sort();
    let _ = std::fs::write(path, lines.concat());
}

/// The start of the first whole line of `file` at or after `at`.
fn line_start(file: &Path, at: u64) -> u64 {
    use std::io::Seek;
    let Ok(mut f) = std::fs::File::open(file) else {
        return at;
    };
    if at == 0 || f.seek(std::io::SeekFrom::Start(at - 1)).is_err() {
        return at;
    }
    let mut buf = [0u8; 4096];
    let n = f.read(&mut buf).unwrap_or(0);
    buf[..n]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(at, |i| at + i as u64)
}

/// One request's worth of a pull's work.
enum Job {
    /// Small files, many to a request (manifest lines).
    Pack(Vec<usize>),
    /// One piece of a large file.
    Piece(Range),
}

/// Bytes of a large file (`file` is its manifest line).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Range {
    file: usize,
    offset: u64,
    len: u64,
}

/// What a pull still has to fetch. A connection takes as much of it as its `budget` of bytes
/// allows: the small files first, then the large files' ranges from their start.
struct Work {
    /// Small files (manifest lines).
    small: std::collections::VecDeque<usize>,
    /// What the large files lack.
    ranges: std::collections::VecDeque<Range>,
}

impl Work {
    fn take(&mut self, entries: &[Entry], budget: u64) -> Option<Job> {
        if !self.small.is_empty() {
            // At least one file, however large; then as many as fit.
            let (mut batch, mut bytes) = (Vec::new(), 0u64);
            while let Some(&i) = self.small.front() {
                let size = entries[i].size;
                if !batch.is_empty() && (batch.len() >= PACK_FILES || bytes + size > budget) {
                    break;
                }
                bytes += size;
                batch.push(i);
                self.small.pop_front();
            }
            return Some(Job::Pack(batch));
        }
        let mut range = self.ranges.pop_front()?;
        let len = range.len.min((budget / GRAIN).max(1) * GRAIN);
        if len < range.len {
            self.ranges.push_front(Range {
                file: range.file,
                offset: range.offset + len,
                len: range.len - len,
            });
            range.len = len;
        }
        Some(Job::Piece(range))
    }

    /// A job that failed goes to the end: the others' work first.
    fn give_back(&mut self, job: Job) {
        match job {
            Job::Pack(batch) => self.small.extend(batch),
            Job::Piece(range) => self.ranges.push_back(range),
        }
    }
}

/// What a connection asks for next, having fetched `bytes` in `took` with a budget of `budget`:
/// what it carries in `AIM` at that speed, at most twice the last budget, within the limits.
fn next_budget(budget: u64, bytes: u64, took: Duration) -> u64 {
    let rate = bytes as f64 / took.as_secs_f64().max(0.001);
    ((rate * AIM.as_secs_f64()) as u64)
        .min(budget.saturating_mul(2))
        .clamp(BUDGET_MIN, BUDGET_MAX)
}

/// What a large file of `size` bytes lacks, as `(offset, length)` in order, given the notes of
/// its pieces that arrived: a line `p <offset> <length>` each. A line that is a number alone is
/// from a build whose pieces were all `CHUNK` long. Anything else (a line cut short when the app
/// was closed) notes nothing, and that piece is fetched again.
fn missing(size: u64, notes: &str) -> Vec<(u64, u64)> {
    let mut have: Vec<(u64, u64)> = notes
        .lines()
        .filter_map(|line| {
            let mut parts = line.split(' ');
            let (offset, len): (u64, u64) = match (parts.next()?, parts.next(), parts.next()) {
                ("p", Some(offset), Some(len)) => (offset.parse().ok()?, len.parse().ok()?),
                (offset, None, None) => {
                    let offset: u64 = offset.parse().ok()?;
                    if !offset.is_multiple_of(CHUNK as u64) || offset >= size {
                        return None;
                    }
                    (offset, (size - offset).min(CHUNK as u64))
                }
                _ => return None,
            };
            let end = offset.checked_add(len)?;
            (parts.next().is_none() && len > 0 && end <= size).then_some((offset, end))
        })
        .collect();
    have.sort_unstable();
    let mut gaps = Vec::new();
    let mut at = 0;
    for (start, end) in have {
        if start > at {
            gaps.push((at, start - at));
        }
        at = at.max(end);
    }
    if at < size {
        gaps.push((at, size - at));
    }
    gaps
}

/// The line a pull reports when nothing has arrived for a while: how far it is, for how long
/// the link has been silent, and whether the PC answered when asked just now.
fn quiet_line(
    shown: u64,
    total: u64,
    silent: Duration,
    answer: Result<Duration, String>,
) -> String {
    let head = format!(
        "sync: {:.1} of {} MB; nothing has arrived for {} s",
        shown as f64 / 1048576.0,
        total >> 20,
        silent.as_secs()
    );
    match answer {
        Ok(took) => format!(
            "{head}, but the PC is still connected (it answered in {} ms): waiting for the data",
            took.as_millis()
        ),
        Err(e) => format!(
            "{head} and the PC is NOT connected ({e}): waiting for it; keep the app open and Tailscale on"
        ),
    }
}

/// What the connections of one pull share.
struct Shared {
    work: std::sync::Mutex<Work>,
    index: std::sync::Mutex<HashMap<String, (u64, String)>>,
    changed: std::sync::Mutex<Vec<String>>,
    /// The last error any connection saw, for the message if the pull does not finish.
    error: std::sync::Mutex<Option<String>>,
    stale: std::sync::atomic::AtomicBool,
    /// Bytes fetched and stored, per connection.
    bytes: Vec<std::sync::atomic::AtomicU64>,
    /// Small files completed.
    files: std::sync::atomic::AtomicU64,
    /// Connections still working.
    active: std::sync::atomic::AtomicUsize,
}

impl Shared {
    fn total(&self) -> u64 {
        self.bytes
            .iter()
            .map(|b| b.load(std::sync::atomic::Ordering::SeqCst))
            .sum()
    }
}

/// Where a large file is assembled, and where its arrived pieces are noted.
fn part_path(target: &Path) -> PathBuf {
    PathBuf::from(format!("{}.part", target.display()))
}

fn chunks_path(target: &Path) -> PathBuf {
    PathBuf::from(format!("{}.part.chunks", target.display()))
}

fn relative(root: &Path, path: &Path) -> Option<String> {
    let name = path
        .strip_prefix(root)
        .ok()?
        .to_string_lossy()
        .replace('\\', "/");
    safe_relative(&name).then_some(name)
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(&path, out);
        } else {
            out.push(path);
        }
    }
}

fn hash_file(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

fn read_index(path: &Path) -> HashMap<String, (u64, String)> {
    let (_, entries) = parse_manifest(&std::fs::read_to_string(path).unwrap_or_default());
    entries
        .into_iter()
        .map(|e| (e.path, (e.size, e.hash)))
        .collect()
}

fn write_index(path: &Path, index: &HashMap<String, (u64, String)>) {
    let mut lines: Vec<String> = index
        .iter()
        .map(|(p, (s, h))| format!("{h} {s} {p}\n"))
        .collect();
    lines.sort();
    let _ = std::fs::write(path, lines.concat());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_large_log_starts_at_a_whole_line() {
        let path = std::env::temp_dir().join(format!("bm-line-start-{}.log", std::process::id()));
        std::fs::write(
            &path,
            "first line
second line
third
",
        )
        .unwrap();
        // In the middle of the first line: the next line's start. At a line's start: that start.
        assert_eq!(line_start(&path, 3), 11);
        assert_eq!(line_start(&path, 11), 11);
        assert_eq!(line_start(&path, 12), 23);
        assert_eq!(line_start(&path, 0), 0);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_manifest_keeps_only_safe_relative_paths() {
        let h = "a".repeat(64);
        let text = format!(
            "# manifest v1 abc\n{h} 5 logs/x.txt\n{h} 5 ../evil\n{h} 5 /abs\n{h} 5 a\\b\n{h} x bad-size\nshort 1 p\n"
        );
        let (id, entries) = parse_manifest(&text);
        assert_eq!(id, "abc");
        assert_eq!(
            entries,
            [Entry {
                hash: h,
                size: 5,
                path: "logs/x.txt".into()
            }]
        );
    }

    #[test]
    fn a_key_is_64_hex_digits() {
        assert!(key_from_hex(&"0f".repeat(32)).is_some_and(|k| k == [0x0f; 32]));
        assert!(key_from_hex("0f").is_none());
        assert!(key_from_hex(&"zz".repeat(32)).is_none());
    }

    #[test]
    fn upload_names_are_percent_encoded() {
        assert_eq!(percent("logs/a b+c.txt"), "logs/a%20b%2Bc.txt");
    }

    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::Ordering::SeqCst;
    use std::sync::atomic::{AtomicBool, AtomicU64};

    const KEY: [u8; 32] = [9; 32];

    /// File contents for the stand-in PC: no two files alike, no short period.
    fn data(seed: u64, len: usize) -> Vec<u8> {
        let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        (0..len)
            .map(|_| {
                x = x
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (x >> 33) as u8
            })
            .collect()
    }

    /// A stand-in for the PC's server: the manifest, packs and pieces of `files`, sealed as the
    /// server seals them.
    struct Pc {
        addr: String,
        files: Vec<(String, Vec<u8>)>,
        /// Bytes a second its packs and pieces leave at, all connections together (0: no limit).
        rate: u64,
        /// Packs and pieces are not sent while this is set.
        held: AtomicBool,
        /// A hello is not answered while this is set: its connection is closed instead.
        deaf: AtomicBool,
        started: Instant,
        sent: AtomicU64,
        /// Bytes of large files asked for.
        pieces: AtomicU64,
        /// Uploads in the order they came: name, offset, bytes.
        uploads: std::sync::Mutex<Vec<(String, u64, usize)>>,
        /// Bytes of lines that are not entries added to the manifest.
        pad: AtomicU64,
        /// What uploads left, by `<run>/<name>`, written as the server writes them.
        stored: std::sync::Mutex<HashMap<String, Vec<u8>>>,
        /// An old server: `gap=1` is not known, a piece past the end is refused.
        no_gaps: AtomicBool,
        /// Uploads under way at once, and the most there were.
        in_flight: AtomicU64,
        most_in_flight: AtomicU64,
        /// This many `.sha256` uploads are refused (409), as the server does on a mismatch.
        refuse_hashes: AtomicU64,
        /// Manifest requests, and those answered with the whole list.
        lists: AtomicU64,
        full_lists: AtomicU64,
        /// Pieces of the list asked for, and a PC that sends the list whole (no `parts`).
        list_parts: AtomicU64,
        no_parts: AtomicBool,
    }

    fn pc(files: Vec<(String, Vec<u8>)>, rate: u64) -> Arc<Pc> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let pc = Arc::new(Pc {
            addr: listener.local_addr().unwrap().to_string(),
            files,
            rate,
            held: AtomicBool::new(false),
            deaf: AtomicBool::new(false),
            started: Instant::now(),
            sent: AtomicU64::new(0),
            pieces: AtomicU64::new(0),
            uploads: std::sync::Mutex::new(Vec::new()),
            pad: AtomicU64::new(0),
            stored: std::sync::Mutex::new(HashMap::new()),
            no_gaps: AtomicBool::new(false),
            in_flight: AtomicU64::new(0),
            most_in_flight: AtomicU64::new(0),
            refuse_hashes: AtomicU64::new(0),
            lists: AtomicU64::new(0),
            full_lists: AtomicU64::new(0),
            list_parts: AtomicU64::new(0),
            no_parts: AtomicBool::new(false),
        });
        let served = Arc::clone(&pc);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let pc = Arc::clone(&served);
                std::thread::spawn(move || pc.serve(stream));
            }
        });
        pc
    }

    impl Pc {
        fn link(&self) -> Link {
            Link::new(&KEY, &self.addr, &[])
        }

        fn manifest(&self) -> String {
            let mut text = "# manifest v1 test\n".to_owned();
            for (path, data) in &self.files {
                text += &format!("{} {} {path}\n", hex(&sha256(&[data])), data.len());
            }
            let pad = self.pad.load(SeqCst) as usize;
            while text.len() < pad {
                text += "# not an entry: a line the app passes over, to make the manifest large\n";
            }
            text
        }

        fn serve(&self, mut stream: TcpStream) {
            let token = hex(&sha256(&[b"baremetal-transfer-auth-v1", &KEY]))[..32].to_owned();
            let cipher = ChaCha20Poly1305::new(Key::from_slice(&sha256(&[
                b"baremetal-transfer-enc-v1",
                &KEY,
            ])));
            let mut seen = Vec::new();
            let mut buf = [0u8; 4096];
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
                let length = head
                    .lines()
                    .find_map(|l| l.strip_prefix("Content-Length: "))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                while seen.len() < length {
                    match stream.read(&mut buf) {
                        Ok(n) if n > 0 => seen.extend_from_slice(&buf[..n]),
                        _ => return,
                    }
                }
                let sealed: Vec<u8> = seen.drain(..length).collect();
                if !head.contains(&format!("X-BM-Auth: {token}")) {
                    return;
                }
                let path = head.split_whitespace().nth(1).unwrap_or("").to_owned();
                let query = path.split_once('?').map_or("", |(_, q)| q);
                let field = |name: &str| {
                    query
                        .split('&')
                        .find_map(|f| f.strip_prefix(name))
                        .unwrap_or("")
                };
                let data = path.starts_with("/v1/pack") || path.starts_with("/v1/file");
                let plain: Vec<u8> = if path.starts_with("/v1/hello") {
                    if self.deaf.load(SeqCst) {
                        return;
                    }
                    b"ok 0 test".to_vec()
                } else if path.starts_with("/v1/manifest-part") {
                    let text = self.manifest().into_bytes();
                    let number = |name: &str| field(name).parse::<usize>().unwrap();
                    let (o, n) = (number("o="), number("n="));
                    self.list_parts.fetch_add(1, SeqCst);
                    text[o..(o + n).min(text.len())].to_vec()
                } else if path.starts_with("/v1/manifest") {
                    self.lists.fetch_add(1, SeqCst);
                    if field("since=") == "test" {
                        b"# unchanged test\n".to_vec()
                    } else if query.split('&').any(|f| f == "parts=1")
                        && !self.no_parts.load(SeqCst)
                    {
                        self.full_lists.fetch_add(1, SeqCst);
                        format!("# parts test {}\n", self.manifest().len()).into_bytes()
                    } else {
                        self.full_lists.fetch_add(1, SeqCst);
                        self.manifest().into_bytes()
                    }
                } else if path.starts_with("/v1/named") {
                    if field("name=") == "baremetal.env" {
                        b"BAREMETAL_A=1\n".to_vec()
                    } else {
                        let _ = stream
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                        continue;
                    }
                } else if path.starts_with("/v1/upload") {
                    // The body is sealed: 12 bytes of nonce and 16 of tag around the bytes.
                    let n = sealed.len() - 28;
                    let offset: usize = field("o=").parse().unwrap();
                    let plain = cipher
                        .decrypt(
                            Nonce::from_slice(&sealed[..12]),
                            Payload {
                                msg: &sealed[12..],
                                aad: format!("req:{path}").as_bytes(),
                            },
                        )
                        .unwrap();
                    let key = format!("{}/{}", field("run="), field("name="));
                    if key.ends_with(".sha256")
                        && self
                            .refuse_hashes
                            .fetch_update(SeqCst, SeqCst, |n| n.checked_sub(1))
                            .is_ok()
                    {
                        let _ =
                            stream.write_all(b"HTTP/1.1 409 Conflict\r\nContent-Length: 0\r\n\r\n");
                        continue;
                    }
                    let gap = query.split('&').any(|f| f == "gap=1") && !self.no_gaps.load(SeqCst);
                    // Held a moment, so that pieces sent at once overlap here.
                    let now = self.in_flight.fetch_add(1, SeqCst) + 1;
                    self.most_in_flight.fetch_max(now, SeqCst);
                    std::thread::sleep(Duration::from_millis(2));
                    self.in_flight.fetch_sub(1, SeqCst);
                    let mut stored = self.stored.lock().unwrap();
                    let file = stored.entry(key).or_default();
                    if offset > file.len() && !gap {
                        // A gap: as the server, 409, and the app starts the file again.
                        drop(stored);
                        let _ =
                            stream.write_all(b"HTTP/1.1 409 Conflict\r\nContent-Length: 0\r\n\r\n");
                        continue;
                    }
                    if gap {
                        if file.len() < offset + plain.len() {
                            file.resize(offset + plain.len(), 0);
                        }
                        file[offset..offset + plain.len()].copy_from_slice(&plain);
                    } else {
                        file.truncate(offset);
                        file.extend_from_slice(&plain);
                    }
                    drop(stored);
                    self.uploads.lock().unwrap().push((
                        field("name=").to_owned(),
                        offset as u64,
                        n,
                    ));
                    format!("ok {n}").into_bytes()
                } else if path.starts_with("/v1/pack") {
                    let mut out = Vec::new();
                    for i in field("i=").split(',') {
                        let file = &self.files[i.parse::<usize>().unwrap()].1;
                        out.extend_from_slice(&(file.len() as u32).to_le_bytes());
                        out.extend_from_slice(file);
                    }
                    out
                } else if path.starts_with("/v1/file") {
                    let number = |name: &str| field(name).parse::<usize>().unwrap();
                    let (i, o, n) = (number("i="), number("o="), number("n="));
                    self.pieces.fetch_add(n as u64, SeqCst);
                    self.files[i].1[o..o + n].to_vec()
                } else {
                    return;
                };
                let aad = format!("resp:{path}");
                let nonce = ChaCha20Poly1305::generate_nonce(&mut OsRng);
                let mut body = nonce.to_vec();
                body.extend(
                    cipher
                        .encrypt(
                            &nonce,
                            Payload {
                                msg: &plain,
                                aad: aad.as_bytes(),
                            },
                        )
                        .unwrap(),
                );
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
                if stream.write_all(head.as_bytes()).is_err() {
                    return;
                }
                for slice in body.chunks(2048) {
                    if data {
                        while self.held.load(SeqCst) {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        if self.rate > 0 {
                            while self.sent.load(SeqCst) + slice.len() as u64
                                > (self.started.elapsed().as_secs_f64() * self.rate as f64) as u64
                            {
                                std::thread::sleep(Duration::from_millis(2));
                            }
                            self.sent.fetch_add(slice.len() as u64, SeqCst);
                        }
                    }
                    if stream.write_all(slice).is_err() {
                        return;
                    }
                }
            }
        }
    }

    /// An empty folder for one test.
    fn folder(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("bm-sync-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn same(root: &Path, pc: &Pc) {
        for (path, data) in &pc.files {
            assert!(
                std::fs::read(root.join(path)).is_ok_and(|have| have == *data),
                "{path} differs"
            );
            assert!(!part_path(&root.join(path)).exists(), "{path}.part is left");
        }
    }

    #[test]
    fn a_pull_brings_small_files_and_a_large_one() {
        let mut files: Vec<(String, Vec<u8>)> = (0..40u64)
            .map(|i| (format!("cache/{i}.lib"), data(i, (i * 2311) as usize)))
            .collect();
        files.push(("packs/large.gpk".into(), data(99, (3 << 19) + 123)));
        let pc = pc(files, 0);
        let root = folder("whole");
        // Two files are there from another source: one the PC's, one only of its size.
        std::fs::create_dir_all(root.join("cache")).unwrap();
        std::fs::write(root.join("cache/3.lib"), &pc.files[3].1).unwrap();
        std::fs::write(root.join("cache/4.lib"), vec![1; pc.files[4].1.len()]).unwrap();
        let mut pulled = Pulled::default();
        let mut lines = Vec::new();
        pc.link()
            .pull(&root, 4, &mut pulled, &mut |l| lines.push(l.to_owned()))
            .unwrap();
        same(&root, &pc);
        assert_eq!(pulled.fetched, 40);
        assert_eq!(
            pulled.fetched_bytes,
            pc.files.iter().map(|f| f.1.len() as u64).sum::<u64>() - pc.files[3].1.len() as u64
        );
        // A second pull finds everything there.
        let mut again = Pulled::default();
        pc.link().pull(&root, 4, &mut again, &mut |_| {}).unwrap();
        assert_eq!((again.fetched, again.fetched_bytes), (0, 0));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn progress_counts_the_bytes_as_they_arrive() {
        // One file in one request that takes two seconds: the lines before it is whole must
        // already show part of it.
        let pc = pc(vec![("cache/one.lib".into(), data(1, 300_000))], 150_000);
        let root = folder("progress");
        let mut link = pc.link();
        link.set_pace(Duration::from_millis(300), Duration::from_secs(60));
        let mut lines = Vec::new();
        link.pull(&root, 1, &mut Pulled::default(), &mut |l| {
            lines.push(l.to_owned())
        })
        .unwrap();
        same(&root, &pc);
        let under_way: Vec<f64> = lines
            .iter()
            .filter(|l| l.contains(", 0 of 1 files, "))
            .filter_map(|l| l.strip_prefix("sync: ")?.split(' ').next()?.parse().ok())
            .collect();
        assert!(
            under_way.iter().any(|&mb| mb > 0.0),
            "no line shows bytes of the request under way: {lines:#?}"
        );
        assert!(under_way.windows(2).all(|w| w[0] <= w[1]), "{lines:#?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_quiet_link_is_reported_with_whether_the_pc_answers() {
        let files = (0..3u64)
            .map(|i| (format!("cache/{i}.lib"), data(i, 5000)))
            .collect();
        let pc = pc(files, 0);
        pc.held.store(true, SeqCst);
        pc.deaf.store(true, SeqCst);
        let later = Arc::clone(&pc);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1200));
            later.deaf.store(false, SeqCst);
            std::thread::sleep(Duration::from_millis(1200));
            later.held.store(false, SeqCst);
        });
        let root = folder("quiet");
        // The first hello is the app's own, before the pull: the PC answers that one.
        let mut link = pc.link();
        link.set_pace(Duration::from_millis(100), Duration::from_millis(400));
        let mut lines = Vec::new();
        link.pull(&root, 2, &mut Pulled::default(), &mut |l| {
            lines.push(l.to_owned())
        })
        .unwrap();
        same(&root, &pc);
        let away = lines
            .iter()
            .position(|l| l.contains("nothing has arrived for") && l.contains("NOT connected"));
        let there = lines
            .iter()
            .rposition(|l| l.contains("nothing has arrived for") && l.contains("still connected"));
        assert!(
            away.is_some() && there.is_some() && away < there,
            "{lines:#?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_large_file_resumes_from_its_notes_of_either_kind() {
        let size = (5usize << 20) + 1000;
        let pc = pc(vec![("packs/large.gpk".into(), data(5, size))], 0);
        let root = folder("resume");
        // What an earlier pull left: the first 4 MiB (noted as the old builds did) and 64 KiB
        // after it, and a note cut short.
        let have = CHUNK + (64 << 10);
        let mut part = pc.files[0].1.clone();
        part[have..].fill(0);
        let target = root.join("packs/large.gpk");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(part_path(&target), &part).unwrap();
        std::fs::write(
            chunks_path(&target),
            format!("0\np {CHUNK} 65536\np 4300000"),
        )
        .unwrap();
        let mut lines = Vec::new();
        pc.link()
            .pull(&root, 3, &mut Pulled::default(), &mut |l| {
                lines.push(l.to_owned())
            })
            .unwrap();
        same(&root, &pc);
        assert_eq!(pc.pieces.load(SeqCst), (size - have) as u64, "{lines:#?}");
        assert!(!chunks_path(&target).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn notes_tell_what_a_large_file_lacks() {
        let chunk = CHUNK as u64;
        assert_eq!(missing(100, ""), [(0, 100)]);
        assert!(missing(100, "p 0 100\n").is_empty());
        assert_eq!(
            missing(1000, "p 100 50\np 400 100\np 120 80\n"),
            [(0, 100), (200, 200), (500, 500)]
        );
        // An old build's notes: whole pieces of CHUNK, the last one shorter.
        assert_eq!(
            missing(2 * chunk + 5, &format!("{chunk}\n{}\n", 2 * chunk)),
            [(0, chunk)]
        );
        // Not notes: past the end, no length, a line cut short and the next one run into it,
        // an old-style offset that no old build wrote.
        assert_eq!(
            missing(
                1000,
                "p 900 200\np 5\np 10p 20 30\n65536\np 0 0\nx\np 1 2 3\n"
            ),
            [(0, 1000)]
        );
    }

    #[test]
    fn a_request_is_sized_to_its_connections_budget() {
        let entry = |size| Entry {
            hash: String::new(),
            size,
            path: String::new(),
        };
        let entries: Vec<Entry> = [40_000, 40_000, 40_000, 900_000, 10, 5 << 20]
            .into_iter()
            .map(entry)
            .collect();
        let mut work = Work {
            small: (0..5).collect(),
            ranges: [Range {
                file: 5,
                offset: 0,
                len: 5 << 20,
            }]
            .into(),
        };
        let pack = |job: Option<Job>| match job {
            Some(Job::Pack(batch)) => batch,
            _ => panic!("not a pack"),
        };
        let piece = |job: Option<Job>| match job {
            Some(Job::Piece(range)) => (range.offset, range.len),
            _ => panic!("not a piece"),
        };
        // As many files as fit; a file larger than the budget alone; small files first.
        assert_eq!(pack(work.take(&entries, 100_000)), [0, 1]);
        assert_eq!(pack(work.take(&entries, 100_000)), [2]);
        assert_eq!(pack(work.take(&entries, 100_000)), [3]);
        // One that failed is asked for again after the others.
        work.give_back(Job::Pack(vec![2]));
        assert_eq!(pack(work.take(&entries, 100_000)), [4, 2]);
        // Then the large file from its start, in whole grains, at least one.
        assert_eq!(piece(work.take(&entries, 200_000)), (0, 3 * GRAIN));
        assert_eq!(piece(work.take(&entries, 10)), (3 * GRAIN, GRAIN));
        assert_eq!(
            piece(work.take(&entries, u64::MAX)),
            (4 * GRAIN, (5 << 20) - 4 * GRAIN)
        );
        assert!(work.take(&entries, 100_000).is_none());

        // A connection that carries 31 KB/s asks for about 4 s of it; one that slowed asks for
        // less at once; a fast one doubles up to the most one request may carry.
        let secs = Duration::from_secs_f64;
        assert_eq!(next_budget(BUDGET_FIRST, 124_000, secs(4.0)), 124_000);
        assert_eq!(next_budget(4 << 20, 100_000, secs(10.0)), 40_000);
        assert_eq!(next_budget(BUDGET_FIRST, 1000, secs(60.0)), BUDGET_MIN);
        assert_eq!(
            next_budget(BUDGET_FIRST, 128 << 10, secs(0.01)),
            2 * BUDGET_FIRST
        );
        assert_eq!(next_budget(3 << 20, 3 << 20, secs(0.1)), BUDGET_MAX);
    }

    #[test]
    fn the_live_log_goes_first_and_reports_trickle_once() {
        let pc = pc(Vec::new(), 0);
        let root = folder("reports");
        let logs = root.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let lines = |n: usize| -> Vec<u8> {
            (0..n)
                .flat_map(|i| format!("line {i:08}\n").into_bytes())
                .collect()
        };
        std::fs::write(logs.join("baremetal.log"), lines(20_000)).unwrap();
        std::fs::write(logs.join("baremetal-previous.log"), lines(500)).unwrap();
        std::fs::write(logs.join("state.txt"), b"boot 1\n").unwrap();
        for i in 0..4u64 {
            let name = format!("metrickit-diagnostics-{i:016x}.json");
            std::fs::write(logs.join(name), data(i, 150_000)).unwrap();
        }
        std::fs::write(logs.join("metrickit-metrics-0000000000000009.json"), b"{}").unwrap();
        let taken = |pc: &Pc| std::mem::take(&mut *pc.uploads.lock().unwrap());
        let report = |n: &str| n.starts_with("logs/metrickit-");
        let mut link = pc.link();
        let mut sent = Pushed::default().with_round(Duration::ZERO);
        let mut got: HashMap<String, usize> = HashMap::new();
        let mut rounds = 0;
        loop {
            link.push_reports(&root, "b", "1", &mut sent).unwrap();
            let round = taken(&pc);
            if round.is_empty() {
                break;
            }
            rounds += 1;
            // This run's log (or its tail) opens every round it has something to send in.
            if got.get("logs/baremetal.log").copied().unwrap_or(0) < 280_000 {
                assert!(round[0].0.starts_with("logs/baremetal.log"), "{round:?}");
            }
            // At most one piece of the reports a round, and after everything else.
            let at: Vec<usize> = (0..round.len()).filter(|&i| report(&round[i].0)).collect();
            assert!(at.len() <= 1, "{round:?}");
            if let Some(&i) = at.first() {
                assert_eq!(i, round.len() - 1, "{round:?}");
            }
            for (name, o, n) in round {
                if !name.ends_with(".tail") {
                    let have = got.entry(name).or_default();
                    assert_eq!(*have as u64, o);
                    *have += n;
                }
            }
            assert!(rounds < 100);
        }
        for i in 0..4u64 {
            assert_eq!(
                got[&format!("logs/metrickit-diagnostics-{i:016x}.json")],
                150_000
            );
        }
        assert_eq!(got["logs/metrickit-metrics-0000000000000009.json"], 2);
        assert_eq!(got["logs/baremetal.log"], 280_000);
        // New lines go out at once, before anything else.
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(logs.join("baremetal.log"))
            .unwrap();
        f.write_all(b"new line\n").unwrap();
        drop(f);
        link.push_reports(&root, "b", "1", &mut sent).unwrap();
        assert_eq!(taken(&pc), [("logs/baremetal.log".to_owned(), 280_000, 9)]);
        // The next launch sends its logs but no report again, except one that changed.
        std::fs::write(logs.join("metrickit-metrics-0000000000000009.json"), b"{ }").unwrap();
        let mut again = Pushed::default().with_round(Duration::ZERO);
        let mut reports = Vec::new();
        for _ in 0..4 {
            link.push_reports(&root, "b", "2", &mut again).unwrap();
            reports.extend(taken(&pc).into_iter().filter(|u| report(&u.0)));
        }
        assert_eq!(
            reports,
            [(
                "logs/metrickit-metrics-0000000000000009.json".to_owned(),
                0,
                3
            )]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_miss_note_the_pc_has_goes_once_its_library_is_here() {
        let pc = pc(Vec::new(), 0);
        let root = folder("miss-notes");
        let missing = root.join("library-cache").join("missing");
        std::fs::create_dir_all(&missing).unwrap();
        let (fetched, waiting) = ("a".repeat(64), "b".repeat(64));
        for key in [&fetched, &waiting] {
            std::fs::write(missing.join(format!("{key}.txt")), b"v1 dual=0 mesh=0\n").unwrap();
            std::fs::write(missing.join(format!("{key}.dxil")), b"DXBC").unwrap();
        }
        std::fs::write(root.join("library-cache").join(&fetched), b"library").unwrap();
        let notes = || {
            let mut names: Vec<String> = std::fs::read_dir(&missing)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };
        let mut link = pc.link();
        let mut sent = Pushed::default().with_round(Duration::ZERO);
        link.push_reports(&root, "b", "1", &mut sent).unwrap();
        // All four go to the PC; the fetched key's notes then go, the waiting key's stay.
        let mut up: Vec<String> = std::mem::take(&mut *pc.uploads.lock().unwrap())
            .into_iter()
            .map(|u| u.0)
            .filter(|n| n.starts_with("library-cache/"))
            .collect();
        up.sort();
        assert_eq!(up.len(), 4, "{up:?}");
        assert_eq!(
            notes(),
            [format!("{waiting}.dxil"), format!("{waiting}.txt")]
        );
        // Its library arrives: the next round sends nothing again and removes its notes too.
        std::fs::write(root.join("library-cache").join(&waiting), b"library").unwrap();
        link.push_reports(&root, "b", "1", &mut sent).unwrap();
        let again = std::mem::take(&mut *pc.uploads.lock().unwrap());
        assert!(
            again.iter().all(|u| !u.0.starts_with("library-cache/")),
            "{again:?}"
        );
        assert!(notes().is_empty(), "{:?}", notes());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_pull_fetches_only_this_builds_translations() {
        let own = "aaaa1111aaaa1111";
        let files: Vec<(String, Vec<u8>)> = [
            "bootpack/a.gpk.done",
            "library-cache/x.metallib",
            "translations/aaaa1111aaaa1111/ab/0000000000000000000000000000000000000000000000000000000000000",
            "translations/aaaa1111aaaa1111/cd/1111111111111111111111111111111111111111111111111111111111111",
            "translations/aaaa1111aaaa1111x/ab/2222",
            "translations/bbbb2222bbbb2222/ab/3333333333333333333333333333333333333333333333333333333333333",
            "translations/top-level-file",
            "zz/last.txt",
        ]
        .iter()
        .enumerate()
        .map(|(i, p)| (p.to_string(), data(i as u64 + 50, 1000 + i * 37)))
        .collect();
        let pc = pc(files, 0);
        let fetched = |root: &Path| -> Vec<String> {
            pc.files
                .iter()
                .filter(|(p, _)| root.join(p).is_file())
                .map(|(p, _)| p.clone())
                .collect()
        };
        // No build set: nothing under translations/.
        let root = folder("translations-none");
        let mut pulled = Pulled::default();
        pc.link().pull(&root, 2, &mut pulled, &mut |_| {}).unwrap();
        assert_eq!(
            fetched(&root),
            [
                "bootpack/a.gpk.done",
                "library-cache/x.metallib",
                "zz/last.txt"
            ]
        );
        assert_eq!((pulled.files, pulled.fetched), (3, 3));
        // This build's folder only, every file whole (the lines skipped keep the others' numbers).
        let mut link = pc.link();
        link.set_translations(Some(own));
        let mut pulled = Pulled::default();
        link.pull(&root, 2, &mut pulled, &mut |_| {}).unwrap();
        assert_eq!(
            fetched(&root),
            [
                "bootpack/a.gpk.done",
                "library-cache/x.metallib",
                "translations/aaaa1111aaaa1111/ab/0000000000000000000000000000000000000000000000000000000000000",
                "translations/aaaa1111aaaa1111/cd/1111111111111111111111111111111111111111111111111111111111111",
                "zz/last.txt",
            ]
        );
        assert_eq!((pulled.files, pulled.fetched), (5, 2));
        for (path, data) in &pc.files {
            if root.join(path).is_file() {
                assert_eq!(std::fs::read(root.join(path)).unwrap(), *data, "{path}");
            }
        }
        // A name that is not one folder is no build.
        for bad in ["", "..", "a/b", "/abs"] {
            let mut link = pc.link();
            link.set_translations(Some(bad));
            assert!(!link.wanted("translations/a/b/c"), "{bad:?}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_manifest_larger_than_a_piece_is_taken() {
        let pc = pc(
            vec![
                ("a.txt".into(), data(1, 100)),
                ("zz/b.txt".into(), data(2, 200)),
            ],
            0,
        );
        // 13 MB, as the PC's list with the translation map was; more than two pieces.
        pc.pad.store(13 << 20, SeqCst);
        let root = folder("big-manifest");
        let mut pulled = Pulled::default();
        pc.link().pull(&root, 2, &mut pulled, &mut |_| {}).unwrap();
        same(&root, &pc);
        assert_eq!((pulled.files, pulled.fetched), (2, 2));
        // Past the most a manifest may be: refused, as before for every answer.
        pc.pad.store(MANIFEST_MOST as u64 + (1 << 20), SeqCst);
        let e = pc.link().request("GET", "/v1/manifest", None).unwrap_err();
        assert!(e.contains("larger than any"), "{e}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_large_file_goes_on_after_a_relaunch_and_gets_its_hash() {
        let pc = pc(Vec::new(), 0);
        let root = folder("resume-big");
        let logs = root.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let trace = logs.join("pool-1.bmpt");
        std::fs::write(&trace, data(7, 300_000)).unwrap();
        let stored = |key: &str| pc.stored.lock().unwrap().get(key).cloned();
        let launch = || {
            Pushed::default()
                .with_round(Duration::ZERO)
                .with_resume(100_000, Duration::ZERO)
        };
        let mut link = pc.link();
        // Launch 1 sends two pieces, then the run is killed while the trace grows.
        let mut first = launch();
        for _ in 0..2 {
            link.push_reports(&root, "b", "1", &mut first).unwrap();
        }
        assert_eq!(stored("1/logs/pool-1.bmpt").unwrap().len(), 2 * UP_PIECE);
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&trace)
            .unwrap();
        f.write_all(&data(8, 50_000)).unwrap();
        drop(f);
        // Launch 2 goes on in launch 1's folder, from where it stopped, to the end.
        let mut second = launch();
        for _ in 0..20 {
            link.push_reports(&root, "b", "2", &mut second).unwrap();
        }
        let whole = std::fs::read(&trace).unwrap();
        assert_eq!(stored("1/logs/pool-1.bmpt").unwrap(), whole);
        assert_eq!(
            stored("2/logs/pool-1.bmpt"),
            None,
            "not again in launch 2's folder"
        );
        let sum = format!("sha256 {}  size {}\n", hex(&sha256(&[&whole])), whole.len());
        assert_eq!(stored("1/logs/pool-1.bmpt.sha256").unwrap(), sum.as_bytes());
        // Launch 2 picked up exactly where launch 1 stopped: no piece of the start went twice.
        let firsts = pc
            .uploads
            .lock()
            .unwrap()
            .iter()
            .filter(|u| u.0 == "logs/pool-1.bmpt" && u.1 == 0)
            .count();
        assert_eq!(firsts, 1);
        // A file of that name whose bytes differ goes again, whole, in the new launch's folder.
        std::fs::write(&trace, data(9, 400_000)).unwrap();
        let mut third = launch();
        for _ in 0..20 {
            link.push_reports(&root, "b", "3", &mut third).unwrap();
        }
        let whole = std::fs::read(&trace).unwrap();
        assert_eq!(stored("3/logs/pool-1.bmpt").unwrap(), whole);
        // A small file is not tracked across launches.
        let records = std::fs::read_to_string(root.join(UPLOADS)).unwrap();
        assert_eq!(records.lines().count(), 1, "{records}");
        assert!(records.ends_with("\tlogs/pool-1.bmpt\n"), "{records}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Runs the lane until a call sends nothing more (a test's whole upload).
    fn lane_until_done(link: &mut Link, root: &Path, run: &str, lane: &mut Lane) {
        for _ in 0..200 {
            if link.push_big(root, "b", run, lane).unwrap().1 == 0 {
                return;
            }
        }
        panic!("the lane did not finish");
    }

    #[test]
    fn the_lane_sends_a_big_file_on_several_connections_and_the_log_goes_alone() {
        let pc = pc(Vec::new(), 0);
        let root = folder("lane");
        let logs = root.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let trace = logs.join("pool-1.bmpt");
        std::fs::write(&trace, data(11, (3 << 20) + 123)).unwrap();
        std::fs::write(logs.join("baremetal.log"), b"a line\n").unwrap();
        let stored = |key: &str| pc.stored.lock().unwrap().get(key).cloned();
        // The log uploader in lane mode sends the log and leaves the trace alone.
        let mut pushed = Pushed::default()
            .with_round(Duration::ZERO)
            .with_resume(1 << 20, Duration::ZERO)
            .with_lane();
        let mut link = pc.link();
        link.push_reports(&root, "b", "1", &mut pushed).unwrap();
        assert_eq!(stored("1/logs/baremetal.log").unwrap(), b"a line\n");
        assert_eq!(stored("1/logs/pool-1.bmpt"), None);
        // The lane sends it, pieces several at once, and its hash.
        let mut lane = Lane::default()
            .with(4, 64 << 10, Duration::from_secs(5))
            .with_resume(1 << 20, Duration::ZERO)
            .with_settle(Duration::ZERO);
        lane_until_done(&mut link, &root, "1", &mut lane);
        let whole = std::fs::read(&trace).unwrap();
        assert_eq!(stored("1/logs/pool-1.bmpt").unwrap(), whole);
        let sum = format!("sha256 {}  size {}\n", hex(&sha256(&[&whole])), whole.len());
        assert_eq!(stored("1/logs/pool-1.bmpt.sha256").unwrap(), sum.as_bytes());
        assert!(
            pc.most_in_flight.load(SeqCst) > 1,
            "pieces went one at a time"
        );
        // A relaunch with the trace grown: it goes on in launch 1's folder, from where it was.
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&trace)
            .unwrap();
        f.write_all(&data(12, 700_000)).unwrap();
        drop(f);
        let before = pc.uploads.lock().unwrap().len();
        let mut again = Lane::default()
            .with(4, 64 << 10, Duration::from_secs(5))
            .with_resume(1 << 20, Duration::ZERO)
            .with_settle(Duration::ZERO);
        lane_until_done(&mut link, &root, "2", &mut again);
        let whole = std::fs::read(&trace).unwrap();
        assert_eq!(stored("1/logs/pool-1.bmpt").unwrap(), whole);
        assert_eq!(stored("2/logs/pool-1.bmpt"), None);
        let resent = pc.uploads.lock().unwrap()[before..]
            .iter()
            .filter(|u| u.0 == "logs/pool-1.bmpt" && u.1 < ((3 << 20) + 123) as u64)
            .count();
        assert_eq!(resent, 0, "nothing of what the PC had went again");
        let sum = format!("sha256 {}  size {}\n", hex(&sha256(&[&whole])), whole.len());
        assert_eq!(stored("1/logs/pool-1.bmpt.sha256").unwrap(), sum.as_bytes());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pipeline_archives_are_known_by_their_names() {
        let ok = "library-cache/pipelines-0a1b2c3d-1766200000-412-7.metalarchive";
        assert_eq!(archive_secs(ok), Some(1_766_200_000));
        assert!(is_pipeline_archive(
            "library-cache/pipelines-0a1b2c3d-1-2-3-4.metalarchive"
        ));
        for bad in [
            "library-cache/pipelines-0a1b2c3d.metalarchive",
            "library-cache/pipelines-0a1b2c3d-1-2.metalarchive",
            "library-cache/pipelines-0a1b2c3d-1-2-3-4-5.metalarchive",
            "library-cache/pipelines-0a1b2c3-1-2-3.metalarchive",
            "library-cache/pipelines-0a1b2c3x-1-2-3.metalarchive",
            "library-cache/pipelines-0a1b2c3d-1-2-x.metalarchive",
            "library-cache/once-0a1b2c3d-1-2-3.metalarchive",
            "library-cache/sub/pipelines-0a1b2c3d-1-2-3.metalarchive",
            "logs/pipelines-0a1b2c3d-1-2-3.metalarchive",
            "library-cache/pipelines-0a1b2c3d-1-2-3.metalarchive.part",
        ] {
            assert!(!is_pipeline_archive(bad), "{bad}");
        }
    }

    #[test]
    fn pipeline_archives_come_from_the_pc_dated_and_only_the_phones_own_go_up() {
        let name = |run: u64| format!("library-cache/pipelines-0a1b2c3d-{run}-9-0.metalarchive");
        let (pulled_big, pulled_small, mine, both) =
            (name(1000), name(1001), name(2000), name(3000));
        let pc = pc(
            vec![
                (pulled_big.clone(), data(1, (2 << 20) + 5)),
                (pulled_small.clone(), data(2, 900)),
                (both.clone(), data(3, 4000)),
            ],
            0,
        );
        let root = folder("archives");
        std::fs::create_dir_all(root.join(ARCHIVE_DIR)).unwrap();
        // One the phone wrote and the PC lacks, one it wrote that the PC lists otherwise.
        std::fs::write(root.join(&mine), data(4, 3000)).unwrap();
        std::fs::write(root.join(&both), data(5, 5000)).unwrap();
        let mut pulled = Pulled::default();
        pc.link().pull(&root, 4, &mut pulled, &mut |_| {}).unwrap();
        assert_eq!(pulled.fetched, 2, "the phone's own archive is not replaced");
        assert_eq!(std::fs::read(root.join(&both)).unwrap(), data(5, 5000));
        for (n, secs) in [(&pulled_big, 1000), (&pulled_small, 1001)] {
            let at = std::fs::metadata(root.join(n)).unwrap().modified().unwrap();
            assert_eq!(at, std::time::UNIX_EPOCH + Duration::from_secs(secs), "{n}");
        }
        let list = std::fs::read_to_string(root.join(ARCHIVES_PULLED)).unwrap();
        assert_eq!(list, format!("{pulled_big}\n{pulled_small}\n"));
        // The lane sends the phone's two, whatever their size, and none of those pulled.
        let mut link = pc.link();
        let mut lane = Lane::default()
            .with(2, 64 << 10, Duration::from_secs(5))
            .with_resume(1 << 20, Duration::ZERO)
            .with_settle(Duration::ZERO);
        lane_until_done(&mut link, &root, "1", &mut lane);
        let stored = |key: &str| pc.stored.lock().unwrap().get(key).cloned();
        assert_eq!(stored(&format!("1/{mine}")).unwrap(), data(4, 3000));
        assert_eq!(stored(&format!("1/{both}")).unwrap(), data(5, 5000));
        assert!(stored(&format!("1/{mine}.sha256")).is_some());
        assert_eq!(stored(&format!("1/{pulled_big}")), None);
        assert_eq!(stored(&format!("1/{pulled_small}")), None);
        // A file the loader deleted leaves the list at the next pull that brings one.
        std::fs::remove_file(root.join(&pulled_small)).unwrap();
        std::fs::write(root.join(name(4000)), b"x").unwrap();
        settle_pulled_archives(&root, &[name(4000)]);
        let list = std::fs::read_to_string(root.join(ARCHIVES_PULLED)).unwrap();
        assert_eq!(list, format!("{pulled_big}\n{}\n", name(4000)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_lane_goes_one_piece_at_a_time_to_an_old_server_and_restarts_a_lost_file() {
        let pc = pc(Vec::new(), 0);
        pc.no_gaps.store(true, SeqCst);
        let root = folder("lane-old");
        let logs = root.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let trace = logs.join("pool-2.bmpt");
        std::fs::write(&trace, data(13, (2 << 20) + 77)).unwrap();
        let stored = |key: &str| pc.stored.lock().unwrap().get(key).cloned();
        let mut link = pc.link();
        let mut lane = Lane::default()
            .with(4, 64 << 10, Duration::from_secs(5))
            .with_resume(1 << 20, Duration::ZERO)
            .with_settle(Duration::ZERO);
        lane_until_done(&mut link, &root, "1", &mut lane);
        let whole = std::fs::read(&trace).unwrap();
        assert_eq!(stored("1/logs/pool-2.bmpt").unwrap(), whole);
        // The PC loses its copy (its folder was cleared); the trace grows: whole again, from 0.
        pc.stored.lock().unwrap().clear();
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&trace)
            .unwrap();
        f.write_all(&data(14, 300_000)).unwrap();
        drop(f);
        lane_until_done(&mut link, &root, "1", &mut lane);
        let whole = std::fs::read(&trace).unwrap();
        assert_eq!(stored("1/logs/pool-2.bmpt").unwrap(), whole);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pieces_past_the_prefix_join_it_when_the_gap_fills() {
        let mut ahead = vec![(300, 400), (100, 200), (500, 600)];
        assert_eq!(advance(0, &mut ahead), 0);
        assert_eq!(ahead, [(100, 200), (300, 400), (500, 600)]);
        assert_eq!(advance(100, &mut ahead), 200);
        assert_eq!(ahead, [(300, 400), (500, 600)]);
        assert_eq!(advance(300, &mut ahead), 400);
        assert_eq!(advance(500, &mut ahead), 600);
        assert!(ahead.is_empty());
    }

    #[test]
    fn the_lane_sends_only_lengths_that_have_stood_a_while() {
        let pc = pc(Vec::new(), 0);
        let root = folder("lane-settle");
        let logs = root.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let trace = logs.join("pool-3.bmpt");
        std::fs::write(&trace, data(15, 2 << 20)).unwrap();
        let stored = |key: &str| pc.stored.lock().unwrap().get(key).map(Vec::len);
        let mut link = pc.link();
        let settle = Duration::from_millis(400);
        let mut lane = Lane::default()
            .with(4, 64 << 10, Duration::from_secs(5))
            .with_resume(1 << 20, Duration::ZERO)
            .with_settle(settle);
        // Just seen: nothing goes yet.
        assert_eq!(link.push_big(&root, "b", "1", &mut lane).unwrap().1, 0);
        assert_eq!(stored("1/logs/pool-3.bmpt"), None);
        std::thread::sleep(settle);
        link.push_big(&root, "b", "1", &mut lane).unwrap();
        assert_eq!(stored("1/logs/pool-3.bmpt"), Some(2 << 20));
        // Grown: the new bytes wait their turn, the old ones are on the PC.
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&trace)
            .unwrap();
        f.write_all(&data(16, 300_000)).unwrap();
        drop(f);
        assert_eq!(link.push_big(&root, "b", "1", &mut lane).unwrap().1, 0);
        std::thread::sleep(settle);
        link.push_big(&root, "b", "1", &mut lane).unwrap();
        let whole = std::fs::read(&trace).unwrap();
        assert_eq!(pc.stored.lock().unwrap()["1/logs/pool-3.bmpt"], whole);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_bursts_first_piece_keeps_the_pieces_past_it_on_the_pc() {
        let pc = pc(Vec::new(), 0);
        let root = folder("lane-first");
        let logs = root.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let trace = logs.join("pool-4.bmpt");
        let whole = data(17, 3 << 16);
        std::fs::write(&trace, &whole).unwrap();
        // The PC has [0, 64K) and [128K, 192K): the middle piece did not go in the last burst.
        let mut on_pc = whole.clone();
        on_pc[1 << 16..2 << 16].fill(0);
        pc.stored
            .lock()
            .unwrap()
            .insert("1/logs/pool-4.bmpt".into(), on_pc);
        let mut ahead = vec![(2 << 16, 3 << 16)];
        let mut lane = Lane::default().with(2, 64 << 10, Duration::from_secs(5));
        let mut link = pc.link();
        let to = link
            .burst(
                "b",
                "1",
                "logs/pool-4.bmpt",
                &trace,
                1 << 16,
                3 << 16,
                &mut ahead,
                &mut lane,
            )
            .unwrap();
        assert_eq!(to, 3 << 16);
        assert_eq!(pc.stored.lock().unwrap()["1/logs/pool-4.bmpt"], whole);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_hash_the_pc_refuses_sends_the_file_again_from_its_start() {
        let pc = pc(Vec::new(), 0);
        pc.refuse_hashes.store(1, SeqCst);
        let root = folder("lane-hash");
        let logs = root.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let trace = logs.join("pool-5.bmpt");
        std::fs::write(&trace, data(18, (2 << 20) + 5)).unwrap();
        let mut link = pc.link();
        let mut lane = Lane::default()
            .with(4, 64 << 10, Duration::from_secs(5))
            .with_resume(1 << 20, Duration::ZERO)
            .with_settle(Duration::ZERO);
        lane_until_done(&mut link, &root, "1", &mut lane);
        let whole = std::fs::read(&trace).unwrap();
        let stored = pc.stored.lock().unwrap().clone();
        assert_eq!(stored["1/logs/pool-5.bmpt"], whole);
        let sum = format!("sha256 {}  size {}\n", hex(&sha256(&[&whole])), whole.len());
        assert_eq!(stored["1/logs/pool-5.bmpt.sha256"], sum.as_bytes());
        let starts = pc
            .uploads
            .lock()
            .unwrap()
            .iter()
            .filter(|u| u.0 == "logs/pool-5.bmpt" && u.1 == 0)
            .count();
        assert_eq!(starts, 2, "sent again from 0 after the PC refused its hash");
        let notes = lane.notes();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(
            notes[0].starts_with("upload: hash mismatch: the PC's copy of logs/pool-5.bmpt"),
            "{notes:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_unchanged_list_is_not_fetched_again_and_the_files_are_still_checked() {
        let files: Vec<(String, Vec<u8>)> = (0..6u64)
            .map(|i| (format!("cache/{i}.lib"), data(i + 70, 3000 + i as usize)))
            .collect();
        let pc = pc(files, 0);
        let root = folder("since");
        let mut lines = Vec::new();
        pc.link()
            .pull(&root, 2, &mut Pulled::default(), &mut |l| {
                lines.push(l.to_owned())
            })
            .unwrap();
        same(&root, &pc);
        assert_eq!((pc.lists.load(SeqCst), pc.full_lists.load(SeqCst)), (1, 1));
        assert!(
            lines.iter().any(|l| l.contains("the PC's list:")),
            "{lines:#?}"
        );
        // Again: the PC says it is unchanged; a file gone from the phone still comes back.
        std::fs::remove_file(root.join("cache/3.lib")).unwrap();
        let mut lines = Vec::new();
        let mut pulled = Pulled::default();
        pc.link()
            .pull(&root, 2, &mut pulled, &mut |l| lines.push(l.to_owned()))
            .unwrap();
        assert_eq!((pc.lists.load(SeqCst), pc.full_lists.load(SeqCst)), (2, 1));
        assert!(
            lines
                .iter()
                .any(|l| l.contains("the PC's list is unchanged")),
            "{lines:#?}"
        );
        assert_eq!((pulled.files, pulled.fetched), (6, 1));
        same(&root, &pc);
        // A kept list the PC no longer has: the whole list comes, and is kept.
        std::fs::write(root.join(MANIFEST_KEPT), "# manifest v1 older\n").unwrap();
        pc.link()
            .pull(&root, 2, &mut Pulled::default(), &mut |_| {})
            .unwrap();
        assert_eq!(pc.full_lists.load(SeqCst), 2);
        assert!(
            std::fs::read_to_string(root.join(MANIFEST_KEPT))
                .unwrap()
                .starts_with("# manifest v1 test")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_long_list_comes_in_parts_and_an_old_pc_sends_it_whole() {
        // Some 600 KB of list: three pieces of 256 KiB.
        let files: Vec<(String, Vec<u8>)> = (0..4000u64)
            .map(|i| (format!("cache/{i:0>100}.lib"), data(i + 90, 20)))
            .collect();
        let pc = pc(files, 0);
        let root = folder("parts");
        let mut lines = Vec::new();
        pc.link()
            .pull(&root, 4, &mut Pulled::default(), &mut |l| {
                lines.push(l.to_owned())
            })
            .unwrap();
        same(&root, &pc);
        assert_eq!(pc.list_parts.load(SeqCst), 3);
        assert!(
            lines
                .iter()
                .any(|l| l.contains("in parts, several at once")),
            "{lines:#?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("sync: checked 4000 files here in")),
            "{lines:#?}"
        );
        // A PC without parts: the list whole, the same files.
        pc.no_parts.store(true, SeqCst);
        std::fs::remove_file(root.join(MANIFEST_KEPT)).unwrap();
        let mut pulled = Pulled::default();
        pc.link().pull(&root, 4, &mut pulled, &mut |_| {}).unwrap();
        assert_eq!(pc.list_parts.load(SeqCst), 3, "no parts asked of an old PC");
        assert_eq!((pulled.files, pulled.fetched), (4000, 0));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_translations_pass_checks_only_the_translations() {
        let files: Vec<(String, Vec<u8>)> = vec![
            ("cache/a.lib".into(), data(1, 100)),
            ("translations/b1/ab/cd".into(), data(2, 100)),
            ("translations/b2/ab/cd".into(), data(3, 100)),
        ];
        let pc = pc(files, 0);
        let root = folder("tronly");
        let mut link = pc.link();
        link.set_translations(Some("b1"));
        link.set_translations_only(true);
        let mut pulled = Pulled::default();
        link.pull(&root, 2, &mut pulled, &mut |_| {}).unwrap();
        assert_eq!((pulled.files, pulled.fetched), (1, 1));
        assert!(root.join("translations/b1/ab/cd").is_file());
        assert!(!root.join("cache/a.lib").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_settings_file_comes_alone_and_an_unknown_one_is_none() {
        let pc = pc(Vec::new(), 0);
        let mut link = pc.link();
        assert_eq!(
            link.named("baremetal.env").unwrap().as_deref(),
            Some(&b"BAREMETAL_A=1\n"[..])
        );
        assert_eq!(link.named("nothing.txt").unwrap(), None);
    }

    #[test]
    fn a_trace_and_a_dump_the_pc_verified_are_removed_and_one_still_written_stays() {
        let pc = pc(Vec::new(), 0);
        let root = folder("lane-remove");
        let logs = root.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let (trace, dump, live) = (
            logs.join("pool-7.bmpt"),
            logs.join("present_1200.ppm"),
            logs.join("pool-8.bmpt"),
        );
        std::fs::write(&trace, data(21, (2 << 20) + 9)).unwrap();
        // A dump is small: it goes by the lane all the same, and is checked by hash.
        std::fs::write(&dump, data(22, 70_000)).unwrap();
        std::fs::write(logs.join("baremetal.log"), b"a line\n").unwrap();
        let (whole, whole_dump) = (
            std::fs::read(&trace).unwrap(),
            std::fs::read(&dump).unwrap(),
        );
        // "Before this launch": the two files above. The third is written after that time.
        std::thread::sleep(Duration::from_millis(1100));
        let started = std::time::SystemTime::now();
        std::thread::sleep(Duration::from_millis(1100));
        std::fs::write(&live, data(23, (1 << 20) + 1)).unwrap();
        let mut link = pc.link();
        let mut lane = Lane::default()
            .with(4, 64 << 10, Duration::from_secs(5))
            .with_resume(1 << 20, Duration::ZERO)
            .with_settle(Duration::ZERO)
            .remove_verified(started);
        lane_until_done(&mut link, &root, "1", &mut lane);
        let stored = pc.stored.lock().unwrap().clone();
        assert_eq!(stored["1/logs/pool-7.bmpt"], whole);
        assert_eq!(stored["1/logs/present_1200.ppm"], whole_dump);
        assert!(
            stored.contains_key("1/logs/pool-7.bmpt.sha256")
                && stored.contains_key("1/logs/present_1200.ppm.sha256")
        );
        assert!(
            !trace.exists() && !dump.exists(),
            "verified on the PC: removed here"
        );
        // Written in this launch: on the PC and verified, and still here.
        assert!(stored.contains_key("1/logs/pool-8.bmpt.sha256"));
        assert!(live.is_file());
        assert!(logs.join("baremetal.log").is_file());
        let notes = lane.notes();
        assert_eq!(
            notes
                .iter()
                .filter(|n| n.contains("removed from the phone"))
                .count(),
            2,
            "{notes:#?}"
        );
        // The records: the removed files' are gone, the kept file's says verified.
        let verified = verified_uploads(&root);
        assert_eq!(verified.len(), 1, "{verified:?}");
        assert_eq!(verified["logs/pool-8.bmpt"], (1 << 20) + 1);
        // The next launch (a later start time) removes it without sending it again.
        let uploads = pc.uploads.lock().unwrap().len();
        let mut lane = Lane::default()
            .with(4, 64 << 10, Duration::from_secs(5))
            .with_resume(1 << 20, Duration::ZERO)
            .with_settle(Duration::ZERO)
            .remove_verified(std::time::SystemTime::now() + Duration::from_secs(5));
        lane_until_done(&mut pc.link(), &root, "2", &mut lane);
        assert!(!live.exists());
        assert_eq!(
            pc.uploads.lock().unwrap().len(),
            uploads,
            "nothing was sent again"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_file_the_pc_refused_by_its_hash_is_not_removed() {
        let pc = pc(Vec::new(), 0);
        // Every hash is refused: the PC's copy never matches.
        pc.refuse_hashes.store(1000, SeqCst);
        let root = folder("lane-keep");
        let logs = root.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let trace = logs.join("pool-9.bmpt");
        std::fs::write(&trace, data(24, (1 << 20) + 3)).unwrap();
        let mut lane = Lane::default()
            .with(2, 256 << 10, Duration::from_secs(5))
            .with_resume(1 << 20, Duration::ZERO)
            .with_settle(Duration::ZERO)
            .remove_verified(std::time::SystemTime::now() + Duration::from_secs(60));
        let mut link = pc.link();
        for _ in 0..6 {
            let _ = link.push_big(&root, "b", "1", &mut lane);
        }
        assert!(trace.is_file(), "never verified: never removed");
        assert!(verified_uploads(&root).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_kept_list_gives_its_paths() {
        let pc = pc(
            vec![
                ("cache/a.lib".into(), data(1, 10)),
                ("translations/b1/ab/cd".into(), data(2, 10)),
            ],
            0,
        );
        let root = folder("kept-paths");
        assert_eq!(kept_paths(&root), None);
        let mut link = pc.link();
        link.set_translations(Some("b1"));
        link.pull(&root, 2, &mut Pulled::default(), &mut |_| {})
            .unwrap();
        let paths = kept_paths(&root).unwrap();
        assert!(
            paths.contains("cache/a.lib") && paths.contains("translations/b1/ab/cd"),
            "{paths:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_titles_crash_logs_go_once_each_and_its_dump_never() {
        let pc = pc(Vec::new(), 0);
        let root = folder("crash-logs");
        let temp = root.join("baremetal/data/7952987A/temp");
        std::fs::create_dir_all(&temp).unwrap();
        std::fs::create_dir_all(root.join("baremetal/data/7952987A/storage")).unwrap();
        std::fs::create_dir_all(root.join("logs")).unwrap();
        std::fs::write(root.join("logs/baremetal.log"), b"a line\n").unwrap();
        std::fs::write(
            temp.join("game-20261216-224537-742.crash.log"),
            data(31, 2659),
        )
        .unwrap();
        std::fs::write(
            temp.join("game-20261217-094501-118.crash.log"),
            data(32, 2700),
        )
        .unwrap();
        std::fs::write(temp.join("game-20261217-100000-119.crash.log"), b"").unwrap();
        std::fs::write(
            temp.join("00000000-0000-0000-0000-000000000000.dmp"),
            data(33, 300_000),
        )
        .unwrap();
        std::fs::write(temp.join("telemetrycache.dat"), data(34, 4096)).unwrap();
        std::fs::write(
            root.join("baremetal/data/7952987A/storage/save.crash.log"),
            b"not one",
        )
        .unwrap();
        let mut link = pc.link();
        let mut pushed = Pushed::default().with_round(Duration::ZERO);
        for _ in 0..4 {
            link.push_reports(&root, "b", "1", &mut pushed).unwrap();
        }
        let stored = pc.stored.lock().unwrap().clone();
        let prefix = "1/baremetal/data/7952987A/temp/";
        assert_eq!(
            stored[&format!("{prefix}game-20261216-224537-742.crash.log")],
            data(31, 2659)
        );
        assert_eq!(
            stored[&format!("{prefix}game-20261217-094501-118.crash.log")],
            data(32, 2700)
        );
        let of_temp: Vec<&String> = stored
            .keys()
            .filter(|k| k.contains("baremetal/data"))
            .collect();
        assert_eq!(
            of_temp.len(),
            2,
            "the two crash logs and nothing else of the title's: {of_temp:?}"
        );
        // Sent once, ever: the list says so by name and length (the empty one too, with nothing sent).
        let done = pushed_once(&root);
        assert!(
            done.contains("baremetal/data/7952987A/temp/game-20261216-224537-742.crash.log 2659"),
            "{done:?}"
        );
        assert!(
            done.contains("baremetal/data/7952987A/temp/game-20261217-100000-119.crash.log 0"),
            "{done:?}"
        );
        let sent = pc
            .uploads
            .lock()
            .unwrap()
            .iter()
            .filter(|u| u.0.contains("crash.log"))
            .count();
        // The next launch sends none of them again.
        let mut pushed = Pushed::default().with_round(Duration::ZERO);
        pc.link()
            .push_reports(&root, "b", "2", &mut pushed)
            .unwrap();
        assert_eq!(
            pc.uploads
                .lock()
                .unwrap()
                .iter()
                .filter(|u| u.0.contains("crash.log"))
                .count(),
            sent
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
