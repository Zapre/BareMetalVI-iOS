//! The title's budget for streamed memory, lowered (`BAREMETAL_STREAM_BUDGET_MIB`).
//!
//! What the title does (its executable, version 1.0.2.1, image offsets). It sizes its memory for the
//! console it sees and asks the system nothing: +0x75140 answers whether the device type is 6, a Series
//! S (the `ConsoleMode` value 0x60), and that one answer picks
//!
//! - a row of the heap size table at +0x6186250 (ten sizes of eight bytes: the total, then the heaps its
//!   start reserves; as a Series S 8,572 MiB in all with heaps of 1,162, 1,277, 194 and 258 MiB, as a
//!   Series X 13,312 MiB with 1,172, 2,199, 563 and 596 MiB);
//! - eleven constants +0x2479690 sets at the graphics init: the budget of the pool of streamed textures
//!   and geometry (+0x9c3e060: 3,977 MiB as a Series S, 6,236 MiB as a Series X) and ten category budgets
//!   (+0x98d26e0, eight bytes each: 1,029, 96, 100, 80, 100, 16, 8, 16, 1 and 0 MiB as a Series S; 1,855,
//!   246, 200, 80, 100, 64, 8, 64, 1 and 0 MiB as a Series X).
//!
//! Right after it has set them it makes its pager with a pool of exactly the budget's size (+0x5c4ceb0 to
//! +0x1e6c110). From then on a hand-out that would take the pool's use (+0x98d26d8) past the budget is
//! refused (+0x14c6cb), and the title's fit lowers the detail of the least important owners of a category
//! that is over its budget. The budgets are the title's own means to stream less; there is no console
//! smaller than a Series S to report.
//!
//! Here the budget asked for takes the place of the title's, with the category budgets lowered in its
//! ratio (the pool's alone would refuse loads without telling the fit what to thin), when the title asks
//! the host for the first page pool after it has set them: its pager's. The pool keeps its size, which is
//! in the title's registers by then, but pages the title never hands out are never written, and a pool
//! that is a file or lazy memory does not pay for them. Only lower: a budget at or above the title's
//! leaves the title's. A budget is a multiple of 64 KiB, as the title counts its use.
//!
//! The pool itself becomes smaller only where the constants are changed before the title is lifted
//! (`BAREMETAL_STREAM_POOL_MIB`, `baremetal_loader::resolution::STREAM_BUDGETS`): the title then sets the
//! lower budget itself and this module lowers it further if asked to.
// Ported from larpcity/larp (crates/larp-gpu/src/pager.rs `lower_budget` and the offsets of
// crates/larp-game/src/hooks.rs), GPL-3.0-or-later; there the layer's own allocator serves the pager.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) mod grow;

/// The function that sets the budgets, and its first bytes (compared before anything is read or written:
/// another build of the title is left alone).
const SETTER: usize = 0x247_9690;
const SETTER_BYTES: [u8; 48] = [
    0x48, 0x83, 0xec, 0x28, 0xe8, 0xa7, 0xba, 0xbf, 0xfd, 0x84, 0xc0, 0xb8, 0x00, 0x00, 0x50, 0x40, 0xb9, 0x00,
    0x00, 0xf0, 0x73, 0xba, 0x00, 0x00, 0x60, 0x0f, 0x41, 0xb9, 0x00, 0x00, 0x00, 0x01, 0x41, 0xba, 0x00, 0x00,
    0x00, 0x04, 0x41, 0xb8, 0x00, 0x00, 0x80, 0x0c, 0x49, 0xbb, 0x00, 0x00,
];
/// The pool's budget, its use and the use's peak: eight bytes each.
const BUDGET: usize = 0x9C3_E060;
const USED: usize = 0x98D_26D8;
const PEAK: usize = 0x75D_DB98;
/// One byte the title sets when it refuses a hand-out for the budget (+0x14c6db) and clears once a frame.
const STARVED: usize = 0x98D_26D0;
/// The category budgets, eight bytes each.
const CATEGORIES: usize = 0x98D_26E0;
pub const CATEGORY_COUNT: usize = 10;

const MIB: u64 = 1 << 20;
/// What a phone gets when nobody chose: about half the title's own as a Series S.
const IOS_DEFAULT: u64 = 2048 * MIB;
/// The lowest budget at which a new story loaded on a PC (Larp, this build of the title as a Series S,
/// 2026-12-11): 1,792 MiB loaded like the title's own 3,977 does, 1,536 MiB and 1,024 MiB never did.
const LEAST_PROVEN: u64 = 1792 * MIB;

/// The budget `BAREMETAL_STREAM_BUDGET_MIB` asks for, in bytes: a number of MiB from 256 up; `title`, `off`
/// or 0 for the title's own; unset is 2,048 MiB on iOS and the title's own elsewhere.
pub fn parse(raw: Option<&str>, ios: bool) -> Result<Option<u64>, String> {
    let Some(raw) = raw.map(str::trim).filter(|r| !r.is_empty()) else {
        return Ok(ios.then_some(IOS_DEFAULT));
    };
    if matches!(raw, "title" | "off" | "0") {
        return Ok(None);
    }
    match raw.parse::<u64>() {
        Ok(mib) if (256..=16_384).contains(&mib) => Ok(Some(mib * MIB)),
        _ => Err(format!(
            "BAREMETAL_STREAM_BUDGET_MIB={raw}: expected a number of MiB from 256 to 16384, or title; the title's budget stays"
        )),
    }
}

