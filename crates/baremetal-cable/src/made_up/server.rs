//! Who answers the computer: Apple's service, and behind it the phone's doorkeeper, its list of apps and the way
//! into an app's folder.

use std::io::{self, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

use rustls::client::danger::HandshakeSignatureValid;
use rustls::pki_types::{CertificateDer, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::{
    CertificateError, DigitallySignedStruct, DistinguishedName, Error, ServerConfig,
    ServerConnection, SignatureScheme, StreamOwned,
};

use super::cable::{Line, Shared, lock};
use super::{How, Trust, Who, files, keys};
use crate::plist::{Value, dict};
use crate::tls::{OwnedKey, certificate, computer_with, provider};

/// What the made-up phone is called where only machines look.
const SERIAL: &str = "MADEUP-0000000000000001";
const ANOTHER: &str = "MADEUP-0000000000000002";
/// With [`How::other_serial`].
const SOMEBODY_ELSE: &str = "MADEUP-0000000000000003";
const COMPUTER: &str = "00000000-1111-2222-3333-444444444444";
const SERVICE: &str = "55555555-6666-7777-8888-999999999999";
const DOOR: u16 = 62078;

const APPS: &str = "com.apple.mobile.installation_proxy";
const HOUSE: &str = "com.apple.mobile.house_arrest";

/// One caller of Apple's service. Ends when the caller hangs up.
pub(super) fn answer(shared: &Arc<Shared>, mut caller: TcpStream) {
    let _ = caller.set_nodelay(true);
    while !shared.over.load(Relaxed) {
        let mut head = [0; 16];
        if caller.read_exact(&mut head).is_err() {
            return;
        }
        let word =
            |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        let mut body = vec![0; word(0).saturating_sub(16) as usize];
        if caller.read_exact(&mut body).is_err() {
            return;
        }
        let Some(message) = Value::read(&body) else {
            return;
        };
        if shared
            .silence(|how| how.silent == Some(Who::Computer), || false)
            .is_err()
        {
            return;
        }
        let how = lock(&shared.how).clone();
        let device = shared.device.load(Relaxed);
        let result = |n: u64| dict([("MessageType", "Result".into()), ("Number", n.into())]);
        let mut to_phone = None;
        let answer = match message.word("MessageType").unwrap_or_default() {
            "ReadBUID" => dict([("BUID", SERVICE.into())]),
            "ListDevices" => dict([("DeviceList", phones(&how, device).into())]),
            "ReadPairRecord" => {
                let known = message.word("PairRecordID") == Some(serial(&how));
                match known && how.trust != Trust::Never {
                    true => dict([("PairRecordData", Value::Data(pairing(&how).xml()))]),
                    false => result(2),
                }
            }
            "Connect" => {
                let port = message.get("PortNumber").and_then(Value::number);
                let port = u16::try_from(port.unwrap_or(0)).unwrap_or(0).swap_bytes();
                let to = message.get("DeviceID").and_then(Value::number);
                let there = (how.plugged && to == Some(device))
                    || (how.over_network && to == Some(device + 1));
                let service = lock(&shared.ports).remove(&port);
                match (there, service) {
                    (false, _) => result(2),
                    (true, None) if port != DOOR => result(3),
                    (true, service) => {
                        to_phone = Some(service);
                        result(0)
                    }
                }
            }
            "Listen" => result(0),
            _ => result(1),
        };
        let body = answer.xml();
        let length = match shared.too_long(Who::Computer) {
            true => u32::MAX,
            false => body.len() as u32 + 16,
        };
        let head = [length, 1, 8, word(12)].map(u32::to_le_bytes).concat();
        if caller.write_all(&[head, body].concat()).is_err() {
            return;
        }
        if let Some(service) = to_phone {
            if let Ok(line) = shared.line(caller) {
                let _ = match service {
                    None => door(shared, Talk::Plain(line)),
                    Some(name) => begin(shared, line, &name),
                };
            }
            return;
        }
    }
}

fn serial(how: &How) -> &'static str {
    match how.other_serial {
        true => SOMEBODY_ELSE,
        false => SERIAL,
    }
}

fn phones(how: &How, device: u64) -> Vec<Value> {
    let phone = |device: u64, serial: &str, way: &str| {
        dict([
            ("MessageType", "Attached".into()),
            ("DeviceID", device.into()),
            (
                "Properties",
                dict([
                    ("ConnectionType", way.into()),
                    ("DeviceID", device.into()),
                    ("SerialNumber", serial.into()),
                    ("ProductID", 4776u64.into()),
                ]),
            ),
        ])
    };
    let all = [
        (how.over_network, phone(device + 1, serial(how), "Network")),
        (how.another, phone(device + 2, ANOTHER, "USB")),
        (how.plugged, phone(device, serial(how), "USB")),
    ];
    all.into_iter()
        .filter(|(there, _)| *there)
        .map(|(_, phone)| phone)
        .collect()
}

fn pairing(how: &How) -> Value {
    let phone = match how.old_certificates {
        true => keys::PHONE_OLD,
        false => keys::PHONE,
    };
    let text = |text: &str| Value::Data(text.into());
    dict([
        ("DeviceCertificate", text(phone)),
        ("HostCertificate", text(keys::COMPUTER)),
        ("HostID", COMPUTER.into()),
        ("HostPrivateKey", text(keys::COMPUTER_KEY)),
        ("RootCertificate", text(keys::ROOT)),
        ("SystemBUID", SERVICE.into()),
    ])
}

/// A line inside the phone, with TLS on it or without.
pub(super) enum Talk {
    Plain(Line),
    Secure(Box<StreamOwned<ServerConnection, Line>>),
}

impl Read for Talk {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        match self {
            Talk::Plain(line) => line.read(into),
            Talk::Secure(line) => line.read(into),
        }
    }
}

