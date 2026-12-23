//! Mach VM implementation of `mem`.

use std::io;

pub use crate::map_plan::Cut;
use crate::map_plan::{self, Held, Seen, Space};

#[path = "map_fast.rs"]
mod map_fast_check;
pub use map_fast_check::start_map_fast;

#[path = "split_pool.rs"]
mod split_pool;
pub use split_pool::{set_split_pool_check, split_pool_requested, split_pool_status};

type KernReturn = i32;
type MachPort = u32;

const KERN_SUCCESS: KernReturn = 0;
const VM_FLAGS_FIXED: i32 = 0;
const VM_FLAGS_ANYWHERE: i32 = 1;
const VM_FLAGS_OVERWRITE: i32 = 0x4000;
const VM_INHERIT_NONE: u32 = 2;
/// `VM_INHERIT_COPY`, what `mach_vm_allocate` gives.
const VM_INHERIT_DEFAULT: u32 = 1;
const MAP_MEM_NAMED_CREATE: i32 = 0x2_0000;
const MAP_MEM_VM_SHARE: i32 = 0x40_0000;
const VM_REGION_BASIC_INFO_64: i32 = 9;
const VM_REGION_BASIC_INFO_COUNT_64: u32 = 9;

const VM_PROT_READ: i32 = 1;
const VM_PROT_WRITE: i32 = 2;
const VM_PROT_EXECUTE: i32 = 4;
const VM_PROT_ALL: i32 = VM_PROT_READ | VM_PROT_WRITE | VM_PROT_EXECUTE;

#[repr(C)]
#[derive(Default)]
struct RegionBasicInfo64 {
    protection: i32,
    max_protection: i32,
    inheritance: u32,
    shared: u32,
    reserved: u32,
    offset: u64,
    behavior: i32,
    user_wired_count: u16,
}

unsafe extern "C" {
    static mach_task_self_: MachPort;
    fn mach_vm_allocate(task: MachPort, addr: *mut u64, size: u64, flags: i32) -> KernReturn;
    fn mach_vm_deallocate(task: MachPort, addr: u64, size: u64) -> KernReturn;
    fn mach_vm_protect(task: MachPort, addr: u64, size: u64, max: u32, prot: i32) -> KernReturn;
    #[allow(clippy::too_many_arguments)]
    fn mach_vm_map(
        task: MachPort,
        addr: *mut u64,
        size: u64,
        mask: u64,
        flags: i32,
        object: MachPort,
        offset: u64,
        copy: u32,
        cur: i32,
        max: i32,
        inherit: u32,
    ) -> KernReturn;
    fn mach_make_memory_entry_64(
        task: MachPort,
        size: *mut u64,
        offset: u64,
        permission: i32,
        handle: *mut MachPort,
        parent: MachPort,
    ) -> KernReturn;
    fn mach_vm_region(
        task: MachPort,
        addr: *mut u64,
        size: *mut u64,
        flavor: i32,
        info: *mut RegionBasicInfo64,
        count: *mut u32,
        object: *mut MachPort,
    ) -> KernReturn;
    fn mach_port_deallocate(task: MachPort, name: MachPort) -> KernReturn;
    fn mach_vm_region_recurse(
        task: MachPort,
        addr: *mut u64,
        size: *mut u64,
        depth: *mut u32,
        info: *mut SubmapShortInfo64,
        count: *mut u32,
    ) -> KernReturn;
}

/// `vm_region_submap_short_info_64` (packed to 4, as the header has it).
#[repr(C, packed(4))]
#[derive(Default)]
struct SubmapShortInfo64 {
    protection: i32,
    max_protection: i32,
    inheritance: u32,
    offset: u64,
    user_tag: u32,
    ref_count: u32,
    shadow_depth: u16,
    external_pager: u8,
    share_mode: u8,
    is_submap: i32,
    behavior: i32,
    object_id: u32,
    user_wired_count: u16,
}

const SUBMAP_SHORT_INFO_COUNT_64: u32 = (size_of::<SubmapShortInfo64>() / 4) as u32;

/// The task's own address space, for the decisions of [`map_plan`].
struct Task;

impl Space for Task {
    fn region(&self, at: usize) -> Option<Seen> {
        let (mut base, mut size, mut depth) = (at as u64, 0u64, 0u32);
        let mut info = SubmapShortInfo64::default();
        let mut count = SUBMAP_SHORT_INFO_COUNT_64;
        // SAFETY: out-pointers to locals of the sizes the flavour documents.
        let kr = unsafe {
            mach_vm_region_recurse(task(), &mut base, &mut size, &mut depth, &mut info, &mut count)
        };
        let (tag, submap) = (info.user_tag, info.is_submap);
        (kr == KERN_SUCCESS).then_some(Seen { base: base as usize, len: size as usize, tag, submap: submap != 0 })
    }

    fn allocate_over(&self, at: usize, len: usize) -> Result<usize, KernReturn> {
        let mut at = at as u64;
        // SAFETY: the callers of the decisions own the range they name.
        let kr = unsafe { mach_vm_allocate(task(), &mut at, len as u64, VM_FLAGS_FIXED | VM_FLAGS_OVERWRITE) };
        if kr == KERN_SUCCESS { Ok(at as usize) } else { Err(kr) }
    }

    fn no_access(&self, at: usize, len: usize) -> KernReturn {
        // SAFETY: as above.
        unsafe { mach_vm_protect(task(), at as u64, len as u64, 0, 0) }
    }

    fn empty_over(&self, at: usize, len: usize) -> KernReturn {
        let mut at = at as u64;
        // SAFETY: as above. No object: zero-filled memory, as `mach_vm_allocate` gives.
        unsafe {
            mach_vm_map(
                task(),
                &mut at,
                len as u64,
                0,
                VM_FLAGS_FIXED | VM_FLAGS_OVERWRITE,
                0,
                0,
                0,
                0,
                VM_PROT_ALL,
                VM_INHERIT_DEFAULT,
            )
        }
    }
}

/// What this module reserved and has not given back. Kept whether or not [`map_fast`]: a range
/// reserved before [`start_map_fast`] is known too. It changes nothing by itself.
static HELD: std::sync::RwLock<Held> = std::sync::RwLock::new(Held::new());

fn hold(addr: usize, len: usize) {
    HELD.write().unwrap_or_else(|e| e.into_inner()).insert(addr, len);
}

/// Gives a range back to the kernel. The one way out: it leaves [`HELD`] first, so that whoever
/// is given the addresses next is never taken for this host.
///
/// # Safety
/// The range must be the caller's, and not used afterwards.
unsafe fn deallocate(addr: u64, len: u64) -> KernReturn {
    HELD.write().unwrap_or_else(|e| e.into_inner()).remove(addr as usize, len as usize);
    // SAFETY: forwarded from the caller.
    unsafe { mach_vm_deallocate(task(), addr, len) }
}

/// Whether mapping calls take the short ways of [`map_plan`]: 0 no, 1 yes. A word, so that a tool
/// can turn it in the running program: both ways leave the address space the same after every call,
/// so any moment is as good.
static MAP_FAST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// `BAREMETAL_MAP_FAST`: fewer kernel calls for a mapping, see [`map_plan`]. No before
/// [`start_map_fast`]: memory is reserved long before the app has put its settings in the environment,
/// so the switch is not read here.
pub fn map_fast() -> bool {
    MAP_FAST.load(std::sync::atomic::Ordering::Relaxed) == 1
}

/// Where the word behind [`map_fast`] is, for a tool that changes it (0 or 1) in the running program.
pub fn map_fast_word() -> usize {
    MAP_FAST.as_ptr() as usize
}

/// The first region in `[addr, addr + len)` that this module did not map: one with a VM tag
/// (malloc, thread stacks, Metal, Rosetta, libraries all tag theirs; `mach_vm_allocate` and
/// `mach_vm_map` here leave it 0), as `(base, len, tag)`.
fn foreign(addr: usize, len: usize) -> Option<(usize, usize, u32)> {
    map_plan::foreign(&Task, addr, len).map(|r| (r.base, r.len, r.tag))
}

/// Refuses an unmap or overwrite of `[addr, addr + len)` that would reach memory the host did
/// not map here (#109: a host hash table's malloc pages vanished under a title-range call). Says
/// who asked, with a backtrace for the first few, on stderr (the run log).
fn refuse_foreign(call: &str, addr: usize, len: usize) -> io::Result<()> {
    if map_fast() && HELD.read().unwrap_or_else(|e| e.into_inner()).covers(addr, len) {
        return Ok(());
    }
    let Some((base, size, tag)) = foreign(addr, len) else {
        return Ok(());
    };
    static SEEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let at = format!(
        "mem: refused {call} of {addr:#x}+{len:#x}: {base:#x}+{size:#x} (VM tag {tag}) is not memory this host mapped"
    );
    if n < 8 {
        let trace = std::backtrace::Backtrace::force_capture().to_string();
        let frames: Vec<&str> = trace.lines().filter(|l| l.contains("baremetal")).take(24).collect();
        eprintln!("{at}; from {}", frames.join(" | "));
    } else if n.is_power_of_two() {
        eprintln!("{at} ({n} refused so far)");
    }
    Err(io::Error::other(at))
}

fn task() -> MachPort {
    // SAFETY: a process-wide constant set by libSystem at start-up.
    unsafe { mach_task_self_ }
}

fn check(call: &str, kr: KernReturn) -> io::Result<()> {
    if kr == KERN_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::other(format!("{call} failed: kern_return {kr}")))
    }
}

/// Page protection, as the raw `VM_PROT_*` bits.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Protect(pub u32);

impl Protect {
    pub const NO_ACCESS: Protect = Protect(0);
    pub const READ: Protect = Protect(VM_PROT_READ as u32);
    pub const READ_WRITE: Protect = Protect((VM_PROT_READ | VM_PROT_WRITE) as u32);
    pub const READ_EXECUTE: Protect = Protect((VM_PROT_READ | VM_PROT_EXECUTE) as u32);
    pub const READ_WRITE_EXECUTE: Protect =
        Protect((VM_PROT_READ | VM_PROT_WRITE | VM_PROT_EXECUTE) as u32);
}

/// The protection the kernel is asked for.
///
/// An iOS app cannot make memory it allocated executable (that takes a JIT entitlement), and
/// `mach_vm_protect` fails the whole call if asked to. Nothing in this host needs it: the title's
/// code runs from the lifted dylibs, and the code sections of the mapped image are only ever
/// read (jump tables, constants, the title checking its own bytes). So on iOS the execute bit is
/// dropped and the pages are readable (and writable, if that was asked for) instead.
/// [`query`] then reports them without it.
fn kernel_protection(prot: Protect) -> i32 {
    let bits = prot.0 as i32;
    if cfg!(target_os = "ios") {
        bits & !VM_PROT_EXECUTE
    } else {
        bits
    }
}

/// The host's VM page size: 16 KiB on Apple Silicon.
pub fn page_size() -> usize {
    // SAFETY: plain libc query.
    unsafe extern "C" {
        fn getpagesize() -> i32;
    }
    // SAFETY: no preconditions.
    unsafe { getpagesize() as usize }
}

/// Alignment of reservations and views: the page size here (Windows: 64 KiB).
pub fn granularity() -> usize {
    page_size()
}