fn asked() -> Option<u64> {
    static ASKED: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| {
        let raw = baremetal_core::switches::STREAM_BUDGET_MIB.var().ok();
        let asked = parse(raw.as_deref(), cfg!(target_os = "ios")).unwrap_or_else(|why| {
            tracing::warn!("{why}");
            None
        });
        if let Some(low) = asked.filter(|&a| a < LEAST_PROVEN) {
            tracing::warn!(
                "BAREMETAL_STREAM_BUDGET_MIB={}: under {} MiB a new story's load did not end on a PC (the title is refused its own requests without end); used as asked",
                low / MIB,
                LEAST_PROVEN / MIB
            );
        }
        asked
    })
}

/// The pool's budget and the categories' with `asked` in place of the title's `own`; `None` when that
/// would not lower it.
pub fn lowered(own: u64, asked: u64, categories: [u64; CATEGORY_COUNT]) -> Option<(u64, [u64; CATEGORY_COUNT])> {
    let asked = asked & !0xFFFF;
    if own == 0 || asked == 0 || asked >= own {
        return None;
    }
    let scaled = categories.map(|c| ((u128::from(c) * u128::from(asked) / u128::from(own)) as u64) & !0xFFFF);
    Some((asked, scaled))
}

/// The least image these offsets fit in.
const IMAGE_LEAST: usize = BUDGET + 8;

/// Whether the image of `len` bytes at `base` is the build these offsets are of.
///
/// # Safety
/// `len` bytes at `base` are readable.
unsafe fn known_build(base: usize, len: usize) -> bool {
    len >= IMAGE_LEAST && {
        // SAFETY: inside the image (checked above), whose code bytes are only ever read.
        let there = unsafe { std::slice::from_raw_parts((base + SETTER) as *const u8, SETTER_BYTES.len()) };
        there == SETTER_BYTES
    }
}

/// The main image's base if it is the build these offsets are of. `None` until the image is mapped;
/// `Some(None)` for another build.
#[cfg(target_vendor = "apple")]
fn title() -> Option<Option<usize>> {
    static TITLE: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    if let Some(known) = TITLE.get() {
        return Some(*known);
    }
    let base = crate::runtime::main_image()?;
    let image = baremetal_loader::native::seh::unwind::image_base_of;
    // SAFETY: the mapped image holds both ends of what is read (asked of the loader's tables).
    let known = image(base + SETTER) == Some(base) && image(base + IMAGE_LEAST - 1) == Some(base) && unsafe { known_build(base, IMAGE_LEAST) };
    Some(*TITLE.get_or_init(|| known.then_some(base)))
}

// The portable host has no native loader or mapped title to query.
#[cfg(not(target_vendor = "apple"))]
fn title() -> Option<Option<usize>> {
    None
}

/// The title's image if it is the build these modules know: `None` until it is mapped, `Some(None)` for
/// another build (`command_pages`).
pub(crate) fn image() -> Option<Option<usize>> {
    title()
}

/// The pager's init and its first bytes (compared before its two words are read), the address of the view
/// it maps all of its pool's pages in, and the pool's size.
const PAGER_INIT: usize = 0x1E6_C110;
const PAGER_INIT_BYTES: [u8; 23] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40, 0x48, 0x83, 0x3d,
    0x99, 0x19, 0xfb, 0x07, 0x00,
];
const PAGER_VIEW: usize = 0x71B_FAA8;
const PAGER_POOL_SIZE: usize = 0x71B_FAC8;

/// The view of its whole pool the title's pager made (address, bytes), read from the title's own words:
/// `None` before the pager is up, `Some(None)` for another build of the title.
pub(crate) fn pager_view() -> Option<Option<(usize, usize)>> {
    let Some(base) = title()? else {
        return Some(None);
    };
    // SAFETY: the known build's mapped image, which reaches past the budget's word and so past these.
    unsafe {
        if std::slice::from_raw_parts((base + PAGER_INIT) as *const u8, PAGER_INIT_BYTES.len()) != PAGER_INIT_BYTES {
            return Some(None);
        }
        let (view, size) = (word(base, PAGER_VIEW).read_volatile(), word(base, PAGER_POOL_SIZE).read_volatile());
        (view != 0 && size != 0).then_some(Some((view as usize, size as usize)))
    }
}

/// The title's eight bytes at image offset `at`.
///
/// # Safety
/// `base` is a mapped image of the known build.
unsafe fn word(base: usize, at: usize) -> *mut u64 {
    (base + at) as *mut u64
}

/// The pool's use, budget and peak use in bytes, as the title has them now, and whether it has refused a
/// hand-out for the budget since its last frame; `None` before the image is mapped and for another build.
pub fn figures() -> Option<([u64; 3], bool)> {
    let base = title()??;
    // SAFETY: the title's own words and byte in its mapped image, read as it reads them.
    unsafe {
        let starved = ((base + STARVED) as *const u8).read_volatile() != 0;
        Some(([USED, BUDGET, PEAK].map(|at| word(base, at).read_volatile()), starved))
    }
}

