//! A phone on the cable that this computer is paired with, and how something went wrong with it.

use std::sync::Arc;

use rustls::ClientConfig;

use crate::plist::Value;
use crate::trouble::Trouble;
use crate::wire::Broken;
use crate::{Service, tls};

/// Why a step did not work, before anybody knows what to tell the person.
#[derive(Debug)]
pub(crate) enum Fault {
    /// The line is of no use any more. Why has to be found out: see `Docs::why`.
    Broken(Broken),
    /// This is it.
    Is(Trouble),
}

impl From<Broken> for Fault {
    fn from(broken: Broken) -> Fault {
        Fault::Broken(broken)
    }
}

impl From<Trouble> for Fault {
    fn from(trouble: Trouble) -> Fault {
        Fault::Is(trouble)
    }
}

/// A phone as Apple's service lists it. The serial number stays in here.
#[derive(Clone)]
pub(crate) struct Listed {
    /// Its number until the cable is pulled out.
    pub device: u64,
    pub serial: String,
}

impl Listed {
    /// What it is told apart by outside of this crate: see [`crate::PhoneInfo::mark`].
    pub fn mark(&self) -> String {
        let hash = baremetal_setup::sha256(format!("a phone {}", self.serial).as_bytes());
        baremetal_setup::hex(&hash[..12])
    }
}

/// What was agreed on when somebody tapped "Trust".
#[derive(Clone)]
pub(crate) struct Pairing {
    /// How the phone knows this computer, and how it knows Apple's service on it.
    pub computer: String,
    pub service: String,
    pub tls: Arc<ClientConfig>,
}

impl Pairing {
    /// `Err` says what is wrong with it, for the notes.
    pub fn read(record: &Value) -> Result<Pairing, String> {
        let data = |key: &str| {
            let value = record.get(key).and_then(Value::data);
            value.ok_or_else(|| format!("no {key}"))
        };
        let word = |key: &str| {
            let value = record.word(key).map(str::to_owned);
            value.ok_or_else(|| format!("no {key}"))
        };
        Ok(Pairing {
            computer: word("HostID")?,
            service: word("SystemBUID")?,
            tls: tls::config(
                data("DeviceCertificate")?,
                data("HostCertificate")?,
                data("HostPrivateKey")?,
            )?,
        })
    }
}

#[derive(Clone)]
pub(crate) struct Phone {
    pub service: Service,
    pub listed: Listed,
    pub pairing: Pairing,
}
