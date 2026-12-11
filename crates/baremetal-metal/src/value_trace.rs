//! `BAREMETAL_TRACE_VALUE_WRITES`: the value writes the title asks of the GPU (fills of title
//! memory that run in queue order, behind the passes submitted before them) and the fence
//! signals the host pays from the CPU, one line each.
//!
//! A value write goes to the place in a pool that the title's address showed when the write
//! was prepared. One done late (paid on the CPU for a command buffer that failed or was never
//! reported on, or after a piece boundary) lands there whatever the title has put there since,
//! and a signal paid on the CPU moves a fence's completed value without the GPU having reached
//! it. A phone's runs ended on a list node in the title's command pages that had been written
//! over; these lines say whether a value write did it and whether a fence ran ahead.
//!
//! `1`: the writes that touch the range the system layer asked to have watched ([`watch`]),
//! and every signal paid on the CPU. `all`: every write. Each line has the seconds since the
//! start, as the command-page watch's has.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Asked {
    Off,
    Watched,
    All,
}

/// The switch's value: unset, empty or `0` is off; `all` is every write; anything else the
/// watched range's.
pub(crate) fn parse(raw: Option<&str>) -> Asked {
    match raw.map(str::trim) {
        None | Some("" | "0") => Asked::Off,
        Some("all") => Asked::All,
        Some(_) => Asked::Watched,
    }
}

fn asked() -> Asked {
    static ASKED: std::sync::OnceLock<Asked> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| parse(baremetal_core::switches::TRACE_VALUE_WRITES.var().ok().as_deref()))
}

/// The memory whose value writes are logged: (address, bytes) in this process, as the pool's
/// own mapping has it.
static WATCHED: Mutex<Option<(usize, usize)>> = Mutex::new(None);

/// Value writes that touch `[address, address + len)` of a pool's own mapping are logged from
/// now on (`BAREMETAL_TRACE_VALUE_WRITES=1`). For the system layer, which knows where the
/// title keeps what it watches.
pub fn watch(address: usize, len: usize) {
    *WATCHED.lock().unwrap_or_else(|e| e.into_inner()) = Some((address, len));
    if asked() != Asked::Off {
        tracing::info!(address = format_args!("{address:#x}"), len, "value writes into this range are logged (BAREMETAL_TRACE_VALUE_WRITES)");
    }
}

/// Whether a write of `len` bytes at `at` is one to log.
pub(crate) fn wanted(asked: Asked, watched: Option<(usize, usize)>, at: usize, len: usize) -> bool {
    match asked {
        Asked::Off => false,
        Asked::All => true,
        Asked::Watched => watched.is_some_and(|(from, n)| at < from.saturating_add(n) && from < at.saturating_add(len.max(1))),
    }
}

/// Lines of `all` printed so far, which stops at [`MOST`]: a frame has hundreds of writes.
static LINES: AtomicU32 = AtomicU32::new(0);
const MOST: u32 = 50_000;

/// A value write of `len` bytes of `value` at `at` (this process's address of the pool's
/// memory). `how`: encoded for the GPU, or paid on the CPU and why.
pub(crate) fn write(how: &str, seconds: f64, at: usize, len: usize, value: u8) {
    let asked = asked();
    if asked == Asked::Off {
        return;
    }
    let watched = *WATCHED.lock().unwrap_or_else(|e| e.into_inner());
    if !wanted(asked, watched, at, len) || (asked == Asked::All && LINES.fetch_add(1, Ordering::Relaxed) >= MOST) {
        return;
    }
    tracing::info!("value write {how}: t={seconds:.3} at={at:#x} len={len} value={value:#x}");
}

/// One thing of the GPU's seen over the watched range: what it is, where, and when.
struct Touch {
    what: &'static str,
    at: usize,
    len: usize,
    detail: String,
    /// Seconds since the start when it was first and last set up, and how often.
    first: f64,
    last: f64,
    times: u64,
}

/// The views and copies seen over the watched range, by kind, place and length.
#[derive(Default)]
pub(crate) struct Touched(std::collections::HashMap<(usize, usize, usize), Touch>, usize);

