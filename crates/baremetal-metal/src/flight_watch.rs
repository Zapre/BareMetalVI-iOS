//! `BAREMETAL_TRACE_DISPATCH_INPUT`: whether title memory a dispatch reads had changed by the
//! time its command buffer ended.
//!
//! The GPU reads title memory when it runs a dispatch, not when the title records it. A
//! console wave reads a scalar once; the host's threads each read it, so a block that changes
//! while a dispatch runs can give the threads of one group different values (the group vote in
//! the translator's console flow is there for that). A run that passes cannot say whether the
//! memory changed under it. This does: the host snapshots the block when the dispatch is
//! recorded ([`note`]), and compares it when the command buffer that holds the dispatch is
//! committed and again when Metal reports it ended.
//!
//! A note finds its command buffer by the shader's hash in the command buffer's pass labels,
//! which only `BAREMETAL_TRACE_GPU_FAILS=1` keeps: without it nothing is logged.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// A block a dispatch reads, as it was when the dispatch was recorded.
struct Note {
    hash: String,
    at: usize,
    before: Vec<u8>,
    recorded: f64,
    /// The command buffer that holds the dispatch, when it was committed, and whether the
    /// block had already changed by then.
    flight: Option<(u64, f64, bool)>,
}

/// The notes not yet reported, oldest first.
#[derive(Default)]
pub(crate) struct Watch {
    notes: VecDeque<Note>,
    lines: u32,
}

/// Notes kept (a dispatch that is never committed leaves one) and lines printed.
const KEPT: usize = 256;
const LINES: u32 = 400;

/// The bytes that differ between two equal-length blocks, and the first dword that does (its
/// byte offset, the old value, the new one).
pub(crate) fn difference(before: &[u8], now: &[u8]) -> Option<(usize, usize, u32, u32)> {
    let bytes = before.iter().zip(now).filter(|(a, b)| a != b).count();
    let at = before.iter().zip(now).position(|(a, b)| a != b)? & !3;
    let word = |b: &[u8]| {
        let mut w = [0u8; 4];
        let end = (at + 4).min(b.len());
        w[..end - at].copy_from_slice(&b[at..end]);
        u32::from_le_bytes(w)
    };
    Some((bytes, at, word(before), word(now)))
}

impl Watch {
    fn note(&mut self, hash: &str, at: usize, before: Vec<u8>, now: f64) {
        if self.notes.len() >= KEPT {
            self.notes.pop_front();
        }
        self.notes.push_back(Note { hash: hash.to_owned(), at, before, recorded: now, flight: None });
    }

    /// Command buffer `serial` was committed: each `compute <hash>` in its pass labels takes the
    /// oldest note of that hash that has no command buffer yet.
    fn committed(&mut self, serial: u64, labels: &str, now: f64, read: &dyn Fn(usize, &mut [u8]) -> bool) {
        let hashes: Vec<String> = self.notes.iter().filter(|n| n.flight.is_none()).map(|n| n.hash.clone()).collect();
        let mut seen = std::collections::HashSet::new();
        for hash in hashes.into_iter().filter(|h| seen.insert(h.clone())) {
            let dispatches = labels.matches(&format!("compute {hash}")).count();
            for note in self.notes.iter_mut().filter(|n| n.flight.is_none() && n.hash == hash).take(dispatches) {
                let mut current = vec![0u8; note.before.len()];
                let changed = read(note.at, &mut current) && current != note.before;
                note.flight = Some((serial, now, changed));
            }
        }
    }

    /// Command buffer `serial` ended: a line for each of its notes.
    fn ended(&mut self, serial: u64, now: f64, read: &dyn Fn(usize, &mut [u8]) -> bool) -> Vec<(bool, String)> {
        let mut lines = Vec::new();
        let mut kept = VecDeque::with_capacity(self.notes.len());
        for note in self.notes.drain(..) {
            let Some((s, committed, early)) = note.flight.filter(|f| f.0 == serial) else {
                kept.push_back(note);
                continue;
            };
            let mut current = vec![0u8; note.before.len()];
            let head = format!(
                "dispatch input of compute {}: {} bytes at {:#x}, command buffer #{s} (recorded t={:.3}, committed t={committed:.3}, ended t={now:.3})",
                note.hash,
                note.before.len(),
                note.at,
                note.recorded
            );
            let line = if !read(note.at, &mut current) {
                (false, format!("{head}: could not be read again"))
            } else {
                match difference(&note.before, &current) {
                    None => (false, format!("{head}: unchanged")),
                    Some((bytes, at, old, new)) => (
                        true,
                        format!(
                            "{head}: CHANGED before its command buffer ended, {bytes} bytes differ, first at +{at:#x} ({old:08x} -> {new:08x}); {}",
                            if early { "it had already changed when the command buffer was committed" } else { "it was still the same when the command buffer was committed" }
                        ),
                    ),
                }
            };
            if self.lines < LINES {
                self.lines += 1;
                lines.push(line);
            }
        }
        self.notes = kept;
        lines
    }
}

static WATCH: Mutex<Option<Watch>> = Mutex::new(None);
/// Whether a note was ever made: the commit and completion paths ask nothing else otherwise.
static NOTED: AtomicBool = AtomicBool::new(false);

/// Seconds since the start, as the other lines have them.
fn now() -> f64 {
    #[cfg(target_vendor = "apple")]
    return crate::metal::since_start();
    #[cfg(not(target_vendor = "apple"))]
    0.0
}