/// Counts footprint lines in a row on which the title was refusing hand-outs, and says so after six (half
/// a minute at the default period), then at each doubling: a budget too low for a load shows as a load
/// that never ends (on a PC a budget of 1,024 MiB stopped the story's load for good).
pub fn note_starved(starved: bool, used: u64, budget: u64) {
    use std::sync::atomic::AtomicU32;
    static IN_A_ROW: AtomicU32 = AtomicU32::new(0);
    if !starved {
        IN_A_ROW.store(0, Ordering::Relaxed);
        return;
    }
    let n = IN_A_ROW.fetch_add(1, Ordering::Relaxed) + 1;
    if n >= 6 && (n / 6).is_power_of_two() && n.is_multiple_of(6) {
        tracing::warn!(
            lines = n,
            "streamed memory: the title is refusing its own streaming requests for its budget ({} of {} MiB in use): detail is lower; if a load does not end, serve a higher BAREMETAL_STREAM_BUDGET_MIB (title = its own)",
            used / MIB,
            budget / MIB
        );
    }
}

/// What [`lower_in`] did.
#[derive(Debug, PartialEq, Eq)]
enum Lowering {
    /// The title has not set its budgets yet.
    NotSet,
    /// The budget asked for is not below the title's.
    Stays { own: u64 },
    Lowered { own: u64, budget: u64, from: [u64; CATEGORY_COUNT], to: [u64; CATEGORY_COUNT] },
}

/// Puts `asked` in place of the title's pool budget in the image at `base`, the category budgets in
/// its ratio.
///
/// # Safety
/// `base` is a mapped image of the known build, writable at the budgets, and nothing reads them
/// meanwhile: the title's init thread set them just before it asked for its pager's pool, and nothing
/// reads them before the pager's first hand-out.
unsafe fn lower_in(base: usize, asked: u64) -> Lowering {
    // SAFETY: the caller's promise.
    unsafe {
        let own = word(base, BUDGET).read_volatile();
        if own == 0 {
            return Lowering::NotSet;
        }
        let mut from = [0u64; CATEGORY_COUNT];
        for (i, c) in from.iter_mut().enumerate() {
            *c = word(base, CATEGORIES + i * 8).read_volatile();
        }
        let Some((budget, to)) = lowered(own, asked, from) else {
            return Lowering::Stays { own };
        };
        for (i, c) in to.iter().enumerate() {
            word(base, CATEGORIES + i * 8).write_volatile(*c);
        }
        word(base, BUDGET).write_volatile(budget);
        Lowering::Lowered { own, budget, from, to }
    }
}

/// The title asked the host for a page pool of `size` bytes: lowers its budgets if they are set and not
/// lowered yet (module docs). Cheap once that is settled.
pub(crate) fn pool_asked(size: usize) {
    static SETTLED: AtomicBool = AtomicBool::new(false);
    static APPLYING: Mutex<()> = Mutex::new(());
    if SETTLED.load(Ordering::Relaxed) {
        return;
    }
    let _one = APPLYING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if SETTLED.load(Ordering::Relaxed) {
        return;
    }
    let Some(asked) = asked() else {
        SETTLED.store(true, Ordering::Relaxed);
        return;
    };
    let base = match title() {
        None => return,
        Some(None) => {
            SETTLED.store(true, Ordering::Relaxed);
            tracing::warn!(
                asked_mib = asked / MIB,
                "streamed memory: the title's budget is not lowered, its code at +{SETTER:#x} is not the one expected (another build?)"
            );
            return;
        }
        Some(Some(base)) => base,
    };
    // SAFETY: the known build's mapped image; this is the first pool asked for since the title set its
    // budgets (a pool of the title's start finds them unset and changes nothing).
    match unsafe { lower_in(base, asked) } {
        Lowering::NotSet => return,
        Lowering::Stays { own } => tracing::info!(
            asked_mib = asked / MIB,
            title_mib = own / MIB,
            "streamed memory: the title's pool budget is at or below the one asked for and stays (its own, or a lift made with BAREMETAL_STREAM_POOL_MIB)"
        ),
        Lowering::Lowered { own, budget, from, to } => {
            let mib = |all: &[u64]| all.iter().map(|c| (c / MIB).to_string()).collect::<Vec<_>>().join(", ");
            tracing::info!(
                "streamed memory: the title's pool budget lowered from {} MiB to {} MiB (BAREMETAL_STREAM_BUDGET_MIB; title = the title's own), its category budgets from {} MiB to {} MiB; the pool asked for now is {} MiB",
                own / MIB,
                budget / MIB,
                mib(&from),
                mib(&to),
                size as u64 / MIB,
            );
        }
    }
    SETTLED.store(true, Ordering::Relaxed);
}

// ---- relief (`BAREMETAL_STREAM_RELIEF`) ----
//
// A title whose use is at its budget refuses its own streaming requests (+0x14c6cb sets the starved byte),
// and what it holds is evicted and thinned at its frames. A piece of a frame's work that waits for a
// refused request then stands the frame for good: nothing is freed until the frame moves (phone, launch
// 1797388973: use flat at 2,039 of 2,048 MiB, the frame at 1874 for minutes). Relief raises the budget a
// step (512 MiB unless asked otherwise) when the frame has stood that way for a while, another step while it
// still stands at the raised budget, never past the pool's size; it holds it until frames have moved on,
// then lowers it again, following the use down and never below it: the title reads the budget live at
// each hand-out (+0x14c6cb, +0x221c0c0) and beside its use elsewhere (+0xc17f40), and a budget under the
// use is a state the console never shows it. It needs a pool larger than the budget (a lift made with a
// larger `BAREMETAL_STREAM_POOL_MIB`, a lower `BAREMETAL_STREAM_BUDGET_MIB`); the pages beyond the budget
// are the pool's own and are never handed out past it.

