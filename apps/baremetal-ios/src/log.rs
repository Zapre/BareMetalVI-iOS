//! The app's log: appended to `Documents/baremetal.log` (visible in the Files app, sent with the
//! Share button) and mirrored to the on-screen text view.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Bytes of log kept for the screen.
const SCREEN_BYTES: usize = 64 * 1024;

struct State {
    file: Option<File>,
    path: PathBuf,
    screen: String,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static REFRESH_PENDING: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    static _dispatch_main_q: std::ffi::c_void;
    fn dispatch_async_f(
        queue: *const std::ffi::c_void,
        context: *mut std::ffi::c_void,
        work: extern "C" fn(*mut std::ffi::c_void),
    );
}

/// The app's data root: `Documents` in the sandbox container.
pub fn documents() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    home.join("Documents")
}

/// Opens the log (appending) and shows its tail on screen. Call once, first thing in `main`.
pub fn open() {
    let dir = documents();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("baremetal.log");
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

pub fn screen_text() -> String {
    STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|s| s.screen.clone())
        .unwrap_or_default()
}

/// `logln!("format {}", x)`: a line in the log.
#[macro_export]
macro_rules! logln {
    ($($arg:tt)*) => { $crate::log_line(&format!($($arg)*)) };
}
