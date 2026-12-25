//! One line: a socket nobody ever waits on without end, with TLS on it where the phone wants that.
//!
//! The socket never blocks. Whoever waits does so here, in steps of a tenth of a second, with a limit for how
//! long not a single byte may move and somebody to ask in between whether to go on ([`Patience`]). (A socket
//! with a timeout of its own would be simpler, but on Windows it is of no use any more once that has run out.)

use std::io::{self, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection};

/// Without a byte for so long the other side counts as silent. A call that has nobody to tell how far it is needs up
/// to a fifth of it on top to find out why, and has to end within ten seconds.
const QUIET: Duration = Duration::from_millis(7500);
/// The longest single wait, and so the time a stop takes to be noticed.
const STEP: Duration = Duration::from_millis(100);
/// Apple's service is on this computer: it takes a connection at once or not at all. (To a port where nobody
/// listens Windows itself tries for two seconds.)
const KNOCK: Duration = Duration::from_millis(900);
/// What is taken from the socket in one go.
const GULP: usize = 256 << 10;

/// Why a line is of no use any more.
#[derive(Debug)]
pub(crate) enum Broken {
    /// The other side ended it.
    Closed,
    /// Not a byte moved for too long, or the time was up.
    Silent,
    /// We were asked to stop.
    Stopped,
    /// The phone said no to one of several questions that were on their way at once.
    Refused,
    Socket(io::Error),
    /// TLS did not come about, or somebody meddled with it.
    Tls(rustls::Error),
}

/// How long a phone may be silent for whoever begins something on this thread. The tests with the made-up phone
/// have less time to wait: see `made_up::hurry`.
pub(crate) fn quiet() -> Duration {
    #[cfg(feature = "made-up")]
    if let Some(quiet) = crate::made_up::hurried() {
        return quiet;
    }
    QUIET
}

impl Broken {
    /// For the notes.
    pub fn why(&self) -> String {
        match self {
            Broken::Closed => "closed by the other side".into(),
            Broken::Silent => "no answer".into(),
            Broken::Stopped => "stopped".into(),
            Broken::Refused => "no to one of several questions at once".into(),
            Broken::Socket(e) => format!("socket: {:?}", e.kind()),
            Broken::Tls(e) => format!("TLS: {e}"),
        }
    }
}

/// How long to wait for the other side, and whom to ask meanwhile.
pub(crate) struct Patience<'a> {
    quiet: Duration,
    until: Option<Instant>,
    /// Is asked at least ten times a second while there is something to wait for; `false` ends it.
    go_on: Option<&'a mut dyn FnMut() -> bool>,
}

impl<'a> Patience<'a> {
    pub fn new(quiet: Duration) -> Patience<'a> {
        Patience {
            quiet,
            until: None,
            go_on: None,
        }
    }

    /// Ends at this moment, even if bytes still move.
    pub fn until(mut self, moment: Instant) -> Patience<'a> {
        self.until = Some(moment);
        self
    }

    pub fn asking(mut self, go_on: &'a mut dyn FnMut() -> bool) -> Patience<'a> {
        self.go_on = Some(go_on);
        self
    }

    /// The same, but less of it.
    pub fn at_most(&mut self, quiet: Duration) -> Patience<'_> {
        Patience {
            quiet: self.quiet.min(quiet),
            until: self.until,
            go_on: match &mut self.go_on {
                Some(go_on) => Some(&mut **go_on),
                None => None,
            },
        }
    }

    /// Lets a little time go by.
    pub fn pause(&mut self, length: Duration) -> Result<(), Broken> {
        let since = Instant::now();
        while let Some(left) = length.checked_sub(since.elapsed())
            && !left.is_zero()
        {
            std::thread::sleep(self.step(since)?.min(left));
        }
        Ok(())
    }

    /// The next wait, after nothing has moved since `since`.
    fn step(&mut self, since: Instant) -> Result<Duration, Broken> {
        if let Some(go_on) = &mut self.go_on
            && !go_on()
        {
            return Err(Broken::Stopped);
        }
        let now = Instant::now();
        let end = since + self.quiet;
        let end = self.until.map_or(end, |until| until.min(end));
        match end.saturating_duration_since(now) {
            Duration::ZERO => Err(Broken::Silent),
            left => Ok(left.min(STEP)),
        }
    }
}

/// Bytes that come in at one end and go out at the other.
#[derive(Default)]
struct Pile {
    bytes: Vec<u8>,
    gone: usize,
}

impl Pile {
    fn rest(&self) -> &[u8] {
        &self.bytes[self.gone..]
    }

    fn take(&mut self, count: usize) {
        self.gone += count;
        if self.gone == self.bytes.len() {
            self.bytes.clear();
            self.gone = 0;
        } else if self.gone > self.bytes.len() / 2 {
            self.bytes.drain(..self.gone);
            self.gone = 0;
        }
    }

    /// `count` new bytes at the end, to be filled.
    fn more(&mut self, count: usize) -> &mut [u8] {
        let from = self.bytes.len();
        self.bytes.resize(from + count, 0);
        &mut self.bytes[from..]
    }
}

