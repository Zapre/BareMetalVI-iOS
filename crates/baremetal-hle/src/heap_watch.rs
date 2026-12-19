//! Whose the host heap is.
//!
//! On the phone the host heap was 1.4 GiB of a 2.2 GiB footprint, most of it in large blocks written once and
//! then left, and nothing said who had asked for them. This is the allocator the iOS build uses for Rust code (the
//! system's, with counting in front; nothing changes elsewhere) and what it counts:
//!
//! - the live blocks of 128 KiB and more (what the system's allocator calls large), by size class;
//! - for blocks of 1 MiB and more, where they were asked for: the return addresses of the call, so that a report
//!   can name the functions, with the live bytes and the number of blocks made at each such place. The size can
//!   be lowered to 128 KiB for a run that has to name the smaller blocks' owners ([`follow_from`],
//!   `BAREMETAL_HEAP_OWNERS_KIB`): each block followed costs a stack walk, so that is not the default.
//!
//! Memory that C code asks for (the lifted runtime, the system's frameworks, the title's C runtime heap) does not
//! pass through here; the footprint line has the whole heap from the system, so the difference is theirs.
//!
//! The cost is a comparison for a small block. A large block costs a short stack walk (read through the kernel, a
//! few microseconds) and a search of a table; large blocks are rare by nature. Nothing here allocates or logs: the
//! footprint thread reads the tables and writes the lines.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// Blocks counted by size class: from this size on.
const LARGE: usize = 128 << 10;
/// Blocks whose place of allocation is kept: from this size on.
static SITED: AtomicUsize = AtomicUsize::new(1 << 20);

/// The size from which a block's place of allocation is kept, in bytes: 1 MiB until this is called, never under
/// the smallest block counted (128 KiB). Blocks made before the call keep what they were made with.
pub fn follow_from(bytes: usize) -> usize {
    let bytes = bytes.max(LARGE);
    SITED.store(bytes, Ordering::Relaxed);
    bytes
}

/// [`follow_from`]'s size now.
pub fn followed_from() -> usize {
    SITED.load(Ordering::Relaxed)
}
/// The lower bounds of the size classes, in bytes.
pub const CLASSES: [usize; 5] = [LARGE, 1 << 20, 4 << 20, 16 << 20, 64 << 20];
/// Return addresses kept for a place, and how many of them (after the allocator's own) make its identity.
const FRAMES: usize = 12;
const KEY_FRAMES: usize = 5;
/// Places told apart; a place beyond that is counted under the last one.
const SITES: usize = 256;
/// Live blocks whose place is remembered. A block that finds no room in its stretch of the table is still counted
/// by size, but leaves its place's live bytes too high when it is freed (the report says how many such there were).
const LIVE: usize = 8192;
const PROBE: usize = 32;

/// Live blocks and bytes of each class.
static CLASS_BLOCKS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
static CLASS_BYTES: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

struct Site {
    /// 0 while free; else a hash of the first [`KEY_FRAMES`] return addresses (never 0).
    key: AtomicU64,
    frames: [AtomicU64; FRAMES],
    live_bytes: AtomicU64,
    made: AtomicU64,
    made_bytes: AtomicU64,
}

static SITE_TABLE: [Site; SITES] = [const {
    Site {
        key: AtomicU64::new(0),
        frames: [const { AtomicU64::new(0) }; FRAMES],
        live_bytes: AtomicU64::new(0),
        made: AtomicU64::new(0),
        made_bytes: AtomicU64::new(0),
    }
}; SITES];

struct Block {
    ptr: AtomicUsize,
    site: AtomicU32,
}

static LIVE_TABLE: [Block; LIVE] = [const {
    Block {
        ptr: AtomicUsize::new(0),
        site: AtomicU32::new(0),
    }
}; LIVE];
/// Blocks that found no room in [`LIVE_TABLE`].
static UNPLACED: AtomicU64 = AtomicU64::new(0);