/// Places and lengths kept, and lines printed for new ones. A phone's run set up more than
/// 4,096 distinct views over the title's command pages before the world's first frame: with
/// that many kept, later ones were dropped unseen, and "nothing covers it" said nothing of
/// them. Past the limit the half seen longest ago makes room, so what is set up now is kept.
const KEPT: usize = 262_144;
const SAID: usize = 4096;

/// The title's rule for what it cuts from its command pages, as the system layer read it from
/// the title's code: blocks are cut downward from a page's top, a request that does not fit
/// takes a new page, and the page's last bytes hold its list node. So nothing the title hands
/// out of those pages crosses a page's end, and nothing reaches a page's last [`NODE`] bytes
/// where the page has an end node (a page taken by a context without a command-allocator
/// record has none, and the title may cut a block up to its end: such a line is read against
/// the system layer's line for the same page). The watched range is those pages, [`PAGE`]
/// bytes each from the range's start; the page size is the title's own word, 128 KiB in this
/// build.
const PAGE: usize = 128 << 10;
const NODE: usize = 24;

/// How `[at, at + len)` breaks that rule in pages that start at `from`: `None` if it does not.
pub(crate) fn outside_the_rule(from: usize, at: usize, len: usize) -> Option<&'static str> {
    if len == 0 {
        return None;
    }
    let Some(offset) = at.checked_sub(from) else { return Some("starts before the pages and runs into them") };
    let end = offset % PAGE + len;
    if end > PAGE {
        Some("crosses a page's end")
    } else if end > PAGE - NODE {
        Some("reaches a page's last 24 bytes (the title's own only in a page that has no end node)")
    } else {
        None
    }
}

impl Touched {
    /// Notes one; whether it is new and among the first [`SAID`] (those get a line each).
    fn note(&mut self, what: &'static str, at: usize, len: usize, detail: &dyn std::fmt::Debug, now: f64) -> bool {
        self.note_new(what, at, len, detail, now).1
    }

    /// Notes one; whether it is new, and whether it is among the first [`SAID`] new ones.
    fn note_new(&mut self, what: &'static str, at: usize, len: usize, detail: &dyn std::fmt::Debug, now: f64) -> (bool, bool) {
        let key = (what.as_ptr() as usize, at, len);
        if let Some(t) = self.0.get_mut(&key) {
            (t.last, t.times) = (now, t.times + 1);
            return (false, false);
        }
        if self.0.len() >= KEPT {
            // Rare: the half set up longest ago goes, in one pass.
            let mut times: Vec<f64> = self.0.values().map(|t| t.last).collect();
            let middle = times.len() / 2;
            let (_, &mut median, _) = times.select_nth_unstable_by(middle, f64::total_cmp);
            self.0.retain(|_, t| t.last >= median);
        }
        self.0.insert(key, Touch { what, at, len, detail: format!("{detail:?}"), first: now, last: now, times: 1 });
        self.1 += 1;
        (true, self.1 <= SAID)
    }

    /// What was seen over `[address, address + len)`, lowest address first: one clause each.
    fn covering(&self, address: usize, len: usize) -> Vec<String> {
        let mut found: Vec<&Touch> = self
            .0
            .values()
            .filter(|t| t.at < address.saturating_add(len.max(1)) && address < t.at.saturating_add(t.len.max(1)))
            .collect();
        found.sort_by(|a, b| (a.at, a.len, a.what).cmp(&(b.at, b.len, b.what)));
        found
            .iter()
            .map(|t| {
                format!(
                    "{} {:#x}..{:#x} ({}) set up {} times, t={:.3} to t={:.3}",
                    t.what,
                    t.at,
                    t.at + t.len,
                    t.detail,
                    t.times,
                    t.first,
                    t.last
                )
            })
            .collect()
    }
}

static TOUCHED: Mutex<Option<Touched>> = Mutex::new(None);

/// Seconds since the start, as the other lines have them.
fn now() -> f64 {
    #[cfg(target_vendor = "apple")]
    return crate::metal::since_start();
    #[cfg(not(target_vendor = "apple"))]
    0.0
}

