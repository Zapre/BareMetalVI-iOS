//! Values held in the title's own data (`BAREMETAL_TITLE_VALUES`, `BAREMETAL_TITLE_VALUES_FILE`).
//!
//! The title (its executable, version 1.0.2.1, image offsets) reads a few dozen numbers of its image's
//! writable data afresh every frame: switches of whole effects, distances, shares of its crowds. Only its
//! start, its settings and a level load write them. Another number there makes a frame cheaper with none of
//! its code changed. [`table`] names the places; [`hold`] has the values there and gives the title's back.
//!
//! When they are written. The title's main thread closes its frame, signals the render thread and waits.
//! The render thread (+0x23cf4c0) runs the frame's lists, waits for the jobs that record them, and asks the
//! title's device object whether a reset of the frame's resources is asked for (+0x23cf537: the method at
//! +0xa0, which returns the byte +0x75de420). When it is not, the main thread may go on to the next frame
//! (+0x23cf547). So while that question is answered no job records, the next frame has not begun, and what
//! is written then holds for the whole of it. In a frame after which the title draws with another function
//! (a loading screen comes) it asks only later (+0x23cf562), and the main thread waits until after that. The
//! title presents later still, from a thread of its own (+0x2481e90) that runs beside both: nowhere on it are
//! the readers at rest.
//!
//! What a reset needs. Two of the switches also decide whether the title makes the targets of their effect,
//! at its start and at each reset (+0x1eea9e0, +0x1ee7bc0): they have to be 1 by then. The render thread
//! asks the same question right before every reset (+0x2473560) and resets only if the answer is not 0, on
//! the same thread. So these two are the title's own again before that answer is given.
//!
//! The question comes here because the first word of the device object (+0x75de450, writable data), which
//! points at its methods, is made to point at a copy of them with that one replaced. It answers what the
//! title's does. Nothing of this happens until there is a value to hold.
//!
//! The budget of streamed memory that grows by need (`stream_budget::grow`, `BAREMETAL_STREAM_GROW`) is looked at by
//! the thread that looks at the file, and held here like the others, but at every such question: it is taken back in
//! a loading screen, where the others rest.

use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

mod distances;
mod hold;
mod table;
mod turns;

#[cfg_attr(not(all(target_vendor = "apple", target_arch = "aarch64")), allow(unused_imports))]
pub(crate) use distances::Distances;

use super::stream_budget::grow::ByHand;
use hold::{Holder, SafeRead};
use table::{Asked, Item, budget_by_hand, merged, parse};

/// The build the offsets are of, from its image's headers: when it was linked, and its size in memory.
const BUILD: (u32, u32) = (0x6AF7_83D4, 0xB06_D000);
/// Where the title keeps the manager of its drawing phases. It makes the manager last in the start of its
/// renderer (+0xcba630), after the targets a reset makes too, and takes it away with the renderer: with one
/// here the title draws a world, and those targets exist.
const PHASES: usize = 0x983_C0E0;
/// Where the title keeps its sound mixer. It makes it once and keeps it until it quits (+0x1e73fea).
const MIXER: usize = 0xA92_4088;
/// How much of the pool of streamed textures and geometry is handed out, and the pool's size, in bytes.
const POOL_USED: usize = 0x98D_26D8;
const POOL_SIZE: usize = 0x71B_FAC8;
/// The title's device object. Its first word points at its methods.
const DEVICE: usize = 0x75D_E450;
const METHODS: usize = 0x61E_CC90;
const METHOD_COUNT: usize = 25;
/// The method that says whether a reset is asked for, its code, and the byte it returns.
const ASK: usize = 0xA0 / 8;
const ASK_CODE: usize = 0x247_3680;
const ASK_CODE_BYTES: [u8; 7] = [0x8a, 0x05, 0x9a, 0xad, 0x16, 0x05, 0xc3];
const RESET_ASKED: usize = 0x75D_E420;
/// Where the render thread asks, each the address its `call [rax+0xa0]` returns to: at the end of a frame,
/// once more after it, and in a loading screen's two places. All but the first are before a reset.
const FRAME_END: usize = 0x23C_F53D;
const FRAME_OVER: usize = 0x23C_F568;
const RENDER_ASKS: [usize; 4] = [FRAME_END, FRAME_OVER, 0x23C_F2A0, 0x23C_F309];
const ASK_CALL: [u8; 6] = [0xff, 0x90, 0xa0, 0x00, 0x00, 0x00];

/// How often the file is looked at.
const LOOK: Duration = Duration::from_secs(2);
/// The largest file that is read.
const FILE_MOST: u64 = 64 << 10;

/// Whether the image mapped at `base` is the build the offsets are of.
///
/// # Safety
/// `base` is a mapped image with its headers, readable for the size they give.
pub(super) unsafe fn known_build(base: usize) -> bool {
    // SAFETY: the headers first; the rest only once they give the known size.
    unsafe {
        let number = |at: usize| ((base + at) as *const u32).read_unaligned();
        let bytes =
            |at: usize, len: usize| std::slice::from_raw_parts((base + at) as *const u8, len);
        let pe = number(0x3c) as usize;
        pe < 0xF00
            && bytes(pe, 4) == b"PE\0\0"
            && (number(pe + 8), number(pe + 0x50)) == BUILD
            && bytes(ASK_CODE, ASK_CODE_BYTES.len()) == ASK_CODE_BYTES
            && RENDER_ASKS
                .iter()
                .all(|at| bytes(at - ASK_CALL.len(), ASK_CALL.len()) == ASK_CALL)
            && ((base + METHODS + ASK * 8) as *const u64).read() == (base + ASK_CODE) as u64
    }
}