/// Reserves `len` bytes of address space, no access, at `at` exactly if
/// given (failing if anything is mapped there).
///
/// # Safety
/// `at`, if given, must be page aligned; a reservation is the caller's to release.
pub unsafe fn reserve(at: Option<usize>, len: usize) -> io::Result<*mut u8> {
    let mut addr = at.unwrap_or(0) as u64;
    let flags = if at.is_some() {
        VM_FLAGS_FIXED
    } else {
        VM_FLAGS_ANYWHERE
    };
    // SAFETY: allocates fresh address space; FIXED fails rather than overwrites.
    check("mach_vm_allocate", unsafe {
        mach_vm_allocate(task(), &mut addr, len as u64, flags)
    })?;
    // SAFETY: the range was just allocated.
    if let Err(e) = check("mach_vm_protect", unsafe {
        mach_vm_protect(task(), addr, len as u64, 0, 0)
    }) {
        // SAFETY: release the allocation we just made so it does not leak.
        unsafe { deallocate(addr, len as u64) };
        return Err(e);
    }
    hold(addr as usize, len);
    Ok(addr as *mut u8)
}

/// Reserves and commits `len` bytes in one step (`at` as for [`reserve`]).
///
/// # Safety
/// As [`reserve`].
pub unsafe fn alloc(at: Option<usize>, len: usize, prot: Protect) -> io::Result<*mut u8> {
    // SAFETY: forwarded from the caller.
    let p = unsafe { reserve(at, len) }?;
    // SAFETY: the reservation just made.
    if let Err(e) = unsafe { commit(p, len, prot) } {
        // SAFETY: as above.
        unsafe { release(p, len) }?;
        return Err(e);
    }
    Ok(p)
}

/// Makes code just written to `[addr, addr + len)` visible to the CPU. Only
/// an arm64 host needs it.
///
/// # Safety
/// The range must be mapped.
pub unsafe fn flush_icache(addr: *mut u8, len: usize) {
    unsafe extern "C" {
        fn sys_icache_invalidate(start: *mut u8, len: usize);
    }
    // SAFETY: forwarded from the caller.
    unsafe { sys_icache_invalidate(addr, len) };
}

/// Makes `[addr, addr + len)` of a reservation usable, zero filled.
///
/// # Safety
/// The range must lie in a reservation of the caller.
pub unsafe fn commit(addr: *mut u8, len: usize, prot: Protect) -> io::Result<()> {
    // SAFETY: forwarded from the caller.
    unsafe { protect(addr, len, prot) }.map(|_| ())
}

/// Sets the protection of a range and returns the first page's previous one.
///
/// # Safety
/// The range must be mapped and owned by the caller.
pub unsafe fn protect(addr: *mut u8, len: usize, prot: Protect) -> io::Result<Protect> {
    let old = query(addr as usize).map_or(Protect::NO_ACCESS, |r| r.protect);
    // The maximum protection is left alone: it only ever shrinks.
    // SAFETY: forwarded from the caller.
    check("mach_vm_protect", unsafe {
        mach_vm_protect(task(), addr as u64, len as u64, 0, kernel_protection(prot))
    })?;
    Ok(old)
}

/// Gives the pages back and returns the range to reserved, no access.
///
/// # Safety
/// The range must lie in a reservation of the caller.
pub unsafe fn decommit(addr: *mut u8, len: usize) -> io::Result<()> {
    refuse_foreign("a decommit", addr as usize, len)?;
    // Replaces the caller's own pages with fresh no-access ones.
    map_plan::decommit(&Task, addr as usize, len, map_fast()).or_else(|(call, kr)| check(call, kr))
}

/// Unmaps `[addr, addr + len)`. On Windows the whole reservation starting at
/// `addr` goes, whatever `len`.
///
/// # Safety
/// The range must be the caller's, and not used afterwards.
pub unsafe fn release(addr: *mut u8, len: usize) -> io::Result<()> {
    refuse_foreign("a release", addr as usize, len)?;
    // SAFETY: forwarded from the caller.
    check("mach_vm_deallocate", unsafe {
        deallocate(addr as u64, len as u64)
    })
}

/// What is mapped at an address.
#[derive(Clone, Copy, Debug)]
pub struct Region {
    pub base: usize,
    pub len: usize,
    pub protect: Protect,
}

/// The mapped region containing `addr` (a run of pages with one protection),
/// or `None` if nothing is mapped there.
pub fn query(addr: usize) -> Option<Region> {
    next_region(addr).filter(|r| r.base <= addr)
}

/// Reserves `len` bytes (no access) at the lowest free address that is a
/// multiple of `align` and at or above `lowest`, provided the range ends at
/// or below `highest` (inclusive). First fit from `lowest`, so a miss means
/// no free range of that size below `highest` exists.
///
/// # Safety
/// A reservation is the caller's to release.
pub unsafe fn reserve_in(
    lowest: usize,
    highest: usize,
    len: usize,
    align: usize,
) -> io::Result<*mut u8> {
    let Some(step) = align.max(page_size()).checked_next_power_of_two() else {
        return Err(io::Error::other("alignment overflow"));
    };
    // A gap the walk sees as free may not be (a test binary's page zero is
    // not a region): the next one up then.
    let mut from = lowest;
    let mut refused = 0usize;
    while let Some(start) = free_gap(from, highest, len, align) {
        // SAFETY: the gap is free as far as the region walk saw; FIXED fails if not.
        if let Ok(p) = unsafe { reserve(Some(start), len) } {
            return Ok(p);
        }
        refused += 1;
        if cfg!(target_os = "ios") && refused >= FIXED_TRIES {
            // The kernel keeps refusing addresses the region walk saw as free: stop asking for
            // particular ones (stepping through the whole range would take hours).
            break;
        }
        let Some(next) = start.checked_add(step) else {
            break;
        };
        from = next;
    }
    if cfg!(target_os = "ios") {
        // SAFETY: fresh address space wherever the kernel puts it.
        return unsafe { reserve_anywhere_in(lowest, highest, len, step) };
    }
    Err(io::Error::other("no free address range below the limit"))
}

/// How many free-looking addresses [`reserve_in`] asks for on iOS before it lets the kernel
/// choose.
const FIXED_TRIES: usize = 32;

/// Reserves `len` bytes where the kernel chooses, aligned to `align` (a power of two), and keeps
/// the reservation only if it lies in `[lowest, highest]`.
///
/// On an iPhone the user address space ends at 512 GiB and large "anywhere" reservations all land
/// near `0x70_0000_0000`, which is inside every range the title's memory may be in except the
/// low 4 GiB one. This is the way out when the kernel will not give out the fixed addresses the
/// first-fit walk finds.
///
/// # Safety
/// A reservation is the caller's to release.
unsafe fn reserve_anywhere_in(
    lowest: usize,
    highest: usize,
    len: usize,
    align: usize,
) -> io::Result<*mut u8> {
    let out_of_range = || io::Error::other("no free address range below the limit");
    let padded = len.checked_add(align).ok_or_else(out_of_range)?;
    // SAFETY: fresh address space.
    let raw = unsafe { reserve(None, padded) }? as usize;
    let start = raw.next_multiple_of(align);
    let fits = start >= lowest && start.checked_add(len).is_some_and(|end| end - 1 <= highest);
    if !fits {
        // SAFETY: the reservation just made.
        unsafe { deallocate(raw as u64, padded as u64) };
        return Err(out_of_range());
    }
    // Give back the padding before and after the aligned range.
    let (head, tail) = (start - raw, raw + padded - (start + len));
    if head != 0 {
        // SAFETY: the head of the reservation just made.
        unsafe { deallocate(raw as u64, head as u64) };
    }
    if tail != 0 {
        // SAFETY: the tail of the reservation just made.
        unsafe { deallocate((start + len) as u64, tail as u64) };
    }
    Ok(start as *mut u8)
}

/// The lowest address at or above `lowest`, a multiple of `align`, where
/// `len` bytes lie free and end at or below `highest`.
fn free_gap(lowest: usize, highest: usize, len: usize, align: usize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    // Walk the mapped regions for the first gap that fits: the kernel's own
    // "anywhere" placement ignores the hint when the process is full of
    // libraries (a window brings Metal's) and lands above `highest`.
    let align = align.max(page_size()).checked_next_power_of_two()?;
    let up = |a: usize| a.checked_add(align - 1).map(|v| v & !(align - 1));
    let mut at = up(lowest);
    while let Some(start) = at {
        let end = start.checked_add(len).filter(|&e| e - 1 <= highest)?;
        match next_region(start) {
            Some(r) if r.base < end => at = r.base.checked_add(r.len).and_then(up),
            _ => return Some(start),
        }
    }
    None
}

/// The process's memory footprint in bytes (what the system charges it for).
pub fn footprint() -> usize {
    // `task_vm_info`: `phys_footprint` is the u64 at byte 144.
    vm_info_word(18)
}

/// The largest [`footprint`] the process has had since it started, in bytes: the kernel's own
/// lifetime maximum, not a sample.
pub fn footprint_peak() -> usize {
    // `task_vm_info`: `ledger_phys_footprint_peak` is the u64 at byte 168 (revision 3 on).
    vm_info_word(21)
}

/// The process's pages in physical memory now, in bytes: shared and clean ones too, unlike
/// [`footprint`].
pub fn resident() -> usize {
    // `task_vm_info`: `resident_size` is the u64 at byte 16.
    vm_info_word(2)
}

/// The bytes of the process the compressor holds (counted in [`footprint`]).
pub fn compressed() -> usize {
    // `task_vm_info`: `compressed` is the u64 at byte 120.
    vm_info_word(15)
}

/// What the process may still take before the system ends it for its memory, in bytes
/// (`os_proc_available_memory`). `None` where the system gives no such number (macOS).
pub fn available() -> Option<usize> {
    #[cfg(target_os = "ios")]
    {
        unsafe extern "C" {
            fn os_proc_available_memory() -> usize;
        }
        // SAFETY: takes nothing; iOS 13 and later.
        Some(unsafe { os_proc_available_memory() })
    }
    #[cfg(not(target_os = "ios"))]
    None
}

/// What the process has read from and written to storage, and how many page faults were served
/// from it, since it started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiskIo {
    pub bytes_read: u64,
    pub bytes_written: u64,
    /// Faults that had to read a page back from a file (or from swap, where there is one).
    pub pageins: u64,
}

/// The process's storage traffic so far (`proc_pid_rusage`), or `None` if the system refuses.
/// With file-backed pools this is what the backing costs: dirty pages written out, and pages
/// read back after the system dropped them.
pub fn disk_io() -> Option<DiskIo> {
    const RUSAGE_INFO_V2: i32 = 2;
    unsafe extern "C" {
        fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut u64) -> i32;
        fn getpid() -> i32;
    }
    // `rusage_info_v2`: a 16-byte UUID, then 64-bit fields; slots here are 8 bytes each from the
    // start. 6 pageins, 18 diskio_bytesread, 19 diskio_byteswritten. Room for later versions.
    let mut info = [0u64; 64];
    // SAFETY: a local buffer larger than the structure of this flavor.
    if unsafe { proc_pid_rusage(getpid(), RUSAGE_INFO_V2, info.as_mut_ptr()) } != 0 {
        return None;
    }
    Some(DiskIo {
        bytes_read: info[18],
        bytes_written: info[19],
        pageins: info[6],
    })
}

/// More of this task's `task_vm_info`, in bytes, from one query.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VmCounts {
    /// Anonymous pages in physical memory (`internal`): the title's and the host's written
    /// memory that the compressor does not hold.
    pub internal: usize,
    /// Memory tagged as graphics that counts in the footprint (`ledger_tag_graphics_footprint`).
    pub graphics: usize,
    /// Purgeable memory kept (`ledger_purgeable_nonvolatile`).
    pub purgeable: usize,
}

/// [`VmCounts`] now; all zeros if the kernel refuses or has no such words.
pub fn vm_counts() -> VmCounts {
    // `task_vm_info` in 8-byte words: 6 internal, 22 ledger_purgeable_nonvolatile,
    // 34 ledger_tag_graphics_footprint (revision 4 on).
    VmCounts {
        internal: vm_info_word(6),
        graphics: vm_info_word(34),
        purgeable: vm_info_word(22),
    }
}

