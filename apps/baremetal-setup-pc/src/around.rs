//! What lies outside the program: this computer with its drives and its cable, or one that is made up.

use std::path::{Path, PathBuf};

use crate::cable::{self, Cable};
use crate::system::{self, Drive};
use crate::{app::Around, look};

/// This computer.
pub struct ThisPc {
    cable: Box<dyn Cable>,
    /// Nothing is opened on the screen.
    quiet: bool,
}

impl ThisPc {
    /// Without `iphone` nobody asks whether there is one.
    pub fn new(quiet: bool, iphone: bool) -> ThisPc {
        ThisPc {
            cable: match iphone {
                true => Box::new(cable::Real::default()),
                false => Box::new(cable::Nobody),
            },
            quiet,
        }
    }
}

impl Around for ThisPc {
    fn drives(&self) -> Vec<Drive> {
        system::drives()
    }

    fn starts(&self, drives: &[Drive]) -> Vec<PathBuf> {
        look::starts(drives)
    }

    fn free(&self, at: &Path) -> Option<u64> {
        system::free(at)
    }

    fn cable(&self) -> &dyn Cable {
        &*self.cable
    }

    fn open(&self, what: &str) -> bool {
        self.quiet || system::open(what)
    }
}

#[cfg(any(test, feature = "stand-in"))]
pub use made_up::MadeUp;

#[cfg(any(test, feature = "stand-in"))]
mod made_up {
    use std::sync::Mutex;
    use std::time::Duration;

    use baremetal_json::Json;

    use super::*;
    use crate::cable::stand_in::Folder;
    use crate::lock;
    use crate::system::{MADE_UP, Plugged, drive_of};

    /// Folders that play drives and an iPhone, for the tests and to look at the pages.
    pub struct MadeUp {
        pub starts: Vec<PathBuf>,
        pub drives: Mutex<Vec<Drive>>,
        pub phone: Folder,
        /// The cable itself, to a made-up phone that is a program of its own.
        cable: Option<crate::cable::Real>,
        /// Another program can change the drives by writing this file.
        told: Option<PathBuf>,
        /// How long the search takes before it finds anything.
        takes: Duration,
    }

    impl MadeUp {
        #[cfg(test)]
        pub fn new(starts: Vec<PathBuf>, phone: Folder) -> MadeUp {
            MadeUp {
                starts,
                drives: Mutex::default(),
                phone,
                cable: None,
                told: None,
                takes: Duration::ZERO,
            }
        }

        /// As a file says: `starts`, `drives`, `phone` (its Documents), `tells` (how it behaves) and `takes`
        /// (seconds before the search finds anything). With `service`, the address `made_up_phone` of the crate
        /// `baremetal-cable` prints, everything goes over the real cable code to that one instead.
        #[cfg(feature = "stand-in")]
        pub fn told_by(file: &Path) -> Option<MadeUp> {
            let said = Json::parse(&std::fs::read_to_string(file).ok()?).ok()?;
            let path = |name: &str| said.get(name).and_then(Json::as_str).map(PathBuf::from);
            let starts = said.get("starts")?.as_list()?;
            Some(MadeUp {
                starts: starts
                    .iter()
                    .filter_map(|s| Some(s.as_str()?.into()))
                    .collect(),
                drives: Mutex::default(),
                phone: Folder::told_by(&path("phone")?, &path("tells")?),
                cable: said
                    .get("service")
                    .and_then(Json::as_str)
                    .and_then(|address| Some(crate::cable::Real::at(address.parse().ok()?))),
                told: Some(file.to_owned()),
                takes: Duration::from_secs(said.get("takes").and_then(Json::as_u64).unwrap_or(0)),
            })
        }
    }

    fn drive(said: &Json) -> Option<Drive> {
        let text = |name: &str| said.get(name).and_then(Json::as_str);
        let number = |name: &str| said.get(name).and_then(Json::as_u64);
        Some(Drive {
            root: text("root")?.into(),
            label: text("label").unwrap_or_default().to_owned(),
            format: text("format")?.to_owned(),
            total: number("total")?,
            free: number("free")?,
            plugged: match text("plugged")? {
                "usb" => Plugged::Usb,
                "network" => Plugged::Network,
                _ => Plugged::Inside,
            },
            turns: said.get("turns").and_then(Json::as_bool) == Some(true),
        })
    }

    impl Around for MadeUp {
        fn drives(&self) -> Vec<Drive> {
            let said = self
                .told
                .as_ref()
                .and_then(|f| std::fs::read_to_string(f).ok());
            let Some(said) = said.and_then(|text| Json::parse(&text).ok()) else {
                return lock(&self.drives).clone();
            };
            let all = said.get("drives").and_then(Json::as_list).unwrap_or(&[]);
            let mut names = MADE_UP
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for one in all {
                let text = |name: &str| one.get(name).and_then(Json::as_str);
                if let (Some(root), Some(name)) = (text("root"), text("name")) {
                    let pair = (PathBuf::from(root), name.to_owned());
                    if !names.contains(&pair) {
                        names.push(pair);
                    }
                }
            }
            all.iter().filter_map(drive).collect()
        }

        fn starts(&self, _drives: &[Drive]) -> Vec<PathBuf> {
            std::thread::sleep(self.takes);
            self.starts.clone()
        }

        fn free(&self, at: &Path) -> Option<u64> {
            let drives = self.drives();
            drive_of(&drives, at)
                .map(|d| d.free)
                .or_else(|| system::free(at))
        }

        fn cable(&self) -> &dyn Cable {
            match &self.cable {
                Some(cable) => cable,
                None => &self.phone,
            }
        }

        fn open(&self, _what: &str) -> bool {
            true
        }
    }
}