/// Frames, and seconds, a raised budget is held for after the frame first moves on.
const HOLD_FRAMES: u64 = 120;
const HOLD_SECONDS: u64 = 30;
/// How often relief looks, in seconds.
const RELIEF_STEP: u64 = 1;
/// The title counts its use in pages of 64 KiB.
const PAGE: u64 = 0x1_0000;

/// What `BAREMETAL_STREAM_RELIEF` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReliefAsked {
    /// Seconds the frame stands while streaming is refused before the budget is raised.
    pub stand: u64,
    /// Bytes one raise adds to the budget, up to the pool's size; a frame that still stands that long at the
    /// raised budget gets another.
    pub step: u64,
}

/// The step when none is asked for: room for a refused load and the next few, not the whole pool (the title
/// fills what it is given while relief holds, up to 3.5 GB within minutes on a PC).
const RELIEF_RAISE: u64 = 512 * MIB;

/// `BAREMETAL_STREAM_RELIEF`: `<seconds>[,<MiB>]` (2 to 600 s, a step of 64 to 16384 MiB, 512 if not given),
/// `on` for 10 s and 512 MiB; unset, empty, `off` or `0` for none. The setting to serve: `10,512`.
pub fn parse_relief(raw: Option<&str>) -> Result<Option<ReliefAsked>, String> {
    let Some(raw) = raw.map(str::trim).filter(|r| !r.is_empty() && !matches!(*r, "off" | "0")) else {
        return Ok(None);
    };
    if raw == "on" {
        return Ok(Some(ReliefAsked { stand: 10, step: RELIEF_RAISE }));
    }
    let (stand, step) = raw.split_once(',').map_or((raw, None), |(s, m)| (s, Some(m)));
    let stand = stand.trim().parse::<u64>().ok().filter(|s| (2..=600).contains(s));
    let step = match step.map(|m| m.trim().parse::<u64>().ok().filter(|m| (64..=16_384).contains(m))) {
        None => Some(RELIEF_RAISE),
        Some(Some(mib)) => Some(mib * MIB),
        Some(None) => None,
    };
    match (stand, step) {
        (Some(stand), Some(step)) => Ok(Some(ReliefAsked { stand, step })),
        _ => Err(format!(
            "BAREMETAL_STREAM_RELIEF={raw}: expected <seconds>[,<MiB>] (2 to 600 s, 64 to 16384 MiB), on or off; no relief"
        )),
    }
}

/// What relief sees at one look.
#[derive(Debug, Clone, Copy)]
struct Seen {
    frame: u64,
    used: u64,
    budget: u64,
    starved: bool,
    pool: u64,
    /// The kernel holds one of the GPU's submissions (`baremetal_gpu::native::kernel_holds_submissions`):
    /// the frame stands for it, not for streaming (launch 1797640295 stood at world entry with three for
    /// 31 s, and relief raised the budget from 2048 to 3977 MiB). Asked only while the title refuses.
    kernel_holds: bool,
}

/// What relief does after one look.
#[derive(Debug, PartialEq, Eq)]
enum Relieve {
    Nothing,
    /// Raise the budget (said in one line).
    Raise { from: u64, to: u64 },
    /// The frame stands while refused, but the kernel holds a GPU submission: not counted, and the stand
    /// starts again from nothing once it lets go (said once a frame).
    KernelHolds,
    /// The frame stands while refused, and the budget is the pool's size already (said once).
    NoRoom,
    /// Lower the budget toward the one it had, to the use (not said).
    Follow(u64),
    /// The budget is back at the one it had (said in one line).
    Lowered(u64),
}

#[derive(Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Watching,
    /// Raised at frame `at`; `held` seconds since the frame first moved past it.
    Raised { at: u64, moved: bool, held: u64 },
    Lowering,
}

/// Relief's state from one look to the next.
#[derive(Debug, Default)]
struct Relief {
    frame: u64,
    /// Seconds the frame has stood while the title refused hand-outs.
    stood: u64,
    phase: Phase,
    /// The budget before the first raise, while raised or lowering.
    base: Option<u64>,
    no_room_said: bool,
    /// `Relieve::KernelHolds` was said at this frame.
    kernel_said: bool,
    /// For the lines: raises so far, and the frame, seconds and peak use since the last.
    raises: u32,
    raised_frame: u64,
    since_raise: u64,
    peak: u64,
}

fn page_up(bytes: u64) -> u64 {
    bytes.div_ceil(PAGE) * PAGE
}

impl Relief {
    /// One look, `step` seconds after the last.
    fn look(&mut self, s: Seen, step: u64, asked: ReliefAsked) -> Relieve {
        let standing = s.frame != 0 && s.frame == self.frame && s.starved;
        self.kernel_said &= s.frame == self.frame;
        let done = self.weigh(s, step, asked);
        if done == Relieve::Nothing && standing && s.kernel_holds && !self.kernel_said {
            self.kernel_said = true;
            return Relieve::KernelHolds;
        }
        done
    }