impl Write for Talk {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self {
            Talk::Plain(line) => line.write(bytes),
            Talk::Secure(line) => line.write(bytes),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Talk::Plain(line) => line.flush(),
            Talk::Secure(line) => line.flush(),
        }
    }
}

impl Talk {
    pub fn line(&self) -> &Line {
        match self {
            Talk::Plain(line) => line,
            Talk::Secure(line) => &line.sock,
        }
    }

    /// Whether more has come than was read so far, on the cable or already without its wrapping.
    pub fn more(&mut self) -> io::Result<bool> {
        let held = self.line().more();
        match self {
            Talk::Plain(_) => Ok(held),
            Talk::Secure(line) => {
                let state = line.conn.process_new_packets();
                let state = state.map_err(|_| ErrorKind::InvalidData)?;
                Ok(held || state.plaintext_bytes_to_read() > 0)
            }
        }
    }

    /// Says nothing for as long as this one is not to answer.
    pub fn silence(&self, shared: &Shared, who: Who) -> io::Result<()> {
        shared.silence(|how| how.silent == Some(who), || self.line().gone())
    }

    fn hear(&mut self) -> io::Result<Value> {
        let mut length = [0; 4];
        self.read_exact(&mut length)?;
        let mut body = vec![0; u32::from_be_bytes(length) as usize];
        self.read_exact(&mut body)?;
        Value::read(&body).ok_or(ErrorKind::InvalidData.into())
    }

    fn say(&mut self, shared: &Shared, who: Who, message: &Value) -> io::Result<()> {
        let body = message.xml();
        let length = match shared.too_long(who) {
            true => u32::MAX,
            false => body.len() as u32,
        };
        self.write_all(&[&length.to_be_bytes(), &body[..]].concat())?;
        self.flush()
    }
}

/// The phone's side of the handshake.
fn secure(how: &How, line: Line) -> io::Result<Talk> {
    let shown = match (how.trust, how.old_certificates) {
        (Trust::Stranger, _) => (keys::STRANGER, keys::STRANGER_KEY),
        (Trust::OtherCertificate, false) | (_, true) => (keys::PHONE_OLD, keys::PHONE_KEY),
        _ => (keys::PHONE, keys::PHONE_KEY),
    };
    let provider = provider();
    let own = computer_with(shown.0.as_bytes(), shown.1.as_bytes(), &provider);
    let own = own.map_err(io::Error::other)?;
    let versions: &[_] = match how.old_tls {
        true => &[&rustls::version::TLS12],
        false => rustls::ALL_VERSIONS,
    };
    let config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(versions)
        .map_err(io::Error::other)?
        .with_client_cert_verifier(Arc::new(OnlyThisComputer))
        .with_cert_resolver(Arc::new(Own(own)));
    let tls = ServerConnection::new(Arc::new(config)).map_err(io::Error::other)?;
    Ok(Talk::Secure(Box::new(StreamOwned::new(tls, line))))
}

