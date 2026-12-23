//! Memory checks for a device: what the title's memory layer does, tried on the machine it will
//! run on, before any title code. For the "Run checks" stage of an app (an iPhone has other
//! limits than a Mac: 16 KiB pages, about 64 GiB of address space, placement hints ignored, a
//! footprint limit and no swap).
//!
//! [`run`] reports one line per check, `PASS mem.<name>: <what was seen>` or
//! `FAIL mem.<name>: <why>`, and returns how many passed and failed. No check touches memory it
//! has not first seen as readable and writable, so a failed expectation is a `FAIL` line, not a
//! crash. Nothing is left mapped, and the scratch file is removed.

use std::io;
use std::path::Path;

use crate::mem::{self, PagePool, Protect};

const MIB: usize = 1 << 20;
const GIB: usize = 1 << 30;
/// The title's range for its own reservations (`XMemVirtualAlloc` with no address).
const TITLE_LOWEST: usize = 4 * GIB;
const TITLE_HIGHEST: usize = (1 << 40) - 1;
/// The largest single request seen from the title: its physical pages, asked for at once.
const TITLE_POOL: usize = 6_400 * MIB;

type Check = Result<String, String>;

fn io_err(what: &str) -> impl Fn(io::Error) -> String + '_ {
    move |e| format!("{what}: {e}")
}

/// Whether `[at, at + len)` is mapped readable and writable.
fn writable(at: usize, len: usize) -> bool {
    let mut next = at;
    while next < at + len {
        match mem::query(next) {
            Some(r) if r.protect.0 & Protect::READ_WRITE.0 == Protect::READ_WRITE.0 => next = r.base + r.len,
            _ => return false,
        }
    }
    true
}

/// Whether the page at `at` is mapped with no access (a reservation), or not mapped at all.
fn no_access(at: usize) -> bool {
    mem::query(at).is_none_or(|r| r.protect == Protect::NO_ACCESS)
}

/// Writes one byte in every page of `[at, at + len)`.
///
/// # Safety
/// The range must be writable.
unsafe fn touch(at: usize, len: usize, value: u8) {
    let page = mem::page_size();
    for offset in (0..len).step_by(page) {
        // SAFETY: the caller's range.
        unsafe { ((at + offset) as *mut u8).write_volatile(value) };
    }
}

/// # Safety
/// The address must be readable.
unsafe fn peek(at: usize) -> u8 {
    // SAFETY: forwarded from the caller.
    unsafe { (at as *const u8).read_volatile() }
}

fn footprint_mib() -> i64 {
    (mem::footprint() / MIB) as i64
}

/// Releases a reservation when the check leaves, whichever way.
struct Reserved(usize, usize);

impl Drop for Reserved {
    fn drop(&mut self) {
        // SAFETY: the check's own reservation, not used afterwards.
        let _ = unsafe { mem::release(self.0 as *mut u8, self.1) };
    }
}

fn reserve(len: usize) -> Result<Reserved, String> {
    // SAFETY: fresh address space.
    let at = unsafe { mem::reserve(None, len) }.map_err(io_err("reserve"))?;
    Ok(Reserved(at as usize, len))
}

fn page() -> Check {
    let (page, granularity) = (mem::page_size(), mem::granularity());
    if !page.is_power_of_two() {
        return Err(format!("page size {page} is not a power of two"));
    }
    Ok(format!("page {page}, granularity {granularity}"))
}