/// The distance factors the title draws with now, for the place trace (`BAREMETAL_TRACE_PLACE`); `None` before its
/// image is mapped and for another build.
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub(crate) fn distances_now() -> Option<distances::Factors> {
    static KNOWN: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    let base = match KNOWN.get() {
        Some(known) => (*known)?,
        None => {
            // Not settled before the image is mapped.
            let image = super::stream_budget::image()?;
            // SAFETY: the main image, mapped with its headers and never unmapped.
            (*KNOWN.get_or_init(|| image.filter(|&base| unsafe { known_build(base) })))?
        }
    };
    // SAFETY: the known build's writable data, each word read whole and aligned as the title's code reads it.
    distances::read(&|at| Some(unsafe { std::sync::atomic::AtomicU32::from_ptr((base + at) as *mut u32) }.load(Ordering::Relaxed)))
}

/// The values to hold from now on, on their way from the thread that reads the file to the render thread.
#[derive(Default)]
struct Next(AtomicPtr<Vec<Item>>);

impl Next {
    fn put(&self, items: Vec<Item>) {
        let unread = self
            .0
            .swap(Box::into_raw(Box::new(items)), Ordering::AcqRel);
        if !unread.is_null() {
            // SAFETY: made by an earlier `put`, and out of the slot: nobody else has it.
            drop(unsafe { Box::from_raw(unread) });
        }
    }

    /// One load while there is nothing new.
    fn take(&self) -> Option<Vec<Item>> {
        if self.0.load(Ordering::Relaxed).is_null() {
            return None;
        }
        let next = self.0.swap(null_mut(), Ordering::AcqRel);
        // SAFETY: as in `put`.
        (!next.is_null()).then(|| *unsafe { Box::from_raw(next) })
    }
}

/// The budget of streamed memory does not grow: it is an item like the others.
const NO_GROWTH: u64 = u64::MAX;

/// What answers the title's question.
struct Frames {
    base: usize,
    next: Next,
    /// The bytes the budget of streamed memory has at the least by its growth (0: none now), or [`NO_GROWTH`].
    grown: AtomicU64,
    /// Only the render thread takes this lock.
    holder: Mutex<Holder>,
    /// The render thread has asked at this frame's end, so the main thread does not wait any more. True as
    /// well before the first question that comes here, which may be the second of a frame. Only the render
    /// thread touches it.
    asked: AtomicBool,
}

impl Frames {
    fn new(base: usize, read: SafeRead) -> Frames {
        Frames {
            base,
            next: Next::default(),
            grown: AtomicU64::new(NO_GROWTH),
            holder: Mutex::new(Holder::new(base, read)),
            asked: AtomicBool::new(true),
        }
    }

    /// The title's own answer to the question asked from `from`, once our work of that moment is done; and a
    /// line for the log when other values are held from now on.
    ///
    /// # Safety
    /// `base` is the mapped image of the known build, and `from` is where the calling thread asked.
    unsafe fn answer(&self, from: usize) -> (u8, Option<String>) {
        // SAFETY: the title's byte, read once as its own method reads it.
        let asked = unsafe { AtomicU8::from_ptr((self.base + RESET_ASKED) as *mut u8) };
        let asked = asked.load(Ordering::Acquire);
        let at = from.wrapping_sub(self.base);
        // The main thread asks too, while the render thread draws: that is no moment for anything.
        if !RENDER_ASKS.contains(&at) {
            return (asked, None);
        }
        // Whether the main thread waits: until the first question of a frame's end, or, when the title left
        // that one out, until the second.
        let waits = match at {
            FRAME_END => {
                self.asked.store(true, Ordering::Relaxed);
                true
            }
            FRAME_OVER => !self.asked.swap(false, Ordering::Relaxed),
            _ => false,
        };
        let mut holder = self.holder.lock().unwrap_or_else(PoisonError::into_inner);
        let grown = self.grown.load(Ordering::Relaxed);
        if grown != NO_GROWTH {
            // SAFETY: the caller's image, on the render thread.
            unsafe { holder.grow(grown) };
        }
        if asked == 0 && !waits {
            // The second question of a frame changes nothing. In a loading screen everything runs in every
            // frame: a load may wait for any of it.
            if at != FRAME_OVER {
                // SAFETY: the caller's image, on the render thread.
                unsafe { holder.rest() };
            }
            return (asked, None);
        }
        // SAFETY: the render thread, between two frames: it asks from there only.
        unsafe {
            if asked != 0 {
                holder.before_reset();
                return (asked, None);
            }
            (asked, holder.frame(|| self.next.take()))
        }
    }
}

/// What came of putting ours in place of the title's method.
#[derive(Debug, PartialEq, Eq)]
enum Routed {
    Yes,
    /// The title has not made its device object yet.
    NotYet,
    /// It has other methods than expected.
    Other(u64),
}

/// Has the device object point at a copy of its methods with `ours` as the one that is asked for a reset. The
/// copy is never freed: a thread may be on its way through it at any time.
///
/// # Safety
/// `base` is the mapped image of the known build, and `ours` can be called by the title in place of its own.
unsafe fn route(base: usize, ours: u64) -> Routed {
    let own = base + METHODS;
    // SAFETY: the object's first word: writable data, aligned, read whole by the title.
    let slot = unsafe { AtomicU64::from_ptr((base + DEVICE) as *mut u64) };
    // Its word before the first method belongs to the table as well.
    let mut table = Box::new([0u64; 1 + METHOD_COUNT]);
    // SAFETY: the known build's table, which has that many.
    unsafe {
        std::ptr::copy_nonoverlapping((own - 8) as *const u64, table.as_mut_ptr(), table.len())
    };
    table[1 + ASK] = ours;
    let copy = &raw const table[1] as u64;
    match slot.compare_exchange(own as u64, copy, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => {
            Box::leak(table);
            Routed::Yes
        }
        Err(0) => Routed::NotYet,
        Err(other) => Routed::Other(other),
    }
}