pub(crate) struct Wire {
    socket: TcpStream,
    tls: Option<Box<ClientConnection>>,
    /// What came, without its wrapping.
    came: Pile,
    /// What still has to go, on a line without TLS. With it `tls` holds that.
    goes: Pile,
    gulp: Vec<u8>,
    /// Nothing more will come.
    ended: bool,
}

impl Wire {
    /// A line to a program on this computer.
    pub fn to(address: SocketAddr, patience: &Patience) -> Result<Wire, Broken> {
        let left = patience.until.map_or(KNOCK, |until| {
            until.saturating_duration_since(Instant::now())
        });
        if left.is_zero() {
            return Err(Broken::Silent);
        }
        let open = || {
            let socket = TcpStream::connect_timeout(&address, left.min(KNOCK))?;
            socket.set_nodelay(true)?;
            socket.set_nonblocking(true)?;
            Ok(socket)
        };
        Ok(Wire {
            socket: open().map_err(Broken::Socket)?,
            tls: None,
            came: Pile::default(),
            goes: Pile::default(),
            gulp: vec![0; GULP],
            ended: false,
        })
    }

    /// Puts TLS on the line.
    pub fn secure(
        &mut self,
        config: &Arc<ClientConfig>,
        patience: &mut Patience,
    ) -> Result<(), Broken> {
        // Nobody is asked for by name (see `tls`), but rustls wants something.
        let name = ServerName::IpAddress(Ipv4Addr::LOCALHOST.into());
        let tls = ClientConnection::new(config.clone(), name).map_err(Broken::Tls)?;
        let tls = self.tls.insert(Box::new(tls));
        // What may wait to be sent is limited by whoever sends (`afc`).
        tls.set_buffer_limit(None);
        let mut since = Instant::now();
        while self.tls.as_ref().is_some_and(|tls| tls.is_handshaking()) || self.waits_to_go() {
            if self.ended {
                return Err(Broken::Closed);
            }
            if self.round(patience.step(since)?)? {
                since = Instant::now();
            }
        }
        Ok(())
    }

    /// Hands over bytes to be sent. They go whenever this line waits for something or is given a [`Wire::turn`].
    pub fn send(&mut self, bytes: &[u8]) -> Result<(), Broken> {
        match &mut self.tls {
            Some(tls) => tls.writer().write_all(bytes).map_err(Broken::Socket),
            None => {
                self.goes.more(bytes.len()).copy_from_slice(bytes);
                Ok(())
            }
        }
    }

    /// Lets the socket do what it can at once.
    pub fn turn(&mut self) -> Result<(), Broken> {
        self.round(Duration::ZERO).map(drop)
    }

    /// What has come so far.
    pub fn came(&self) -> &[u8] {
        self.came.rest()
    }

    pub fn take(&mut self, count: usize) -> Vec<u8> {
        let out = self.came.rest()[..count].to_vec();
        self.came.take(count);
        out
    }

    /// Waits until at least `count` bytes have come.
    pub fn need(&mut self, count: usize, patience: &mut Patience) -> Result<(), Broken> {
        let mut since = Instant::now();
        while self.came().len() < count {
            if self.ended {
                return Err(Broken::Closed);
            }
            if self.round(patience.step(since)?)? {
                since = Instant::now();
            }
        }
        Ok(())
    }

    fn waits_to_go(&self) -> bool {
        match &self.tls {
            Some(tls) => tls.wants_write(),
            None => !self.goes.rest().is_empty(),
        }
    }

    /// Waits at most `wait` until the socket can do something, and lets it. Says whether bytes moved.
    fn round(&mut self, wait: Duration) -> Result<bool, Broken> {
        let writing = self.waits_to_go();
        let (reads, writes) = ready(&self.socket, writing, wait).map_err(Broken::Socket)?;
        // Reading first: what the phone said last tells more than that it hung up.
        let came = reads && self.fetch()?;
        let went = writes && self.push()?;
        Ok(came || went)
    }