/// Commit, write, decommit (fixed, over our own reservation), commit again: zeros.
fn commit_decommit() -> Check {
    let r = reserve(64 * MIB)?;
    let (at, len) = (r.0 + 2 * MIB, MIB);
    // SAFETY: inside the reservation, here and below.
    unsafe { mem::commit(at as *mut u8, len, Protect::READ_WRITE) }.map_err(io_err("commit"))?;
    if !writable(at, len) {
        return Err("committed pages are not readable and writable".into());
    }
    // SAFETY: seen writable.
    unsafe {
        touch(at, len, 0xA5);
        if peek(at) != 0xA5 || peek(at + len - mem::page_size()) != 0xA5 {
            return Err("a committed page did not keep what was written".into());
        }
    }
    // SAFETY: inside the reservation.
    unsafe { mem::decommit(at as *mut u8, len) }.map_err(io_err("decommit (fixed, overwrite)"))?;
    if !no_access(at) {
        return Err("decommitted pages are still accessible".into());
    }
    if !no_access(r.0) || !no_access(at + len) {
        return Err("the decommit changed its neighbours".into());
    }
    // SAFETY: inside the reservation.
    unsafe { mem::commit(at as *mut u8, len, Protect::READ_WRITE) }.map_err(io_err("second commit"))?;
    if !writable(at, len) {
        return Err("pages committed again are not readable and writable".into());
    }
    // SAFETY: seen writable.
    if unsafe { peek(at) } != 0 {
        return Err("a page committed again does not read zero".into());
    }
    Ok(format!("at {at:#x}: write, decommit over the reservation, commit again reads zero"))
}

/// A fixed reservation lands where asked when the place is free, and fails when it is taken.
fn fixed_address() -> Check {
    let len = 32 * MIB;
    let at = {
        let r = reserve(len)?;
        r.0
    };
    // SAFETY: the range was just released.
    let again = unsafe { mem::reserve(Some(at), len) }.map_err(io_err("fixed reserve in a free range"))?;
    let _held = Reserved(again as usize, len);
    if again as usize != at {
        return Err(format!("asked for {at:#x}, got {:#x}", again as usize));
    }
    // SAFETY: fails rather than overwrites.
    match unsafe { mem::reserve(Some(at), len) } {
        Ok(p) => {
            let _second = Reserved(p as usize, len);
            Err("a fixed reservation over a taken range succeeded".into())
        }
        Err(_) => Ok(format!("{at:#x}: placed where asked; refused while taken")),
    }
}

/// A reservation in the title's range, aligned.
fn title_range() -> Check {
    let (len, align) = (256 * MIB, 2 * MIB);
    // SAFETY: fresh address space.
    let at = unsafe { mem::reserve_in(TITLE_LOWEST, TITLE_HIGHEST, len, align) }.map_err(io_err("reserve_in"))? as usize;
    let _held = Reserved(at, len);
    if at < TITLE_LOWEST || at + len - 1 > TITLE_HIGHEST {
        return Err(format!("{at:#x} is outside [4 GiB, 2^40)"));
    }
    if !at.is_multiple_of(align) {
        return Err(format!("{at:#x} is not 2 MiB aligned"));
    }
    Ok(format!("256 MiB at {at:#x}, 2 MiB aligned, inside [4 GiB, 2^40)"))
}

/// One pool shown at two addresses: a write through one is read through the other, and taking
/// access from one leaves the other.
fn pool_alias() -> Check {
    let pool = PagePool::new(4 * MIB).map_err(io_err("pool"))?;
    let len = MIB;
    // SAFETY: views of the check's own pool, unmapped below.
    let a = unsafe { pool.map(0, len, None, Protect::READ_WRITE) }.map_err(io_err("first view"))? as usize;
    // SAFETY: as above.
    let b = match unsafe { pool.map(0, len, None, Protect::READ_WRITE) } {
        Ok(b) => b as usize,
        Err(e) => {
            // SAFETY: the first view, not used afterwards.
            let _ = unsafe { mem::unmap(a as *mut u8, len) };
            return Err(format!("second view: {e}"));
        }
    };
    let result = (|| {
        if a == b {
            return Err("both views are at one address".to_owned());
        }
        if !writable(a, len) || !writable(b, len) {
            return Err("a view is not readable and writable".into());
        }
        // SAFETY: seen writable.
        unsafe {
            (a as *mut u8).write_volatile(0x5A);
            if peek(b) != 0x5A {
                return Err("a write through one view is not seen through the other".into());
            }
            if let Some(base) = pool.base()
                && peek(base as usize) != 0x5A
            {
                return Err("the pool's own mapping does not show the write".into());
            }
        }
        // SAFETY: the check's own view.
        unsafe { mem::protect(a as *mut u8, len, Protect::NO_ACCESS) }.map_err(io_err("protect"))?;
        if !no_access(a) || !writable(b, len) {
            return Err("taking access from one view changed the other".into());
        }
        Ok(format!("views at {a:#x} and {b:#x} show the same pages; protections are per view"))
    })();
    // SAFETY: the views are not used afterwards.
    unsafe {
        let _ = mem::unmap(a as *mut u8, len);
        let _ = mem::unmap(b as *mut u8, len);
    }
    result
}