/// What tells one state of a file from another: its size, when it was written, and when anything about it
/// changed last where the system keeps that (a copy may bring its old time along). `None`: there is none.
type Stamp = Option<(u64, SystemTime, (i64, i64))>;

fn stamp(path: &Path) -> Stamp {
    let meta = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    #[cfg(unix)]
    let changed = {
        use std::os::unix::fs::MetadataExt as _;
        (meta.ctime(), meta.ctime_nsec())
    };
    #[cfg(not(unix))]
    let changed = (0, 0);
    Some((
        meta.len(),
        meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        changed,
    ))
}

/// The file with items, as it was at the last looks.
struct Source {
    path: PathBuf,
    seen: Stamp,
    /// What was last taken from it: nothing before the first look.
    taken: Option<Stamp>,
    /// The file that could not be read at the last look: that is said once.
    unread: Stamp,
    asked: Asked,
}

impl Source {
    fn new(path: PathBuf) -> Source {
        Source {
            path,
            seen: None,
            taken: None,
            unread: None,
            asked: Asked::default(),
        }
    }

    /// One look (one `stat`): whether its items are others now. A change counts once the file stands the
    /// same at two looks on end, as it may be on its way here just now; the first look takes what there is.
    fn look(&mut self) -> bool {
        let now = stamp(&self.path);
        let stands = now == self.seen || self.taken.is_none();
        self.seen = now;
        if !stands || self.taken == Some(now) {
            return false;
        }
        let before = self.taken.replace(now);
        let text = match now {
            None => Ok(Vec::new()),
            Some((len, ..)) if len > FILE_MOST => {
                Err(format!("it has more than {FILE_MOST} bytes"))
            }
            Some(_) => match std::fs::read(&self.path) {
                Ok(text) => Ok(text),
                // It may be readable at a later look, though nothing about it changes: as if it had not been
                // seen.
                Err(e) => {
                    self.taken = Some(before.flatten());
                    if std::mem::replace(&mut self.unread, now) == now {
                        return false;
                    }
                    Err(e.to_string())
                }
            },
        };
        match text {
            Ok(text) => {
                self.asked = parse(&String::from_utf8_lossy(&text));
                true
            }
            Err(why) => {
                tracing::warn!(
                    "title values: {} is not used, nothing changes: {why}",
                    self.path.display()
                );
                false
            }
        }
    }
}

/// The switch and the file.
struct Sources {
    switch: Asked,
    file: Option<Source>,
}

/// What a look at the sources found.
#[derive(Debug, PartialEq)]
struct News {
    items: Vec<Item>,
    /// What cannot be used, with where it stands.
    bad: Vec<String>,
}

impl Sources {
    /// The sources the two switches name; `None` when there is nothing to hold, no file to look at and no
    /// budget that `grows`, or when the switch says `off`.
    fn new(
        values: Option<&str>,
        file: Option<&str>,
        data_root: &Path,
        ios: bool,
        grows: bool,
    ) -> Option<Sources> {
        let values = values.map_or("", str::trim);
        let switch = parse(if values == "0" { "off" } else { values });
        if switch.off {
            return None;
        }
        let file = match file.map(str::trim) {
            None => ios.then(|| data_root.join("title-values.txt")),
            Some("" | "0") => None,
            Some(off) if off.eq_ignore_ascii_case("off") => None,
            Some(path) => Some(data_root.join(path)),
        };
        let sources = Sources {
            switch,
            file: file.map(Source::new),
        };
        (grows || sources.switch != Asked::default() || sources.file.is_some()).then_some(sources)
    }

    /// What is asked of the budget of streamed memory by name now.
    fn budget(&self) -> ByHand {
        budget_by_hand(&self.switch, self.file.as_ref().map(|f| &f.asked))
    }

    /// The first look, and after that a look that finds the file changed, give what is to be held now.
    fn look(&mut self) -> Option<News> {
        let first = self.file.as_ref().is_none_or(|f| f.taken.is_none());
        let changed = self.file.as_mut().is_some_and(Source::look);
        if !first && !changed {
            return None;
        }
        let mut bad = Vec::new();
        if first {
            bad.extend(
                self.switch
                    .bad
                    .iter()
                    .map(|b| format!("BAREMETAL_TITLE_VALUES: {b}")),
            );
        }
        let file = self.file.as_ref();
        if let Some(file) = file {
            bad.extend(
                file.asked
                    .bad
                    .iter()
                    .map(|b| format!("{}: {b}", file.path.display())),
            );
        }
        Some(News {
            items: merged(&self.switch, file.map(|f| &f.asked)),
            bad,
        })
    }

    /// Where the values come from, for the log.
    fn places(&self) -> String {
        let file = self.file.as_ref();
        let file = file.map(|f| {
            format!(
                "{} (looked at every {} s)",
                f.path.display(),
                LOOK.as_secs()
            )
        });
        let switch = (!self.switch.items.is_empty()).then(|| "BAREMETAL_TITLE_VALUES".to_owned());
        [switch, file]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" and ")
    }
}

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
static FRAMES: std::sync::OnceLock<Frames> = std::sync::OnceLock::new();

