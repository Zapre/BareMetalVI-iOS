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
/// The category budgets, eight bytes each.
const CATEGORIES: usize = 0x98D_26E0;
pub const CATEGORY_COUNT: usize = 10;

const MIB: u64 = 1 << 20;
/// What a phone gets when nobody chose: about half the title's own as a Series S.
const IOS_DEFAULT: u64 = 2048 * MIB;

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
        parse(raw.as_deref(), cfg!(target_os = "ios")).unwrap_or_else(|why| {
            tracing::warn!("{why}");
            None
        })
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

/// The main image's base if it is the build these offsets are of. `None` until the image is mapped;
/// `Some(None)` for another build.
fn title() -> Option<Option<usize>> {
    static TITLE: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    if let Some(known) = TITLE.get() {
        return Some(*known);
    }
    let base = crate::runtime::main_image()?;
    let inside = |at: usize, len: usize| {
        let image = baremetal_loader::native::seh::unwind::image_base_of;
        image(base + at) == Some(base) && image(base + at + len - 1) == Some(base)
    };
    let known = inside(SETTER, SETTER_BYTES.len()) && inside(BUDGET, 8) && inside(PEAK, 8) && inside(USED, 8 + 8 * CATEGORY_COUNT) && {
        // SAFETY: inside the mapped image (checked above), whose code bytes are only ever read.
        let there = unsafe { std::slice::from_raw_parts((base + SETTER) as *const u8, SETTER_BYTES.len()) };
        there == SETTER_BYTES
    };
    Some(*TITLE.get_or_init(|| known.then_some(base)))
}

/// The title's eight bytes at image offset `at`.
///
/// # Safety
/// `base` is the mapped image [`title`] checked.
unsafe fn word(base: usize, at: usize) -> *mut u64 {
    (base + at) as *mut u64
}

/// The pool's use, budget and peak use in bytes, as the title has them now; `None` before the image is
/// mapped and for another build.
pub fn figures() -> Option<[u64; 3]> {
    let base = title()??;
    // SAFETY: the title's own words in its mapped image, read as it reads them.
    Some([USED, BUDGET, PEAK].map(|at| unsafe { word(base, at).read_volatile() }))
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
    // SAFETY: the title's own words in its mapped image. Its init thread set them just before it asked
    // for this pool and nothing reads them before the pager's first hand-out.
    unsafe {
        let own = word(base, BUDGET).read_volatile();
        if own == 0 {
            // Not set yet: a pool of the title's start.
            return;
        }
        SETTLED.store(true, Ordering::Relaxed);
        let mut categories = [0u64; CATEGORY_COUNT];
        for (i, c) in categories.iter_mut().enumerate() {
            *c = word(base, CATEGORIES + i * 8).read_volatile();
        }
        let Some((budget, scaled)) = lowered(own, asked, categories) else {
            tracing::warn!(
                asked_mib = asked / MIB,
                title_mib = own / MIB,
                "streamed memory: the budget asked for is not below the title's, which stays"
            );
            return;
        };
        for (i, c) in scaled.iter().enumerate() {
            word(base, CATEGORIES + i * 8).write_volatile(*c);
        }
        word(base, BUDGET).write_volatile(budget);
        let mib = |all: &[u64]| all.iter().map(|c| (c / MIB).to_string()).collect::<Vec<_>>().join(", ");
        tracing::info!(
            "streamed memory: the title's pool budget lowered from {} MiB to {} MiB (BAREMETAL_STREAM_BUDGET_MIB; title = the title's own), its category budgets from {} MiB to {} MiB; the pool asked for now is {} MiB",
            own / MIB,
            budget / MIB,
            mib(&categories),
            mib(&scaled),
            size as u64 / MIB,
        );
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