/// Pool pages mapped over a part of a reservation, and taken away again.
fn pool_over_reservation() -> Check {
    let pool = PagePool::new(4 * MIB).map_err(io_err("pool"))?;
    let r = reserve(16 * MIB)?;
    let (at, len) = (r.0 + 4 * MIB, 2 * MIB);
    // SAFETY: inside the check's reservation.
    unsafe { pool.map_over(MIB, len, at, Protect::READ_WRITE) }.map_err(io_err("map over the reservation"))?;
    if !writable(at, len) {
        return Err("the view over the reservation is not readable and writable".into());
    }
    if !no_access(at - mem::page_size()) || !no_access(at + len) {
        return Err("mapping over a part of the reservation changed its neighbours".into());
    }
    // SAFETY: seen writable; the pool's own mapping is always readable.
    unsafe {
        (at as *mut u8).write_volatile(0x3C);
        if let Some(base) = pool.base()
            && peek(base as usize + MIB) != 0x3C
        {
            return Err("the view does not show the pool's pages at the offset asked".into());
        }
    }
    // SAFETY: the view just made.
    unsafe { mem::unmap_over(at as *mut u8, len) }.map_err(io_err("unmap over"))?;
    if !no_access(at) {
        return Err("the range is still accessible after the view was taken away".into());
    }
    Ok(format!("2 MiB of a pool at {at:#x} inside a reservation, then a reservation again"))
}

/// Asking for execute access must not fail the call (iOS drops the bit).
fn execute_bit() -> Check {
    let r = reserve(4 * MIB)?;
    // SAFETY: inside the reservation.
    unsafe { mem::commit(r.0 as *mut u8, MIB, Protect::READ_WRITE_EXECUTE) }
        .map_err(io_err("commit with execute access"))?;
    let seen = mem::query(r.0).map_or(0, |region| region.protect.0);
    if seen & Protect::READ_WRITE.0 != Protect::READ_WRITE.0 {
        return Err(format!("asked for read, write, execute; the pages have protection {seen:#x}"));
    }
    Ok(format!("read-write-execute accepted; the pages have protection {seen:#x}"))
}

/// The largest single reservation in the title's range, and how much of the range can be held.
fn address_space() -> Check {
    let ladder = [64, 48, 32, 24, 16, 12, 8, 6, 4, 2];
    let mut largest = 0;
    for gib in ladder {
        // SAFETY: fresh address space, released at once.
        if let Ok(p) = unsafe { mem::reserve_in(TITLE_LOWEST, TITLE_HIGHEST, gib * GIB, 64 << 10) } {
            drop(Reserved(p as usize, gib * GIB));
            largest = gib;
            break;
        }
    }
    let mut held = Vec::new();
    while held.len() < 32 {
        // SAFETY: as above; released when `held` drops.
        match unsafe { mem::reserve_in(TITLE_LOWEST, TITLE_HIGHEST, 4 * GIB, 64 << 10) } {
            Ok(p) => held.push(Reserved(p as usize, 4 * GIB)),
            Err(_) => break,
        }
    }
    let total = held.len() * 4;
    let first = held.first().map_or(0, |r| r.0);
    drop(held);
    let line = format!(
        "largest single reservation {largest} GiB; {total} GiB held at once in 4 GiB pieces (first at {first:#x}); the title asks for {} MiB at once",
        TITLE_POOL / MIB
    );
    if largest * GIB < TITLE_POOL || total * GIB < 3 * TITLE_POOL {
        return Err(line);
    }
    Ok(line)
}

