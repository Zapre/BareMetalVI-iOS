//! The phone's doorkeeper (`lockdownd`): it says what the phone is and starts its other services.
//!
//! A message is its length in four bytes, the highest first, and a property list. A session begins with who we
//! are; the phone answers with "now TLS", and from then on it is sure of us and we are of it. Everything that
//! matters is asked inside.

use std::time::Duration;

use crate::mux;
use crate::notes::note;
use crate::phone::{Fault, Phone};
use crate::plist::{Value, dict};
use crate::trouble::Trouble;
use crate::wire::{Broken, Patience, Wire};

const PORT: u16 = 62078;
/// A longer answer is none. The longest is the list of all apps.
const LONGEST: usize = 64 << 20;

/// A line on which property lists go back and forth: this one, and those to the services it starts.
pub(crate) struct Talk {
    pub wire: Wire,
}

impl Talk {
    pub fn say(&mut self, message: &Value) -> Result<(), Broken> {
        let body = message.xml();
        self.wire.send(&(body.len() as u32).to_be_bytes())?;
        self.wire.send(&body)
    }

    pub fn hear(&mut self, patience: &mut Patience) -> Result<Value, Fault> {
        self.wire.need(4, patience)?;
        let head = self.wire.take(4);
        let length = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        if length > LONGEST {
            note(format!("the phone: a message of {length} bytes"));
            return Err(Trouble::odd().into());
        }
        self.wire.need(length, patience)?;
        Value::read(&self.wire.take(length)).ok_or_else(|| {
            note("the phone: a message that is no property list");
            Trouble::odd().into()
        })
    }

    pub fn ask(&mut self, message: &Value, patience: &mut Patience) -> Result<Value, Fault> {
        self.say(message)?;
        self.hear(patience)
    }
}

/// A session with the doorkeeper.
pub(crate) struct Lockdown {
    talk: Talk,
    /// The version of iOS.
    pub ios: String,
}

impl Lockdown {
    /// Begins a session. When a phone does not want this computer any more it may just hang up, and a cable that
    /// comes loose looks the same. So that counts as "not trusted" only if it happens twice in a row while the
    /// phone is on the cable.
    pub fn open(phone: &Phone, patience: &mut Patience) -> Result<Lockdown, Fault> {
        for again in [false, true] {
            let why = match Lockdown::session(phone, patience) {
                Err(Fault::Broken(why)) if !matches!(why, Broken::Silent | Broken::Stopped) => why,
                other => return other,
            };
            note(format!("the phone: no session, {}", why.why()));
            // Apple's service needs a moment to notice that a phone is gone.
            std::thread::sleep(Duration::from_millis(150));
            let still = mux::phones(&phone.service, patience)?;
            if !still.iter().any(|l| l.serial == phone.listed.serial) {
                return Err(Trouble::Unplugged.into());
            }
            if again || matches!(why, Broken::Tls(_)) {
                break;
            }
        }
        Err(Trouble::NotTrusted.into())
    }

    fn session(phone: &Phone, patience: &mut Patience) -> Result<Lockdown, Fault> {
        let Some(wire) = mux::line(phone, PORT, patience)? else {
            note("the phone: its doorkeeper is not there");
            return Err(Trouble::silent().into());
        };
        let mut door = Lockdown {
            talk: Talk { wire },
            ios: String::new(),
        };
        door.ask("QueryType", [], patience)?;
        let who = [
            ("HostID", phone.pairing.computer.as_str().into()),
            ("SystemBUID", phone.pairing.service.as_str().into()),
        ];
        let answer = door.ask("StartSession", who, patience)?;
        if !answer.get("EnableSessionSSL").is_some_and(Value::yes) {
            // Without TLS nobody knows who is at the other end.
            note("the phone: a session without TLS");
            return Err(Trouble::NotTrusted.into());
        }
        door.talk.wire.secure(&phone.pairing.tls, patience)?;
        // Whether the phone takes our certificate shows with TLS 1.3 only in its first answer.
        let version = door.value("", "ProductVersion", patience)?;
        let version = version.as_ref().and_then(Value::text);
        door.ios = version.unwrap_or_default().to_owned();
        Ok(door)
    }

    fn ask<const N: usize>(
        &mut self,
        what: &str,
        more: [(&str, Value); N],
        patience: &mut Patience,
    ) -> Result<Value, Fault> {
        let mut message = dict([
            ("Label", "BareMetal VI Setup".into()),
            ("Request", what.into()),
        ]);
        for (key, value) in more {
            message = message.with(key, value);
        }
        let answer = self.talk.ask(&message, patience)?;
        match answer.word("Error") {
            None => Ok(answer),
            Some(error) => Err(refused(what, error).into()),
        }
    }

    /// One of the phone's values. `None`: it does not say.
    pub fn value(
        &mut self,
        domain: &str,
        key: &str,
        patience: &mut Patience,
    ) -> Result<Option<Value>, Fault> {
        let mut message = dict([
            ("Label", "BareMetal VI Setup".into()),
            ("Request", "GetValue".into()),
            ("Key", key.into()),
        ]);
        if !domain.is_empty() {
            message = message.with("Domain", domain);
        }
        let answer = self.talk.ask(&message, patience)?;
        Ok(answer.get("Value").cloned())
    }

    /// Whether the phone is locked right now.
    pub fn locked(&mut self, patience: &mut Patience) -> Result<bool, Fault> {
        let value = self.value("", "PasswordProtected", patience)?;
        Ok(value.is_some_and(|v| v.yes()))
    }

    /// What is really empty on the phone, by the doorkeeper's word. Without what iOS says it could clear: on 22
    /// and 23 December this figure went down with every byte that was written.
    pub fn free(&mut self, patience: &mut Patience) -> Result<Option<u64>, Fault> {
        let value = self.value("com.apple.disk_usage", "AmountDataAvailable", patience)?;
        Ok(value.and_then(|v| v.number()))
    }

    /// Starts a service and opens a line to it.
    pub fn start(
        &mut self,
        phone: &Phone,
        name: &str,
        patience: &mut Patience,
    ) -> Result<Talk, Fault> {
        let answer = self.ask("StartService", [("Service", name.into())], patience)?;
        let port = answer.get("Port").and_then(Value::number);
        let port = port.and_then(|p| u16::try_from(p).ok()).ok_or_else(|| {
            note(format!("the phone: {name} without a port"));
            Trouble::odd()
        })?;
        let Some(mut wire) = mux::line(phone, port, patience)? else {
            note(format!("the phone: {name} is not at its port"));
            return Err(Fault::Broken(Broken::Closed));
        };
        // Most want TLS from the first byte. One that does not is taken too: that it is so was said inside a
        // session with this very phone.
        if answer.get("EnableServiceSSL").is_some_and(Value::yes) {
            wire.secure(&phone.pairing.tls, patience)?;
        }
        Ok(Talk { wire })
    }
}

/// What a refusal means for the person.
fn refused(what: &str, error: &str) -> Trouble {
    note(format!("the phone: {what} refused, {error}"));
    match error {
        "PasswordProtected" | "PasscodeRequired" | "DeviceLocked" => Trouble::Locked,
        "InvalidHostID"
        | "InvalidPairRecord"
        | "MissingHostID"
        | "MissingPairRecord"
        | "PairingDialogResponsePending"
        | "UserDeniedPairing"
        | "SessionInactive" => Trouble::NotTrusted,
        _ => Trouble::odd(),
    }
}