/// The device object's method +0xa0 while values are held: no arguments, the byte in `al`.
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
unsafe extern "C" fn reset_asked(cpu: *mut baremetal_rt::Cpu) {
    use baremetal_rt::reg::{RAX, RSP};
    // SAFETY: the Cpu of the call, handed to us by the runtime; the call's return address is on its stack.
    let (cpu, from) = unsafe { (&mut *cpu, ((*cpu).r[RSP] as *const u64).read() as usize) };
    // SAFETY: made for the title's image before the title could call this, on the thread that asks.
    let answer = FRAMES.get().map(|frames| unsafe { frames.answer(from) });
    let (asked, line) = answer.unwrap_or_default();
    if let Some(line) = line {
        tracing::info!("title values: {line}");
    }
    cpu.r[RAX] = (cpu.r[RAX] & !0xff) | u64::from(asked);
}

/// Starts the thread that reads the file and hands the values over, if the switch has any or there is a file
/// to look at. Call it once, when the title's image is mapped.
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub(crate) fn start(data_root: &Path) {
    let values = baremetal_core::switches::TITLE_VALUES.var().ok();
    let file = baremetal_core::switches::TITLE_VALUES_FILE.var().ok();
    let ios = cfg!(target_os = "ios");
    let growth = super::stream_budget::growth();
    let sources = Sources::new(
        values.as_deref(),
        file.as_deref(),
        data_root,
        ios,
        growth.is_some(),
    );
    let Some(sources) = sources else {
        if growth.is_some() {
            tracing::warn!(
                "streamed memory: BAREMETAL_STREAM_GROW is not used: BAREMETAL_TITLE_VALUES=off holds nothing"
            );
        }
        return;
    };
    if let Some(growth) = &growth {
        tracing::info!("streamed memory: {}", growth.begins());
    }
    let spawned = std::thread::Builder::new()
        .name("title values".into())
        .spawn(move || {
            crate::thread_class::bookkeeping();
            watch(sources, growth);
        });
    if let Err(e) = spawned {
        tracing::warn!("title values: no thread to hold them: {e}");
    }
}