/// The title's physical pages, asked for at once: the pool must exist without being paid for.
fn title_pool() -> Check {
    let before = footprint_mib();
    let pool = PagePool::new(TITLE_POOL).map_err(io_err("a pool of the title's size"))?;
    let base = pool.base().ok_or("the pool has no mapping of its own")? as usize;
    let last = TITLE_POOL - mem::page_size();
    if !writable(base, mem::page_size()) || !writable(base + last, mem::page_size()) {
        return Err("the pool's mapping is not readable and writable".into());
    }
    // SAFETY: seen writable.
    unsafe {
        for offset in [0, TITLE_POOL / 2, last] {
            ((base + offset) as *mut u8).write_volatile(1);
        }
    }
    let grown = footprint_mib() - before;
    drop(pool);
    if grown > 64 {
        return Err(format!("a {} MiB pool cost {grown} MiB of footprint with three pages touched", TITLE_POOL / MIB));
    }
    Ok(format!("{} MiB pool at {base:#x}; three pages touched cost {grown} MiB of footprint", TITLE_POOL / MIB))
}

/// Decommitted memory leaves the footprint.
fn decommit_returns() -> Check {
    let len = 64 * MIB;
    let r = reserve(2 * len)?;
    // SAFETY: inside the reservation.
    unsafe { mem::commit(r.0 as *mut u8, len, Protect::READ_WRITE) }.map_err(io_err("commit"))?;
    if !writable(r.0, len) {
        return Err("committed pages are not readable and writable".into());
    }
    let before = footprint_mib();
    // SAFETY: seen writable.
    unsafe { touch(r.0, len, 7) };
    let used = footprint_mib();
    // SAFETY: inside the reservation.
    unsafe { mem::decommit(r.0 as *mut u8, len) }.map_err(io_err("decommit"))?;
    let after = footprint_mib();
    let line = format!("footprint {before} MiB, {used} after writing 64 MiB, {after} after the decommit");
    if used - before < 48 || used - after < 48 {
        return Err(line);
    }
    Ok(line)
}

/// Pool pages the title decommits read as zeros afterwards and leave the footprint
/// (`mem::zero_range`, as `BAREMETAL_DECOMMIT_ZERO` has it).
fn pool_zero_returns() -> Check {
    let len = 64 * MIB;
    let pool = PagePool::new(2 * len).map_err(io_err("pool"))?;
    let base = pool.base().ok_or("the pool has no mapping of its own")? as usize;
    if !writable(base, 2 * len) {
        return Err("the pool's mapping is not readable and writable".into());
    }
    let before = footprint_mib();
    // SAFETY: seen writable. The first half is written, the second never.
    unsafe { touch(base, len, 5) };
    let used = footprint_mib();
    // SAFETY: the pool's own mapping.
    let z = unsafe { mem::zero_range(base as *mut u8, 2 * len) };
    let after = footprint_mib();
    let method = mem::ZeroMethod::configured().name();
    let line = format!(
        "method {method}: footprint {before} MiB, {used} after writing 64 of 128 MiB, {after} after zeroing all 128 (dropped {} MiB, untouched {}, written {})",
        z.dropped / MIB,
        z.untouched / MIB,
        z.written / MIB
    );
    // Checked after the footprint is read: reading the pages puts zero pages back.
    // SAFETY: the pool's own mapping.
    let zero = unsafe { std::slice::from_raw_parts(base as *const u8, 2 * len) }.iter().all(|&b| b == 0);
    if !zero || mem::zero_drop_failed() {
        return Err(format!("the range does not read as zeros: {line}"));
    }
    // The half never written must not have entered the footprint, whatever the method.
    if after - before > 80 {
        return Err(format!("zeroing put the unwritten half in the footprint: {line}"));
    }
    Ok(line)
}

/// A released pool leaves the footprint.
fn pool_returns() -> Check {
    let len = 64 * MIB;
    let before = footprint_mib();
    let pool = PagePool::new(len).map_err(io_err("pool"))?;
    let base = pool.base().ok_or("the pool has no mapping of its own")? as usize;
    if !writable(base, len) {
        return Err("the pool's mapping is not readable and writable".into());
    }
    // SAFETY: seen writable.
    unsafe { touch(base, len, 9) };
    let used = footprint_mib();
    drop(pool);
    let after = footprint_mib();
    let line = format!("footprint {before} MiB, {used} with a 64 MiB pool written, {after} after its release");
    if used - before < 48 || used - after < 48 {
        return Err(line);
    }
    Ok(line)
}