#[derive(Debug)]
struct Own(Arc<CertifiedKey>);

impl ResolvesServerCert for Own {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }
}

/// The phone, too, takes only the one certificate it knows.
#[derive(Debug)]
struct OnlyThisComputer;

impl OnlyThisComputer {
    fn signed(
        message: &[u8],
        shown: &[u8],
        signed: &DigitallySignedStruct,
        new: bool,
    ) -> Result<HandshakeSignatureValid, Error> {
        let key = OwnedKey::of(shown).ok_or(CertificateError::BadEncoding)?;
        let known = &provider().signature_verification_algorithms;
        match new {
            true => key.signed_13(known, message, signed.scheme, signed.signature()),
            false => key.signed(known, message, signed.scheme, signed.signature()),
        }
    }
}

impl ClientCertVerifier for OnlyThisComputer {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        shown: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        match certificate(keys::COMPUTER.as_bytes()).as_ref() == Some(shown) {
            true => Ok(ClientCertVerified::assertion()),
            false => Err(CertificateError::UnknownIssuer.into()),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        shown: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        OnlyThisComputer::signed(message, shown, signed, false)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        shown: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        OnlyThisComputer::signed(message, shown, signed, true)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// The doorkeeper.
fn door(shared: &Arc<Shared>, mut talk: Talk) -> io::Result<()> {
    let mut session = false;
    loop {
        let message = talk.hear()?;
        talk.silence(shared, Who::Door)?;
        let how = lock(&shared.how).clone();
        let what = message.word("Request").unwrap_or_default();
        let answer = dict([("Request", what.into())]);
        let no = |why: &str| answer.clone().with("Error", why);
        let mut now_secure = false;
        let answer = match what {
            "QueryType" => answer.with("Type", "com.apple.mobile.lockdown"),
            "GetValue" => {
                let domain = message.word("Domain").unwrap_or_default();
                let key = message.word("Key").unwrap_or_default();
                match value(&how, session, domain, key) {
                    Ok(value) => answer.with("Key", key).with("Value", value),
                    Err(why) => no(why),
                }
            }
            "StartSession" => {
                let known = message.word("HostID") == Some(COMPUTER)
                    && message.word("SystemBUID") == Some(SERVICE);
                match known && !matches!(how.trust, Trust::Never | Trust::TakenBack) {
                    false => no("InvalidHostID"),
                    true => {
                        now_secure = true;
                        answer
                            .with("SessionID", "MADE-UP")
                            .with("EnableSessionSSL", true)
                    }
                }
            }
            "StopSession" if session => {
                talk.say(shared, Who::Door, &answer)?;
                return Ok(());
            }
            _ if !session => no("SessionInactive"),
            "StartService" => {
                let name = message.word("Service").unwrap_or_default();
                match name {
                    _ if how.locked && !how.locked_lets_in => no("PasswordProtected"),
                    APPS | HOUSE => {
                        let port = {
                            let mut ports = lock(&shared.ports);
                            let free = |p: &u16| !ports.contains_key(p);
                            let port = (49152..=u16::MAX).find(free).unwrap_or(49152);
                            ports.insert(port, name.to_owned());
                            port
                        };
                        answer
                            .with("Service", name)
                            .with("Port", u64::from(port))
                            .with("EnableServiceSSL", true)
                    }
                    _ => no("InvalidService"),
                }
            }
            _ => no("InvalidRequest"),
        };
        talk.say(shared, Who::Door, &answer)?;
        if now_secure {
            let Talk::Plain(line) = talk else {
                return Ok(());
            };
            if how.trust == Trust::HangsUp {
                return Ok(());
            }
            talk = secure(&how, line)?;
            session = true;
        }
    }
}

/// What the doorkeeper says about itself, most of it only to somebody it knows.
fn value(how: &How, session: bool, domain: &str, key: &str) -> Result<Value, &'static str> {
    let general = [
        ("DeviceClass", "iPhone".into()),
        ("DeviceName", how.name.as_str().into()),
        ("ProductName", "iPhone OS".into()),
        ("ProductType", "iPhone0,0".into()),
        ("ProductVersion", how.ios.as_str().into()),
        ("BuildVersion", "0A000".into()),
        ("UniqueDeviceID", serial(how).into()),
    ];
    let private = [
        ("PasswordProtected", how.locked.into()),
        ("SerialNumber", "MADEUP".into()),
        ("TrustedHostAttached", true.into()),
    ];
    let disk = [
        ("AmountDataAvailable", how.free.into()),
        ("TotalDiskCapacity", how.total.into()),
        ("TotalDataCapacity", (how.total / 10 * 9).into()),
    ];
    let all: &[(&str, Value)] = match (domain, session) {
        ("", false) => &general,
        ("", true) => &[&general[..], &private].concat(),
        ("com.apple.disk_usage", true) => &disk,
        (_, false) => return Err("GetProhibited"),
        (_, true) => &[],
    };
    if key.is_empty() {
        let all = all.iter().map(|(k, v)| ((*k).to_owned(), v.clone()));
        return Ok(Value::Dict(all.collect()));
    }
    let found = all.iter().find(|(k, _)| *k == key);
    found.map(|(_, v)| v.clone()).ok_or("MissingValue")
}

/// A service that was started has got its line.
fn begin(shared: &Arc<Shared>, line: Line, name: &str) -> io::Result<()> {
    let how = lock(&shared.how).clone();
    let talk = secure(&how, line)?;
    match name {
        APPS => apps(shared, talk),
        _ => house(shared, talk),
    }
}

/// The list of the apps.
fn apps(shared: &Shared, mut talk: Talk) -> io::Result<()> {
    loop {
        let message = talk.hear()?;
        talk.silence(shared, Who::Apps)?;
        let how = lock(&shared.how).clone();
        let app = |a: &super::App| {
            dict([
                ("ApplicationType", "User".into()),
                ("CFBundleIdentifier", a.id.as_str().into()),
                ("CFBundleDisplayName", a.name.as_str().into()),
                ("CFBundleName", a.name.as_str().into()),
                ("CFBundleVersion", a.build.as_str().into()),
                ("UIFileSharingEnabled", true.into()),
            ])
        };
        let options = message.get("ClientOptions");
        match message.word("Command") {
            Some("Lookup") => {
                let ids = options.and_then(|o| o.get("BundleIDs"));
                let wanted = |id: &str| {
                    ids.is_none_or(|ids| ids.list().iter().any(|w| w.text() == Some(id)))
                };
                let found = how.apps.iter().filter(|a| wanted(&a.id));
                let found = found.map(|a| (a.id.clone(), app(a))).collect();
                let answer = dict([
                    ("LookupResult", Value::Dict(found)),
                    ("Status", "Complete".into()),
                ]);
                talk.say(shared, Who::Apps, &answer)?;
            }
            Some("Browse") => {
                // One by one, so that somebody who reads the first message only finds nothing.
                for (at, one) in how.apps.iter().enumerate() {
                    let part = dict([
                        ("CurrentAmount", 1u64.into()),
                        ("CurrentIndex", (at as u64).into()),
                        ("CurrentList", vec![app(one)].into()),
                        ("Status", "BrowsingApplications".into()),
                    ]);
                    talk.say(shared, Who::Apps, &part)?;
                }
                talk.say(shared, Who::Apps, &dict([("Status", "Complete".into())]))?;
            }
            _ => talk.say(
                shared,
                Who::Apps,
                &dict([("Error", "UnknownCommand".into())]),
            )?,
        }
    }
}

/// The way into an app's folder. After it was opened the same line speaks with the file service.
fn house(shared: &Shared, mut talk: Talk) -> io::Result<()> {
    let message = talk.hear()?;
    talk.silence(shared, Who::House)?;
    let how = lock(&shared.how).clone();
    let known = message.word("Identifier");
    let known = how.apps.iter().any(|a| Some(a.id.as_str()) == known);
    let no = match message.word("Command") {
        Some("VendDocuments") if known => None,
        Some("VendDocuments") => Some("ApplicationLookupFailed"),
        _ => Some("InvalidCommand"),
    };
    {
        let mut open = lock(&shared.houses);
        if no.is_none() && *open >= how.lines {
            return Err(ErrorKind::ConnectionRefused.into());
        }
        *open += 1;
    }
    let answer = match no {
        None => dict([("Status", "Complete".into())]),
        Some(why) => dict([("Error", why.into())]),
    };
    let mut end = talk.say(shared, Who::House, &answer);
    if no.is_none() && end.is_ok() {
        lock(&shared.counts).lines += 1;
        end = files::serve(shared, talk);
    }
    let lingers = lock(&shared.how).lingers;
    std::thread::sleep(lingers);
    *lock(&shared.houses) -= 1;
    end
}
