//! The switches a run translates with: settings files as the phone reads them (`NAME=VALUE`
//! lines, `#` comments; later files and `--set` win, as the phone's own `baremetal.env` wins over
//! its defaults), put into this process's environment before anything reads it. The parsing is
//! `crates/baremetal-metal/examples/translation_map.rs`'s `read_env` / `parse_line`.

use std::path::PathBuf;

/// The phone's defaults, then the settings it fetches: the order the app applies them in.
pub const PHONE_FILES: [&str; 2] = [
    "D:/port/ios/transfer/phone-defaults.txt",
    "D:/port/ios/transfer/baremetal.env",
];

/// Settings in the order they apply: files first (in order), then single `NAME=VALUE`s.
#[derive(Clone, Debug, Default)]
pub struct Settings {
    pub files: Vec<PathBuf>,
    pub sets: Vec<(String, String)>,
}

impl Settings {
    /// Every `NAME=VALUE` in application order (a name set twice keeps the later value).
    pub fn pairs(&self) -> Result<Vec<(String, String)>, String> {
        let mut out = Vec::new();
        for f in &self.files {
            let text = std::fs::read_to_string(f).map_err(|e| format!("{}: {e}", f.display()))?;
            out.extend(text.lines().filter_map(parse_line));
        }
        out.extend(self.sets.iter().cloned());
        Ok(out)
    }

    /// Puts the settings into the environment. Call once, first thing, before any thread starts
    /// and before anything reads a switch (the switches are read once and kept).
    pub fn apply(&self) -> Result<Vec<(String, String)>, String> {
        let pairs = self.pairs()?;
        for (name, value) in &pairs {
            // SAFETY: called before any other thread exists and before the environment is read.
            unsafe { std::env::set_var(name, value) };
        }
        Ok(pairs)
    }

    /// The arguments that give a child process the same settings.
    pub fn args(&self) -> Vec<String> {
        let mut a = Vec::new();
        for f in &self.files {
            a.push("--env".into());
            a.push(f.display().to_string());
        }
        for (n, v) in &self.sets {
            a.push("--set".into());
            a.push(format!("{n}={v}"));
        }
        a
    }
}

pub fn parse_line(line: &str) -> Option<(String, String)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (name, value) = line.split_once('=')?;
    Some((name.trim().to_string(), value.trim().to_string()))
}

/// The value the environment has for `name` now (after [`Settings::apply`]), for the summary.
pub fn current(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| "(unset)".into())
}