/// The whole machine's memory (every process and the kernel), in bytes, and its paging since
/// boot, in pages (`host_statistics64`, `HOST_VM_INFO64`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostMemory {
    pub free: u64,
    pub active: u64,
    pub inactive: u64,
    /// Pages no one can page out or compress: kernel memory, and pages a driver (the GPU's
    /// among them) holds for its work.
    pub wired: u64,
    pub speculative: u64,
    /// Pages of files (page pools on a file are these), and anonymous pages.
    pub file_backed: u64,
    pub anonymous: u64,
    /// What the compressor's own pages take.
    pub compressor: u64,
    pub purgeable: u64,
    pub throttled: u64,
    pub pageins: u64,
    pub pageouts: u64,
    pub swapouts: u64,
}

/// `HOST_VM_INFO64_COUNT`: `vm_statistics64` in 32-bit words.
const HOST_VM_INFO64_WORDS: usize = 38;

/// [`HostMemory`] from the words of a `vm_statistics64` and the size of a page.
fn host_memory_of(words: &[u32; HOST_VM_INFO64_WORDS], page: u64) -> HostMemory {
    let count = |i: usize| u64::from(words[i]);
    let pages = |i: usize| count(i) * page;
    // A 64-bit counter at 32-bit word `i` (8-byte aligned in the structure).
    let wide = |i: usize| u64::from(words[i]) | (u64::from(words[i + 1]) << 32);
    HostMemory {
        free: pages(0),
        active: pages(1),
        inactive: pages(2),
        wired: pages(3),
        // Words 4..22: zero_fill_count, reactivations, pageins, pageouts, faults, cow_faults,
        // lookups, hits, purges (64 bits each).
        pageins: wide(8),
        pageouts: wide(10),
        purgeable: pages(22),
        speculative: pages(23),
        // Words 24..32: decompressions, compressions, swapins, swapouts.
        swapouts: wide(30),
        compressor: pages(32),
        throttled: pages(33),
        file_backed: pages(34),
        anonymous: pages(35),
    }
}

/// The machine's memory now ([`HostMemory`]), or `None` if the kernel refuses.
pub fn host_memory() -> Option<HostMemory> {
    const HOST_VM_INFO64: i32 = 4;
    unsafe extern "C" {
        fn mach_host_self() -> MachPort;
        fn host_statistics64(
            host: MachPort,
            flavor: i32,
            info: *mut u32,
            count: *mut u32,
        ) -> KernReturn;
    }
    // `mach_host_self` makes a send right each call: one for the process.
    static HOST: std::sync::OnceLock<MachPort> = std::sync::OnceLock::new();
    // SAFETY: a plain Mach trap with no preconditions.
    let host = *HOST.get_or_init(|| unsafe { mach_host_self() });
    let mut words = [0u32; HOST_VM_INFO64_WORDS];
    let mut count = HOST_VM_INFO64_WORDS as u32;
    // SAFETY: a buffer of `count` 32-bit words, the size of `vm_statistics64`.
    let kr = unsafe { host_statistics64(host, HOST_VM_INFO64, words.as_mut_ptr(), &mut count) };
    (kr == KERN_SUCCESS && count as usize == HOST_VM_INFO64_WORDS)
        .then(|| host_memory_of(&words, page_size() as u64))
}

/// The host heap (every malloc zone): blocks in use, the bytes in them, and the bytes the
/// allocator holds from the system for them. `None` where the system gives no such numbers.
pub fn heap() -> Option<(usize, usize, usize)> {
    #[repr(C)]
    #[derive(Default)]
    struct Statistics {
        blocks_in_use: u32,
        size_in_use: usize,
        max_size_in_use: usize,
        size_allocated: usize,
    }
    unsafe extern "C" {
        fn malloc_zone_statistics(zone: *mut std::ffi::c_void, stats: *mut Statistics);
    }
    let mut stats = Statistics::default();
    // SAFETY: a null zone asks for the sum over all zones; the structure is ours.
    unsafe { malloc_zone_statistics(std::ptr::null_mut(), &mut stats) };
    (stats.size_allocated != 0).then_some((stats.blocks_in_use as usize, stats.size_in_use, stats.size_allocated))
}

/// Asks every malloc zone to give the free memory it holds back to the system; returns the bytes it says it
/// gave. For a memory warning.
pub fn heap_relief() -> usize {
    unsafe extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
    }
    // SAFETY: a null zone is every zone, a goal of 0 is as much as possible.
    unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) }
}

/// Asks the system to move the pages of `[addr, addr + len)` out of physical memory now (a file mapping's dirty
/// pages go to the file, anonymous ones to the compressor). `false` if it refuses. For a memory warning: the
/// pages are read back, slowly, when next touched.
///
/// # Safety
/// The range must be mapped.
pub unsafe fn page_out(addr: usize, len: usize) -> bool {
    const MADV_PAGEOUT: i32 = 10;
    // SAFETY: advice about the caller's own mapping; no content changes.
    unsafe { madvise(addr as *mut _, len, MADV_PAGEOUT) == 0 }
}

const MINCORE_INCORE: u8 = 0x1;
const MINCORE_PAGED_OUT: u8 = 0x20;
/// `madvise`: zero the pages, giving up what backs them where the system can (XNU 10002 on).
const MADV_ZERO: i32 = 11;
/// `msync`'s flag that drops the pages of the range, leaving it mapped (`<sys/mman.h>`).
const MS_KILLPAGES: i32 = 0x4;
/// `madvise`: the pages' bytes may go; pages in memory leave the footprint at once.
const MADV_FREE_REUSABLE: i32 = 7;
/// `mincore`: the page was written since it was last clean (through this mapping, or another).
const MINCORE_MODIFIED: u8 = 0x4;
const MINCORE_MODIFIED_OTHER: u8 = 0x10;

/// `fcntl`: gives a range of a file back to the file system; it then reads as zeros (APFS).
const F_PUNCHHOLE: i32 = 99;
const MS_SYNC: i32 = 0x10;

/// `fpunchhole_t`.
#[repr(C)]
struct PunchHole {
    flags: u32,
    reserved: u32,
    offset: i64,
    length: i64,
}

unsafe extern "C" {
    fn mincore(addr: *const std::ffi::c_void, len: usize, vec: *mut u8) -> i32;
    fn madvise(addr: *mut std::ffi::c_void, len: usize, advice: i32) -> i32;
    fn msync(addr: *mut std::ffi::c_void, len: usize, flags: i32) -> i32;
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
}

/// Pages asked about in one `mincore` call (256 MiB of 16 KiB pages).
const MINCORE_PAGES: usize = 16 << 10;

/// Calls `each(index of the page in the range, its mincore byte)` for every page of the
/// page-aligned range; `false` if the system refused part of it.
fn for_each_page(start: usize, len: usize, mut each: impl FnMut(usize, u8)) -> bool {
    let page = page_size();
    let pages = len / page;
    let mut vec = vec![0u8; pages.min(MINCORE_PAGES)];
    let mut done = 0;
    while done < pages {
        let n = (pages - done).min(MINCORE_PAGES);
        // SAFETY: `vec` has a byte for each of the `n` pages asked about.
        if unsafe { mincore((start + done * page) as *const _, n * page, vec.as_mut_ptr()) } != 0 {
            return false;
        }
        for (i, &b) in vec[..n].iter().enumerate() {
            each(done + i, b);
        }
        done += n;
    }
    true
}

/// [`page_states`]: the page is in physical memory.
pub const PAGE_IN_MEMORY: u8 = MINCORE_INCORE;
/// [`page_states`]: the page was used, through this mapping or another, since the system last
/// looked for pages to take (`MINCORE_REFERENCED`, `MINCORE_REFERENCED_OTHER`).
pub const PAGE_USED: u8 = 0x2 | 0x8;

/// `mincore`'s byte for each page from the one at `start` (page aligned) on: [`PAGE_IN_MEMORY`],
/// [`PAGE_USED`]. Nothing is brought in. `false` if the system refused.
pub fn page_states(start: usize, out: &mut [u8]) -> bool {
    // SAFETY: `out` has a byte for each page asked about; the kernel checks the range.
    unsafe { mincore(start as *const _, out.len() * page_size(), out.as_mut_ptr()) == 0 }
}

/// Reads the byte at `at` as the kernel does for a system call: the page comes into memory (from
/// its file, if that holds it), and an address nothing is mapped at gives `false`, not a fault.
pub fn read_in(at: usize) -> bool {
    unsafe extern "C" {
        fn mach_vm_read_overwrite(task: MachPort, address: u64, size: u64, data: u64, got: *mut u64) -> KernReturn;
    }
    let (mut byte, mut got) = (0u8, 0u64);
    // SAFETY: one byte is written to a local; the kernel checks the source.
    unsafe { mach_vm_read_overwrite(task(), at as u64, 1, &raw mut byte as u64, &mut got) == KERN_SUCCESS && got == 1 }
}

/// Calls `each(start, len)` for every run of pages of `[addr, addr + len)` that are in physical memory
/// now, in address order: what a diagnostic can read without bringing anything in from a file or the
/// compressor. `false` if the system refused part of the range (nothing is mapped there).
pub fn resident_runs(addr: usize, len: usize, mut each: impl FnMut(usize, usize)) -> bool {
    let page = page_size();
    let (start, end) = (addr / page * page, (addr + len).next_multiple_of(page));
    let mut run: Option<(usize, usize)> = None;
    let ok = for_each_page(start, end - start, |i, b| {
        let at = start + i * page;
        if b & MINCORE_INCORE != 0 {
            run = match run {
                Some((from, n)) if from + n == at => Some((from, n + page)),
                Some((from, n)) => {
                    each(from, n);
                    Some((at, page))
                }
                None => Some((at, page)),
            };
        }
    });
    if let Some((from, n)) = run {
        each(from, n);
    }
    ok
}

/// How much of a mapped range has been written to and not given back, in bytes: pages in
/// physical memory, and pages the compressor (or, for a file mapping, the file) holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Touched {
    pub resident: usize,
    pub paged_out: usize,
}

/// [`Touched`] of `[addr, addr + len)`, which must be mapped; `None` if the system refuses.
/// Costs a table lookup per page: for diagnostics every few seconds, not for a hot path.
pub fn touched(addr: usize, len: usize) -> Option<Touched> {
    let page = page_size();
    let (start, end) = (addr / page * page, (addr + len).next_multiple_of(page));
    let mut t = Touched::default();
    for_each_page(start, end - start, |_, b| {
        if b & MINCORE_INCORE != 0 {
            t.resident += page;
        } else if b & MINCORE_PAGED_OUT != 0 {
            t.paged_out += page;
        }
    })
    .then_some(t)
}

/// How [`zero_range`] makes pool pages read as zeros (`BAREMETAL_DECOMMIT_ZERO`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZeroMethod {
    /// `madvise(MADV_ZERO)`: the system drops what backs the pages; nothing is written.
    Drop,
    /// Pages never written are left alone (they are zero); the others are written.
    SkipUntouched,
    /// Every byte is written: every page of the range ends up in the footprint.
    Write,
}