/// A large file with holes, mapped: the bytes written are read through the mapping, a hole reads
/// zero, and the file takes little room on the disk.
fn sparse_file(scratch: &Path) -> Check {
    use std::io::{Seek, SeekFrom, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;

    unsafe extern "C" {
        fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut u8;
        fn munmap(addr: *mut u8, len: usize) -> i32;
    }
    const PROT_READ: i32 = 1;
    const MAP_PRIVATE: i32 = 2;
    let (len, at) = (GIB, 700 * MIB + 4096);
    let path = scratch.join("baremetal-selftest-sparse.bin");
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .map_err(io_err("creating the file"))?;
        file.set_len(len as u64).map_err(io_err("setting its length"))?;
        file.seek(SeekFrom::Start(at as u64)).map_err(io_err("seek"))?;
        file.write_all(&[0xC3; 4096]).map_err(io_err("write"))?;
        file.sync_all().map_err(io_err("sync"))?;
        let on_disk = file.metadata().map_err(io_err("metadata"))?.blocks() * 512;
        // SAFETY: a read-only private mapping of the whole file, unmapped below.
        let map = unsafe { mmap(std::ptr::null_mut(), len, PROT_READ, MAP_PRIVATE, file.as_raw_fd(), 0) };
        if map as isize == -1 {
            return Err(format!("mmap: {}", io::Error::last_os_error()));
        }
        // SAFETY: inside the mapping, which is readable.
        let (written, hole) = unsafe { (peek(map as usize + at + 100), peek(map as usize + 100 * MIB)) };
        // SAFETY: the mapping just made.
        unsafe { munmap(map, len) };
        if written != 0xC3 || hole != 0 {
            return Err(format!("the mapping reads {written:#x} where 0xc3 was written and {hole:#x} in a hole"));
        }
        let line = format!("1 GiB file with one block written takes {} KiB on disk; mapped at {:#x}", on_disk >> 10, map as usize);
        if on_disk > 64 * MIB as u64 {
            return Err(line);
        }
        Ok(line)
    })();
    let _ = std::fs::remove_file(&path);
    result
}

/// A pool over an unlinked file (`BAREMETAL_POOL_BACKING=file`): two views show the same pages,
/// and writing 64 MiB costs (almost) no footprint.
fn file_pool(scratch: &Path) -> Check {
    let len = 256 * MIB;
    let pool = PagePool::new_file_backed(len, scratch).map_err(io_err("file-backed pool"))?;
    let base = pool.base().ok_or("the pool has no mapping of its own")? as usize;
    if !writable(base, len) {
        return Err("the pool's mapping is not readable and writable".into());
    }
    // SAFETY: a view of the check's own pool, unmapped below.
    let view = unsafe { pool.map(16 * MIB, MIB, None, Protect::READ_WRITE) }.map_err(io_err("view"))? as usize;
    let result = (|| {
        if !writable(view, MIB) {
            return Err("the view is not readable and writable".to_owned());
        }
        // SAFETY: seen writable.
        unsafe {
            (view as *mut u8).write_volatile(0x77);
            if peek(base + 16 * MIB) != 0x77 {
                return Err("a write through a view is not seen through the pool's own mapping".into());
            }
        }
        let before = footprint_mib();
        let started = std::time::Instant::now();
        // SAFETY: seen writable.
        unsafe { touch(base + 64 * MIB, 64 * MIB, 5) };
        let (grown, took) = (footprint_mib() - before, started.elapsed());
        let line = format!(
            "views alias; writing 64 MiB took {:.0} ms and cost {grown} MiB of footprint",
            took.as_secs_f64() * 1000.0
        );
        if grown > 16 {
            return Err(line);
        }
        Ok(line)
    })();
    // SAFETY: the view is not used afterwards.
    let _ = unsafe { mem::unmap(view as *mut u8, MIB) };
    result
}

