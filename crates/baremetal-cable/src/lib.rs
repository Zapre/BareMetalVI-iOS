//! The cable: files from this computer straight into the app's `Documents` on an iPhone.
//!
//! A service of Apple's stands between the two. It comes with Apple Devices or iTunes, listens on
//! 127.0.0.1:27015 and knows which phones are on a cable. Through it this crate talks with the phone itself:
//!
//! | Module | Speaks with | For |
//! |---|---|---|
//! | `mux` | Apple's service on this computer | which phones are there, the pairing, a line to a port of a phone |
//! | `lockdown` | the phone's doorkeeper | its name and its room, and the start of its other services |
//! | `apps` | the phone's list of apps | whether ours is there, and under which id |
//! | `afc` | the phone's file service, which sees nothing but the app's `Documents` | everything else |
//!
//! [`look`] says in two seconds what is on the cable. [`Docs`] is the app's folder; [`Docs::put`] brings a file
//! into it, goes on with one that was left half, and compares every byte before the file gets its name.
//!
//! What must never happen, and why it cannot:
//!
//! - *Something of the app is lost.* Without `asked: true` nothing is removed, renamed or replaced but our own
//!   unfinished files ([`COMING`]). What the app keeps for itself (saves, settings, its notes) is refused even
//!   then: see `docs::own`.
//! - *A half file that looks whole.* A file grows under another name and gets its own only when every part of it
//!   was compared on the phone.
//! - *A full phone.* Nothing begins without room for all of it and [`FLOOR`] on top, and what is really empty is
//!   asked anew before every GiB.
//! - *Another phone, or a program in between.* A session is only opened with the very certificate that this
//!   computer and the phone agreed on when somebody tapped "Trust" (`tls`).
//! - *A program that hangs.* No answer is waited for longer than ten seconds without a byte moving, and while
//!   [`Docs::put`] waits it says so ten times a second.
//!
//! This crate never pairs a phone, never changes a setting and never speaks with a phone over the network. It
//! writes down what happened ([`notes`]), without names, serial numbers or app ids.

mod afc;
mod apps;
mod docs;
mod lockdown;
mod look;
mod mux;
mod notes;
mod phone;
mod plist;
mod put;
mod tls;
mod trouble;
mod wire;

#[cfg(feature = "made-up")]
pub mod made_up;

use std::fmt;
use std::io::{Read, Seek};
use std::net::{Ipv4Addr, SocketAddr};

pub use baremetal_setup::{COMING, Digest, End};
pub use docs::Docs;
pub use look::look;
pub use notes::notes;
pub use trouble::Trouble;

/// Bytes of a part in [`Docs::put`]: what one hash of the list stands for, and the most that is sent again when
/// something went wrong. The same as in a set's list.
pub const PART: u64 = 64 << 20;
/// What has to stay really empty on the phone. The game writes about 3.5 GB of its own beside its files.
pub const FLOOR: u64 = 4_000_000_000;

/// Where Apple's service on this computer listens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Service {
    pub address: SocketAddr,
}

impl Default for Service {
    fn default() -> Service {
        Service {
            address: (Ipv4Addr::LOCALHOST, 27015).into(),
        }
    }
}

/// What is on the cable right now.
#[derive(Clone, Debug, PartialEq)]
pub enum Seen {
    /// Apple's service is not there, or it does not answer.
    NoService,
    /// No phone on a cable, or one that did not answer in time. Ask again.
    NoPhone,
    Locked,
    /// Nobody has tapped "Trust" for this computer yet, or it was taken back.
    NotTrusted,
    /// A phone without the app.
    NoApp(PhoneInfo),
    Ready(PhoneInfo),
}

impl Seen {
    /// What to tell the person, and what to press. Empty when everything is ready.
    pub fn sentence(&self) -> String {
        match self {
            Seen::NoService => Trouble::NoService.sentence(),
            Seen::NoPhone => "Connect the iPhone with its cable.".to_owned(),
            Seen::Locked => "The iPhone is locked. Unlock it.".to_owned(),
            Seen::NotTrusted => Trouble::NotTrusted.sentence(),
            Seen::NoApp(_) => Trouble::NoApp.sentence(),
            Seen::Ready(_) => String::new(),
        }
    }
}

/// A phone on the cable.
#[derive(Clone, PartialEq)]
pub struct PhoneInfo {
    /// What its owner called it. To be shown, never to be written down.
    pub name: String,
    /// The version of iOS.
    pub ios: String,
    /// Its storage in bytes.
    pub total: u64,
    /// What of it is really empty, without what iOS says it could clear.
    pub free: u64,
    /// The build number of the app.
    pub app_build: Option<String>,
    /// The id the app was found under. A service that signs apps may have changed it, so it is the one to hand
    /// to [`Docs::open`]. Not to be written down either: such a service puts its customer's number in it.
    pub bundle: Option<String>,
    /// The same for this phone every time, and another one for every other phone, also for one with the same name
    /// and the same storage. A hash of the number Apple's service knows it by; the number itself stays in here.
    pub mark: String,
}

/// Without the name, the id and the mark, so that none gets into a log by accident.
impl fmt::Debug for PhoneInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PhoneInfo")
            .field("ios", &self.ios)
            .field("total", &self.total)
            .field("free", &self.free)
            .field("app_build", &self.app_build)
            .finish_non_exhaustive()
    }
}

/// A file or a folder on the phone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub bytes: u64,
    pub folder: bool,
    /// When it was last written, by the phone's clock, in nanoseconds since 1970. Whoever checked a file can note
    /// this beside its size and knows later that nothing has happened to it.
    pub changed: u64,
}

/// Where the bytes for the phone come from.
pub trait Source: Read + Seek {}

impl<T: Read + Seek + ?Sized> Source for T {}