impl ZeroMethod {
    pub fn name(self) -> &'static str {
        match self {
            ZeroMethod::Drop => "drop",
            ZeroMethod::SkipUntouched => "skip",
            ZeroMethod::Write => "write",
        }
    }

    /// The method for the switch's value `raw`, given what the host can do (`probed`): unset or
    /// `auto` is the best the host can do, a named method is that one if the host can do it
    /// and the next best otherwise.
    pub fn of(raw: Option<&str>, probed: ZeroMethod) -> ZeroMethod {
        let rank = |m: ZeroMethod| match m {
            ZeroMethod::Drop => 0,
            ZeroMethod::SkipUntouched => 1,
            ZeroMethod::Write => 2,
        };
        let asked = match raw.map(str::trim) {
            Some("write") => ZeroMethod::Write,
            Some("skip") => ZeroMethod::SkipUntouched,
            _ => ZeroMethod::Drop,
        };
        if rank(asked) >= rank(probed) { asked } else { probed }
    }

    /// The method in use: the switch, limited to what a probe on a small pool showed to work
    /// here. `MADV_ZERO` is used only if it returned success, the page then read as zeros and
    /// its neighbour kept its bytes; skipping untouched pages only if `mincore` told a written
    /// page from one never written.
    pub fn configured() -> ZeroMethod {
        static METHOD: std::sync::OnceLock<ZeroMethod> = std::sync::OnceLock::new();
        *METHOD.get_or_init(|| {
            let raw = baremetal_core::switches::DECOMMIT_ZERO.var().ok();
            ZeroMethod::of(raw.as_deref(), probe_zero())
        })
    }
}

/// What this host can do to zero pool pages, tried on a pool of four pages.
fn probe_zero() -> ZeroMethod {
    let page = page_size();
    let Ok(pool) = PagePool::new(4 * page) else {
        return ZeroMethod::Write;
    };
    let Some(base) = pool.base() else {
        return ZeroMethod::Write;
    };
    // SAFETY: the pool's own mapping of four pages, read-write, ours alone.
    unsafe {
        std::ptr::write_bytes(base, 0x5a, page);
        std::ptr::write_bytes(base.add(page), 0xa5, page);
        let mut vec = [0u8; 4];
        let present = |b: u8| b & (MINCORE_INCORE | MINCORE_PAGED_OUT) != 0;
        let told = mincore(base.cast(), 4 * page, vec.as_mut_ptr()) == 0
            && present(vec[0])
            && present(vec[1])
            && !present(vec[2])
            && !present(vec[3]);
        let all = |at: *const u8, byte: u8| std::slice::from_raw_parts(at, page).iter().all(|&b| b == byte);
        let dropped = madvise(base.add(page).cast(), page, MADV_ZERO) == 0
            && all(base.add(page), 0)
            && all(base, 0x5a);
        if dropped {
            ZeroMethod::Drop
        } else if told {
            ZeroMethod::SkipUntouched
        } else {
            ZeroMethod::Write
        }
    }
}

/// What [`zero_range`] did, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Zeroed {
    /// Given to the system to zero and take back.
    pub dropped: usize,
    /// Never written, so left alone.
    pub untouched: usize,
    /// Zeroed by writing.
    pub written: usize,
}

/// Makes `[addr, addr + len)` of a pool's mapping read as zeros, giving the memory back to the
/// system where [`ZeroMethod::configured`] can. Writing zeros (what this replaces) puts every
/// page of the range in the process's footprint, also pages never used, and keeps it there.
///
/// # Safety
/// The range must be mapped read-write and the caller's to overwrite.
pub unsafe fn zero_range(addr: *mut u8, len: usize) -> Zeroed {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    /// The first drops are read back: a system that says it zeroed and did not is not believed again.
    static CHECKED: AtomicU32 = AtomicU32::new(0);
    static DISTRUSTED: AtomicBool = AtomicBool::new(false);
    let method = match ZeroMethod::configured() {
        ZeroMethod::Drop if DISTRUSTED.load(Ordering::Relaxed) => ZeroMethod::SkipUntouched,
        method => method,
    };
    // SAFETY: forwarded.
    let z = unsafe { zero_range_with(addr, len, method) };
    if z.dropped != 0 && CHECKED.fetch_add(1, Ordering::Relaxed) < 32 {
        // SAFETY: the caller's range, readable.
        let zero = unsafe { std::slice::from_raw_parts(addr, len) }.iter().all(|&b| b == 0);
        if !zero {
            DISTRUSTED.store(true, Ordering::Relaxed);
            ZERO_DROP_FAILED.store(true, Ordering::Relaxed);
            // SAFETY: the caller's range, writable.
            unsafe { std::ptr::write_bytes(addr, 0, len) };
            return Zeroed { written: len, ..Zeroed::default() };
        }
    }
    z
}

static ZERO_DROP_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a range the system said it had zeroed ([`ZeroMethod::Drop`]) was found not to be: from then on
/// pages are written. A host that reports this needs `BAREMETAL_DECOMMIT_ZERO=skip`.
pub fn zero_drop_failed() -> bool {
    ZERO_DROP_FAILED.load(std::sync::atomic::Ordering::Relaxed)
}

unsafe fn zero_range_with(addr: *mut u8, len: usize, method: ZeroMethod) -> Zeroed {
    let page = page_size();
    let (start, end) = (addr as usize, addr as usize + len);
    let mut z = Zeroed::default();
    let write = |from: usize, to: usize, z: &mut Zeroed| {
        // SAFETY: inside the caller's range.
        unsafe { std::ptr::write_bytes(from as *mut u8, 0, to - from) };
        z.written += to - from;
    };
    if method == ZeroMethod::Write {
        write(start, end, &mut z);
        return z;
    }
    // Whole pages inside the range can be dropped; the parts of pages at its ends cannot.
    let (inner, inner_end) = (start.next_multiple_of(page).min(end), (end / page * page).max(start));
    let mut drop_from = None;
    if method == ZeroMethod::Drop && inner < inner_end {
        // SAFETY: whole pages of the caller's range.
        if unsafe { madvise(inner as *mut _, inner_end - inner, MADV_ZERO) } == 0 {
            z.dropped += inner_end - inner;
            drop_from = Some((inner, inner_end));
        }
    }
    // The rest: written, unless the page was never written to.
    let (cover, cover_end) = (start / page * page, end.next_multiple_of(page));
    let mut pieces = Vec::new();
    let told = for_each_page(cover, cover_end - cover, |i, b| {
        let (from, to) = ((cover + i * page).max(start), (cover + (i + 1) * page).min(end));
        if drop_from.is_some_and(|(a, b)| from >= a && to <= b) {
            return;
        }
        pieces.push((from, to, b & (MINCORE_INCORE | MINCORE_PAGED_OUT) != 0));
    });
    if !told {
        // No answer about the pages: write whatever was not dropped.
        match drop_from {
            Some((a, b)) => {
                write(start, a, &mut z);
                write(b, end, &mut z);
            }
            None => write(start, end, &mut z),
        }
        return z;
    }
    for (from, to, present) in pieces {
        if present {
            write(from, to, &mut z);
        } else {
            z.untouched += to - from;
        }
    }
    z
}

/// Tries [`PagePool::give_back`] on a small file-backed pool made in `dir`: pages written, and pages
/// the file already holds that were written again, must be gone from memory afterwards, read as
/// zeros, and leave their neighbours alone. `Ok` says what was seen, `Err` what was seen instead.
pub fn try_give_back(dir: &std::path::Path) -> Result<String, String> {
    let page = KERNEL_PAGE;
    let pool = PagePool::new_file_backed(8 * page, dir).map_err(|e| e.to_string())?;
    let base = pool.mapping.base;
    let all = |i: usize, byte: u8| {
        // SAFETY: a page of the pool's own mapping, read-write, ours alone.
        unsafe { std::slice::from_raw_parts((base + i * page) as *const u8, page) }.iter().all(|&b| b == byte)
    };
    // SAFETY: the pool's own mapping of eight pages, read-write, ours alone.
    unsafe {
        std::ptr::write_bytes(base as *mut u8, 0x5a, 8 * page);
        // The last four reach the file, then change in memory.
        if msync((base + 4 * page) as *mut _, 4 * page, MS_SYNC) != 0 {
            return Err(format!("msync: {}", io::Error::last_os_error()));
        }
        std::ptr::write_bytes((base + 4 * page) as *mut u8, 0xa5, 4 * page);
    }
    for first in [1, 5] {
        pool.give_back(first * page, 2 * page).map_err(|e| format!("the hole: {e}"))?;
    }
    let mut vec = [0u8; 8];
    // SAFETY: a byte for each of the eight pages.
    let told = unsafe { mincore(base as *const _, 8 * page, vec.as_mut_ptr()) } == 0;
    let given = [1, 2, 5, 6];
    let in_memory = given.iter().filter(|&&i| vec[i] & MINCORE_INCORE != 0).count();
    if !given.iter().all(|&i| all(i, 0)) {
        return Err("pages given back do not read as zeros".into());
    }
    if !(all(0, 0x5a) && all(3, 0x5a) && all(4, 0xa5) && all(7, 0xa5)) {
        return Err("pages beside the ones given back lost their bytes".into());
    }
    if !told {
        return Err("the system does not say which pages are in memory".into());
    }
    if in_memory != 0 {
        return Err(format!("{in_memory} of 4 pages given back read as zeros but stayed in memory"));
    }
    Ok("pages given back leave memory and read as zeros, their neighbours keep their bytes".into())
}

/// How [`PagePool::give_back`] gives an anonymous pool's pages back, as [`try_give_back_anon`]
/// found works here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnonGiveBack {
    /// `msync(MS_KILLPAGES)`: compressed copies leave the footprint at once; pages in memory
    /// become clean, and the system takes them first, without compressing them, when it needs
    /// memory (they count in the footprint till then).
    Kill,
    /// That, then `madvise(MADV_FREE_REUSABLE)`: pages in memory leave the footprint at once too.
    KillReusable,
}