    fn weigh(&mut self, s: Seen, step: u64, asked: ReliefAsked) -> Relieve {
        let moved = s.frame != self.frame;
        self.frame = s.frame;
        // A stand while the kernel holds a GPU submission is not counted, and one counted before it starts
        // again from nothing: only a stand of `asked.stand` seconds refused with the kernel letting go raises.
        self.stood = if moved || !s.starved || s.kernel_holds { 0 } else { self.stood + step };
        self.since_raise += step;
        self.peak = self.peak.max(s.used);
        // Before the title's first frame nothing stands: its start is not watched.
        if s.frame == 0 {
            return Relieve::Nothing;
        }
        let stood_out = self.stood >= asked.stand;
        if let Phase::Raised { at, moved, held } = &mut self.phase {
            // Still standing refused at the raised budget: another step, up to the pool.
            if stood_out {
                self.stood = 0;
                let to = s.budget.saturating_add(asked.step).min(s.pool) / PAGE * PAGE;
                if to > s.budget && to > s.used {
                    (*at, *moved, *held) = (s.frame, false, 0);
                    self.raises += 1;
                    (self.raised_frame, self.since_raise) = (s.frame, 0);
                    return Relieve::Raise { from: s.budget, to };
                }
                if self.no_room_said {
                    return Relieve::Nothing;
                }
                self.no_room_said = true;
                return Relieve::NoRoom;
            }
            *moved |= s.frame > *at;
            if *moved {
                *held += step;
            }
            if *moved && (s.frame.saturating_sub(*at) >= HOLD_FRAMES || *held >= HOLD_SECONDS) {
                self.phase = Phase::Lowering;
            }
            return Relieve::Nothing;
        }
        if stood_out {
            let base = self.base.unwrap_or(s.budget);
            let to = s.budget.saturating_add(asked.step).min(s.pool) / PAGE * PAGE;
            self.stood = 0;
            if to <= s.budget || to <= s.used {
                if self.no_room_said {
                    return Relieve::Nothing;
                }
                self.no_room_said = true;
                return Relieve::NoRoom;
            }
            self.base = Some(base);
            self.phase = Phase::Raised { at: s.frame, moved: false, held: 0 };
            self.raises += 1;
            (self.raised_frame, self.since_raise, self.peak) = (s.frame, 0, s.used);
            return Relieve::Raise { from: s.budget, to };
        }
        let (Phase::Lowering, Some(base)) = (&self.phase, self.base) else {
            return Relieve::Nothing;
        };
        // Down to the use, never below it and never up: the title frees as it thins at its frames.
        let want = base.max(page_up(s.used));
        if want > base {
            return if want < s.budget { Relieve::Follow(want) } else { Relieve::Nothing };
        }
        self.phase = Phase::Watching;
        self.base = None;
        Relieve::Lowered(base)
    }
}

/// Whether relief holds the budget up, or lowers it again: growth waits then (`grow`).
static RELIEVING: AtomicBool = AtomicBool::new(false);

/// The budget that grows by need, if `BAREMETAL_STREAM_GROW` asks for it (`grow`).
pub(crate) fn growth() -> Option<grow::Growth> {
    let raw = baremetal_core::switches::STREAM_GROW.var().ok();
    let most = grow::parse(raw.as_deref()).unwrap_or_else(|why| {
        tracing::warn!("{why}");
        None
    });
    most.map(grow::Growth::new)
}

/// Whether `frames` new frames of the title with `draws` draws in all show a world, not the start, a menu, a film or a
/// loading screen. For the app, which tells by it when the loading ends.
pub fn draws_a_world(frames: u64, draws: u64) -> bool {
    grow::draws_a_world(frames, draws)
}

/// What growth goes by at a look, `after` the last one; `None` until the title has its pool and frames.
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub(crate) fn seen(after: std::time::Duration) -> Option<grow::Look> {
    let ([used, budget, _], refused) = figures()?;
    let (_, pool) = pager_view()??;
    let wired = baremetal_gpu::native::wired_room::wired();
    Some(grow::Look {
        after,
        frame: crate::stall::title_frame()?,
        draws: baremetal_gpu::native::draws_recorded(),
        used,
        budget,
        refused,
        margin: grow::margin(baremetal_core::switches::STREAM_MARGIN_MIB.var().ok().as_deref()),
        pool: pool as u64,
        wired: wired.now?,
        ceiling: wired.ceiling,
        hidden: wired.hidden,
        left: baremetal_platform::mem::available().map_or(u64::MAX, |bytes| bytes as u64),
        warnings: crate::relief::warnings(),
        relief: RELIEVING.load(Ordering::Relaxed),
    })
}

fn relief_asked() -> Option<ReliefAsked> {
    let raw = baremetal_core::switches::STREAM_RELIEF.var().ok();
    parse_relief(raw.as_deref()).unwrap_or_else(|why| {
        tracing::warn!("{why}");
        None
    })
}

