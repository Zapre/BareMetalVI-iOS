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
