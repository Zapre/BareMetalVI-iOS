//! The app's log: appended to `Documents/logs/baremetal.log` (visible in the Files app, sent with
//! the Share buttons) and mirrored to the on-screen text view. Every line is written to the file at
//! once, so a kill by the system loses nothing that was logged. `state.txt` beside it names the
//! stage in progress; a stage still named there at the next launch did not end cleanly.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Bytes of log kept for the screen.
const SCREEN_BYTES: usize = 64 * 1024;
/// A log larger than this at launch is set aside as `baremetal-previous.log`.
const ROTATE_BYTES: u64 = 4 << 20;

struct State {
    file: Option<File>,
    path: PathBuf,
    screen: String,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static REFRESH_PENDING: AtomicBool = AtomicBool::new(false);
/// A title has the screen: the log view is drawn at a low rate, last lines only.
static QUIET: AtomicBool = AtomicBool::new(false);
static DIRTY: AtomicBool = AtomicBool::new(false);
static TICKS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// While quiet, the view is drawn every this many seconds and shows this much of the end.
const QUIET_EVERY: u32 = 3;
const QUIET_BYTES: usize = 1800;

unsafe extern "C" {
    static _dispatch_main_q: std::ffi::c_void;
    fn dispatch_async_f(
        queue: *const std::ffi::c_void,
        context: *mut std::ffi::c_void,
        work: extern "C" fn(*mut std::ffi::c_void),
    );
}

/// `Documents/logs`.
pub fn dir() -> PathBuf {
    crate::data::documents().join("logs")
}

/// Opens the log (appending) and shows its tail on screen. Call once, first thing in `main`.
pub fn open() {
    let dir = dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("baremetal.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > ROTATE_BYTES) {
        let _ = std::fs::rename(&path, dir.join("baremetal-previous.log"));
    }
    let mut screen = String::new();
    if let Ok(old) = std::fs::read(&path) {
        let tail = &old[old.len().saturating_sub(SCREEN_BYTES / 2)..];
        let text = String::from_utf8_lossy(tail);
        // Start at a line boundary.
        screen.push_str(text.split_once('\n').map_or(&*text, |(_, rest)| rest));
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .ok();
    if let Some(file) = &file {
        use std::os::fd::AsRawFd;
        let fd = file.as_raw_fd();
        // The runtime crates and the lifted runtime also print (`println!`, `eprintln!`, C's
        // `stderr`): a phone shows that to nobody, so it goes to the log file too. And the last
        // words of a dying process are written to the same file.
        // SAFETY: duplicating an open descriptor onto standard output and standard error.
        unsafe {
            libc::dup2(fd, 1);
            libc::dup2(fd, 2);
        }
        crate::crash::set_log_fd(fd);
    }
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(State { file, path, screen });
    std::panic::set_hook(Box::new(|info| {
        line(&format!("PANIC: {info}"));
    }));
    // What the runtime crates report through `tracing` goes to the same log.
    let _ = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_target(false)
        .without_time()
        .with_max_level(tracing::Level::INFO)
        .with_writer(|| LineWriter(Vec::new()))
        .try_init();
}

/// Collects one `tracing` event and writes it as log lines when dropped.
struct LineWriter(Vec<u8>);

impl Write for LineWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for LineWriter {
    fn drop(&mut self) {
        for text in String::from_utf8_lossy(&self.0).lines() {
            line(text);
        }
    }
}

pub fn path() -> PathBuf {
    STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|s| s.path.clone())
        .unwrap_or_default()
}

/// One line to the file and the screen. Callable from any thread.
pub fn line(text: &str) {
    {
        let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(state) = guard.as_mut() else { return };
        if let Some(file) = state.file.as_mut() {
            let _ = writeln!(file, "{text}");
        }
        state.screen.push_str(text);
        state.screen.push('\n');
        if state.screen.len() > SCREEN_BYTES {
            let mut cut = state.screen.len() - SCREEN_BYTES / 2;
            while !state.screen.is_char_boundary(cut) {
                cut += 1;
            }
            let cut = state.screen[cut..].find('\n').map_or(cut, |i| cut + i + 1);
            state.screen.drain(..cut);
        }
    }
    if QUIET.load(Ordering::Relaxed) {
        // Laying out the whole text for every line cost 8 % of the samples in a CPU report of a
        // boot: `tick` draws the end of it every few seconds instead.
        DIRTY.store(true, Ordering::Relaxed);
        return;
    }
    if !REFRESH_PENDING.swap(true, Ordering::SeqCst) {
        // SAFETY: the main queue exists for the life of the process; the callback takes no context.
        unsafe {
            dispatch_async_f(
                &raw const _dispatch_main_q,
                std::ptr::null_mut(),
                refresh_on_main,
            )
        };
    }
}

extern "C" fn refresh_on_main(_: *mut std::ffi::c_void) {
    REFRESH_PENDING.store(false, Ordering::SeqCst);
    crate::app::show_log(&screen_text());
}

/// A title has the screen (`true`) or gave it back: the log view is then drawn rarely, or again
/// with every line.
pub fn set_quiet(quiet: bool) {
    QUIET.store(quiet, Ordering::Relaxed);
    DIRTY.store(true, Ordering::Relaxed);
    if !quiet && !REFRESH_PENDING.swap(true, Ordering::SeqCst) {
        // SAFETY: as in `line`.
        unsafe {
            dispatch_async_f(
                &raw const _dispatch_main_q,
                std::ptr::null_mut(),
                refresh_on_main,
            )
        };
    }
}

/// Once a second on the main thread: while quiet, draws the last lines every few seconds.
pub fn tick() {
    if !QUIET.load(Ordering::Relaxed) {
        return;
    }
    if TICKS.fetch_add(1, Ordering::Relaxed) % QUIET_EVERY != 0
        || !DIRTY.swap(false, Ordering::Relaxed)
    {
        return;
    }
    let text = screen_text();
    let mut from = text.len().saturating_sub(QUIET_BYTES);
    while !text.is_char_boundary(from) {
        from += 1;
    }
    let from = text[from..].find('\n').map_or(from, |i| from + i + 1);
    crate::app::show_log(&format!(
        "(a title is running: last lines only, drawn every {QUIET_EVERY} s; the log file and the PC have every line)\n{}",
        &text[from..]
    ));
}

pub fn screen_text() -> String {
    STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|s| s.screen.clone())
        .unwrap_or_default()
}

// ---- how the last run ended ----

fn state_path() -> PathBuf {
    dir().join("state.txt")
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Records that `stage` is in progress (`checks`, `boot`).
pub fn stage_begin(stage: &str) {
    let _ = std::fs::write(state_path(), format!("{stage} {}\n", now()));
    line(&format!(
        "--- stage {stage} started, unix time {} ---",
        now()
    ));
}

/// Records that the stage in progress ended in an orderly way.
pub fn stage_end(stage: &str, outcome: &str) {
    let _ = std::fs::write(state_path(), "idle\n");
    line(&format!("--- stage {stage} ended: {outcome} ---"));
}

/// The stage the previous launch was in when the process went away, if any. Clears the record.
pub fn take_unfinished_stage() -> Option<String> {
    let text = std::fs::read_to_string(state_path()).ok()?;
    let _ = std::fs::write(state_path(), "idle\n");
    let stage = text.split_whitespace().next()?;
    (stage != "idle").then(|| stage.to_owned())
}

/// `logln!("format {}", x)`: a line in the log.
#[macro_export]
macro_rules! logln {
    ($($arg:tt)*) => { $crate::log_line(&format!($($arg)*)) };
}
