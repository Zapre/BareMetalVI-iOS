//! The program's own window is a page in a browser. This serves it, to this computer only and only to the page
//! itself.
//!
//! Other programs and other pages in a browser can reach a port on 127.0.0.1 too. So every request has to bring the
//! key, which is made anew at every start and stands in the address. It has to name this very address as its host, so
//! that no other name in the network can be led here. And if a browser says that a page of somewhere else sent it,
//! it is refused. What a person presses only comes in with the page's own origin.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use baremetal_json::{Json, object};
use baremetal_setup::hex;

use crate::app::App;
use crate::{lock, system};

/// More connections than a few windows need are not kept. Whoever says nothing goes first.
const MOST: usize = 48;
const LONGEST_HEAD: usize = 16 << 10;
const LONGEST_BODY: usize = 64 << 10;
const PATIENCE: Duration = Duration::from_secs(10);
/// So often a line in the log says how many requests were refused.
const REFUSED: Duration = Duration::from_secs(60);
/// How soon a change shows, while something moves and while nothing does. A window that was closed is noticed as
/// often.
const SOON: Duration = Duration::from_millis(250);
const CALM: Duration = Duration::from_millis(1500);

/// The page may only load what comes from here, and nobody may put it into a page of their own.
const HEADERS: &str = "Cache-Control: no-store\r\n\
    X-Content-Type-Options: nosniff\r\n\
    X-Frame-Options: DENY\r\n\
    Referrer-Policy: no-referrer\r\n\
    Cross-Origin-Resource-Policy: same-origin\r\n\
    Cross-Origin-Opener-Policy: same-origin\r\n\
    Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; \
    img-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\n\
    Connection: close\r\n";

macro_rules! web {
    ($name:literal, $kind:literal) => {
        ($name, $kind, include_bytes!(concat!("../web/", $name)))
    };
}

/// The page, its parts and their kinds.
const FILES: [(&str, &str, &[u8]); 7] = [
    (
        "",
        "text/html; charset=utf-8",
        include_bytes!("../web/index.html"),
    ),
    web!("look.css", "text/css; charset=utf-8"),
    web!("setup.css", "text/css; charset=utf-8"),
    web!("setup.js", "text/javascript; charset=utf-8"),
    web!("icon.svg", "image/svg+xml"),
    web!("fonts/display.woff2", "font/woff2"),
    web!("fonts/text.woff2", "font/woff2"),
];

// Pictures are never in the repository. Whoever packs the program can put some in (build.rs).
include!(concat!(env!("OUT_DIR"), "/pictures.rs"));

pub struct Server {
    app: Arc<App>,
    listener: TcpListener,
    port: u16,
    key: String,
    open: AtomicUsize,
    /// Connections that have not said yet what they want, the oldest first.
    silent: Mutex<VecDeque<(usize, TcpStream)>>,
    /// Requests that were refused and are not in the log yet, and when the last line about them was written.
    refused: Mutex<(u64, Option<Instant>)>,
    /// Windows that show the page now, and when the last one was there.
    windows: AtomicUsize,
    last: Mutex<Instant>,
    /// There was a window at all.
    any: AtomicBool,
}

struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        let mut all = self.headers.iter().filter(|(n, _)| n == name);
        let one = all.next()?;
        // Two of a kind are no browser's work.
        Some(if all.next().is_some() {
            ""
        } else {
            one.1.as_str()
        })
    }
}