    fn push(&mut self) -> Result<bool, Broken> {
        let mut moved = false;
        while self.waits_to_go() {
            let went = match &mut self.tls {
                Some(tls) => tls.write_tls(&mut self.socket),
                None => self.socket.write(self.goes.rest()),
            };
            match went {
                Ok(0) => return Err(Broken::Closed),
                Ok(count) => {
                    moved = true;
                    if self.tls.is_none() {
                        self.goes.take(count);
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(Broken::Socket(e)),
            }
        }
        Ok(moved)
    }

    fn fetch(&mut self) -> Result<bool, Broken> {
        let count = match self.socket.read(&mut self.gulp) {
            Ok(0) => {
                self.ended = true;
                return Ok(false);
            }
            Ok(count) => count,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                return Ok(false);
            }
            Err(e) => return Err(Broken::Socket(e)),
        };
        let mut raw = &self.gulp[..count];
        let Some(tls) = &mut self.tls else {
            self.came.more(count).copy_from_slice(raw);
            return Ok(true);
        };
        while !raw.is_empty() && !self.ended {
            // It takes 4 KiB at a time.
            tls.read_tls(&mut raw).map_err(Broken::Socket)?;
            let state = match tls.process_new_packets() {
                Ok(state) => state,
                Err(e) => {
                    // The other side is told, if it still listens.
                    let _ = tls.write_tls(&mut self.socket);
                    return Err(Broken::Tls(e));
                }
            };
            let plain = state.plaintext_bytes_to_read();
            let mut reader = tls.reader();
            (reader.read_exact(self.came.more(plain))).map_err(Broken::Socket)?;
            self.ended = state.peer_has_closed();
        }
        Ok(true)
    }
}

/// Waits until the socket has something to read or, if `write`, takes something: (reads, writes).
#[cfg(windows)]
fn ready(socket: &TcpStream, write: bool, wait: Duration) -> io::Result<(bool, bool)> {
    use std::os::windows::io::AsRawSocket;

    use windows_sys::Win32::Networking::WinSock::{POLLRDNORM, POLLWRNORM, WSAPOLLFD, WSAPoll};

    let mut one = WSAPOLLFD {
        fd: socket.as_raw_socket() as _,
        events: POLLRDNORM | if write { POLLWRNORM } else { 0 },
        revents: 0,
    };
    // SAFETY: `one` is a list of one, and lives longer than the call.
    if unsafe { WSAPoll(&mut one, 1, milliseconds(wait)) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // A line that ended or broke shows when it is read.
    Ok((
        one.revents & !POLLWRNORM != 0,
        one.revents & POLLWRNORM != 0,
    ))
}

#[cfg(unix)]
fn ready(socket: &TcpStream, write: bool, wait: Duration) -> io::Result<(bool, bool)> {
    use std::os::fd::AsRawFd;

    let mut one = libc::pollfd {
        fd: socket.as_raw_fd(),
        events: libc::POLLIN | if write { libc::POLLOUT } else { 0 },
        revents: 0,
    };
    // SAFETY: `one` is a list of one, and lives longer than the call.
    if unsafe { libc::poll(&mut one, 1, milliseconds(wait)) } < 0 {
        let e = io::Error::last_os_error();
        let again = e.kind() == ErrorKind::Interrupted;
        return if again { Ok((false, false)) } else { Err(e) };
    }
    // A line that ended or broke shows when it is read.
    Ok((
        one.revents & !libc::POLLOUT != 0,
        one.revents & libc::POLLOUT != 0,
    ))
}

/// Rounded up: a wait of less than a thousandth must not become no wait at all.
fn milliseconds(wait: Duration) -> i32 {
    wait.as_micros()
        .div_ceil(1000)
        .try_into()
        .unwrap_or(i32::MAX)
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;

    fn pair() -> (Wire, TcpStream) {
        let door = TcpListener::bind("127.0.0.1:0").unwrap();
        let wire = Wire::to(door.local_addr().unwrap(), &Patience::new(QUIET)).unwrap();
        (wire, door.accept().unwrap().0)
    }

    #[test]
    fn bytes_go_both_ways_whatever_their_number() {
        let (mut wire, mut other) = pair();
        // More than any buffer in between holds.
        let much: Vec<u8> = (0..20u32 << 20).map(|n| ((n * 7) >> 3) as u8).collect();
        let sent = much.clone();
        let echo = std::thread::spawn(move || {
            let mut got = vec![0; sent.len()];
            other.read_exact(&mut got).unwrap();
            assert!(got == sent);
            other.write_all(&got).unwrap();
            other
        });
        wire.send(&much).unwrap();
        wire.need(1000, &mut Patience::new(QUIET)).unwrap();
        assert!(wire.take(1000) == much[..1000]);
        (wire.need(much.len() - 1000, &mut Patience::new(QUIET))).unwrap();
        assert!(wire.came() == &much[1000..]);
        drop(echo.join().unwrap());
        let more = wire.need(much.len(), &mut Patience::new(QUIET));
        assert!(matches!(more, Err(Broken::Closed)));
    }

    #[test]
    fn waiting_ends_when_nothing_moves_or_somebody_says_so() {
        let (mut wire, _other) = pair();
        let begun = Instant::now();
        let short = Duration::from_millis(300);
        let end = wire.need(1, &mut Patience::new(short));
        assert!(matches!(end, Err(Broken::Silent)));
        assert!(begun.elapsed() >= short && begun.elapsed() < short * 4);

        let mut asked = 0;
        let mut three = || {
            asked += 1;
            asked < 3
        };
        let end = wire.need(1, &mut Patience::new(QUIET).asking(&mut three));
        assert!(matches!(end, Err(Broken::Stopped)));
        assert_eq!(asked, 3);

        let soon = Patience::new(QUIET).until(Instant::now() + short);
        let end = wire.need(1, &mut { soon });
        assert!(matches!(end, Err(Broken::Silent)));
    }

    #[test]
    fn nobody_listening_is_noticed_quickly() {
        let door = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = door.local_addr().unwrap();
        drop(door);
        let begun = Instant::now();
        assert!(Wire::to(address, &Patience::new(QUIET)).is_err());
        assert!(begun.elapsed() < Duration::from_millis(1500));
    }
}