fn class_of(size: usize) -> Option<usize> {
    CLASSES.iter().rposition(|&from| size >= from)
}

/// The place's slot for these return addresses: found, or taken.
fn site_of(frames: &[u64; FRAMES]) -> usize {
    let mut key = 0xcbf2_9ce4_8422_2325u64;
    for &f in &frames[..KEY_FRAMES] {
        key = (key ^ f).wrapping_mul(0x0100_0000_01b3);
    }
    let key = key.max(1);
    for (i, site) in SITE_TABLE.iter().enumerate() {
        match site
            .key
            .compare_exchange(0, key, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => {
                for (slot, &f) in site.frames.iter().zip(frames) {
                    slot.store(f, Ordering::Relaxed);
                }
                return i;
            }
            Err(found) if found == key => return i,
            Err(_) => {}
        }
    }
    SITES - 1
}

fn live_start(ptr: usize) -> usize {
    // Blocks of this size are page aligned: the low bits say nothing.
    ((ptr >> 14).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40) % LIVE
}

fn remember(ptr: usize, site: usize) -> bool {
    let start = live_start(ptr);
    for k in 0..PROBE {
        let block = &LIVE_TABLE[(start + k) % LIVE];
        if block
            .ptr
            .compare_exchange(0, ptr, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            block.site.store(site as u32, Ordering::Release);
            return true;
        }
    }
    false
}

fn forget(ptr: usize) -> Option<usize> {
    let start = live_start(ptr);
    for k in 0..PROBE {
        let block = &LIVE_TABLE[(start + k) % LIVE];
        if block.ptr.load(Ordering::Acquire) == ptr {
            let site = block.site.load(Ordering::Acquire) as usize;
            block.ptr.store(0, Ordering::Release);
            return Some(site);
        }
    }
    None
}

/// The return addresses of the calling thread's stack, from the caller of the allocator outwards.
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
#[inline(always)]
fn callers() -> [u64; FRAMES] {
    let fp: u64;
    // SAFETY: reads the frame pointer register.
    unsafe {
        std::arch::asm!("mov {}, x29", out(reg) fp, options(nomem, nostack, preserves_flags))
    };
    let mut all = [0u64; crate::guest_stack::MAX_FRAMES];
    // The walk reads through the kernel, so a frame chain that is not one ends it.
    let n = crate::guest_stack::walk_some(fp, &mut all, FRAMES + 3);
    let mut out = [0u64; FRAMES];
    // The first frames are the allocator's own (this module, the standard library's entry points).
    for (slot, &a) in out.iter_mut().zip(all[..n].iter().skip(3)) {
        *slot = a;
    }
    out
}

#[cfg(not(all(target_vendor = "apple", target_arch = "aarch64")))]
fn callers() -> [u64; FRAMES] {
    [0; FRAMES]
}