impl Server {
    pub fn start(app: Arc<App>) -> io::Result<Arc<Server>> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let server = Arc::new(Server {
            app,
            port: listener.local_addr()?.port(),
            listener,
            key: hex(&system::random()),
            open: AtomicUsize::new(0),
            silent: Mutex::default(),
            refused: Mutex::default(),
            windows: AtomicUsize::new(0),
            last: Mutex::new(Instant::now()),
            any: AtomicBool::new(false),
        });
        let accepting = server.clone();
        std::thread::spawn(move || accepting.accept());
        Ok(server)
    }

    pub fn address(&self) -> String {
        format!("{}/{}/", self.origin(), self.key)
    }

    fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// For how long no window has been open; `None`: there is one.
    pub fn alone_for(&self) -> Option<Duration> {
        (self.windows.load(Relaxed) == 0).then(|| lock(&self.last).elapsed())
    }

    /// Whether a window was ever open.
    pub fn was_seen(&self) -> bool {
        self.any.load(Relaxed)
    }

    fn accept(self: Arc<Server>) {
        for (number, stream) in self.listener.incoming().enumerate() {
            let Ok(stream) = stream else {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            };
            if self.open.load(Relaxed) >= MOST && !self.make_room() {
                continue;
            }
            let Ok(other) = stream.try_clone() else {
                continue;
            };
            lock(&self.silent).push_back((number, other));
            self.open.fetch_add(1, Relaxed);
            let server = self.clone();
            std::thread::spawn(move || {
                // A browser that goes away in the middle is nothing to talk about.
                _ = server.serve(number, stream);
                server.speaks(number);
                server.open.fetch_sub(1, Relaxed);
            });
        }
    }

    /// Ends the connection that has said nothing for the longest time: a press must not wait for it.
    fn make_room(&self) -> bool {
        let oldest = lock(&self.silent).pop_front();
        oldest.is_some_and(|(_, stream)| stream.shutdown(Shutdown::Both).is_ok())
    }

    /// This connection has said what it wants.
    fn speaks(&self, number: usize) {
        lock(&self.silent).retain(|(n, _)| *n != number);
    }

    /// Any program on this computer can knock as often as it likes. That must not fill the log.
    fn refuse(&self, code: u16) {
        let mut refused = lock(&self.refused);
        refused.0 += 1;
        if refused.1.is_none_or(|last| last.elapsed() >= REFUSED) {
            let count = crate::say::count(refused.0, "request was", "requests were");
            *refused = (0, Some(Instant::now()));
            self.app
                .log
                .say(&format!("{count} refused, the last one: {code}"));
        }
    }

    fn serve(&self, number: usize, mut stream: TcpStream) -> io::Result<()> {
        stream.set_read_timeout(Some(PATIENCE))?;
        stream.set_write_timeout(Some(PATIENCE))?;
        stream.set_nodelay(true)?;
        let request = read(&mut stream);
        self.speaks(number);
        let request = match request {
            Ok(request) => request,
            Err(Bad(code)) => return send(&mut stream, code, "text/plain", b""),
        };
        let name = match self.allowed(&request) {
            Ok(name) => name,
            Err(code) => {
                self.refuse(code);
                return send(&mut stream, code, "text/plain", b"");
            }
        };
        match (request.method.as_str(), name) {
            ("GET", "events") => self.events(&mut stream),
            // Who comes now gets a program of its own, not one that is about to go.
            ("GET", "") if self.app.is_over() => send(&mut stream, 503, "text/plain", b""),
            ("GET", "pictures.js") => {
                let names = PICTURES.iter().map(|(name, _)| Json::from(*name));
                let text = format!(
                    "window.PICTURES = {};\n",
                    Json::from(names.collect::<Vec<_>>())
                );
                send(
                    &mut stream,
                    200,
                    "text/javascript; charset=utf-8",
                    text.as_bytes(),
                )
            }
            ("GET", name) => {
                let file = FILES.iter().find(|(file, ..)| *file == name);
                let picture = name.strip_prefix("pictures/");
                let picture = picture.and_then(|p| PICTURES.iter().find(|(file, _)| *file == p));
                match (file, picture) {
                    (Some((_, kind, bytes)), _) => send(&mut stream, 200, kind, bytes),
                    (_, Some((name, bytes))) => {
                        let png = name.ends_with(".png");
                        let kind = if png { "image/png" } else { "image/webp" };
                        send(&mut stream, 200, kind, bytes)
                    }
                    _ => send(&mut stream, 404, "text/plain", b""),
                }
            }
            ("POST", "do") => {
                let text = String::from_utf8_lossy(&request.body);
                let answer = match Json::parse(&text) {
                    Ok(what) => self.app.act(&what),
                    Err(_) => return send(&mut stream, 400, "text/plain", b""),
                };
                let answer = match answer {
                    Ok(answer) => object([("ok", true.into()), ("answer", answer)]),
                    Err(text) => object([("ok", false.into()), ("text", text.into())]),
                };
                let text = answer.to_string();
                send(&mut stream, 200, "application/json", text.as_bytes())
            }
            _ => send(&mut stream, 405, "text/plain", b""),
        }
    }

    /// Whether the request comes from our own page. Gives what it asks for, or the code of the refusal.
    fn allowed<'a>(&self, request: &'a Request) -> Result<&'a str, u16> {
        if request.header("host") != Some(&format!("127.0.0.1:{}", self.port)) {
            return Err(421);
        }
        let name = request
            .path
            .strip_prefix('/')
            .and_then(|p| p.split_once('/'));
        let Some((_, name)) = name.filter(|(key, _)| same(key, &self.key)) else {
            return Err(404);
        };
        let origin = request.header("origin");
        if origin.is_some_and(|o| o != self.origin()) {
            return Err(403);
        }
        // Every browser of today says where a request comes from. `none`: a person opened the address.
        let from = request.header("sec-fetch-site");
        if from.is_some_and(|site| site != "same-origin" && site != "none") {
            return Err(403);
        }
        if request.method != "GET" {
            let json = request
                .header("content-type")
                .is_some_and(|kind| kind == "application/json");
            if origin.is_none() || !json || from == Some("none") {
                return Err(403);
            }
        }
        Ok(name)
    }

    /// Tells a window what it shows, each time it is something else, until it is closed.
    fn events(&self, stream: &mut TcpStream) -> io::Result<()> {
        let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n{HEADERS}\r\n");
        stream.write_all(head.as_bytes())?;
        self.windows.fetch_add(1, Relaxed);
        self.any.store(true, Relaxed);
        let end = self.tell(stream);
        *lock(&self.last) = Instant::now();
        self.windows.fetch_sub(1, Relaxed);
        end
    }

    fn tell(&self, stream: &mut TcpStream) -> io::Result<()> {
        let (mut told, mut version) = (String::new(), 0);
        while !self.app.is_over() {
            let page = self.app.page().to_string();
            if page == told {
                // Without a word now and then nobody would notice that the window is gone.
                stream.write_all(b":\n\n")?;
            } else {
                stream.write_all(format!("data: {page}\n\n").as_bytes())?;
                told = page;
            }
            let time = if self.app.is_busy() { SOON } else { CALM };
            version = self.app.wait(version, time);
            // Many changes in a row become one.
            std::thread::sleep(Duration::from_millis(30));
        }
        stream.write_all(b"event: over\ndata: \n\n")?;
        stream.shutdown(Shutdown::Both)
    }
}

