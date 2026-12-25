//! What can go wrong, as a sentence for the person in front of the computer.

use std::fmt;

use baremetal_setup::size;

/// Why something did not work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// Apple's service is not on this computer, or it does not run or answer.
    NoService,
    /// The phone is no longer on the cable.
    Unplugged,
    /// The phone is locked and refuses to begin anything new.
    Locked,
    NotTrusted,
    /// The app is not on the phone.
    NoApp,
    /// Not enough room: what is needed for the rest of this file, with what has to stay empty, and what there is.
    Full {
        need: u64,
        have: u64,
    },
    /// Another file of this name is on the phone, and nothing was changed. Whoever wants it replaced asks the
    /// person with this name and size, then calls `remove` with `asked: true`.
    Taken {
        name: String,
        bytes: u64,
    },
    /// The file of this name did not arrive as it was sent, several times.
    Damaged(String),
    /// Anything else. The text is a sentence for the person.
    Other(String),
}

impl Trouble {
    /// What happened and what to do now, in one or two short sentences.
    pub fn sentence(&self) -> String {
        match self {
            Trouble::NoService => {
                "This PC cannot talk to iPhones yet. Install Apple Devices from the Microsoft Store and open it once.".to_owned()
            }
            Trouble::Unplugged => {
                "The iPhone is not on the cable any more. Plug it in and try again.".to_owned()
            }
            Trouble::Locked => "The iPhone is locked. Unlock it and try again.".to_owned(),
            Trouble::NotTrusted => {
                "The iPhone does not trust this PC yet. Unlock it and tap Trust. If it does not ask, open Apple Devices.".to_owned()
            }
            Trouble::NoApp => "Install BareMetal VI on the iPhone first.".to_owned(),
            Trouble::Full { need, have } => format!(
                "The iPhone has {} free, {} are needed. Make room on it and try again.",
                size(*have),
                size(*need)
            ),
            Trouble::Taken { name, bytes } => format!(
                "Another file called {name} ({}) is on the iPhone already. Nothing was changed.",
                size(*bytes)
            ),
            Trouble::Damaged(name) => format!(
                "{name} arrives damaged on the iPhone. Try another USB port or another cable, then try again."
            ),
            Trouble::Other(sentence) => sentence.clone(),
        }
    }

    pub(crate) fn odd() -> Trouble {
        let text = "The iPhone gave an answer this program does not understand. Restart the iPhone and try again.";
        Trouble::Other(text.to_owned())
    }

    pub(crate) fn silent() -> Trouble {
        let text = "The iPhone does not answer. Unlock it, pull out the cable and put it back in.";
        Trouble::Other(text.to_owned())
    }

    pub(crate) fn broken() -> Trouble {
        let text =
            "The connection to the iPhone breaks off. Try another cable or another USB port.";
        Trouble::Other(text.to_owned())
    }
}

impl fmt::Display for Trouble {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.sentence())
    }
}

impl std::error::Error for Trouble {}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rules for words on the screen: short, plain, nothing that shouts, no codes.
    #[test]
    fn every_trouble_says_what_to_do_in_plain_words() {
        let all = [
            Trouble::NoService,
            Trouble::Unplugged,
            Trouble::Locked,
            Trouble::NotTrusted,
            Trouble::NoApp,
            Trouble::Full {
                need: 12_400_000_000,
                have: 3_900_000_000,
            },
            Trouble::Taken {
                name: "levels.rpf.gpk".into(),
                bytes: 7_500_000_000,
            },
            Trouble::Damaged("levels.rpf.gpk".into()),
            Trouble::odd(),
            Trouble::silent(),
            Trouble::broken(),
        ];
        for trouble in all {
            let text = trouble.sentence();
            assert!(text.ends_with('.') && text.len() < 130, "{text}");
            assert!(!text.contains(['!', '_', '{']), "{text}");
        }
        let full = Trouble::Full {
            need: 12_400_000_000,
            have: 3_900_000_000,
        };
        assert_eq!(
            full.sentence(),
            "The iPhone has 3.9 GB free, 12.4 GB are needed. Make room on it and try again."
        );
    }
}