/// Starts relief's thread if `BAREMETAL_STREAM_RELIEF` asks for it (module notes above `HOLD_FRAMES`).
/// Call it once, when the title's image is mapped.
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub(crate) fn start_relief() {
    let Some(asked) = relief_asked() else {
        return;
    };
    tracing::info!(
        stand_s = asked.stand,
        step_mib = asked.step / MIB,
        "streamed memory: relief on: a frame that stands while the title refuses streaming raises its budget toward its pool (BAREMETAL_STREAM_RELIEF)"
    );
    let spawned = std::thread::Builder::new().name("stream-relief".into()).spawn(move || {
        crate::thread_class::bookkeeping();
        let mut relief = Relief::default();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(RELIEF_STEP));
            let (Some(Some(base)), Some(([used, budget, _], starved)), Some(Some((_, pool))), Some(frame)) =
                (title(), figures(), pager_view(), crate::stall::title_frame())
            else {
                continue;
            };
            let kernel_holds = starved && baremetal_gpu::native::kernel_holds_submissions();
            let seen = Seen { frame, used, budget, starved, pool: pool as u64, kernel_holds };
            let set = |to: u64| {
                // SAFETY: the known build's budget word, read whole by the title at each hand-out; one
                // aligned store, never below the use (`Relief::look`).
                unsafe { word(base, BUDGET).write_volatile(to) }
            };
            let done = relief.look(seen, RELIEF_STEP, asked);
            RELIEVING.store(relief.base.is_some(), Ordering::Relaxed);
            match done {
                Relieve::Nothing => {}
                Relieve::Raise { from, to } => {
                    set(to);
                    tracing::info!(
                        "streamed memory: relief {}: the title's frame stood at {frame} for {} s while it refused streaming ({} of {} MiB in use); budget raised from {} to {} MiB (pool {} MiB) until frames move on",
                        relief.raises,
                        asked.stand,
                        used / MIB,
                        budget / MIB,
                        from / MIB,
                        to / MIB,
                        pool / (1 << 20)
                    );
                }
                Relieve::KernelHolds => tracing::info!(
                    "streamed memory: relief: the title's frame stands at {frame} while it refuses streaming ({} of {} MiB in use), but the kernel holds a GPU submission: not counted as a refusal, budget unchanged (said once a frame)",
                    used / MIB,
                    budget / MIB
                ),
                Relieve::NoRoom => tracing::warn!(
                    "streamed memory: relief: the title's frame stands at {frame} while it refuses streaming, but its budget ({} MiB) leaves no room in its pool ({} MiB): a lift with a larger BAREMETAL_STREAM_POOL_MIB or a lower BAREMETAL_STREAM_BUDGET_MIB gives it some (said once)",
                    budget / MIB,
                    pool / (1 << 20)
                ),
                Relieve::Follow(to) => set(to),
                Relieve::Lowered(to) => {
                    set(to);
                    tracing::info!(
                        "streamed memory: relief {} over: budget back at {} MiB, {} frames and {} s after it was raised at frame {}; use peaked at {} MiB, now {} MiB",
                        relief.raises,
                        to / MIB,
                        frame.saturating_sub(relief.raised_frame),
                        relief.since_raise,
                        relief.raised_frame,
                        relief.peak / MIB,
                        used / MIB
                    );
                }
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!("streamed memory: relief's thread did not start: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERIES_S: [u64; CATEGORY_COUNT] =
        [1029 * MIB, 96 * MIB, 100 * MIB, 80 * MIB, 100 * MIB, 16 * MIB, 8 * MIB, 16 * MIB, MIB, 0];

    #[test]
    fn a_budget_is_only_lowered_and_the_categories_follow_in_its_ratio() {
        let own = 3977 * MIB;
        assert_eq!(lowered(own, own, SERIES_S), None);
        assert_eq!(lowered(own, own + MIB, SERIES_S), None);
        assert_eq!(lowered(0, 2048 * MIB, SERIES_S), None);
        assert_eq!(lowered(own, 0xFFFF, SERIES_S), None);
        let (budget, categories) = lowered(own, 2048 * MIB + 5, SERIES_S).unwrap();
        assert_eq!(budget, 2048 * MIB);
        for (was, now) in SERIES_S.iter().zip(categories) {
            assert_eq!(now % 0x1_0000, 0);
            assert!(now <= *was);
            let exact = u128::from(*was) * u128::from(budget) / u128::from(own);
            assert!(exact - u128::from(now) < 0x1_0000, "{was} -> {now}");
        }
        assert_eq!(categories[0] / MIB, 529);
        assert_eq!(categories[9], 0);
    }

    /// An image as large as the title's, zero but for what is put in it.
    fn image() -> Vec<u8> {
        let mut image = vec![0u8; IMAGE_LEAST];
        image[SETTER..SETTER + SETTER_BYTES.len()].copy_from_slice(&SETTER_BYTES);
        image
    }

    fn put(image: &mut [u8], at: usize, value: u64) {
        image[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn get(image: &[u8], at: usize) -> u64 {
        u64::from_le_bytes(image[at..at + 8].try_into().unwrap())
    }

    #[test]
    fn the_budgets_are_lowered_in_the_known_build_once_the_title_has_set_them() {
        let mut image = image();
        let base = image.as_mut_ptr() as usize;
        // SAFETY: a buffer of the image's size that nothing else reads.
        unsafe {
            assert!(known_build(base, image.len()));
            assert!(!known_build(base, image.len() - 1));
            assert_eq!(lower_in(base, 2048 * MIB), Lowering::NotSet);
        }
        put(&mut image, BUDGET, 3977 * MIB);
        for (i, c) in SERIES_S.iter().enumerate() {
            put(&mut image, CATEGORIES + 8 * i, *c);
        }
        put(&mut image, USED, 7 * MIB);
        // SAFETY: as above.
        unsafe {
            assert_eq!(lower_in(base, 4096 * MIB), Lowering::Stays { own: 3977 * MIB });
            assert_eq!(get(&image, BUDGET), 3977 * MIB);
            let Lowering::Lowered { own, budget, from, to } = lower_in(base, 2048 * MIB) else { panic!("not lowered") };
            assert_eq!((own, budget, from), (3977 * MIB, 2048 * MIB, SERIES_S));
            assert_eq!(get(&image, BUDGET), 2048 * MIB);
            for (i, c) in to.iter().enumerate() {
                assert_eq!(get(&image, CATEGORIES + 8 * i), *c);
            }
            assert_eq!(get(&image, CATEGORIES) / MIB, 529);
        }
        // The use beside the categories is the title's to count.
        assert_eq!(get(&image, USED), 7 * MIB);
        image[SETTER] ^= 1;
        // SAFETY: as above.
        assert!(!unsafe { known_build(base, image.len()) });
    }

    #[test]
    fn relief_is_a_number_of_seconds_and_a_most_or_off() {
        for off in [None, Some(""), Some(" off "), Some("0")] {
            assert_eq!(parse_relief(off), Ok(None), "{off:?}");
        }
        assert_eq!(parse_relief(Some("on")), Ok(Some(ReliefAsked { stand: 10, step: 512 * MIB })));
        assert_eq!(parse_relief(Some("20")), Ok(Some(ReliefAsked { stand: 20, step: 512 * MIB })));
        assert_eq!(parse_relief(Some("10,512")), Ok(Some(ReliefAsked { stand: 10, step: 512 * MIB })));
        assert_eq!(parse_relief(Some(" 15 , 256 ")), Ok(Some(ReliefAsked { stand: 15, step: 256 * MIB })));
        for bad in ["1", "601", "10,32", "10,16385", "10,", "x", "10,x", "-5"] {
            assert!(parse_relief(Some(bad)).is_err(), "{bad}");
        }
    }

    const STAND: ReliefAsked = ReliefAsked { stand: 10, step: 512 * MIB };

    fn seen(frame: u64, used_mib: u64, budget: u64, starved: bool, pool_mib: u64) -> Seen {
        Seen { frame, used: used_mib * MIB, budget, starved, pool: pool_mib * MIB, kernel_holds: false }
    }

    /// Refused while the kernel holds a GPU submission.
    fn held(frame: u64, used_mib: u64, budget: u64, pool_mib: u64) -> Seen {
        Seen { kernel_holds: true, ..seen(frame, used_mib, budget, true, pool_mib) }
    }

    #[test]
    fn a_stand_while_the_kernel_holds_a_submission_is_not_counted_and_its_count_starts_again() {
        let mut r = Relief::default();
        let budget = 2048 * MIB;
        let said = |looks: Vec<Relieve>| looks.into_iter().filter(|x| *x != Relieve::Nothing).collect::<Vec<_>>();
        for frame in 1..30 {
            assert_eq!(r.look(seen(frame, 2039, budget, true, 3977), 1, STAND), Relieve::Nothing);
        }
        // The frame stands refused at 2496 for 8 s, 2 short of a raise.
        for _ in 0..9 {
            assert_eq!(r.look(seen(2496, 2039, budget, true, 3977), 1, STAND), Relieve::Nothing);
        }
        // Launch 1797640295: then the kernel holds submissions for 31 s. Not a raise, said once.
        assert_eq!(said((0..40).map(|_| r.look(held(2496, 2039, budget, 3977), 1, STAND)).collect()), [Relieve::KernelHolds]);
        // It lets go and the frame still stands refused: a whole stand again, not the 2 s that were left.
        for _ in 0..9 {
            assert_eq!(r.look(seen(2496, 2039, budget, true, 3977), 1, STAND), Relieve::Nothing);
        }
        assert_eq!(r.look(seen(2496, 2039, budget, true, 3977), 1, STAND), Relieve::Raise { from: budget, to: 2560 * MIB });
        // At the raised budget a kernel hold gives no further step, and is said again only at another frame.
        let budget = 2560 * MIB;
        assert_eq!(said((0..40).map(|_| r.look(held(2496, 2550, budget, 3977), 1, STAND)).collect()), Vec::<Relieve>::new());
        r.look(seen(2497, 2550, budget, true, 3977), 1, STAND);
        assert_eq!(said((0..20).map(|_| r.look(held(2497, 2550, budget, 3977), 1, STAND)).collect()), [Relieve::KernelHolds]);
        assert_eq!(r.raises, 1);
    }

    #[test]
    fn a_frame_that_stands_refused_raises_the_budget_which_then_follows_the_use_back_down() {
        let mut r = Relief::default();
        let mut budget = 2304 * MIB;
        // The title's start, and frames that move while refused, are left alone.
        for _ in 0..30 {
            assert_eq!(r.look(seen(0, 2300, budget, true, 2560), 1, STAND), Relieve::Nothing);
        }
        for frame in 1..30 {
            assert_eq!(r.look(seen(frame, 2300, budget, true, 2560), 1, STAND), Relieve::Nothing);
        }
        // The frame stands at 1874 while refused: after 10 s the budget goes to the pool.
        for _ in 0..10 {
            assert_eq!(r.look(seen(1874, 2300, budget, true, 2560), 1, STAND), Relieve::Nothing);
        }
        assert_eq!(r.look(seen(1874, 2300, budget, true, 2560), 1, STAND), Relieve::Raise { from: budget, to: 2560 * MIB });
        budget = 2560 * MIB;
        // Held while the frame still stands, and for 120 frames once it moves.
        for _ in 0..30 {
            assert_eq!(r.look(seen(1874, 2500, budget, false, 2560), 1, STAND), Relieve::Nothing);
        }
        for step in 1..=12 {
            assert_eq!(r.look(seen(1874 + 10 * step, 2540, budget, false, 2560), 1, STAND), Relieve::Nothing);
        }
        // Then down with the use, never below it, to the budget it had.
        assert_eq!(r.look(seen(2000, 2560, budget, true, 2560), 1, STAND), Relieve::Nothing);
        assert_eq!(r.look(seen(2001, 2500, budget, false, 2560), 1, STAND), Relieve::Follow(2500 * MIB));
        budget = 2500 * MIB;
        let used = 2400 * MIB + 5;
        let Relieve::Follow(to) = r.look(Seen { frame: 2002, used, budget, starved: false, pool: 2560 * MIB, kernel_holds: false }, 1, STAND) else {
            panic!("not lowered");
        };
        assert!(to >= used && to % PAGE == 0 && to - used < PAGE);
        budget = to;
        assert_eq!(r.look(seen(2003, 2200, budget, false, 2560), 1, STAND), Relieve::Lowered(2304 * MIB));
        budget = 2304 * MIB;
        assert_eq!(r.look(seen(2004, 2200, budget, false, 2560), 1, STAND), Relieve::Nothing);
        assert_eq!((r.raises, r.base, r.phase == Phase::Watching), (1, None, true));
        // A second stand raises again from the same budget.
        for _ in 0..10 {
            r.look(seen(2100, 2304, budget, true, 2560), 1, STAND);
        }
        assert_eq!(r.look(seen(2100, 2304, budget, true, 2560), 1, STAND), Relieve::Raise { from: budget, to: 2560 * MIB });
        assert_eq!(r.raises, 2);
    }

    #[test]
    fn a_stand_while_lowering_raises_again_by_a_step() {
        let mut r = Relief::default();
        let asked = ReliefAsked { stand: 5, step: 128 * MIB };
        for _ in 0..5 {
            r.look(seen(10, 2304, 2304 * MIB, true, 2560), 1, asked);
        }
        // Raised by the step asked for, not to the pool.
        assert_eq!(r.look(seen(10, 2304, 2304 * MIB, true, 2560), 1, asked), Relieve::Raise { from: 2304 * MIB, to: 2432 * MIB });
        for frame in 11..=140 {
            r.look(seen(frame, 2400, 2432 * MIB, false, 2560), 1, asked);
        }
        assert_eq!(r.look(seen(141, 2350, 2432 * MIB, false, 2560), 1, asked), Relieve::Follow(2350 * MIB));
        // It stands again at 2350 while coming down: up again by one step over the budget it has now.
        for _ in 0..5 {
            r.look(seen(142, 2350, 2350 * MIB, true, 2560), 1, asked);
        }
        assert_eq!(r.look(seen(142, 2350, 2350 * MIB, true, 2560), 1, asked), Relieve::Raise { from: 2350 * MIB, to: 2478 * MIB });
        assert_eq!(r.base, Some(2304 * MIB));
    }

    #[test]
    fn a_frame_that_still_stands_at_the_raised_budget_gets_another_step_up_to_the_pool() {
        let mut r = Relief::default();
        let mut budget = 2048 * MIB;
        // The frame stands refused at `budget`: what relief does first, within 30 s.
        let stand = |r: &mut Relief, budget: u64| {
            (0..30).map(|_| r.look(seen(1874, 2039, budget, true, 3977), 1, STAND)).find(|x| *x != Relieve::Nothing).unwrap_or(Relieve::Nothing)
        };
        assert_eq!(stand(&mut r, budget), Relieve::Raise { from: budget, to: 2560 * MIB });
        budget = 2560 * MIB;
        assert_eq!(stand(&mut r, budget), Relieve::Raise { from: budget, to: 3072 * MIB });
        budget = 3072 * MIB;
        assert_eq!(stand(&mut r, budget), Relieve::Raise { from: budget, to: 3584 * MIB });
        budget = 3584 * MIB;
        // The last step only to the pool, then no room (said once).
        assert_eq!(stand(&mut r, budget), Relieve::Raise { from: budget, to: 3977 * MIB / PAGE * PAGE });
        budget = 3977 * MIB / PAGE * PAGE;
        assert_eq!(stand(&mut r, budget), Relieve::NoRoom);
        assert_eq!(stand(&mut r, budget), Relieve::Nothing);
        assert_eq!((r.raises, r.base), (4, Some(2048 * MIB)));
        // Frames move: held, then down with the use to the first budget.
        for step in 1..=12 {
            assert_eq!(r.look(seen(1874 + 10 * step, 2300, budget, false, 3977), 1, STAND), Relieve::Nothing);
        }
        assert_eq!(r.look(seen(2000, 2300, budget, false, 3977), 1, STAND), Relieve::Follow(2300 * MIB));
        assert_eq!(r.look(seen(2001, 2000, 2300 * MIB, false, 3977), 1, STAND), Relieve::Lowered(2048 * MIB));
    }

    #[test]
    fn a_budget_that_is_the_pool_has_no_room_and_says_so_once() {
        let mut r = Relief::default();
        let mut said = 0;
        for _ in 0..100 {
            match r.look(seen(1874, 2039, 2048 * MIB, true, 2048), 1, STAND) {
                Relieve::NoRoom => said += 1,
                Relieve::Nothing => {}
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(said, 1);
        assert_eq!(r.base, None);
    }

    #[test]
    fn the_switch_is_a_number_of_mib_or_the_titles_own() {
        assert_eq!(parse(None, false), Ok(None));
        assert_eq!(parse(None, true), Ok(Some(2048 * MIB)));
        assert_eq!(parse(Some("  "), true), Ok(Some(2048 * MIB)));
        for own in ["title", "off", "0", " title "] {
            assert_eq!(parse(Some(own), true), Ok(None), "{own}");
        }
        assert_eq!(parse(Some("1536"), false), Ok(Some(1536 * MIB)));
        assert_eq!(parse(Some("256"), true), Ok(Some(256 * MIB)));
        for bad in ["255", "16385", "2g", "-1", "2048.5"] {
            assert!(parse(Some(bad), true).is_err(), "{bad}");
        }
    }
}