/// Whether the page at `address` is there. A program that was ended can hold its port a little longer.
pub fn answers(address: &str) -> bool {
    let ask = || -> Option<bool> {
        let (host, path) = address.trim().strip_prefix("http://")?.split_once('/')?;
        let time = Duration::from_secs(1);
        let mut stream = TcpStream::connect_timeout(&host.parse().ok()?, time).ok()?;
        stream.set_read_timeout(Some(time)).ok()?;
        stream.set_write_timeout(Some(time)).ok()?;
        write!(stream, "GET /{path} HTTP/1.1\r\nHost: {host}\r\n\r\n").ok()?;
        let mut first = [0; 12];
        stream.read_exact(&mut first).ok()?;
        Some(first == *b"HTTP/1.1 200")
    };
    ask().unwrap_or(false)
}

/// Takes as long for a key that is wrong at its beginning as for one that is wrong at its end.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0, |all, (a, b)| all | (a ^ b))
            == 0
}

/// The code a request that makes no sense is answered with.
struct Bad(u16);

impl From<io::Error> for Bad {
    fn from(_: io::Error) -> Bad {
        Bad(408)
    }
}

fn read(stream: &mut impl Read) -> Result<Request, Bad> {
    let began = Instant::now();
    let (mut bytes, mut piece) = (Vec::new(), [0; 4096]);
    let mut more = |bytes: &mut Vec<u8>| -> Result<(), Bad> {
        // Somebody who sends a letter now and then does not hold a thread for ever.
        if began.elapsed() > PATIENCE {
            return Err(Bad(408));
        }
        match stream.read(&mut piece)? {
            0 => Err(Bad(400)),
            got => {
                bytes.extend_from_slice(&piece[..got]);
                Ok(())
            }
        }
    };
    let end = loop {
        if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            break end;
        }
        if bytes.len() > LONGEST_HEAD {
            return Err(Bad(431));
        }
        more(&mut bytes)?;
    };
    let head = String::from_utf8(bytes[..end].to_vec()).map_err(|_| Bad(400))?;
    let mut lines = head.split("\r\n");
    let first: Vec<&str> = lines.next().unwrap_or_default().split(' ').collect();
    let [method, path, "HTTP/1.1"] = first[..] else {
        return Err(Bad(400));
    };
    let mut headers = Vec::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(Bad(400))?;
        headers.push((name.to_ascii_lowercase(), value.trim().to_owned()));
    }
    let mut request = Request {
        method: method.to_owned(),
        path: path.to_owned(),
        headers,
        body: bytes.split_off(end + 4),
    };
    if request.header("transfer-encoding").is_some() {
        return Err(Bad(411));
    }
    let length = request.header("content-length").map_or(Ok(0), str::parse);
    let length: usize = length.map_err(|_| Bad(400))?;
    if length > LONGEST_BODY {
        return Err(Bad(413));
    }
    while request.body.len() < length {
        more(&mut request.body)?;
    }
    request.body.truncate(length);
    Ok(request)
}

fn send(stream: &mut impl Write, code: u16, kind: &str, body: &[u8]) -> io::Result<()> {
    let name = match code {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        421 => "Misdirected Request",
        503 => "Service Unavailable",
        _ => "Refused",
    };
    let head = format!(
        "HTTP/1.1 {code} {name}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n{HEADERS}\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}