/// Something of the GPU's that lies over title memory was set up: a buffer view written into
/// a descriptor heap, or a copy whose destination is a buffer. With the switch on, each one
/// that touches the watched range is a line, once for each place and length, and is kept for
/// [`what_covers`]: nothing else in a run's log says what a shader or a copy could reach
/// there, and a store past a typed view's last element went on into the bytes after it before
/// the translated shader checked the index. `at` is this process's address, as the pool's own
/// mapping has it; a view of a second mapping of the same memory is not seen.
pub(crate) fn touches(what: &'static str, at: usize, len: usize, detail: &dyn std::fmt::Debug) {
    if asked() == Asked::Off {
        return;
    }
    let watched = *WATCHED.lock().unwrap_or_else(|e| e.into_inner());
    // Only the watched range's, also with `all`: a frame has thousands of views.
    if !wanted(Asked::Watched, watched, at, len) {
        return;
    }
    let (from, n) = watched.unwrap_or_default();
    let mut touched = TOUCHED.lock().unwrap_or_else(|e| e.into_inner());
    let (new, say) = touched.get_or_insert_with(Default::default).note_new(what, at, len, detail, now());
    drop(touched);
    if say {
        tracing::info!(
            "in the watched range: {what} at={at:#x} len={len} end={:#x} ({detail:?}); the range is {from:#x}..{:#x}",
            at + len,
            from + n
        );
    }
    // What the title does not cut from its command pages: said for each new place, whatever
    // the number of lines before.
    if new
        && let Some(how) = outside_the_rule(from, at, len)
    {
        static SAID_OUTSIDE: AtomicU32 = AtomicU32::new(0);
        if SAID_OUTSIDE.fetch_add(1, Ordering::Relaxed) < 2000 {
            let offset = at.saturating_sub(from);
            tracing::warn!(
                "in the watched range, not as the title cuts its command pages: {what} at={at:#x} len={len} end={:#x} ({detail:?}) {how}: page {} at +{:#x}, t={:.3}",
                at + len,
                offset / PAGE,
                offset % PAGE,
                now()
            );
        }
    }
}

/// The value writes one command buffer owed and the host paid from the CPU, as one line: how
/// many, where they lie, and the first of them. Byte fills that follow one another (the bytes
/// of one 32 or 64-bit value) are joined into one write. `at` is this process's address of the
/// pool's memory.
pub(crate) fn paid_line(why: &str, seconds: f64, fills: &[(usize, usize, u8)]) -> String {
    // (address, bytes, the value's bytes in order, lowest first)
    let mut writes: Vec<(usize, Vec<u8>)> = Vec::new();
    for &(at, len, value) in fills {
        match writes.last_mut() {
            Some((start, bytes)) if *start + bytes.len() == at && bytes.len() + len <= 8 => bytes.extend(std::iter::repeat_n(value, len)),
            _ => writes.push((at, std::iter::repeat_n(value, len.min(64)).collect())),
        }
    }
    let (low, high) = (writes.iter().map(|w| w.0).min().unwrap_or(0), writes.iter().map(|w| w.0 + w.1.len()).max().unwrap_or(0));
    let shown: Vec<String> = writes
        .iter()
        .take(48)
        .map(|(at, bytes)| {
            let value = bytes.iter().rev().fold(String::new(), |mut text, b| {
                text.push_str(&format!("{b:02x}"));
                text
            });
            format!("{at:#x}={value}")
        })
        .collect();
    format!(
        "value writes {why}: t={seconds:.3}, {} byte fills, {} values between {low:#x} and {high:#x}: {}{}",
        fills.len(),
        writes.len(),
        shown.join(" "),
        if writes.len() > shown.len() { " ..." } else { "" }
    )
}

/// [`paid_line`] logged, for the first command buffers that are paid this way (always: a
/// failed command buffer is rare, and where its value writes went is what a title fault right
/// after it asks).
pub(crate) fn paid(why: &str, seconds: f64, fills: &[(usize, usize, u8)]) {
    static SAID: AtomicU32 = AtomicU32::new(0);
    if !fills.is_empty() && SAID.fetch_add(1, Ordering::Relaxed) < 64 {
        tracing::warn!("{}", paid_line(why, seconds, fills));
    }
}

