//! The title's suspend and resume: the routines it registers with
//! `RegisterAppStateChangeNotification`, run when the app leaves the front
//! and when it comes back.
//!
//! The console suspends a title that leaves the screen: its routines run
//! with `quiesced` set, it has about a second to save and go quiet, then it
//! is frozen; on its return they run again with `quiesced` clear. The phone
//! does the same to an app that goes to the background, so the title is
//! told here, with `suspend` among the values of `BAREMETAL_GUESS_DSP` (a set,
//! e.g. `ir,suspend`; nothing to do with DSP), off by default until a
//! phone run has shown it safe. The changes run on a thread of ours, one after another in the
//! order they came, each running the routines in the order they were
//! registered: titles hand the suspend to another thread of theirs and wait
//! for it inside the routine, and the app's own thread must not wait for
//! the title.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Registration id, routine and context of each routine (title addresses).
static ROUTINES: Mutex<Vec<(usize, usize, usize)>> = Mutex::new(Vec::new());

/// Changes not yet run, oldest first: a resume never overtakes the suspend
/// before it.
static CHANGES: (Mutex<VecDeque<bool>>, Condvar) = (Mutex::new(VecDeque::new()), Condvar::new());

/// How long a title may take on a change before it is logged: the console
/// gives a suspending title about a second.
const DEADLINE: Duration = Duration::from_secs(1);

fn routines() -> std::sync::MutexGuard<'static, Vec<(usize, usize, usize)>> {
    ROUTINES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Keeps a routine; its registration id, never 0.
pub fn register(routine: usize, context: usize) -> usize {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    routines().push((id, routine, context));
    id
}

pub fn unregister(id: usize) {
    routines().retain(|&(i, ..)| i != id);
}

/// Tells the title it is suspended (`quiesced`) or resumed, on a thread of
/// ours; nothing when it registered no routine, or the title is in that
/// state already (a resume comes only after a suspend).
pub fn changed(quiesced: bool) {
    static STARTED: OnceLock<bool> = OnceLock::new();
    static SUSPENDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !enabled() {
        return;
    }
    if routines().is_empty() || SUSPENDED.swap(quiesced, std::sync::atomic::Ordering::AcqRel) == quiesced {
        return;
    }
    let started = *STARTED.get_or_init(|| {
        let worker = || loop {
            let changes = CHANGES.0.lock().unwrap_or_else(|e| e.into_inner());
            let mut changes = CHANGES.1.wait_while(changes, |c| c.is_empty()).unwrap_or_else(|e| e.into_inner());
            let Some(quiesced) = changes.pop_front() else {
                continue;
            };
            drop(changes);
            run_routines(quiesced);
        };
        std::thread::Builder::new().name("baremetal app state".into()).spawn(worker).is_ok()
    });
    if !started {
        tracing::warn!(quiesced, "app state: no thread to tell the title on");
        return;
    }
    CHANGES.0.lock().unwrap_or_else(|e| e.into_inner()).push_back(quiesced);
    CHANGES.1.notify_one();
}

/// Whether the title is told (`suspend` in `BAREMETAL_GUESS_DSP`); a test turns it
/// on for itself.
fn enabled() -> bool {
    #[cfg(test)]
    if tests::ON.load(std::sync::atomic::Ordering::Relaxed) {
        return true;
    }
    super::dsp::guess_dsp_values().is_some_and(|values| values.iter().any(|v| v == "suspend"))
}

/// Runs the routines registered now, with `quiesced`. Meanwhile a command
/// queue method we do not have (SuspendX, ResumeX) answers S_OK.
fn run_routines(quiesced: bool) {
    let now: Vec<(usize, usize, usize)> = routines().clone();
    let start = Instant::now();
    baremetal_gpu::object::set_title_changing_state(true);
    for (_, routine, context) in &now {
        // SAFETY: the title's state change routine, `(BOOLEAN quiesced, PVOID context)`.
        unsafe { crate::title::call(*routine, &[u64::from(quiesced), *context as u64]) };
    }
    baremetal_gpu::object::set_title_changing_state(false);
    let took = start.elapsed();
    tracing::info!(quiesced, routines = now.len(), ms = took.as_millis() as u64, "app state: the title was told");
    if took > DEADLINE {
        tracing::warn!(quiesced, ms = took.as_millis() as u64, "app state: the title took longer than the console allows");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;

    /// The switch, for the test.
    pub(super) static ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// A suspend and a resume reach every routine registered, in that order,
    /// with its context; a routine unregistered hears nothing.
    #[test]
    fn suspend_and_resume_reach_the_routines_in_order() {
        static HEARD: Mutex<Vec<(u8, usize)>> = Mutex::new(Vec::new());
        extern "system" fn routine(quiesced: u8, context: *mut c_void) {
            HEARD.lock().unwrap().push((quiesced, context as usize));
        }
        let kept = register(routine as usize, 7);
        let gone = register(routine as usize, 9);
        unregister(gone);
        changed(true); // the switch is off: nothing
        ON.store(true, std::sync::atomic::Ordering::Relaxed);
        changed(false); // not suspended: no resume
        changed(true);
        changed(true);
        changed(false);
        let start = Instant::now();
        while HEARD.lock().unwrap().len() < 2 {
            assert!(start.elapsed() < Duration::from_secs(5), "the title was not told");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(*HEARD.lock().unwrap(), [(1, 7), (0, 7)]);
        unregister(kept);
    }
}