/// Looks at the sources, and at whether the budget of streamed memory is to grow, for as long as the title runs, and
/// has the title ask us once there is a value to hold.
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
fn watch(mut sources: Sources, mut growth: Option<super::stream_budget::grow::Growth>) {
    // SAFETY: the main image, mapped with its headers and never unmapped.
    let known = super::stream_budget::image()
        .flatten()
        .filter(|&base| unsafe { known_build(base) });
    // What the title's method is replaced with, from when there is a value to hold until that is done.
    let mut ours = None;
    let mut tries = 0u32;
    let mut last = std::time::Instant::now();
    loop {
        let items = sources.look().map(|News { items, bad }| {
            for bad in bad {
                tracing::warn!("title values: not used: {bad}");
            }
            items
        });
        let mut grown = NO_GROWTH;
        if let Some(growth) = &mut growth {
            let after = std::mem::replace(&mut last, std::time::Instant::now()).elapsed();
            if let Some(line) = super::stream_budget::seen(after)
                .and_then(|seen| growth.look(&seen, sources.budget()))
            {
                tracing::info!("streamed memory: {line} (BAREMETAL_STREAM_GROW)");
            }
            grown = growth.wish();
        }
        let named = items.as_ref().is_some_and(|items| !items.is_empty());
        if FRAMES.get().is_none() && (named || !matches!(grown, 0 | NO_GROWTH)) {
            let Some(base) = known else {
                tracing::warn!(
                    "title values: none are held: the title is not the build whose data is known"
                );
                return;
            };
            if let Some(items) = items.as_ref().filter(|_| named) {
                let names = items
                    .iter()
                    .map(|i| &*i.name)
                    .collect::<Vec<_>>()
                    .join(", ");
                tracing::info!(
                    "title values: {} asks for {names}; held once the title draws",
                    sources.places()
                );
            }
            FRAMES.get_or_init(|| Frames::new(base, baremetal_loader::native::read_into));
            let raw = baremetal_rt::Binding::Raw(reset_asked);
            match baremetal_rt::import_thunk("the title's device +0xa0 (title values)", raw) {
                Ok(thunk) => ours = Some(thunk),
                Err(e) => {
                    tracing::warn!(
                        "title values: none are held: no thunk for the title to call: {e:#}"
                    );
                    return;
                }
            }
        }
        if let Some(frames) = FRAMES.get() {
            frames.grown.store(grown, Ordering::Relaxed);
            if let Some(items) = items {
                frames.next.put(items);
            }
        }
        if let (Some(frames), Some(thunk)) = (FRAMES.get(), ours) {
            // SAFETY: the known build, and a thunk that answers as the method it replaces.
            match unsafe { route(frames.base, thunk) } {
                Routed::Yes => ours = None,
                // One of the title's start-up initializers makes it (+0x24709c0), once. It is looked for as
                // long as that takes.
                other => {
                    tries += 1;
                    // Shaders may be warmed for minutes before the title starts.
                    if tries == 150 {
                        tracing::warn!(
                            "title values: none are held yet: the title has not made its device object ({other:x?})"
                        );
                    }
                }
            }
        }
        if sources.file.is_none() && ours.is_none() && growth.is_none() {
            return;
        }
        std::thread::sleep(LOOK);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nothing of the mock heap is mapped here: the phases' walk has tests of its own (`hold`).
    fn unmapped(_: usize, _: &mut [u8]) -> bool {
        false
    }

    /// A mapped image of the known build as far as this module looks at it.
    struct Image(Vec<u64>);

    impl Image {
        fn new() -> Image {
            let mut image = Image(vec![0; table::DATA.end / 8 + 1]);
            image.put(0x3c, &0x118u32.to_le_bytes());
            image.put(0x118, b"PE\0\0");
            image.put(0x118 + 8, &BUILD.0.to_le_bytes());
            image.put(0x118 + 0x50, &BUILD.1.to_le_bytes());
            image.put(ASK_CODE, &ASK_CODE_BYTES);
            for at in RENDER_ASKS {
                image.put(at - ASK_CALL.len(), &ASK_CALL);
            }
            for method in 0..METHOD_COUNT {
                let code = image.base()
                    + if method == ASK {
                        ASK_CODE
                    } else {
                        0x4380 + method
                    };
                image.put(METHODS + method * 8, &(code as u64).to_le_bytes());
            }
            image.made();
            image
        }

        fn base(&mut self) -> usize {
            self.0.as_mut_ptr() as usize
        }

        fn put(&mut self, at: usize, bytes: &[u8]) {
            let base = self.base();
            // SAFETY: inside the mock image.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), (base + at) as *mut u8, bytes.len())
            };
        }

        fn byte(&mut self, at: usize) -> u8 {
            // SAFETY: inside the mock image.
            unsafe { ((self.base() + at) as *const u8).read_volatile() }
        }

        fn word(&mut self, at: usize) -> u64 {
            // SAFETY: inside the mock image.
            unsafe { ((self.base() + at) as *const u64).read_volatile() }
        }

        /// The title's start makes its device object.
        fn made(&mut self) {
            let methods = (self.base() + METHODS) as u64;
            self.put(DEVICE, &methods.to_le_bytes());
        }

        fn world(&mut self) {
            // Some address: only the phases' walk follows it.
            self.put(PHASES, &0x1000u64.to_le_bytes());
        }

        fn known(&mut self) -> bool {
            // SAFETY: the mock image has headers and reaches past every place looked at.
            unsafe { known_build(self.base()) }
        }
    }

    const REFLECTIONS: usize = 0x876_E10C;

    #[test]
    fn another_build_is_told_by_its_headers_and_by_its_code() {
        let mut image = Image::new();
        assert!(image.known());
        let build = [
            (0x118 + 8, 1u32),
            (0x118 + 0x50, 0xB06_E000),
            (0x3c, 0xFFFF_FFF0),
            (0x118, 0),
        ];
        for (at, other) in build {
            let mut image = Image::new();
            image.put(at, &other.to_le_bytes());
            assert!(!image.known(), "{at:#x}");
        }
        for at in [ASK_CODE, FRAME_END - 6, 0x23C_F309 - 4, METHODS + ASK * 8] {
            let mut image = Image::new();
            image.put(at, &[0x90]);
            assert!(!image.known(), "{at:#x}");
        }
    }

    #[test]
    fn only_the_one_method_is_replaced_and_only_once_the_object_is_there() {
        let mut image = Image::new();
        let (base, own) = (image.base(), (image.base() + METHODS) as u64);
        image.put(DEVICE, &[0; 8]);
        // SAFETY: the mock image; nothing calls the methods here.
        let put = || unsafe { route(base, 0x1234) };
        assert_eq!(put(), Routed::NotYet);
        assert_eq!(image.word(DEVICE), 0);
        image.put(DEVICE, &0x61E_0550u64.to_le_bytes());
        assert_eq!(put(), Routed::Other(0x61E_0550));
        assert_eq!(image.word(DEVICE), 0x61E_0550);
        image.made();
        assert_eq!(put(), Routed::Yes);
        let copy = image.word(DEVICE);
        assert_ne!(copy, own);
        for method in 0..=METHOD_COUNT {
            // SAFETY: the copy's words, from the one before its first method on.
            let has = unsafe { ((copy as usize + method * 8 - 8) as *const u64).read() };
            let title = image.word(METHODS + method * 8 - 8);
            assert_eq!(
                has,
                if method == ASK + 1 { 0x1234 } else { title },
                "{method}"
            );
        }
        // The title's own table is as it was, and a second time changes nothing.
        assert!(image.known());
        assert_eq!(put(), Routed::Other(copy));
    }

    #[test]
    fn the_question_is_answered_as_the_title_does_and_the_values_follow_it() {
        let mut image = Image::new();
        let base = image.base();
        let frames = Frames::new(base, unmapped);
        // SAFETY: the mock image.
        let ask = |at: usize| unsafe { frames.answer(base + at) };
        image.put(REFLECTIONS, &[1]);
        frames.next.put(parse("reflections=0").items);
        // No renderer yet; then the main thread, and the render thread where it draws no frame of a world.
        assert_eq!(ask(FRAME_END), (0, None));
        image.world();
        for at in [
            0x27D_9D10, 0x3D9_7335, 0x23C_F568, 0x23C_F2A0, 0x23C_F309, 0,
        ] {
            assert_eq!(ask(at), (0, None), "{at:#x}");
            assert_eq!(image.byte(REFLECTIONS), 1);
        }
        let line = "1 held: reflections=0 (the title's 1)".to_owned();
        assert_eq!(ask(FRAME_END), (0, Some(line)));
        assert_eq!(image.byte(REFLECTIONS), 0);
        assert_eq!(ask(FRAME_OVER), (0, None));

        // A reset is asked for. The main thread learns of it and nothing changes; wherever the render thread
        // learns of it, the title's switch is 1 before it does.
        for at in RENDER_ASKS {
            image.put(RESET_ASKED, &[1]);
            for main in [0x27D_9D10, 0x3D9_7335] {
                assert_eq!(ask(main), (1, None));
                assert_eq!(image.byte(REFLECTIONS), 0);
            }
            assert_eq!(ask(at), (1, None));
            assert_eq!(image.byte(REFLECTIONS), 1, "{at:#x}");
            if at == FRAME_END {
                assert_eq!(ask(FRAME_OVER), (1, None));
                assert_eq!(image.byte(REFLECTIONS), 1);
            }
            // The title has reset. Our value is back with the next frame's end.
            image.put(RESET_ASKED, &[0]);
            assert_eq!(ask(0x23C_F2A0), (0, None));
            assert_eq!(image.byte(REFLECTIONS), 1);
            assert_eq!(ask(FRAME_END), (0, None));
            assert_eq!(image.byte(REFLECTIONS), 0);
            assert_eq!(ask(FRAME_OVER), (0, None));
        }
    }

    #[test]
    fn a_frame_whose_first_question_is_left_out_has_its_end_at_the_second() {
        let mut image = Image::new();
        image.world();
        image.put(REFLECTIONS, &[1]);
        let base = image.base();
        let frames = Frames::new(base, unmapped);
        // SAFETY: the mock image.
        let ask = |at: usize| unsafe { frames.answer(base + at) }.1;
        // As always: at the second question the main thread is on its way. It may be the first that comes.
        frames.next.put(parse("reflections=0").items);
        assert_eq!(ask(FRAME_OVER), None);
        frames.next.put(Vec::new());
        assert!(ask(FRAME_END).is_some());
        frames.next.put(parse("reflections=0").items);
        assert_eq!(ask(FRAME_OVER), None);
        assert_eq!(image.byte(REFLECTIONS), 1);
        // The first is left out: the main thread waits until after the second, however often that happens.
        assert!(ask(FRAME_OVER).is_some());
        assert_eq!(image.byte(REFLECTIONS), 0);
        frames.next.put(Vec::new());
        assert!(ask(FRAME_OVER).is_some());
        assert_eq!(image.byte(REFLECTIONS), 1);
        // And as always again.
        frames.next.put(parse("reflections=0").items);
        assert!(ask(FRAME_END).is_some());
        assert_eq!(ask(FRAME_OVER), None);
        assert_eq!(image.byte(REFLECTIONS), 0);
    }

    #[test]
    fn a_loading_screen_finds_every_task() {
        /// Every address this test hands out is one of its own.
        fn own(at: usize, out: &mut [u8]) -> bool {
            // SAFETY: see above.
            unsafe { std::ptr::copy_nonoverlapping(at as *const u8, out.as_mut_ptr(), out.len()) };
            true
        }
        let mut image = Image::new();
        image.world();
        let mut node = vec![0u64; 0x100 / 8];
        node[0xDC / 8] = 5 << 32;
        let nodes = [node.as_mut_ptr() as u64];
        let mut graph = [0u64; 0x10];
        (graph[0x38 / 8], graph[0x40 / 8]) = (1 << 32, nodes.as_ptr() as u64);
        image.put(0x98F_6A00, &(graph.as_ptr() as u64).to_le_bytes());
        let base = image.base();
        let frames = Frames::new(base, own);
        // SAFETY: the mock image.
        let ask = |at: usize| unsafe { frames.answer(base + at) };
        // SAFETY: the mock node.
        let left_out = || unsafe { ((nodes[0] + 0xE2) as *const u8).read_volatile() } == 1;
        frames.next.put(parse("task:98F6A00/5=0").items);
        ask(FRAME_END);
        assert!(left_out());
        // The second question of the same frame leaves it so.
        ask(FRAME_OVER);
        assert!(left_out());
        for loading in &RENDER_ASKS[2..] {
            ask(*loading);
            assert!(!left_out(), "{loading:#x}");
            ask(FRAME_END);
            assert!(left_out());
            ask(FRAME_OVER);
        }
        // And before a reset.
        image.put(RESET_ASKED, &[1]);
        assert_eq!(ask(FRAME_END).0, 1);
        assert!(!left_out());
    }

    /// From the refusals of a scene to the title's budget, and back in the next loading screen: there, where every
    /// other value rests, and when the title has no renderer.
    #[test]
    fn a_budget_grows_in_the_world_and_is_back_before_the_next_one() {
        use super::super::stream_budget::grow::{ByHand, Growth, Look};
        const BUDGET: usize = 0x9C3_E060;
        const MIB: u64 = 1 << 20;
        let mut image = Image::new();
        image.world();
        for (at, mib) in [(BUDGET, 2048), (POOL_SIZE, 3977), (POOL_USED, 2047)] {
            image.put(at, &(mib * MIB).to_le_bytes());
        }
        let base = image.base();
        let frames = Frames::new(base, unmapped);
        // SAFETY: the mock image.
        let ask = |at: usize| unsafe { frames.answer(base + at) };
        // Without growth the budget is the title's in a loading screen as in the world.
        ask(FRAME_END);
        ask(0x23C_F2A0);
        assert_eq!(image.word(BUDGET), 2048 * MIB);
        let mut growth = Growth::new(3072 * MIB);
        let (mut frame, mut draws, mut lines) = (1000, 30_000, Vec::new());
        // Two seconds: a look, and the render thread's next question from `at`.
        let mut step = |image: &mut Image, at: usize, a_frame: u64, lines: &mut Vec<String>| {
            (frame, draws) = (frame + 8, draws + 8 * a_frame);
            let (used, budget) = (image.word(POOL_USED), image.word(BUDGET));
            let look = Look {
                after: Duration::from_secs(2),
                frame,
                draws,
                used,
                budget,
                refused: budget - used < MIB,
                margin: 0,
                pool: image.word(POOL_SIZE),
                wired: 5700 * MIB,
                ceiling: 7168 * MIB,
                hidden: false,
                left: 1800 * MIB,
                warnings: 0,
                relief: false,
            };
            lines.extend(growth.look(&look, ByHand::Nothing));
            frames.grown.store(growth.wish(), Ordering::Relaxed);
            // SAFETY: the mock image.
            let answer = unsafe { frames.answer(base + at) };
            assert_eq!(answer, (0, None), "a step says nothing here");
            assert!(image.word(POOL_USED) <= image.word(BUDGET));
        };
        // The scene wants 2,230 MiB and takes what there is of it.
        for _ in 0..60 {
            step(&mut image, FRAME_END, 2500, &mut lines);
            let used = image.word(BUDGET).min(2230 * MIB);
            image.put(POOL_USED, &used.to_le_bytes());
        }
        assert_eq!(image.word(BUDGET), 2304 * MIB, "{lines:?}");
        assert_eq!(lines.len(), 2, "{lines:?}");
        // The title quits its world. It asks from the loading screen only, and has no renderer for a while.
        image.put(PHASES, &0u64.to_le_bytes());
        for left in [
            2200, 2100, 1800, 1200, 600, 400, 300, 300, 300, 300, 300, 300,
        ] {
            image.put(POOL_USED, &(left * MIB).to_le_bytes());
            step(&mut image, 0x23C_F2A0, 20, &mut lines);
        }
        assert_eq!(image.word(BUDGET), 2048 * MIB, "{lines:?}");
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(
            lines[2].starts_with("pool back from 2304 to 2048 MiB"),
            "{lines:?}"
        );
        // The next world begins with that.
        image.world();
        image.put(POOL_USED, &(2048 * MIB).to_le_bytes());
        for _ in 0..20 {
            step(&mut image, FRAME_END, 2500, &mut lines);
        }
        assert_eq!((image.word(BUDGET), lines.len()), (2048 * MIB, 3));
    }

    #[test]
    fn values_handed_over_twice_are_the_later_ones() {
        let next = Next::default();
        assert_eq!(next.take(), None);
        next.put(parse("lod0=0.5").items);
        next.put(parse("lod1=0.5").items);
        assert_eq!(
            next.take().map(|items| items[0].name.clone()).as_deref(),
            Some("lod1")
        );
        assert_eq!(next.take(), None);
        next.put(Vec::new());
        assert_eq!(next.take(), Some(Vec::new()));
    }

    /// A folder of this test's own, removed at the end.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let path =
                std::env::temp_dir().join(format!("title-values-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Folder(path)
        }

        fn write(&self, name: &str, text: &str) {
            std::fs::write(self.0.join(name), text).unwrap();
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_switches_say_where_to_look() {
        let folder = Folder::new("switches");
        let sources = |values, file, ios| Sources::new(values, file, &folder.0, ios, false);
        let path = |s: Option<Sources>| s.and_then(|s| s.file).map(|f| f.path);
        // Unset: nothing at all, but on the phone a file in Documents.
        assert!(sources(None, None, false).is_none());
        assert_eq!(
            path(sources(None, None, true)),
            Some(folder.0.join("title-values.txt"))
        );
        assert!(sources(Some(" "), Some("off"), true).is_none());
        assert!(
            sources(None, Some("0"), true).is_none() && sources(None, Some(""), true).is_none()
        );
        // Off is off for the file too.
        assert!(
            sources(Some("off"), None, true).is_none() && sources(Some("0"), None, true).is_none()
        );
        assert!(sources(Some("lod0=0.5,off"), Some("v.txt"), true).is_none());
        // Values alone need no file, and a file no values.
        assert!(sources(Some("lod0=0.5"), Some("off"), true).is_some_and(|s| s.file.is_none()));
        assert_eq!(
            path(sources(None, Some("v.txt"), false)),
            Some(folder.0.join("v.txt"))
        );
        let whole = folder.0.join("elsewhere").join("v.txt");
        assert_eq!(
            path(sources(None, whole.to_str(), false)).as_ref(),
            Some(&whole)
        );
        // Where from, for the log.
        let from = |values, file| sources(values, file, true).unwrap().places();
        assert_eq!(
            from(Some("lod0=0.5"), Some("off")),
            "BAREMETAL_TITLE_VALUES"
        );
        assert!(from(None, Some("v.txt")).ends_with("v.txt (looked at every 2 s)"));
        assert!(from(Some("lod0=0.5"), None).starts_with("BAREMETAL_TITLE_VALUES and "));
        // A budget that grows needs neither values nor a file, and has none while everything is off.
        let grows = |values, file| Sources::new(values, file, &folder.0, true, true);
        let alone = grows(None, Some("off")).unwrap();
        assert!(alone.file.is_none() && alone.budget() == ByHand::Nothing);
        assert!(grows(Some("off"), None).is_none() && grows(Some("0"), None).is_none());
        // Bad items alone are still said.
        let mut bad = sources(Some("lod9=1"), None, false).unwrap();
        let news = bad.look().unwrap();
        assert!(
            news.items.is_empty() && news.bad[0].starts_with("BAREMETAL_TITLE_VALUES: lod9=1: ")
        );
        assert_eq!(bad.look().map(|n| n.bad.len()), Some(1));
    }

    #[test]
    fn a_file_is_taken_when_it_stands_and_given_up_when_it_goes() {
        let folder = Folder::new("file");
        let mut sources =
            Sources::new(Some("lod0=0.5,lod1=0.5"), None, &folder.0, true, false).unwrap();
        let names = |news: Option<News>| {
            news.map(|n| {
                n.items
                    .iter()
                    .map(|i| format!("{}={}", i.name, i.kind.show(i.bits.unwrap())))
                    .collect::<Vec<_>>()
            })
        };
        // No file: the switch's values, once.
        assert_eq!(names(sources.look()).unwrap(), ["lod0=0.5", "lod1=0.5"]);
        assert_eq!(names(sources.look()), None);
        // It comes: half of it is there at the first look, and it counts when it has stood for one.
        folder.write("title-values.txt", "lod0=0.6\nlo");
        assert_eq!(names(sources.look()), None);
        folder.write("title-values.txt", "lod0=0.6\nlod2=0.7\nlod9=1\n");
        assert_eq!(names(sources.look()), None);
        let news = sources.look().unwrap();
        assert_eq!(news.bad.len(), 1);
        assert!(
            news.bad[0].contains("title-values.txt: lod9=1: no value of that name"),
            "{:?}",
            news.bad
        );
        assert_eq!(
            names(Some(news)).unwrap(),
            ["lod1=0.5", "lod0=0.6", "lod2=0.7"]
        );
        assert_eq!(names(sources.look()), None);
        // Off, for all of it.
        folder.write("title-values.txt", "off\nlod0=0.6\n");
        assert_eq!(names(sources.look()), None);
        assert_eq!(names(sources.look()).unwrap(), Vec::<String>::new());
        // It goes: the switch's are back.
        std::fs::remove_file(folder.0.join("title-values.txt")).unwrap();
        assert_eq!(names(sources.look()), None);
        assert_eq!(names(sources.look()).unwrap(), ["lod0=0.5", "lod1=0.5"]);
        assert_eq!(names(sources.look()), None);
        // Something else than a file by that name is none.
        std::fs::create_dir(folder.0.join("title-values.txt")).unwrap();
        assert_eq!((names(sources.look()), names(sources.look())), (None, None));
        std::fs::remove_dir(folder.0.join("title-values.txt")).unwrap();
        // One that is far too long for a list of values changes nothing, and the next one does again.
        folder.write("title-values.txt", &"lod0=0.6 ".repeat(10_000));
        assert_eq!((names(sources.look()), names(sources.look())), (None, None));
        folder.write("title-values.txt", "lod1=title");
        assert_eq!(names(sources.look()), None);
        assert_eq!(names(sources.look()).unwrap(), ["lod0=0.5"]);
    }

    /// A file can be there and not be read for a moment (it is being copied, or the phone is locked).
    #[test]
    #[cfg(windows)]
    fn a_file_that_cannot_be_read_now_is_read_later() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let folder = Folder::new("locked");
        folder.write("title-values.txt", "lod0=0.6");
        let path = folder.0.join("title-values.txt");
        let locked = || {
            let mut all = std::fs::OpenOptions::new();
            all.read(true).share_mode(0).open(&path).unwrap()
        };
        let mut sources = Sources::new(Some("lod1=0.5"), None, &folder.0, true, false).unwrap();
        let lock = locked();
        let names = |news: Option<News>| {
            news.map(|n| {
                n.items
                    .iter()
                    .map(|i| i.name.to_string())
                    .collect::<Vec<_>>()
            })
        };
        // The switch's values are there at once, and only once.
        assert_eq!(names(sources.look()).unwrap(), ["lod1"]);
        assert_eq!(names(sources.look()), None);
        drop(lock);
        assert_eq!(names(sources.look()).unwrap(), ["lod1", "lod0"]);
        assert_eq!(names(sources.look()), None);
        // The same for a change of it: what was taken before counts until then.
        folder.write("title-values.txt", "lod2=0.75");
        assert_eq!(names(sources.look()), None);
        let lock = locked();
        assert_eq!((names(sources.look()), names(sources.look())), (None, None));
        drop(lock);
        assert_eq!(names(sources.look()).unwrap(), ["lod1", "lod2"]);
    }

    /// From the file to the title's data and back, as the two threads do it.
    #[test]
    fn a_change_of_the_file_takes_effect_at_the_next_frame() {
        const LOD0: usize = 0xA15_E0AC;
        let folder = Folder::new("whole");
        let mut image = Image::new();
        image.world();
        image.put(LOD0, &1f32.to_le_bytes());
        let base = image.base();
        let frames = Frames::new(base, unmapped);
        let mut sources = Sources::new(None, None, &folder.0, true, false).unwrap();
        let mut step = |lines: &mut Vec<String>| {
            if let Some(news) = sources.look() {
                frames.next.put(news.items);
            }
            // SAFETY: the mock image.
            unsafe {
                lines.extend(frames.answer(base + FRAME_END).1);
                assert_eq!(frames.answer(base + FRAME_OVER), (0, None));
            }
        };
        let mut lines = Vec::new();
        step(&mut lines);
        folder.write("title-values.txt", "lod0=0.5 # half\n");
        for _ in 0..3 {
            step(&mut lines);
        }
        assert_eq!(image.word(LOD0 - 4) >> 32, u64::from(0.5f32.to_bits()));
        folder.write("title-values.txt", "lod0=0.65\n");
        for _ in 0..3 {
            step(&mut lines);
        }
        assert_eq!(image.word(LOD0 - 4) >> 32, u64::from(0.65f32.to_bits()));
        std::fs::remove_file(folder.0.join("title-values.txt")).unwrap();
        for _ in 0..3 {
            step(&mut lines);
        }
        assert_eq!(image.word(LOD0 - 4) >> 32, u64::from(1f32.to_bits()));
        assert_eq!(
            lines,
            [
                "none held",
                "1 held: lod0=0.5 (the title's 1)",
                "1 held: lod0=0.65 (the title's 1)",
                "none held; given back: lod0=1"
            ]
        );
    }
}
