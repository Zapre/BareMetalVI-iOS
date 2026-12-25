//! The cable to the iPhone, as far as this program knows of it.
//!
//! The cable itself is a crate of its own, `baremetal-cable`. Everything here goes through [`Cable`] and [`Phone`],
//! so that the tests can put a folder in its place (`stand_in`).

#[cfg(any(test, feature = "stand-in"))]
pub mod stand_in;

pub use baremetal_cable::{Entry, FLOOR, PART, PhoneInfo, Seen, Source, Trouble, notes};

use baremetal_cable::{Docs, Service};
use baremetal_setup::End;

use crate::sha::Digest;

/// What the app is called on the phone, the present one first. Somebody may still have the one from before beside it,
/// and the set belongs to the new one. Services that sign apps change these; the cable finds ours then too.
const BUNDLES: [&str; 2] = ["org.baremetalvi.app", "org.baremetalvi.ios"];

pub trait Cable: Send + Sync {
    /// What is on the cable now. Answers within two seconds.
    fn look(&self) -> Seen;
    /// The app's `Documents`, over a connection of its own.
    fn open(&self) -> Result<Box<dyn Phone>, Trouble>;
}

/// The app's `Documents` on the phone. Paths have no `/` at the front.
pub trait Phone {
    /// Which phone this is: [`PhoneInfo::mark`].
    fn mark(&self) -> String;
    /// Bytes that are really empty, asked anew.
    fn free(&mut self) -> Result<u64, Trouble>;
    fn list(&mut self, folder: &str) -> Result<Vec<Entry>, Trouble>;
    fn stat(&mut self, path: &str) -> Result<Option<Entry>, Trouble>;
    fn read(&mut self, path: &str, from: u64, into: &mut [u8]) -> Result<usize, Trouble>;
    /// Brings a file over, goes on with one that is there half, compares every byte, and only then gives it its
    /// name. One that has the name already is compared: if it is another, nothing happens and it is `Taken`.
    /// `sha`: what a part of 64 MiB has to be. `tell` hears how many bytes are over; when it says no, the work ends
    /// within a second and can go on later.
    fn put(
        &mut self,
        source: &mut dyn Source,
        bytes: u64,
        sha: &dyn Fn(usize) -> Option<Digest>,
        to: &str,
        tell: &mut dyn FnMut(u64) -> bool,
    ) -> Result<End, Trouble>;
    /// Removes a file. Without `asked` only one of our own unfinished ones.
    fn remove(&mut self, path: &str, asked: bool) -> Result<(), Trouble>;
}

/// The iPhone on the cable.
#[derive(Default)]
pub struct Real {
    service: Service,
}

impl Real {
    /// Not Apple's service on this computer, but the made-up phone of the cable's own tests.
    #[cfg(any(test, feature = "stand-in"))]
    pub fn at(address: std::net::SocketAddr) -> Real {
        Real {
            service: Service { address },
        }
    }
}

impl Cable for Real {
    fn look(&self) -> Seen {
        baremetal_cable::look(&self.service, &BUNDLES)
    }

    fn open(&self) -> Result<Box<dyn Phone>, Trouble> {
        Ok(Box::new(Docs::open(&self.service, &BUNDLES)?))
    }
}

impl Phone for Docs {
    fn mark(&self) -> String {
        Docs::mark(self)
    }

    fn free(&mut self) -> Result<u64, Trouble> {
        Docs::free(self)
    }

    fn list(&mut self, folder: &str) -> Result<Vec<Entry>, Trouble> {
        Docs::list(self, folder)
    }

    fn stat(&mut self, path: &str) -> Result<Option<Entry>, Trouble> {
        Docs::stat(self, path)
    }

    fn read(&mut self, path: &str, from: u64, into: &mut [u8]) -> Result<usize, Trouble> {
        Docs::read(self, path, from, into)
    }

    fn put(
        &mut self,
        source: &mut dyn Source,
        bytes: u64,
        sha: &dyn Fn(usize) -> Option<Digest>,
        to: &str,
        tell: &mut dyn FnMut(u64) -> bool,
    ) -> Result<End, Trouble> {
        Docs::put(self, source, bytes, sha, to, tell)
    }

    fn remove(&mut self, path: &str, asked: bool) -> Result<(), Trouble> {
        Docs::remove(self, path, asked)
    }
}

/// No cable at all: for a start that must not ask Apple's service on this computer (`--no-iphone`).
pub struct Nobody;

impl Cable for Nobody {
    fn look(&self) -> Seen {
        Seen::NoPhone
    }

    fn open(&self) -> Result<Box<dyn Phone>, Trouble> {
        Err(Trouble::Unplugged)
    }
}

/// Why there is nothing to talk to.
pub fn why_not(seen: &Seen) -> Trouble {
    match seen {
        Seen::NoService => Trouble::NoService,
        Seen::Locked => Trouble::Locked,
        Seen::NotTrusted => Trouble::NotTrusted,
        Seen::NoApp(_) => Trouble::NoApp,
        Seen::NoPhone | Seen::Ready(_) => Trouble::Unplugged,
    }
}

/// A word for the log, which must not know what a phone is called.
pub fn name(trouble: &Trouble) -> String {
    match trouble {
        Trouble::NoService => "no service".to_owned(),
        Trouble::Unplugged => "unplugged".to_owned(),
        Trouble::Locked => "locked".to_owned(),
        Trouble::NotTrusted => "not trusted".to_owned(),
        Trouble::NoApp => "no app".to_owned(),
        Trouble::Full { need, have } => format!("full: need {need}, have {have}"),
        Trouble::Taken { name, bytes } => format!("taken: {name}, {bytes} bytes"),
        Trouble::Damaged(file) => format!("read back wrong: {file}"),
        Trouble::Other(text) => text.clone(),
    }
}