/// Whether the switch is on: for a caller that has work to do before it can note anything.
pub fn on() -> bool {
    asked() != Asked::Off
}

/// A buffer view the host wrote into a descriptor heap by a path that does not pass the
/// backend's own note (an entry written from words kept from before), or whose kind the host
/// knows and the backend does not: `kind` says which. As [`touches`]. `title` is the view's
/// address as the title gave it: a pool's regions can lie in another order in the pool's own
/// mapping than in the title's addresses (one reservation mapped in five slices, say), so a
/// view found in the watched pages whose title address is not theirs was carried there by the
/// wrong distance.
pub fn view(kind: &'static str, at: usize, len: usize, title: u64) {
    touches(kind, at, len, &format_args!("title address {title:#x}"));
}

/// What of the GPU's has been set up over `[address, address + len)` (the pool's own mapping)
/// since the watch began: every buffer view written into a descriptor heap and every copy into
/// a buffer that overlaps it, with its range, how often and when (seconds since the start).
/// For the system layer's watch, to put in its line when it finds bytes written over. It
/// takes this module's lock only and calls nothing. Not seen: a view of a second mapping of
/// the same memory, a root view (none of the title's shaders stores through one), and what a
/// shader stores past a view's end.
pub fn what_covers(address: usize, len: usize) -> String {
    if asked() == Asked::Off {
        return "not recorded (BAREMETAL_TRACE_VALUE_WRITES is off)".to_owned();
    }
    let touched = TOUCHED.lock().unwrap_or_else(|e| e.into_inner());
    let found = touched.as_ref().map(|t| (t.covering(address, len), t.0.len())).unwrap_or_default();
    match found {
        (clauses, _) if !clauses.is_empty() => clauses.join("; "),
        (_, kept) => format!("no view and no copy of the GPU's over it ({kept} kept of those seen in the watched range)"),
    }
}

