//! The kernel, asked whether it keeps to what [`map_plan`](crate::map_plan) relies on, before
//! `BAREMETAL_MAP_FAST` takes effect: on memory of its own, some milliseconds, once.
use super::*;
use std::sync::atomic::Ordering::Relaxed;

/// How many pages are replaced for the times in the answer.
const TIMED: u32 = 256;

/// Turns [`map_fast`] on if a check of it passes, and says how that went: what one replaced page
/// costs the old way and the new, in microseconds. Refused, it stays off.
pub fn start_map_fast() -> Result<String, String> {
    let result = check_map_fast();
    MAP_FAST.store(u32::from(result.is_ok()), Relaxed);
    result.map(|(old, new)| format!("one page replaced takes {new:.2} us instead of {old:.2}"))
}

pub(super) fn check_map_fast() -> Result<(f64, f64), String> {
    let unit = 4 * KERNEL_PAGE;
    let what = |step: &'static str| move |e: io::Error| format!("{step}: {e}");
    let pool = PagePool::new_anonymous(4 * unit).map_err(what("a pool"))?;
    let base = pool.base().ok_or("the pool has no address")? as usize;
    for k in 0..4 {
        // SAFETY: inside the pool's own mapping, page-aligned, seen by nobody else.
        unsafe { ((base + k * unit) as *mut u64).write_volatile(k as u64 + 1) };
    }
    // SAFETY: fresh address space, given back below on every path.
    let at = unsafe { reserve(None, 4 * unit) }.map_err(what("a reservation"))? as usize;
    let result = checked(&pool, base, at, unit);
    MAP_FAST.store(0, Relaxed);
    // SAFETY: the reservation above; nothing uses it any more.
    unsafe { release(at as *mut u8, 4 * unit) }.map_err(what("the release"))?;
    if HELD.read().unwrap_or_else(|e| e.into_inner()).covers(at, KERNEL_PAGE) {
        return Err("a released range is still held".into());
    }
    result
}

/// The checks in the reservation of four units at `at`; `pool`'s units start with 1, 2, 3, 4.
fn checked(pool: &PagePool, base: usize, at: usize, unit: usize) -> Result<(f64, f64), String> {
    let show = |unit_of_pool: usize, n: usize, to: usize| {
        // SAFETY: inside the caller's own reservation.
        unsafe { pool.map_over(unit_of_pool * unit, n * unit, to, Protect::READ_WRITE) }.map_err(|e| format!("a mapping: {e}"))
    };
    // SAFETY: as above, for ranges in the reservation and never while they have no access.
    let hide = |from: usize, n: usize| unsafe { unmap_over(from as *mut u8, n * unit) }.map_err(|e| format!("a decommit: {e}"));
    // SAFETY: only where a mapping with read access was just made.
    let read = |from: usize| unsafe { (from as *const u64).read_volatile() };
    let expect = |ok: bool, what: &str| if ok { Ok(()) } else { Err(what.to_string()) };

    MAP_FAST.store(1, Relaxed);
    expect(HELD.read().unwrap_or_else(|e| e.into_inner()).covers(at, 4 * unit), "a reservation is not held")?;
    // Two pages, then the first replaced with no unmap before: its neighbour stays.
    show(1, 2, at)?;
    expect(read(at) == 2 && read(at + unit) == 3, "two pages in one mapping")?;
    show(3, 1, at)?;
    expect(read(at) == 4 && read(at + unit) == 3, "a page mapped over another")?;
    // One call takes the first away: no access, untagged, and the pool keeps its bytes.
    hide(at, 1)?;
    let gone = query(at).ok_or("a decommitted page is not mapped")?;
    expect(gone.protect == Protect::NO_ACCESS, "a decommitted page has access")?;
    expect(foreign(at, 4 * unit).is_none(), "a decommitted page looks foreign")?;
    expect(read(at + unit) == 3 && read(base + 3 * unit) == 4, "a decommit reached further than its page")?;
    // Committed again it is empty, and what is written there is not the pool's.
    // SAFETY: the page just emptied.
    unsafe { commit(at as *mut u8, unit, Protect::READ_WRITE) }.map_err(|e| format!("a commit: {e}"))?;
    expect(read(at) == 0, "a decommitted page is not empty")?;
    // SAFETY: committed read-write above.
    unsafe { (at as *mut u64).write_volatile(9) };
    expect(read(base + 3 * unit) == 4, "a decommitted page still shows the pool")?;

    let mut times = [0.0; 2];
    for (fast, time) in times.iter_mut().enumerate() {
        MAP_FAST.store(fast as u32, Relaxed);
        let start = std::time::Instant::now();
        for i in 0..TIMED {
            if fast == 0 {
                hide(at, 1)?;
            }
            show(i as usize % 4, 1, at)?;
            // SAFETY: just mapped read-write; the pool's page keeps its value.
            unsafe { (at as *mut u64).write_volatile(u64::from(i % 4) + 1) };
        }
        *time = start.elapsed().as_secs_f64() * 1e6 / f64::from(TIMED);
    }
    Ok((times[0], times[1]))
}