/// Pages of a file-backed pool given back (`BAREMETAL_STREAM_GIVE_BACK`): they must leave memory and
/// read as zeros, and how long a hole of 64 MiB takes.
fn pool_give_back(scratch: &Path) -> Check {
    let seen = mem::try_give_back(scratch)?;
    let len = 128 * MIB;
    let pool = PagePool::new_file_backed(len, scratch).map_err(io_err("file-backed pool"))?;
    let base = pool.base().ok_or("the pool has no mapping of its own")? as usize;
    if !writable(base, len) {
        return Err("the pool's mapping is not readable and writable".into());
    }
    // SAFETY: seen writable.
    unsafe { touch(base, 64 * MIB, 6) };
    let started = std::time::Instant::now();
    pool.give_back(0, 64 * MIB).map_err(io_err("the hole"))?;
    let took = started.elapsed();
    let held = mem::touched(base, 64 * MIB).map_or("an unknown part".to_owned(), |t| format!("{} MiB", (t.resident + t.paged_out) / MIB));
    Ok(format!(
        "{seen}; 64 MiB written and given back in {:.1} ms, {held} of it still held",
        took.as_secs_f64() * 1000.0
    ))
}

/// What `BAREMETAL_WIRE_READY` rests on: the system says which pages are in memory and brings none
/// in, one byte read by the kernel brings a page in, and an address with no access is refused.
fn page_read_in() -> Check {
    let page = mem::page_size();
    let r = reserve(3 * page)?;
    // SAFETY: the first two pages of the reservation.
    unsafe { mem::commit(r.0 as *mut u8, 2 * page, Protect::READ_WRITE) }.map_err(io_err("commit"))?;
    // SAFETY: just committed.
    unsafe { touch(r.0, page, 1) };
    let states = || {
        let mut states = [0u8; 2];
        if mem::page_states(r.0, &mut states) { Ok(states) } else { Err("mincore refused".to_owned()) }
    };
    let there = |state: u8| state & mem::PAGE_IN_MEMORY != 0;
    let before = states()?;
    if !there(before[0]) || there(before[1]) {
        return Err(format!("a written page and one never touched are {before:x?}"));
    }
    if !mem::read_in(r.0 + page) || mem::read_in(r.0 + 2 * page) {
        return Err("a page was not read, or one with no access was".into());
    }
    let after = states()?;
    if !there(after[1]) {
        return Err(format!("a page read in is {:x}", after[1]));
    }
    Ok(format!("pages {before:x?}, then {after:x?}"))
}

/// Runs every check, cheapest first, and reports a line for each. `scratch` is a writable folder
/// (a file of 1 GiB with holes is made there and removed). Returns (passed, failed).
pub fn run(scratch: &Path, report: &mut dyn FnMut(&str)) -> (u32, u32) {
    let checks: [(&str, &dyn Fn() -> Check); 12] = [
        ("page", &page),
        ("page_read_in", &page_read_in),
        ("commit_decommit", &commit_decommit),
        ("fixed_address", &fixed_address),
        ("title_range", &title_range),
        ("pool_alias", &pool_alias),
        ("pool_over_reservation", &pool_over_reservation),
        ("execute_bit", &execute_bit),
        ("sparse_file", &|| sparse_file(scratch)),
        ("address_space", &address_space),
        ("title_pool", &title_pool),
        ("decommit_returns", &decommit_returns),
    ];
    let (mut passed, mut failed) = (0, 0);
    let mut one = |name: &str, check: &dyn Fn() -> Check| match check() {
        Ok(seen) => {
            passed += 1;
            report(&format!("PASS mem.{name}: {seen}"));
        }
        Err(why) => {
            failed += 1;
            report(&format!("FAIL mem.{name}: {why}"));
        }
    };
    for (name, check) in checks {
        one(name, check);
    }
    one("pool_zero_returns", &pool_zero_returns);
    one("pool_returns", &pool_returns);
    one("file_pool", &|| file_pool(scratch));
    one("pool_give_back", &|| pool_give_back(scratch));
    report(&format!(
        "memory: footprint {} MiB, peak {} MiB, left before the limit {}",
        mem::footprint() / MIB,
        mem::footprint_peak() / MIB,
        mem::available().map_or("unknown".to_owned(), |a| format!("{} MiB", a / MIB)),
    ));
    if let Some(io) = mem::disk_io() {
        report(&format!(
            "storage: {} MiB read, {} MiB written, {} pageins since the process started",
            io.bytes_read >> 20,
            io.bytes_written >> 20,
            io.pageins
        ));
    }
    (passed, failed)
}