/// A fence signal paid on the CPU: the event's completed value goes from `from` to `to`
/// without the GPU having reached it. `why` as for [`write`].
pub(crate) fn signal(why: &str, seconds: f64, event: usize, from: u64, to: u64) {
    if asked() != Asked::Off {
        tracing::info!("fence signal {why}: t={seconds:.3} event={event:#x} from={from} to={to}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_says_which_writes_are_logged() {
        assert_eq!(parse(None), Asked::Off);
        assert_eq!(parse(Some(" ")), Asked::Off);
        assert_eq!(parse(Some("0")), Asked::Off);
        assert_eq!(parse(Some("1")), Asked::Watched);
        assert_eq!(parse(Some("all")), Asked::All);
        let range = Some((0x1000, 0x100));
        assert!(!wanted(Asked::Off, range, 0x1000, 1));
        assert!(wanted(Asked::All, None, 0, 1));
        // In the range, across its start, across its end; not beside it, and not without one.
        assert!(wanted(Asked::Watched, range, 0x1080, 1));
        assert!(wanted(Asked::Watched, range, 0xff8, 16) && wanted(Asked::Watched, range, 0x10ff, 8));
        assert!(!wanted(Asked::Watched, range, 0xff0, 16) && !wanted(Asked::Watched, range, 0x1100, 1));
        assert!(!wanted(Asked::Watched, None, 0x1080, 1));
    }

    #[test]
    fn the_value_writes_a_failed_command_buffer_was_paid_are_one_line() {
        // A 32-bit 1 at 0x1000 (a byte of 1, three of 0), a 64-bit 0x0102 at 0x2000, a lone byte.
        let fills = [(0x1000, 1, 1u8), (0x1001, 3, 0), (0x2000, 1, 2), (0x2001, 1, 1), (0x2002, 6, 0), (0x3000, 1, 0xff)];
        let line = paid_line("paid on the CPU for a command buffer that failed", 249.548, &fills);
        assert_eq!(
            line,
            "value writes paid on the CPU for a command buffer that failed: t=249.548, 6 byte fills, 3 values between 0x1000 and 0x3001: 0x1000=00000001 0x2000=0000000000000102 0x3000=ff"
        );
        // Two values next to each other stay two once the first has eight bytes.
        let two = paid_line("x", 0.0, &[(0x10, 8, 0), (0x18, 4, 7)]);
        assert!(two.ends_with("0x10=0000000000000000 0x18=07070707"), "{two}");
    }

    #[test]
    fn a_range_the_title_would_not_cut_from_a_command_page_is_told() {
        let from = 0x7a6c_4f00_00usize;
        // Inside a page, up to the node: the title's.
        assert_eq!(outside_the_rule(from, from + 0x1f3e0, 0xa90), None);
        assert_eq!(outside_the_rule(from, from + 5 * PAGE + 0x1ff80, 0x60 + 8), None);
        assert_eq!(outside_the_rule(from, from, PAGE - NODE), None);
        // Into the node, to the page's end, over it.
        assert_eq!(outside_the_rule(from, from + 0x1ff80, 0x60 + 9), Some("reaches a page's last 24 bytes (the title's own only in a page that has no end node)"));
        assert_eq!(outside_the_rule(from, from + 3 * PAGE + 0x1ffe8, 24), Some("reaches a page's last 24 bytes (the title's own only in a page that has no end node)"));
        assert_eq!(outside_the_rule(from, from + 0x1ff68, 0x200), Some("crosses a page's end"));
        assert_eq!(outside_the_rule(from, from + 2 * PAGE, 3 * PAGE), Some("crosses a page's end"));
        // From before the pages into them; nothing at all.
        assert_eq!(outside_the_rule(from, from - 16, 64), Some("starts before the pages and runs into them"));
        assert_eq!(outside_the_rule(from, from + 8, 0), None);
    }

    #[test]
    fn what_was_set_up_over_a_range_is_named_with_its_end() {
        let mut t = Touched::default();
        let (view, copy) = ("a typed buffer view that can be written", "a copy from a buffer");
        // A view that ends 24 bytes before a page's end, set up twice; a copy further on.
        assert!(t.note(view, 0x1_0000, 0xffe8, &"R32Uint", 1.0));
        assert!(!t.note(view, 0x1_0000, 0xffe8, &"R32Uint", 2.5));
        assert!(t.note(copy, 0x4_0000, 0x100, &"from 0x9000", 3.0));
        // The same place and length as another kind is its own entry.
        assert!(t.note("a buffer view", 0x1_0000, 0xffe8, &"raw", 4.0));
        // The node in the page's last 24 bytes: nothing covers it.
        assert!(t.covering(0x1_ffe8, 24).is_empty());
        // The bytes before it: both views, the typed one with its count and times.
        let found = t.covering(0x1_ffc0, 64);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found.iter().any(|c| c.starts_with("a typed buffer view that can be written 0x10000..0x1ffe8 (\"R32Uint\") set up 2 times, t=1.000 to t=2.500")), "{found:?}");
        assert!(t.covering(0x4_00ff, 1).len() == 1 && t.covering(0x4_0100, 1).is_empty());
        // New places past the first `SAID` are kept, without a line each.
        let before = t.0.len();
        let mut lines = 0;
        for k in 0..SAID + 100 {
            lines += usize::from(t.note(copy, 0x10_0000 + k, 1, &"", 5.0 + k as f64));
        }
        assert_eq!(t.0.len(), before + SAID + 100);
        assert_eq!(lines, SAID - before);
        assert_eq!(t.covering(0x10_0000 + SAID + 50, 1).len(), 1, "one set up after the lines ran out is still found");
        // No more than `KEPT` are kept: the half set up longest ago makes room.
        for k in 0..KEPT {
            t.note(copy, 0x1000_0000 + k, 1, &"", 100_000.0 + k as f64);
        }
        assert!(t.0.len() <= KEPT && t.0.len() > KEPT / 2, "{}", t.0.len());
        assert!(t.covering(0x1_ffc0, 64).is_empty(), "the oldest are gone");
        assert_eq!(t.covering(0x1000_0000 + KEPT - 1, 1).len(), 1);
    }
}