/// Gives `[addr, addr + len)`, whole pages of an anonymous pool's mapping, back.
///
/// # Safety
/// The range must be mapped; its bytes become its old ones or zeros.
unsafe fn give_back_anon(addr: usize, len: usize, reusable: bool) -> io::Result<()> {
    // SAFETY: the caller's range; only its bytes are at stake.
    if unsafe { msync(addr as *mut _, len, MS_KILLPAGES) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: as above.
    if reusable && unsafe { madvise(addr as *mut _, len, MADV_FREE_REUSABLE) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// [`try_give_back`] for an anonymous pool (`BAREMETAL_POOL_BACKING=file-below:<MiB>` makes the
/// title's stream pool one). The kernel drops the pages of a memory entry several mappings share
/// (`msync(MS_KILLPAGES)`: a named entry's object is never copied, which it asks), but a page
/// still in memory it only marks clean: the page keeps its bytes, and its place in the footprint,
/// until the system takes it. So pages given back read as their old bytes or as zeros; build
/// 2329's probe asked for zeros and failed. Tried on a pool of 256 pages, mapped a second time as
/// the title maps a pool's pages again, all written, 128 given back:
/// - their neighbours keep their bytes and stay modified, through both mappings;
/// - the pages given back hold their bytes or zeros, the same through both mappings, and most are
///   clean (else the kernel did not drop them);
/// - written again, they are all modified again (new bytes are never dropped as a clean page's);
/// - `madvise(MADV_FREE_REUSABLE)` after the kill is used too if it takes at least three
///   quarters of them out of the footprint at once.
///
/// The line also says what a kill does to pages the compressor holds, where the system
/// compresses on asking ([`compressed_given_back`]).
pub fn try_give_back_anon() -> Result<(String, AnonGiveBack), String> {
    const PAGES: usize = 256;
    let pool = PagePool::new_anonymous(PAGES * KERNEL_PAGE).map_err(|e| format!("no pool: {e}"))?;
    // SAFETY: a second mapping of the pool's whole entry, unmapped below.
    let view = unsafe { pool.map(0, PAGES * KERNEL_PAGE, None, Protect::READ_WRITE) }
        .map_err(|e| format!("a second mapping: {e}"))? as usize;
    let result = probe_give_back_anon(pool.mapping.base, view);
    // SAFETY: the second mapping made above.
    unsafe { unmap(view as *mut u8, PAGES * KERNEL_PAGE) }.ok();
    result.map(|(text, way)| (format!("{text}{}", compressed_given_back()), way))
}

/// [`try_give_back_anon`]'s looks at a pool of 256 pages mapped at `own` and `view`.
fn probe_give_back_anon(own: usize, view: usize) -> Result<(String, AnonGiveBack), String> {
    let page = KERNEL_PAGE;
    let given = || 64..192;
    let beside = || (0..64).chain(192..256);
    let at = |base: usize, i: usize| base + i * page;
    // SAFETY: a page of the probe's pool, through one of its two read-write mappings.
    let bytes = |base: usize, i: usize| unsafe { std::slice::from_raw_parts(at(base, i) as *const u8, page) };
    let modified = |base: usize, i: usize| {
        let mut b = 0u8;
        // SAFETY: one mapped page, one byte out.
        (unsafe { mincore(at(base, i) as *const _, page, &mut b) } == 0) && b & (MINCORE_MODIFIED | MINCORE_MODIFIED_OTHER) != 0
    };
    let name = |base: usize| if base == own { "the pool's own mapping" } else { "the second mapping" };
    let kib = |d: i64| d >> 10;
    // SAFETY: the pool's own mapping, all 256 pages.
    unsafe { std::ptr::write_bytes(own as *mut u8, 0x5a, 256 * page) };
    let before = footprint() as i64;
    // SAFETY: pages 64..192 of the pool's own mapping.
    unsafe { give_back_anon(at(own, 64), 128 * page, false) }.map_err(|e| format!("msync(MS_KILLPAGES) failed: {e}"))?;
    let killed = footprint() as i64;
    let dirty = given().filter(|&i| modified(own, i)).count();
    // SAFETY: as the kill.
    let reusable = unsafe { madvise(at(own, 64) as *mut _, 128 * page, MADV_FREE_REUSABLE) } == 0;
    let freed = footprint() as i64;
    // Only now are the pages read: one the system took comes back as zeros, into the footprint.
    for base in [own, view] {
        for i in beside() {
            let b = bytes(base, i);
            if let Some(o) = b.iter().position(|&x| x != 0x5a) {
                return Err(format!("a page beside those given back lost its bytes: {}, page {i} byte {o} holds {:#04x}", name(base), b[o]));
            }
            if !modified(base, i) {
                return Err(format!("a page beside those given back became clean: {}, page {i}", name(base)));
            }
        }
        for i in given() {
            let b = bytes(base, i);
            if !(b.iter().all(|&x| x == 0x5a) || b.iter().all(|&x| x == 0)) {
                let o = b.iter().position(|&x| x != b[0]).unwrap_or(0);
                return Err(format!("a page given back holds neither its bytes nor zeros: {}, page {i} byte {o} holds {:#04x}", name(base), b[o]));
            }
            if b[0] != bytes(own, i)[0] {
                return Err(format!("page {i} given back reads {:#04x} through the second mapping, {:#04x} through the pool's own", b[0], bytes(own, i)[0]));
            }
        }
    }
    let zeros = given().filter(|&i| bytes(own, i)[0] == 0).count();
    if dirty > 32 && zeros < 96 {
        return Err(format!(
            "msync(MS_KILLPAGES) left the pages as they were: {dirty} of 128 still modified, {zeros} read zeros, footprint down {} KiB",
            kib(before - killed)
        ));
    }
    let read = footprint() as i64;
    // SAFETY: pages 64..192, through the second mapping.
    unsafe { std::ptr::write_bytes(at(view, 64) as *mut u8, 0x77, 128 * page) };
    let written = footprint() as i64;
    let again = given().filter(|&i| modified(own, i) && bytes(own, i).iter().all(|&x| x == 0x77)).count();
    if again < 128 {
        return Err(format!(
            "pages written after they were given back: {again} of 128 are modified with their new bytes (the system could drop the others)"
        ));
    }
    let way = if reusable && freed <= killed - (96 * page) as i64 { AnonGiveBack::KillReusable } else { AnonGiveBack::Kill };
    let reusable = if reusable { format!("down {} KiB more", kib(killed - freed)) } else { "refused".into() };
    Ok((
        format!(
            "MS_KILLPAGES{}: 128 pages given back, {} clean, {zeros} read zeros, the others their bytes; footprint down {} KiB, MADV_FREE_REUSABLE {reusable}; written again, all modified, footprint up {} KiB; their neighbours keep their bytes",
            if way == AnonGiveBack::KillReusable { " and MADV_FREE_REUSABLE" } else { "" },
            128 - dirty,
            kib(before - killed),
            kib(written - read),
        ),
        way,
    ))
}

/// For [`try_give_back_anon`]'s line: a pool of 64 pages written, compressed ([`page_out`]), half of
/// it given back; how far the footprint comes down. Build 1797686752's creep line had 2,168 MiB of
/// the stream pool compressed. Not a condition: the system may not compress on asking.
fn compressed_given_back() -> String {
    let page = KERNEL_PAGE;
    let Ok(pool) = PagePool::new_anonymous(64 * page) else {
        return String::new();
    };
    let base = pool.mapping.base;
    // SAFETY: the pool's own mapping.
    unsafe { std::ptr::write_bytes(base as *mut u8, 0x5a, 64 * page) };
    // SAFETY: as above.
    if !unsafe { page_out(base, 64 * page) } {
        return "; compressed pages: not tried (no page-out on asking)".into();
    }
    // The compressor takes them a little later.
    let mut out = 0;
    for _ in 0..25 {
        out = touched(base, 64 * page).map_or(0, |t| t.paged_out / page);
        if out >= 32 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let before = footprint() as i64;
    // SAFETY: half of the pool's own mapping.
    let given = unsafe { give_back_anon(base, 32 * page, false) };
    let after = footprint() as i64;
    match given {
        Ok(()) => format!(
            "; compressed pages: {out} of 64 compressed, 32 given back: footprint down {} KiB of {} KiB",
            (before - after) >> 10,
            (32 * page) >> 10
        ),
        Err(e) => format!("; compressed pages: {out} of 64 compressed, giving 32 back failed: {e}"),
    }
}

/// [`try_give_back_anon`], once.
fn anon_give_back() -> &'static Result<(String, AnonGiveBack), String> {
    static FOUND: std::sync::OnceLock<Result<(String, AnonGiveBack), String>> = std::sync::OnceLock::new();
    FOUND.get_or_init(try_give_back_anon)
}

/// Whether an anonymous pool can give pages back here ([`try_give_back_anon`], once), and what
/// the probe saw.
pub fn give_back_works_anon() -> Result<String, String> {
    anon_give_back().as_ref().map(|(text, _)| text.clone()).map_err(Clone::clone)
}

/// Whether [`PagePool::give_back`] does what it is for on this system ([`try_give_back`] in the
/// temporary folder, once).
pub fn give_back_works() -> Result<String, String> {
    static WORKS: std::sync::OnceLock<Result<String, String>> = std::sync::OnceLock::new();
    WORKS.get_or_init(|| try_give_back(&std::env::temp_dir())).clone()
}

/// The u64 at word `i` of this task's `task_vm_info`, 0 if the kernel's has no such word.
fn vm_info_word(i: usize) -> usize {
    const TASK_VM_INFO: i32 = 22;
    unsafe extern "C" {
        fn task_info(task: MachPort, flavor: i32, info: *mut u64, count: *mut u32) -> KernReturn;
    }
    let mut info = [0u64; 64];
    let mut count = 128u32;
    // SAFETY: a buffer of `count` 32-bit words.
    let kr = unsafe { task_info(task(), TASK_VM_INFO, info.as_mut_ptr(), &mut count) };
    if kr == KERN_SUCCESS && count as usize >= 2 * (i + 1) {
        info[i] as usize
    } else {
        0
    }
}

/// The first mapped region that ends above `addr`: the one containing it, or
/// the next one up. `None` if nothing is mapped from there on.
pub fn next_region(addr: usize) -> Option<Region> {
    let mut at = addr as u64;
    let mut size = 0u64;
    let mut info = RegionBasicInfo64::default();
    let mut count = VM_REGION_BASIC_INFO_COUNT_64;
    let mut object = 0;
    // SAFETY: out-pointers to locals of the sizes the flavour documents.
    let kr = unsafe {
        mach_vm_region(
            task(),
            &mut at,
            &mut size,
            VM_REGION_BASIC_INFO_64,
            &mut info,
            &mut count,
            &mut object,
        )
    };
    (kr == KERN_SUCCESS).then_some(Region {
        base: at as usize,
        len: size as usize,
        protect: Protect(info.protection as u32),
    })
}

/// A pool of pages that can be mapped, at once, at many addresses. One
/// Mach memory entry stands behind it, so writes through any mapping are
/// seen through all, and `mach_vm_protect` over a range spanning many
/// mappings is one call.
///
/// Every pool also has one mapping of the whole of it, read-write, at
/// [`base`](PagePool::base): never moved, protected or unmapped while the
/// pool lives, so a GPU backend can wrap it once (`newBufferWithBytesNoCopy`).
/// Other mappings come and go at the caller's addresses.
#[derive(Debug)]
pub struct PagePool {
    mapping: PoolMapping<MachCleanup>,
    /// What its pages are: not always what was asked for ([`PagePool::new`]).
    backing: PoolBacking,
    /// A file-backed pool's file, kept for [`PagePool::give_back`].
    file: Option<std::fs::File>,
    /// Present instead of `file` for the optional split stream pool.
    split: Option<Box<split_pool::Parts>>,
}

/// The first reason a file-backed pool could not be made, and how many pools fell back to
/// anonymous memory because of it.
static FILE_POOL_FAILED: std::sync::Mutex<Option<(String, u64)>> = std::sync::Mutex::new(None);

/// The `BAREMETAL_POOL_BACKING` value this build did not understand, and why: its pools are
/// files instead ([`PoolBacking::for_pool`]). `None`: understood.
pub fn backing_not_understood() -> Option<String> {
    NOT_UNDERSTOOD.get().cloned()
}

static NOT_UNDERSTOOD: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Why file-backed pools are anonymous after all, and how many are: `None` when every pool is
/// what `BAREMETAL_POOL_BACKING` asked for.
pub fn file_pool_failure() -> Option<(String, u64)> {
    FILE_POOL_FAILED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

#[derive(Debug)]
struct PoolMapping<C: PoolCleanup> {
    entry: MachPort,
    len: usize,
    base: usize,
    cleanup: C,
}

trait PoolCleanup {
    fn unmap(&self, base: usize, len: usize);
    fn release_entry(&self, entry: MachPort);
}

#[derive(Debug)]
struct MachCleanup;

impl PoolCleanup for MachCleanup {
    fn unmap(&self, base: usize, len: usize) {
        // SAFETY: PoolMapping owns the mapping until drop.
        unsafe { deallocate(base as u64, len as u64) };
    }

    fn release_entry(&self, entry: MachPort) {
        // SAFETY: this is the send right acquired for the pool.
        unsafe { mach_port_deallocate(task(), entry) };
    }
}

impl<C: PoolCleanup> PoolMapping<C> {
    fn new(
        entry: MachPort,
        len: usize,
        cleanup: C,
        map: impl FnOnce(MachPort, usize) -> io::Result<*mut u8>,
    ) -> io::Result<Self> {
        let base = map(entry, len).inspect_err(|_| cleanup.release_entry(entry))?;
        Ok(Self {
            entry,
            len,
            base: base as usize,
            cleanup,
        })
    }
}

impl<C: PoolCleanup> Drop for PoolMapping<C> {
    fn drop(&mut self) {
        self.cleanup.unmap(self.base, self.len);
        self.cleanup.release_entry(self.entry);
    }
}

// SAFETY: a Mach port name is a process-wide integer.
unsafe impl Send for PagePool {}
// SAFETY: as above; the API takes `&self` only.
unsafe impl Sync for PagePool {}

/// The kernel's page size (16 KiB): pools and their bases are a multiple of it.
const KERNEL_PAGE: usize = 0x4000;

/// What the pages of a pool are (`BAREMETAL_POOL_BACKING`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoolBacking {
    /// Anonymous memory: every page written counts in the process's footprint, and under
    /// pressure goes to the compressor (there is no swap on a phone).
    Anonymous,
    /// An unlinked file in the temporary folder, with holes: its pages are the file's cache, not
    /// counted in the footprint; under pressure the system writes dirty ones to the file and
    /// drops them, and a later touch reads them back.
    File,
}

impl PoolBacking {
    /// From the switch's value, the sizes in bytes of the pools that are file-backed, from and
    /// below (`len` file-backed where `from <= len < below`):
    /// - `file` is every pool;
    /// - `file:<MiB>` the pools of at least that many MiB (the large ones, while the small or busy
    ///   ones stay anonymous and are never read back from storage);
    /// - `file-below:<MiB>` the pools smaller than that, the larger ones anonymous: the title's
    ///   stream pool (3,977 MiB, the only one of 2 GiB and more) out of the file, where its pages
    ///   were wired for the GPU, written by dstorage and read by the scanner at once and all of
    ///   them waited on the file (launch 1797684391, a heap set's commit in the kernel);
    /// - unset, empty or `anon` is none (`None`).
    ///
    /// A `,clean` after the value is [`pools_cleaned`]'s, not the backing's.
    fn file_from(raw: Option<&str>) -> io::Result<Option<(usize, usize)>> {
        let bad = |v: &str| io::Error::other(format!("BAREMETAL_POOL_BACKING={v}: anon, file, file:<MiB> or file-below:<MiB>, each with ,clean or not"));
        let mib = |v: &str| v.trim().parse::<usize>().map(|m| m.saturating_mul(1 << 20));
        match raw.map(|v| clean_suffix(v).0) {
            None | Some("" | "anon") => Ok(None),
            Some("file") => Ok(Some((0, usize::MAX))),
            Some(v) => {
                if let Some(below) = v.strip_prefix("file-below:") {
                    return mib(below).map(|b| Some((0, b))).map_err(|_| bad(v));
                }
                match v.strip_prefix("file:").map(mib) {
                    Some(Ok(from)) => Ok(Some((from, usize::MAX))),
                    _ => Err(bad(v)),
                }
            }
        }
    }

    /// The sizes of the pools that are file-backed (`None`: none). A value this build does not
    /// understand (an environment newer than the build) is `file`, every pool as a file, which
    /// every phone build since 10 Dec has run with; [`backing_not_understood`] says what it was,
    /// for the system layer's log. Not an error: a pool that cannot be made ends the title.
    fn configured_from() -> io::Result<Option<(usize, usize)>> {
        static CHOICE: std::sync::OnceLock<Option<(usize, usize)>> = std::sync::OnceLock::new();
        Ok(*CHOICE.get_or_init(|| {
            let raw = baremetal_core::switches::POOL_BACKING.var().ok();
            let (rule, not_understood) = PoolBacking::rule_or_file(raw.as_deref());
            if let Some(why) = not_understood {
                let _ = NOT_UNDERSTOOD.set(why);
            }
            rule
        }))
    }

    /// [`Self::file_from`], or for a value it does not understand `file` (every pool), and why.
    fn rule_or_file(raw: Option<&str>) -> (Option<(usize, usize)>, Option<String>) {
        match PoolBacking::file_from(raw) {
            Ok(rule) => (rule, None),
            Err(e) => (Some((0, usize::MAX)), Some(e.to_string())),
        }
    }

    /// What pools are made of when the switch names a backing for all of them or for the large
    /// ones: [`PoolBacking::File`] if any pool can be file-backed.
    pub fn configured() -> io::Result<PoolBacking> {
        Ok(match PoolBacking::configured_from()? {
            Some(_) => PoolBacking::File,
            None => PoolBacking::Anonymous,
        })
    }

    /// What a new pool of `len` bytes is made of.
    pub fn for_pool(len: usize) -> io::Result<PoolBacking> {
        Ok(PoolBacking::of(PoolBacking::configured_from()?, len))
    }

    /// What a pool of `len` bytes is made of under rule `rule` ([`Self::file_from`]).
    fn of(rule: Option<(usize, usize)>, len: usize) -> PoolBacking {
        match rule {
            Some((from, below)) if len >= from && len < below => PoolBacking::File,
            _ => PoolBacking::Anonymous,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            PoolBacking::Anonymous => "anon",
            PoolBacking::File => "file",
        }
    }
}

/// `value` without a trailing `,clean`, and whether it had one.
fn clean_suffix(value: &str) -> (&str, bool) {
    let v = value.trim();
    match v.rsplit_once(',') {
        Some((rest, tail)) if tail.trim() == "clean" => (rest.trim(), true),
        _ => (v, false),
    }
}

/// `BAREMETAL_POOL_BACKING=<backing>,clean`: the GPU side flushes the pages of a file-backed pool
/// that its buffers no longer hold, in the background ([`flush_async`]), so that the system finds
/// them clean when it wants their memory, instead of writing them out first while a thread waits.
pub fn pools_cleaned() -> bool {
    static CLEAN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CLEAN.get_or_init(|| baremetal_core::switches::POOL_BACKING.var().ok().is_some_and(|v| clean_suffix(&v).1))
}

/// Asks the system to write the dirty pages of `[addr, addr + len)` (whole 16 KiB pages around it)
/// to their file, without waiting (`msync(MS_ASYNC)`). Pages of anonymous memory have no file:
/// nothing is written for them.
///
/// # Safety
/// The range must be mapped (a pool's own mapping); its contents are not changed.
pub unsafe fn flush_async(addr: *mut u8, len: usize) -> io::Result<()> {
    const MS_ASYNC: i32 = 0x1;
    let from = addr as usize & !(KERNEL_PAGE - 1);
    let to = (addr as usize).saturating_add(len).next_multiple_of(KERNEL_PAGE);
    // SAFETY: the caller's mapped range, widened to whole kernel pages of it.
    if to > from && unsafe { msync(from as *mut _, to - from, MS_ASYNC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

impl PagePool {
    /// A pool of `len` bytes (rounded up to 16 KiB), zero filled, committed
    /// as it is first touched. Its pages are what `BAREMETAL_POOL_BACKING` says.
    pub fn new(len: usize) -> io::Result<PagePool> {
        let kind = PoolBacking::for_pool(len)?;
        if kind == PoolBacking::File && let Some(pool) = split_pool::try_pool(len) {
            return Ok(pool);
        }
        match kind {
            PoolBacking::Anonymous => PagePool::new_anonymous(len),
            // A host that cannot make the file-backed pool still runs the title: the pool is
            // anonymous, [`PagePool::backing`] says so and [`file_pool_failure`] says why.
            PoolBacking::File => PagePool::new_file_backed(len, &std::env::temp_dir()).or_else(|e| {
                let mut failed = FILE_POOL_FAILED.lock().unwrap_or_else(|e| e.into_inner());
                failed.get_or_insert_with(|| (e.to_string(), 0)).1 += 1;
                PagePool::new_anonymous(len)
            }),
        }
    }

    /// What this pool's pages are.
    pub fn backing(&self) -> PoolBacking {
        self.backing
    }

    /// A pool over an unlinked file of `len` bytes with holes, made in `dir`. Everything else is
    /// as for an anonymous pool: one memory object, mapped whole once and in views on request.
    /// The file takes room on the disk only for pages the system wrote out, and goes with the
    /// pool (or the process).
    pub fn new_file_backed(len: usize, dir: &std::path::Path) -> io::Result<PagePool> {
        Self::file_with_entry(len, dir, true)
    }

    fn file_with_entry(len: usize, dir: &std::path::Path, allow_share: bool) -> io::Result<PagePool> {
        use std::os::fd::AsRawFd;
        unsafe extern "C" {
            fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut u8;
        }
        const MAP_SHARED: i32 = 1;
        const MAP_FIXED: i32 = 0x10;
        static SERIAL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let size = len.next_multiple_of(KERNEL_PAGE);
        let path = dir.join(format!(
            "baremetal-pool-{}-{}.bin",
            std::process::id(),
            SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let named = |what: &str, e: io::Error| io::Error::new(e.kind(), format!("file-backed pool, {what} {}: {e}", path.display()));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| named("creating", e))?;
        // Unlinked at once: the file lives as long as something maps it, and never outlives the
        // process, whichever way that ends.
        std::fs::remove_file(&path).map_err(|e| named("unlinking", e))?;
        file.set_len(size as u64).map_err(|e| named("sizing", e))?;
        // A place of our own first (above 4 GiB when there is one, as for an anonymous pool),
        // then the file over it: a fixed mapping replaces only what we hold.
        // SAFETY: fresh address space, or exactly a free range (which fails if taken).
        let at = match free_gap(1 << 32, 1 << 46, size, KERNEL_PAGE).map(|gap| unsafe { reserve(Some(gap), size) }) {
            Some(Ok(at)) => at,
            // SAFETY: as above.
            _ => unsafe { reserve(None, size) }?,
        };
        // SAFETY: over the reservation just made; the file is `size` bytes long.
        let base = unsafe {
            mmap(
                at,
                size,
                VM_PROT_READ | VM_PROT_WRITE,
                MAP_SHARED | MAP_FIXED,
                file.as_raw_fd(),
                0,
            )
        };
        if base as isize == -1 || base != at {
            let e = io::Error::last_os_error();
            // SAFETY: the reservation (or the mapping in its place), not used afterwards.
            unsafe { deallocate(at as u64, size as u64) };
            return Err(named("mapping", e));
        }
        // The memory object behind the mapping, so that views are made as for any pool. The plain
        // request first; a kernel that answers it with less than the whole range is asked for a
        // share of the range instead.
        let entry_of = |extra: i32| -> io::Result<MachPort> {
            let (mut got, mut entry) = (size as u64, 0);
            // SAFETY: names a range we mapped; out-pointers are locals.
            check("mach_make_memory_entry_64", unsafe {
                mach_make_memory_entry_64(
                    task(),
                    &mut got,
                    base as u64,
                    extra | VM_PROT_READ | VM_PROT_WRITE,
                    &mut entry,
                    0,
                )
            })?;
            if got < size as u64 {
                // SAFETY: the right just acquired.
                unsafe { mach_port_deallocate(task(), entry) };
                return Err(io::Error::other(format!(
                    "the memory entry covers {got} of {size} bytes"
                )));
            }
            Ok(entry)
        };
        let entry = match entry_of(0).or_else(|e| {
            if allow_share { entry_of(MAP_MEM_VM_SHARE) } else { Err(e) }
        }) {
            Ok(entry) => entry,
            Err(e) => {
                // SAFETY: the mapping made above, not used afterwards.
                unsafe { deallocate(base as u64, size as u64) };
                return Err(io::Error::new(e.kind(), format!("file-backed pool, memory entry: {e}")));
            }
        };
        // The mapping and the entry keep the file; the descriptor is kept for the holes
        // (`give_back`).
        Ok(PagePool {
            mapping: PoolMapping {
                entry,
                len: size,
                base: base as usize,
                cleanup: MachCleanup,
            },
            backing: PoolBacking::File,
            file: Some(file),
            split: None,
        })
    }

    /// A pool of anonymous memory, whatever the switch says.
    pub fn new_anonymous(len: usize) -> io::Result<PagePool> {
        let mut size = len.next_multiple_of(KERNEL_PAGE) as u64;
        let mut entry = 0;
        // SAFETY: creates a new anonymous memory object; out-pointers are locals.
        check("mach_make_memory_entry_64", unsafe {
            mach_make_memory_entry_64(
                task(),
                &mut size,
                0,
                MAP_MEM_NAMED_CREATE | VM_PROT_READ | VM_PROT_WRITE,
                &mut entry,
                0,
            )
        })?;
        let mapping = PoolMapping::new(entry, size as usize, MachCleanup, |entry, len| {
            // SAFETY: map the entire new entry anywhere, without replacing a caller's range.
            unsafe { Self::map_entry(entry, 0, len, None, Protect::READ_WRITE) }
        })?;
        Ok(PagePool {
            mapping,
            backing: PoolBacking::Anonymous,
            file: None,
            split: None,
        })
    }

    /// As [`new`](PagePool::new). Memory is committed on first touch here
    /// whichever way; Windows must be told.
    pub fn new_lazy(len: usize) -> io::Result<PagePool> {
        PagePool::new(len)
    }

    /// Gives `[offset, offset + len)` (whole 16 KiB pages) of a file-backed pool back to the
    /// system: a hole in its file. The pages then read as zeros through every mapping; what the
    /// system does with the ones in memory is its own, so ask [`give_back_works`] first. The
    /// caller's promise is that nobody needs their bytes.
    pub fn give_back(&self, offset: usize, len: usize) -> io::Result<()> {
        let whole = offset.is_multiple_of(KERNEL_PAGE) && len.is_multiple_of(KERNEL_PAGE);
        if !whole || offset.checked_add(len).is_none_or(|end| end > self.mapping.len) {
            return Err(io::Error::other("not whole pages inside the page pool"));
        }
        if len == 0 {
            return Ok(());
        }
        if let Some(parts) = &self.split {
            return parts.give_back(offset, len);
        }
        let Some(file) = &self.file else {
            // Anonymous memory has no file to make a hole in: [`give_back_anon`] drops the pages,
            // the way [`try_give_back_anon`] found works here.
            let reusable = matches!(anon_give_back(), Ok((_, AnonGiveBack::KillReusable)));
            // SAFETY: whole pages of the pool's own mapping; their bytes are the caller's to lose.
            return unsafe { give_back_anon(self.mapping.base + offset, len, reusable) };
        };
        Self::punch(file, offset, len)
    }

    fn punch(file: &std::fs::File, offset: usize, len: usize) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        let hole = PunchHole {
            flags: 0,
            reserved: 0,
            offset: offset as i64,
            length: len as i64,
        };
        // SAFETY: the pool's own descriptor and a hole description that outlives the call.
        if unsafe { fcntl(file.as_raw_fd(), F_PUNCHHOLE, &hole as *const PunchHole) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.mapping.len
    }

    pub fn is_empty(&self) -> bool {
        self.mapping.len == 0
    }

    /// The pool's permanent read-write mapping of all of it (always `Some`
    /// here; a Windows host may fail to map a large pool).
    pub fn base(&self) -> Option<*mut u8> {
        Some(self.mapping.base as *mut u8)
    }

    /// The Mach memory entry (a send right the pool keeps): a `mach_vm_map`
    /// of the entire entry maps the same pages. Use `map` for subranges,
    /// which may need the individual files' entries.
    pub fn memory_entry(&self) -> u32 {
        self.mapping.entry
    }

    /// Bytes `[offset, offset + len)` through [`base`](PagePool::base): no
    /// mapping of its own here.
    pub fn window(&self, offset: usize, len: usize) -> io::Result<Window> {
        if offset.checked_add(len).is_none_or(|end| end > self.mapping.len) {
            return Err(io::Error::other("range outside the page pool"));
        }
        Ok(Window {
            at: self.mapping.base + offset,
        })
    }

    /// Maps `[offset, offset + len)` of the pool, at `at` if given (over
    /// whatever is there, as `MAP_FIXED` does), else anywhere. Returns the
    /// address.
    ///
    /// # Safety
    /// `at` must be page aligned and, if given, the range the caller's to replace.
    pub unsafe fn map(
        &self,
        offset: usize,
        len: usize,
        at: Option<usize>,
        prot: Protect,
    ) -> io::Result<*mut u8> {
        if offset.checked_add(len).is_none_or(|end| end > self.mapping.len) {
            return Err(io::Error::other("range outside the page pool"));
        }
        if let Some(parts) = &self.split {
            // SAFETY: the same range and ownership contract as the one-file path.
            return unsafe { parts.map(offset, len, at, prot) };
        }
        // SAFETY: the range is within the entry and the caller owns any fixed address.
        unsafe { Self::map_entry(self.mapping.entry, offset, len, at, prot) }
    }

    unsafe fn map_entry(
        entry: MachPort,
        offset: usize,
        len: usize,
        at: Option<usize>,
        prot: Protect,
    ) -> io::Result<*mut u8> {
        let try_map = |at: u64, flags: i32, mask: u64| -> io::Result<*mut u8> {
            let mut addr = at;
            // SAFETY: maps our own memory entry; FIXED|OVERWRITE replaces the
            // caller's range, which the caller guaranteed.
            check("mach_vm_map", unsafe {
                mach_vm_map(
                    task(),
                    &mut addr,
                    len as u64,
                    mask,
                    flags,
                    entry,
                    offset as u64,
                    0,
                    kernel_protection(prot),
                    VM_PROT_READ | VM_PROT_WRITE,
                    VM_INHERIT_NONE,
                )
            })?;
            Ok(addr as *mut u8)
        };
        if let Some(at) = at {
            refuse_foreign("a mapping over", at, len)?;
            return try_map(at as u64, VM_FLAGS_FIXED | VM_FLAGS_OVERWRITE, 0);
        }
        // A mapping of our own goes above 4 GiB, which the kernel does not
        // do by itself: the low 4 GiB is where 32-bit `XMemAlloc` memory
        // must come from, and gigabytes of pool bases would fill it.
        if let Some(high) = free_gap(1 << 32, 1 << 46, len, KERNEL_PAGE)
            && let Ok(p) = try_map(high as u64, VM_FLAGS_FIXED, 0)
        {
            return Ok(p);
        }
        // 16 KiB aligned anywhere, also under Rosetta (4 KiB there).
        try_map(0, VM_FLAGS_ANYWHERE, KERNEL_PAGE as u64 - 1)
    }

    /// Maps `[offset, offset + len)` at `at`, in place of what is there (a
    /// part of a reservation of the caller's). On Windows the range must lie
    /// in a placeholder, which it splits as needed.
    ///
    /// # Safety
    /// As [`map`](PagePool::map).
    pub unsafe fn map_over(
        &self,
        offset: usize,
        len: usize,
        at: usize,
        prot: Protect,
    ) -> io::Result<()> {
        // SAFETY: forwarded from the caller.
        unsafe { self.map(offset, len, Some(at), prot) }.map(|_| ())
    }
}

/// Maps all `len` bytes of memory entry `entry` (a pool's, [`PagePool::memory_entry`]) once more,
/// read-only: the protection and the most it may ever have are both read, so nothing can write the
/// pages through it, and the kernel need not take a wiring of it for writing. Above 4 GiB where
/// there is room, as a pool's own mapping. Undone with [`unmap`].
///
/// For the GPU side's read-only alias of a pool (`baremetal_metal`'s probe: whether Metal wraps it
/// without a copy and whether its reads leave the pages clean).
///
/// # Safety
/// `entry` must be a memory entry of at least `len` bytes that the caller keeps.
pub unsafe fn map_entry_read_only(entry: u32, len: usize) -> io::Result<*const u8> {
    let try_map = |at: u64, flags: i32, mask: u64| -> io::Result<*const u8> {
        let mut addr = at;
        // SAFETY: maps the caller's entry at a free place (FIXED without OVERWRITE fails if taken).
        check("mach_vm_map", unsafe {
            mach_vm_map(task(), &mut addr, len as u64, mask, flags, entry, 0, 0, VM_PROT_READ, VM_PROT_READ, VM_INHERIT_NONE)
        })?;
        Ok(addr as *const u8)
    };
    if let Some(high) = free_gap(1 << 32, 1 << 46, len, KERNEL_PAGE)
        && let Ok(p) = try_map(high as u64, VM_FLAGS_FIXED, 0)
    {
        return Ok(p);
    }
    try_map(0, VM_FLAGS_ANYWHERE, KERNEL_PAGE as u64 - 1)
}

/// Bytes of a pool, writable in place (see [`PagePool::window`]).
#[derive(Debug)]
pub struct Window {
    at: usize,
}

impl Window {
    pub fn as_mut_ptr(&self) -> *mut u8 {
        self.at as *mut u8
    }
}

/// Returns a mapping made by [`PagePool::map_over`] to what a reservation
/// is: no access, nothing behind it. On Windows the whole view that starts
/// at `addr` goes, whatever `len`, and becomes a placeholder.
///
/// # Safety
/// The range must be the caller's, and not used afterwards.
pub unsafe fn unmap_over(addr: *mut u8, len: usize) -> io::Result<()> {
    // SAFETY: forwarded from the caller.
    unsafe { decommit(addr, len) }
}

/// Unmaps a view made by [`PagePool::map`].
///
/// # Safety
/// The view must not be used afterwards.
pub unsafe fn unmap(addr: *mut u8, len: usize) -> io::Result<()> {
    // SAFETY: forwarded from the caller.
    unsafe { release(addr, len) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The words of `vm_statistics64` land in the right fields: 32-bit page counts times the page
    /// size, 64-bit counters from two words.
    #[test]
    fn host_memory_reads_each_field_of_the_statistics() {
        let mut words = [0u32; HOST_VM_INFO64_WORDS];
        for (i, w) in words.iter_mut().enumerate() {
            *w = 100 + i as u32;
        }
        // pageins (words 8, 9), pageouts (10, 11) and swapouts (30, 31) with a high half.
        (words[8], words[9]) = (5, 1);
        (words[10], words[11]) = (6, 0);
        (words[30], words[31]) = (7, 2);
        let m = host_memory_of(&words, 16384);
        let pages = |n: u64| n * 16384;
        assert_eq!(
            m,
            HostMemory {
                free: pages(100),
                active: pages(101),
                inactive: pages(102),
                wired: pages(103),
                pageins: (1 << 32) | 5,
                pageouts: 6,
                purgeable: pages(122),
                speculative: pages(123),
                swapouts: (2 << 32) | 7,
                compressor: pages(132),
                throttled: pages(133),
                file_backed: pages(134),
                anonymous: pages(135),
            }
        );
    }

    #[test]
    fn the_zeroing_method_is_the_switch_within_what_the_host_can_do() {
        use ZeroMethod::{Drop, SkipUntouched, Write};
        assert_eq!(ZeroMethod::of(None, Drop), Drop);
        assert_eq!(ZeroMethod::of(Some("auto"), SkipUntouched), SkipUntouched);
        assert_eq!(ZeroMethod::of(Some("write"), Drop), Write);
        assert_eq!(ZeroMethod::of(Some("skip"), Drop), SkipUntouched);
        assert_eq!(ZeroMethod::of(Some("skip"), Write), Write);
        assert_eq!(ZeroMethod::of(Some("drop"), Write), Write);
    }

    /// A read-only alias shows what the pool's own mapping writes, and nothing may make it writable.
    #[test]
    fn a_read_only_alias_of_a_pool_shows_its_writes_and_stays_read_only() {
        let pool = PagePool::new_anonymous(2 * KERNEL_PAGE).unwrap();
        let base = pool.base().unwrap();
        // SAFETY: the pool's entry, kept by `pool` past the unmap below.
        let alias = unsafe { map_entry_read_only(pool.memory_entry(), 2 * KERNEL_PAGE) }.unwrap();
        assert_ne!(alias, base.cast_const());
        // SAFETY: inside the pool's own mapping and the alias.
        unsafe {
            base.add(KERNEL_PAGE + 5).write(0x7A);
            assert_eq!(alias.add(KERNEL_PAGE + 5).read_volatile(), 0x7A);
        }
        // SAFETY: the alias's own range; asking for write must fail (its most protection is read).
        let r = unsafe { mach_vm_protect(task(), alias as u64, KERNEL_PAGE as u64, 0, VM_PROT_READ | VM_PROT_WRITE) };
        assert_ne!(r, 0, "a read-only alias was made writable");
        // SAFETY: the alias made above, not used afterwards.
        unsafe { unmap(alias.cast_mut(), 2 * KERNEL_PAGE) }.unwrap();
    }

    #[test]
    fn zeroing_a_pool_range_leaves_zeros_and_the_bytes_around_it() {
        let page = page_size();
        for method in [ZeroMethod::Write, ZeroMethod::SkipUntouched, probe_zero()] {
            let pool = PagePool::new(8 * page).unwrap();
            let base = pool.base().unwrap();
            // SAFETY: the pool's own eight pages.
            unsafe {
                // Pages 0..4 written, 4..8 never.
                std::ptr::write_bytes(base, 0x77, 4 * page);
                // From the middle of page 1 to the middle of page 6.
                let (at, len) = (base.add(page + 100), 5 * page);
                let z = zero_range_with(at, len, method);
                assert_eq!(z.dropped + z.untouched + z.written, len, "{method:?}");
                let all = std::slice::from_raw_parts(base, 8 * page);
                assert!(all[..page + 100].iter().all(|&b| b == 0x77), "{method:?}: before");
                assert!(all[page + 100..page + 100 + len].iter().all(|&b| b == 0), "{method:?}: the range");
                assert!(all[page + 100 + len..].iter().all(|&b| b == 0), "{method:?}: after, never written");
            }
        }
    }

    #[test]
    fn pool_backing_is_anonymous_unless_the_switch_says_file() {
        assert_eq!(PoolBacking::file_from(None).unwrap(), None);
        assert_eq!(PoolBacking::file_from(Some("")).unwrap(), None);
        assert_eq!(PoolBacking::file_from(Some(" anon ")).unwrap(), None);
        assert_eq!(PoolBacking::file_from(Some("file")).unwrap(), Some((0, usize::MAX)));
        assert_eq!(PoolBacking::file_from(Some("file:2048")).unwrap(), Some((2048 << 20, usize::MAX)));
        assert_eq!(PoolBacking::file_from(Some(" file: 64 ")).unwrap(), Some((64 << 20, usize::MAX)));
        assert!(PoolBacking::file_from(Some("disk")).is_err());
        assert!(PoolBacking::file_from(Some("file:big")).is_err());
        assert!(PoolBacking::file_from(Some("file:")).is_err());
        assert_eq!(PoolBacking::file_from(Some("file,clean")).unwrap(), Some((0, usize::MAX)));
        assert_eq!(PoolBacking::file_from(Some(" file:2048 , clean ")).unwrap(), Some((2048 << 20, usize::MAX)));
        assert_eq!(PoolBacking::file_from(Some("file-below:2048")).unwrap(), Some((0, 2048 << 20)));
        assert!(PoolBacking::file_from(Some("file-below:")).is_err());
        assert!(PoolBacking::file_from(Some("file-below:lots")).is_err());
        assert_eq!(clean_suffix(" file:2048,clean "), ("file:2048", true));
        assert_eq!(clean_suffix("file"), ("file", false));
        assert!(PoolBacking::file_from(Some("anon,clean")).unwrap().is_none());
    }

    /// A value this build does not know makes every pool a file, as the phones have run since
    /// 10 Dec, and says why; one it knows is its own rule.
    #[test]
    fn a_value_not_understood_falls_back_to_file() {
        let (rule, why) = PoolBacking::rule_or_file(Some("file-above:9000"));
        assert_eq!(rule, Some((0, usize::MAX)));
        assert!(why.is_some_and(|w| w.contains("file-above:9000")));
        assert_eq!(PoolBacking::rule_or_file(Some("file-below:2048")), (Some((0, 2048 << 20)), None));
        assert_eq!(PoolBacking::rule_or_file(None), (None, None));
    }

    /// `file-below:2048`: the title's heaps (1,162 and 1,277 MiB) stay files, its stream pool
    /// (3,977 MiB) is anonymous; `file:2048` the other way round; `file` and unset as before.
    #[test]
    fn file_below_leaves_the_largest_pools_anonymous() {
        let mib = |m: usize| m << 20;
        let below = PoolBacking::file_from(Some("file-below:2048")).unwrap();
        assert_eq!(PoolBacking::of(below, mib(1162)), PoolBacking::File);
        assert_eq!(PoolBacking::of(below, mib(1277)), PoolBacking::File);
        assert_eq!(PoolBacking::of(below, mib(3977)), PoolBacking::Anonymous);
        let from = PoolBacking::file_from(Some("file:2048")).unwrap();
        assert_eq!(PoolBacking::of(from, mib(1162)), PoolBacking::Anonymous);
        assert_eq!(PoolBacking::of(from, mib(3977)), PoolBacking::File);
        assert_eq!(PoolBacking::of(PoolBacking::file_from(Some("file")).unwrap(), mib(3977)), PoolBacking::File);
        assert_eq!(PoolBacking::of(None, mib(64)), PoolBacking::Anonymous);
    }

    /// The anonymous give-back probe on this host: what the kernel does here (a probe of the
    /// device's kernel, so not a check that fails).
    #[test]
    #[ignore = "a probe of the kernel; run on an Apple host to read what it does"]
    fn an_anonymous_pool_gives_pages_back_probe() {
        println!("{:?}", try_give_back_anon());
    }

    /// A flush of a file-backed pool's dirty page returns at once and leaves its bytes.
    #[test]
    fn a_pool_range_is_flushed_without_waiting() {
        let pool = PagePool::new_file_backed(4 * KERNEL_PAGE, &std::env::temp_dir()).unwrap();
        let base = pool.base().unwrap();
        // SAFETY: inside the pool's own mapping.
        unsafe {
            base.add(KERNEL_PAGE + 3).write(0x5A);
            flush_async(base.add(KERNEL_PAGE + 3), 1).unwrap();
            assert_eq!(base.add(KERNEL_PAGE + 3).read(), 0x5A);
        }
    }

    #[test]
    fn a_file_backed_pool_is_a_pool() {
        let pool = PagePool::new_file_backed(4 << 20, &std::env::temp_dir()).unwrap();
        let base = pool.base().unwrap();
        // SAFETY: the pool's own mapping and a view of it, unmapped before the pool goes.
        unsafe {
            let view = pool.map(1 << 20, 1 << 20, None, Protect::READ_WRITE).unwrap();
            assert_eq!(view.read_volatile(), 0, "a hole reads zero");
            view.write_volatile(0x42);
            assert_eq!(base.add(1 << 20).read_volatile(), 0x42);
            unmap(view, 1 << 20).unwrap();
        }
    }

    #[derive(Debug, PartialEq)]
    enum CleanupCall {
        Unmap(usize, usize),
        Release(MachPort),
    }

    #[derive(Default)]
    struct CleanupLog(std::cell::RefCell<Vec<CleanupCall>>);

    impl PoolCleanup for &CleanupLog {
        fn unmap(&self, base: usize, len: usize) {
            self.0.borrow_mut().push(CleanupCall::Unmap(base, len));
        }

        fn release_entry(&self, entry: MachPort) {
            self.0.borrow_mut().push(CleanupCall::Release(entry));
        }
    }

    #[test]
    fn a_file_backed_pool_gives_pages_back() {
        let dir = std::env::temp_dir();
        // What the system does with the pages in memory is reported, not asserted: the bytes are.
        match try_give_back(&dir) {
            Ok(seen) => println!("{seen}"),
            Err(seen) => assert!(seen.contains("stayed in memory"), "{seen}"),
        }
        let pool = PagePool::new_file_backed(4 * KERNEL_PAGE, &dir).unwrap();
        assert!(pool.give_back(1, KERNEL_PAGE).is_err());
        assert!(pool.give_back(2 * KERNEL_PAGE, 3 * KERNEL_PAGE).is_err());
        assert!(pool.give_back(0, 0).is_ok());
        let anon = PagePool::new_anonymous(4 * KERNEL_PAGE).unwrap();
        assert_eq!(anon.give_back(0, KERNEL_PAGE).unwrap_err().kind(), io::ErrorKind::Unsupported);
    }

    #[test]
    fn failed_pool_mapping_only_releases_the_entry() {
        let log = CleanupLog::default();
        let result = PoolMapping::new(42, KERNEL_PAGE, &log, |_, _| {
            Err(io::Error::other("mapping failed"))
        });
        assert!(result.is_err());
        assert_eq!(*log.0.borrow(), [CleanupCall::Release(42)]);
    }

    #[test]
    fn pool_drop_unmaps_the_returned_range_then_releases_the_entry() {
        let log = CleanupLog::default();
        let base = 0x1_2345_0000;
        let len = 3 * KERNEL_PAGE;
        let mapping = PoolMapping::new(42, len, &log, |entry, size| {
            assert_eq!((entry, size), (42, len));
            Ok(base as *mut u8)
        })
        .unwrap();
        assert!(log.0.borrow().is_empty());
        drop(mapping);
        assert_eq!(
            *log.0.borrow(),
            [CleanupCall::Unmap(base, len), CleanupCall::Release(42)]
        );
    }

    /// A large `Vec` is malloc's (tagged pages): releasing, decommitting or mapping a pool over
    /// it is refused and its bytes stay; our own reservation still goes.
    #[test]
    fn host_heap_pages_are_never_unmapped_or_mapped_over() {
        let len = 8 << 20;
        let mut heap = vec![0x5au8; len];
        let page = page_size();
        let at = (heap.as_mut_ptr() as usize).next_multiple_of(KERNEL_PAGE);
        let n = 4 * KERNEL_PAGE;
        assert!(foreign(at, n).is_some(), "malloc pages carry a VM tag");
        // SAFETY: refused before anything is changed.
        unsafe {
            assert!(release(at as *mut u8, n).is_err());
            assert!(decommit(at as *mut u8, n).is_err());
        }
        let pool = PagePool::new(n).unwrap();
        // SAFETY: as above.
        assert!(unsafe { pool.map_over(0, n, at, Protect::READ_WRITE) }.is_err());
        assert!(heap.iter().all(|&b| b == 0x5a), "the heap's bytes stay");
        heap[len - 1] = 1;

        // SAFETY: a reservation of our own, released whole.
        let mine = unsafe { reserve(None, 4 * page) }.unwrap();
        assert_eq!(foreign(mine as usize, 4 * page), None, "our own pages are untagged");
        // SAFETY: as above.
        unsafe {
            pool.map_over(0, KERNEL_PAGE.min(4 * page), mine as usize, Protect::READ_WRITE).unwrap();
            decommit(mine, 4 * page).unwrap();
            release(mine, 4 * page).unwrap();
        }
        assert!(query(mine as usize).is_none_or(|r| r.base != mine as usize));
    }

    /// The short ways against the real kernel, and that a range given back is asked about again.
    #[test]
    fn the_kernel_keeps_to_what_the_short_ways_rely_on() {
        let (old, new) = map_fast_check::check_map_fast().unwrap();
        println!("one page replaced: {old:.2} us the old way, {new:.2} us the new");
        assert!(!map_fast(), "the check leaves the switch off");
    }

    #[test]
    fn free_gap_rejects_zero_length_and_overflowing_alignment() {
        assert_eq!(free_gap(0, usize::MAX, 0, page_size()), None);
        assert_eq!(free_gap(0x10000, usize::MAX, 0, page_size()), None);
        assert_eq!(free_gap(0, usize::MAX, page_size(), (usize::MAX >> 1) + 2), None);
        assert_eq!(free_gap(usize::MAX, usize::MAX, page_size(), page_size()), None);
    }
}