fn made(ptr: *mut u8, size: usize) {
    let Some(class) = class_of(size) else { return };
    if ptr.is_null() {
        return;
    }
    CLASS_BLOCKS[class].fetch_add(1, Ordering::Relaxed);
    CLASS_BYTES[class].fetch_add(size as u64, Ordering::Relaxed);
    if size >= SITED.load(Ordering::Relaxed) {
        let site = site_of(&callers());
        let s = &SITE_TABLE[site];
        s.made.fetch_add(1, Ordering::Relaxed);
        s.made_bytes.fetch_add(size as u64, Ordering::Relaxed);
        s.live_bytes.fetch_add(size as u64, Ordering::Relaxed);
        if !remember(ptr as usize, site) {
            UNPLACED.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn freed(ptr: *mut u8, size: usize) {
    let Some(class) = class_of(size) else { return };
    CLASS_BLOCKS[class].fetch_sub(1, Ordering::Relaxed);
    CLASS_BYTES[class].fetch_sub(size as u64, Ordering::Relaxed);
    if size >= SITED.load(Ordering::Relaxed)
        && let Some(site) = forget(ptr as usize)
    {
        SITE_TABLE[site]
            .live_bytes
            .fetch_sub(size as u64, Ordering::Relaxed);
    }
}

/// Requests the system refused at first, and those a second try then served.
static REFUSED: AtomicU64 = AtomicU64::new(0);
static RETRIED: AtomicU64 = AtomicU64::new(0);

/// Requests the system's allocator refused, and how many of those got memory on a later try ([`or_after_relief`]);
/// the footprint line says them.
pub fn refused() -> (u64, u64) {
    (REFUSED.load(Ordering::Relaxed), RETRIED.load(Ordering::Relaxed))
}

/// Tries after a refusal, at most, and the pause before each but the first: about a second in all.
const TRIES: u32 = 40;
const PAUSE: std::time::Duration = std::time::Duration::from_millis(25);

/// `p`, or when the system refused (`p` null): `relieve` once, then up to [`TRIES`] more tries (`again`), with a
/// `pause` before each but the first. Null once they are spent: std's allocation-error handler then aborts, as
/// before.
///
/// A refusal means the process is at its memory limit, or the system refused for a moment. Launch 1797653220
/// aborted on the submit thread over 120 bytes with 331 MB available. `relieve` (the allocator's [`relieve`])
/// hands the allocators' free memory back to the system and wakes the standby relief thread, which drops the
/// pack cache and pages out the file pools (`relief.rs`) while this thread waits. Nothing here allocates or takes
/// a lock of ours.
fn or_after_relief(p: *mut u8, mut again: impl FnMut() -> *mut u8, relieve: impl FnOnce(), mut pause: impl FnMut()) -> *mut u8 {
    if !p.is_null() {
        return p;
    }
    REFUSED.fetch_add(1, Ordering::Relaxed);
    relieve();
    for i in 0..TRIES {
        if i > 0 {
            pause();
        }
        let q = again();
        if !q.is_null() {
            RETRIED.fetch_add(1, Ordering::Relaxed);
            return q;
        }
    }
    std::ptr::null_mut()
}

/// What a refusal sets off: the allocators' free pages back to the system now, and the standby relief thread woken
/// (an atomic store and an unpark): no allocation, no lock.
fn relieve() {
    let _ = baremetal_platform::mem::heap_relief();
    crate::relief::allocation_refused();
}

fn pause() {
    std::thread::sleep(PAUSE);
}

/// The system's allocator, counting large blocks ([module docs](self)).
pub struct Counting;

// SAFETY: every request goes to `System` unchanged; the counting touches only this module's own statics.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded (both tries).
        let p = or_after_relief(unsafe { System.alloc(layout) }, || unsafe { System.alloc(layout) }, relieve, pause);
        if layout.size() >= LARGE {
            made(p, layout.size());
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded (both tries).
        let p = or_after_relief(unsafe { System.alloc_zeroed(layout) }, || unsafe { System.alloc_zeroed(layout) }, relieve, pause);
        if layout.size() >= LARGE {
            made(p, layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if layout.size() >= LARGE {
            freed(ptr, layout.size());
        }
        // SAFETY: forwarded.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: forwarded; a refused realloc leaves `ptr` as it was, so the second try is the same request.
        let p = or_after_relief(
            unsafe { System.realloc(ptr, layout, new_size) },
            || unsafe { System.realloc(ptr, layout, new_size) },
            relieve,
            pause,
        );
        if !p.is_null() && (layout.size() >= LARGE || new_size >= LARGE) {
            if layout.size() >= LARGE {
                freed(ptr, layout.size());
            }
            if new_size >= LARGE {
                made(p, new_size);
            }
        }
        p
    }
}

/// Live blocks and bytes of each size class of [`CLASSES`].
pub fn classes() -> [(u64, u64); 5] {
    std::array::from_fn(|i| {
        (
            CLASS_BLOCKS[i].load(Ordering::Relaxed),
            CLASS_BYTES[i].load(Ordering::Relaxed),
        )
    })
}

/// A place large blocks are asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub live_bytes: u64,
    /// Blocks made there so far, and their bytes.
    pub made: u64,
    pub made_bytes: u64,
    /// Return addresses, innermost first (0 ends them).
    pub frames: [u64; FRAMES],
}

/// The places with the most live bytes, largest first (at most `most`), and how many blocks could not be followed.
pub fn places(most: usize) -> (Vec<Place>, u64) {
    let mut all: Vec<Place> = SITE_TABLE
        .iter()
        .filter(|s| s.key.load(Ordering::Acquire) != 0)
        .map(|s| Place {
            live_bytes: s.live_bytes.load(Ordering::Relaxed),
            made: s.made.load(Ordering::Relaxed),
            made_bytes: s.made_bytes.load(Ordering::Relaxed),
            frames: std::array::from_fn(|i| s.frames[i].load(Ordering::Relaxed)),
        })
        .collect();
    all.sort_by_key(|p| std::cmp::Reverse(p.live_bytes));
    all.truncate(most);
    (all, UNPLACED.load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A served request costs nothing. A refused one sets off the relief once and is tried again, with a pause
    /// before each try but the first, until it is served or the tries are spent (then null, as before), and the
    /// counts say what happened. The failures are injected.
    #[test]
    fn a_refused_request_is_tried_again_with_pauses_until_served_or_spent() {
        let mut block = [0u8; 8];
        let got = block.as_mut_ptr();
        let (refused, retried) = refused();
        let (mut reliefs, mut pauses) = (0, 0);
        assert_eq!(or_after_relief(got, || panic!("no try"), || reliefs += 1, || pauses += 1), got);
        assert_eq!((reliefs, pauses), (0, 0));
        // refused, then served on the fourth try: three pauses
        let mut tries = 0;
        let fourth = || {
            tries += 1;
            if tries == 4 { got } else { std::ptr::null_mut() }
        };
        assert_eq!(or_after_relief(std::ptr::null_mut(), fourth, || reliefs += 1, || pauses += 1), got);
        assert_eq!((tries, reliefs, pauses), (4, 1, 3));
        // never served: TRIES tries, TRIES - 1 pauses (about a second), one relief, then null
        let (mut tries, mut pauses) = (0, 0);
        let never = || {
            tries += 1;
            std::ptr::null_mut()
        };
        assert!(or_after_relief(std::ptr::null_mut(), never, || reliefs += 1, || pauses += 1).is_null());
        assert_eq!((tries, pauses, reliefs), (TRIES, TRIES - 1, 2));
        assert!(PAUSE * TRIES <= std::time::Duration::from_millis(1100), "about a second in all");
        let (r, ok) = super::refused();
        assert!(r >= refused + 2 && ok > retried, "{r} {ok}");
    }

    #[test]
    fn sizes_fall_in_their_class() {
        assert_eq!(class_of(LARGE - 1), None);
        assert_eq!(class_of(LARGE), Some(0));
        assert_eq!(class_of((1 << 20) - 1), Some(0));
        assert_eq!(class_of(1 << 20), Some(1));
        assert_eq!(class_of(5 << 20), Some(2));
        assert_eq!(class_of(63 << 20), Some(3));
        assert_eq!(class_of(1 << 30), Some(4));
    }

    #[test]
    fn a_place_is_found_again_by_its_first_frames_and_blocks_are_followed() {
        let a = [
            0x1000, 0x2000, 0x3000, 0x4000, 0x5000, 0x6000, 0, 0, 0, 0, 0, 0,
        ];
        let mut b = a;
        b[KEY_FRAMES] = 0x9999; // beyond the frames that make the identity
        let mut c = a;
        c[0] = 0x1004;
        let (sa, sb, sc) = (site_of(&a), site_of(&b), site_of(&c));
        assert_eq!(sa, sb);
        assert_ne!(sa, sc);
        let ptr = 0x7000_0000usize;
        assert!(remember(ptr, sa));
        assert_eq!(forget(ptr), Some(sa));
        assert_eq!(forget(ptr), None);
    }
}
