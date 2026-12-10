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
pub const DEFAULT_PORT: u16 = 8765;
const CONNECT: Duration = Duration::from_secs(5);
const IO: Duration = Duration::from_secs(60);
/// Files up to this size travel several to a request (a shader library cache is thousands of
/// small files, and a request costs a round trip on a slow link).
const SMALL: u64 = 1 << 20;
const PACK_FILES: usize = 128;
/// Files of the data root that hold the link's own state.
const INDEX: &str = ".sync-index";
const PUSHED: &str = ".sync-pushed";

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

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256(parts: &[&[u8]]) -> [u8; 32] {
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

/// What a pull did.
#[derive(Debug, Default)]
pub struct Pulled {
    pub files: usize,
    pub fetched: usize,
    pub fetched_bytes: u64,
    /// Paths fetched in this pull (settings among them tell the app to read them again).
    pub changed: Vec<String>,
}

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
        }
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
                        let _ = stream.set_read_timeout(Some(IO));
                        let _ = stream.set_write_timeout(Some(IO));
                        let _ = stream.set_nodelay(true);
                        self.reached = Some(host);
                        return Ok(stream);
                    }
                    Err(e) => why.push(format!("{host} ({addr}): {e}")),
                }
            }
        }
        self.reached = None;
        Err(format!("the PC does not answer: {}", why.join("; ")))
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
        match status {
            200 => {}
            401 => {
                return Err(
                    "the PC refused the app's key (this build and the server have different keys)"
                        .into(),
                );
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
        let result = (|| {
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
            if length > CHUNK * 2 + 1024 {
                return Err("the answer is larger than any this app asks for".to_owned());
            }
            let mut body = answer.split_off(split + 4);
            let have = body.len();
            if have > length {
                return Err("the answer is longer than it says".to_owned());
            }
            body.resize(length, 0);
            stream.read_exact(&mut body[have..]).map_err(io)?;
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

    /// Fetches what `root` lacks of the server's files. `report` gets progress lines; `pulled`
    /// counts what arrived, also when the pull ends in an error (a later pull goes on from there).
    pub fn pull(
        &mut self,
        root: &Path,
        pulled: &mut Pulled,
        report: &mut dyn FnMut(&str),
    ) -> Result<(), String> {
        for attempt in 0..3 {
            let text = self.request("GET", "/v1/manifest", None)?;
            let (id, entries) = parse_manifest(&String::from_utf8_lossy(&text));
            pulled.files = entries.len();
            match self.pull_entries(root, &id, &entries, pulled, report) {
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
        pulled: &mut Pulled,
        report: &mut dyn FnMut(&str),
    ) -> Result<(), String> {
        let mut index = read_index(&root.join(INDEX));
        let total: u64 = entries.iter().map(|e| e.size).sum();
        let mut needed = Vec::new();
        for (i, entry) in entries.iter().enumerate() {
            let target = root.join(&entry.path);
            let on_disk = std::fs::metadata(&target)
                .ok()
                .filter(|m| m.is_file())
                .map(|m| m.len());
            if on_disk == Some(entry.size) {
                if index
                    .get(&entry.path)
                    .is_some_and(|(size, hash)| *size == entry.size && *hash == entry.hash)
                {
                    continue;
                }
                // There from another source (the bundle, an earlier build): keep it if it is the same file.
                if hash_file(&target).is_ok_and(|h| h == entry.hash) {
                    index.insert(entry.path.clone(), (entry.size, entry.hash.clone()));
                    continue;
                }
            }
            needed.push(i);
        }
        let need_bytes: u64 = needed.iter().map(|&i| entries[i].size).sum();
        report(&format!(
            "sync: {} files on the PC ({} MB); {} to fetch ({} MB)",
            entries.len(),
            total >> 20,
            needed.len(),
            need_bytes >> 20
        ));
        let started = Instant::now();
        let mut last_report = Instant::now();
        let mut done = 0u64;
        // Small files first, many to a request.
        let small: Vec<usize> = needed
            .iter()
            .copied()
            .filter(|&i| entries[i].size <= SMALL)
            .collect();
        let mut at = 0;
        while at < small.len() {
            let mut batch = Vec::new();
            let mut bytes = 0u64;
            while at < small.len()
                && batch.len() < PACK_FILES
                && bytes + entries[small[at]].size <= CHUNK as u64
            {
                bytes += entries[small[at]].size;
                batch.push(small[at]);
                at += 1;
            }
            let list: Vec<String> = batch.iter().map(usize::to_string).collect();
            let path = format!("/v1/pack?i={}&m={manifest}", list.join(","));
            let mut tries = 0;
            let answer = loop {
                match self.request("GET", &path, None) {
                    Ok(answer) => break answer,
                    Err(e) if e == "stale" => return Err(e),
                    Err(e) if tries < 4 => {
                        tries += 1;
                        report(&format!("sync: {e}; trying again ({tries})"));
                        std::thread::sleep(Duration::from_secs(2 * tries));
                    }
                    Err(e) => return Err(format!("{e} (the sync resumes where it stopped)")),
                }
            };
            let mut rest = answer.as_slice();
            for &i in &batch {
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
                    std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", entry.path))?;
                }
                std::fs::write(&target, data).map_err(|e| format!("{}: {e}", entry.path))?;
                index.insert(entry.path.clone(), (entry.size, entry.hash.clone()));
                pulled.fetched += 1;
                pulled.fetched_bytes += entry.size;
                pulled.changed.push(entry.path.clone());
                done += entry.size;
            }
            write_index(&root.join(INDEX), &index);
            if last_report.elapsed() >= Duration::from_secs(2) {
                last_report = Instant::now();
                let rate = done as f64 / 1048576.0 / started.elapsed().as_secs_f64().max(0.001);
                report(&format!(
                    "sync: {} of {} MB, {rate:.1} MB/s ({} small files so far)",
                    done >> 20,
                    need_bytes >> 20,
                    pulled.fetched
                ));
            }
        }
        for &i in needed.iter().filter(|&&i| entries[i].size > SMALL) {
            let entry = &entries[i];
            let target = root.join(&entry.path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", entry.path))?;
            }
            let part = PathBuf::from(format!("{}.part", target.display()));
            // Resume a broken download at the last whole piece.
            let have = std::fs::metadata(&part)
                .map_or(0, |m| m.len())
                .min(entry.size);
            let mut offset = have / CHUNK as u64 * CHUNK as u64;
            let mut hasher = Sha256::new();
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .open(&part)
                .map_err(|e| format!("{}: {e}", entry.path))?;
            file.set_len(offset)
                .map_err(|e| format!("{}: {e}", entry.path))?;
            if offset > 0 {
                let mut buf = vec![0u8; 1 << 20];
                let mut left = offset;
                while left > 0 {
                    let n = file
                        .read(&mut buf)
                        .map_err(|e| format!("{}: {e}", entry.path))?;
                    if n == 0 {
                        break;
                    }
                    hasher.update(&buf[..n]);
                    left -= n as u64;
                }
                done += offset;
            }
            while offset < entry.size {
                let want = (entry.size - offset).min(CHUNK as u64);
                let path = format!("/v1/file?i={i}&o={offset}&n={want}&m={manifest}");
                let mut tries = 0;
                let piece = loop {
                    match self.request("GET", &path, None) {
                        Ok(piece) => break piece,
                        Err(e) if e == "stale" => return Err(e),
                        Err(e) if tries < 4 => {
                            tries += 1;
                            report(&format!("sync: {e}; trying again ({tries})"));
                            std::thread::sleep(Duration::from_secs(2 * tries));
                        }
                        Err(e) => {
                            return Err(format!("{e} (the download resumes at the next sync)"));
                        }
                    }
                };
                if piece.len() as u64 != want {
                    return Err(format!(
                        "{}: a piece of {} bytes where {want} were asked",
                        entry.path,
                        piece.len()
                    ));
                }
                file.write_all(&piece)
                    .map_err(|e| format!("{}: {e}", entry.path))?;
                hasher.update(&piece);
                offset += want;
                done += want;
                if last_report.elapsed() >= Duration::from_secs(2) {
                    last_report = Instant::now();
                    let rate = done as f64 / 1048576.0 / started.elapsed().as_secs_f64().max(0.001);
                    report(&format!(
                        "sync: {} of {} MB, {rate:.1} MB/s: {}",
                        done >> 20,
                        need_bytes >> 20,
                        entry.path
                    ));
                }
            }
            drop(file);
            if hex(&hasher.finalize()) != entry.hash {
                let _ = std::fs::remove_file(&part);
                return Err(format!(
                    "{}: the file arrived damaged (hash differs); it will be fetched again",
                    entry.path
                ));
            }
            let _ = std::fs::remove_file(&target);
            std::fs::rename(&part, &target).map_err(|e| format!("{}: {e}", entry.path))?;
            index.insert(entry.path.clone(), (entry.size, entry.hash.clone()));
            write_index(&root.join(INDEX), &index);
            pulled.fetched += 1;
            pulled.fetched_bytes += entry.size;
            pulled.changed.push(entry.path.clone());
        }
        write_index(&root.join(INDEX), &index);
        Ok(())
    }

    /// Sends `[from, end)` of `file` to the PC as `name` of this run. Returns the new offset.
    pub fn push_file(
        &mut self,
        build: &str,
        run: &str,
        name: &str,
        file: &Path,
        from: u64,
    ) -> Result<u64, String> {
        let mut f = std::fs::File::open(file).map_err(|e| format!("{name}: {e}"))?;
        let len = f.metadata().map_err(|e| format!("{name}: {e}"))?.len();
        // A file that shrank (the log was rotated) goes again from its start.
        let mut offset = if from > len { 0 } else { from };
        if offset == len && len > 0 {
            return Ok(offset);
        }
        use std::io::Seek;
        f.seek(std::io::SeekFrom::Start(offset))
            .map_err(|e| format!("{name}: {e}"))?;
        let mut buf = vec![0u8; CHUNK.min((len - offset) as usize).max(1)];
        loop {
            let n = f.read(&mut buf).map_err(|e| format!("{name}: {e}"))?;
            if n == 0 && offset > 0 {
                break;
            }
            let path = format!(
                "/v1/upload?build={build}&run={run}&name={}&o={offset}",
                percent(name)
            );
            self.request("POST", &path, Some(&buf[..n]))?;
            offset += n as u64;
            if n == 0 {
                break;
            }
        }
        Ok(offset)
    }

    /// Sends what a run leaves behind: `logs/` (only what was added since the last push of this
    /// launch), the seeds file, and shader misses not sent before. Returns files and bytes sent.
    pub fn push_reports(
        &mut self,
        root: &Path,
        build: &str,
        run: &str,
        sent: &mut HashMap<String, u64>,
    ) -> Result<(usize, u64), String> {
        let (mut files, mut bytes) = (0usize, 0u64);
        let mut live = Vec::new();
        walk(&root.join("logs"), &mut live);
        let seeds = root.join("runtime-seeds.txt");
        if seeds.is_file() {
            live.push(seeds);
        }
        for path in live {
            let Some(name) = relative(root, &path) else {
                continue;
            };
            if name.ends_with("keys.txt") {
                continue;
            }
            let from = sent.get(&name).copied().unwrap_or(0);
            let to = match self.push_file(build, run, &name, &path, from) {
                // The PC has less of the file than we sent (its folder was cleared, or the server
                // restarted into another one): send it whole.
                Err(e) if e == "stale" => self.push_file(build, run, &name, &path, 0)?,
                other => other?,
            };
            if to != from {
                files += 1;
                bytes += to.saturating_sub(from);
                sent.insert(name, to);
            }
        }
        // Misses are written once and never change: each goes to the PC once, ever.
        let pushed_path = root.join(PUSHED);
        let mut pushed: std::collections::BTreeSet<String> = std::fs::read_to_string(&pushed_path)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        let mut misses = Vec::new();
        walk(&root.join("library-cache").join("missing"), &mut misses);
        misses.sort();
        for path in misses {
            let Some(name) = relative(root, &path) else {
                continue;
            };
            if pushed.contains(&name) {
                continue;
            }
            let to = self.push_file(build, run, &name, &path, 0)?;
            files += 1;
            bytes += to;
            pushed.insert(name);
            if files % 64 == 0 {
                let _ = std::fs::write(
                    &pushed_path,
                    pushed.iter().map(|n| format!("{n}\n")).collect::<String>(),
                );
            }
        }
        let _ = std::fs::write(
            &pushed_path,
            pushed.iter().map(|n| format!("{n}\n")).collect::<String>(),
        );
        Ok((files, bytes))
    }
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
}