/// Reads this process's memory without faulting where it is not mapped: a completion handler
/// runs on Metal's thread, long after the title may have let the memory go.
fn read(at: usize, out: &mut [u8]) -> bool {
    #[cfg(target_vendor = "apple")]
    {
        unsafe extern "C" {
            static mach_task_self_: u32;
            fn vm_read_overwrite(task: u32, address: usize, size: usize, data: usize, got: *mut usize) -> i32;
        }
        let mut got = 0usize;
        // SAFETY: the kernel checks the source range and writes at most `out.len()` bytes to `out`.
        let result = unsafe { vm_read_overwrite(mach_task_self_, at, out.len(), out.as_mut_ptr() as usize, &mut got) };
        result == 0 && got == out.len()
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        let _ = (at, out);
        false
    }
}

/// A dispatch of compute shader `hash` was recorded that reads `len` bytes of title memory at
/// `at` (this process's address): they are kept as they are now. Up to 4 KiB.
pub fn note(hash: &str, at: usize, len: usize) {
    let mut before = vec![0u8; len.min(4096)];
    if before.is_empty() || !read(at, &mut before) {
        return;
    }
    NOTED.store(true, Ordering::Relaxed);
    WATCH.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).note(hash, at, before, now());
}

/// Command buffer `serial` with pass labels `labels` was committed.
pub(crate) fn committed(serial: u64, labels: &str) {
    if NOTED.load(Ordering::Relaxed)
        && let Some(watch) = WATCH.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
    {
        watch.committed(serial, labels, now(), &read);
    }
}

/// Metal reported command buffer `serial` ended (on its own thread: nothing here may panic or
/// wait on the title).
pub(crate) fn ended(serial: u64) {
    if !NOTED.load(Ordering::Relaxed) {
        return;
    }
    let lines = match WATCH.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        Some(watch) => watch.ended(serial, now(), &read),
        None => return,
    };
    for (changed, line) in lines {
        if changed {
            tracing::warn!("{line}");
        } else {
            tracing::info!("{line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn a_block_that_changes_in_flight_is_told_from_one_that_does_not() {
        // Two blocks of "title memory", read by address.
        let memory = RefCell::new(vec![0u8; 64]);
        memory.borrow_mut()[20] = 0x41;
        let read = |at: usize, out: &mut [u8]| {
            let m = memory.borrow();
            match m.get(at..at + out.len()) {
                Some(bytes) => {
                    out.copy_from_slice(bytes);
                    true
                }
                None => false,
            }
        };
        let snapshot = |at: usize, len: usize| memory.borrow()[at..at + len].to_vec();
        let mut w = Watch::default();
        let (hash, other) = ("a1f6cdf8874960a9", "585ecfc8622dffca");
        // Two dispatches of one shader (blocks at 0 and 32) and one of another, in two command
        // buffers: the first holds one of each.
        w.note(hash, 0, snapshot(0, 32), 1.0);
        w.note(hash, 32, snapshot(32, 32), 1.1);
        w.note(other, 0, snapshot(0, 32), 1.2);
        w.committed(7, &format!("q1 #7 | compute: compute {hash} 569x1x1; compute {other} 2x1x1;"), 2.0, &read);
        // The first block changes while #7 is in flight.
        memory.borrow_mut()[20] = 0;
        w.committed(8, &format!("q1 #8 | compute: compute {hash} 693x1x1;"), 2.5, &read);
        // A command buffer with no note prints nothing and takes none.
        assert!(w.ended(6, 2.6, &read).is_empty());
        let lines = w.ended(7, 3.0, &read);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines.iter().all(|(changed, _)| *changed));
        assert!(lines[0].1.contains("CHANGED before its command buffer ended, 1 bytes differ, first at +0x14 (00000041 -> 00000000)"), "{}", lines[0].1);
        assert!(lines[0].1.contains("still the same when the command buffer was committed"), "{}", lines[0].1);
        // #8's block did not change; its note was not taken by #7, whose labels name the
        // shader once.
        let lines = w.ended(8, 3.5, &read);
        assert_eq!(lines.len(), 1);
        assert!(!lines[0].0 && lines[0].1.ends_with("at 0x20, command buffer #8 (recorded t=1.100, committed t=2.500, ended t=3.500): unchanged"), "{}", lines[0].1);
        assert!(w.notes.is_empty());
        // A block that had changed before the commit says so; one that can no longer be read too.
        w.note(hash, 0, snapshot(0, 32), 4.0);
        memory.borrow_mut()[3] = 9;
        w.committed(9, &format!("compute {hash} 1x1x1"), 4.5, &read);
        assert!(w.ended(9, 5.0, &read)[0].1.contains("already changed when the command buffer was committed"));
        w.note(hash, 48, snapshot(48, 16), 6.0);
        w.committed(10, &format!("compute {hash} 1x1x1"), 6.5, &read);
        memory.borrow_mut().truncate(50);
        assert!(w.ended(10, 7.0, &read)[0].1.ends_with("could not be read again"));
        // No more than `KEPT` notes wait for a command buffer.
        for k in 0..KEPT + 8 {
            w.note(hash, 0, vec![0; 4], k as f64);
        }
        assert_eq!(w.notes.len(), KEPT);
    }

    #[test]
    fn the_first_dword_that_differs_is_named() {
        assert_eq!(difference(&[1, 2, 3, 4], &[1, 2, 3, 4]), None);
        assert_eq!(difference(&[0, 0, 0, 0, 5, 6, 7, 8], &[0, 0, 0, 0, 5, 6, 9, 9]), Some((2, 4, 0x0807_0605, 0x0909_0605)));
        // A block that ends inside a dword.
        assert_eq!(difference(&[0, 0, 0, 0, 5, 6], &[0, 0, 0, 0, 5, 7]), Some((1, 4, 0x0605, 0x0705)));
    }
}
