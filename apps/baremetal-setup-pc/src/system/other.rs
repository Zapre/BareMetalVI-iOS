//! Not Windows: enough for the tests.

use std::io::Read as _;
use std::path::Path;
use std::process::Command;

use super::Drive;

pub fn polite() {}

pub struct Awake;

impl Awake {
    pub fn new() -> Awake {
        Awake
    }
}

pub fn random() -> [u8; 16] {
    let mut out = [0; 16];
    let read = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut out));
    read.expect("the system gives random numbers");
    out
}

pub fn clock_is_ahead_by(_seconds: i64) -> i64 {
    0
}

pub fn console() {}

pub fn start(command: &mut Command) -> bool {
    command.spawn().is_ok()
}

pub fn message(title: &str, text: &str) {
    eprintln!("{title}\n{text}");
}

pub fn close_window(_title: &str) {}

pub fn bring_forward(_title: &str) -> bool {
    false
}

pub fn open(what: &str) -> bool {
    Command::new("open").arg(what).spawn().is_ok()
}

pub fn setting_of_app(_name: &str) -> Option<String> {
    None
}

pub fn free(path: &Path) -> Option<u64> {
    let there = path.ancestors().find(|p| p.is_dir())?;
    let out = Command::new("df").arg("-Pk").arg(there).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let kib: u64 = text
        .lines()
        .nth(1)?
        .split_whitespace()
        .nth(3)?
        .parse()
        .ok()?;
    Some(kib * 1024)
}

pub fn drives() -> Vec<Drive> {
    Vec::new()
}
