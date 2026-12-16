//! The thread environment block title code expects at `gs:`.
//!
//! Title code reads `gs:[0x30]` (TEB self), `gs:[0x58]` (the thread's static
//! TLS array), `gs:[0x60]` (the PEB), `gs:[0x10]` (stack limit) and so on.
//! Recompiled code (`baremetal-rt`) keeps the guest GS base per thread and
//! points it at this TEB; the host's own thread state is untouched.
//! `docs/native-host.md` has the layout.

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::cell::{Cell, RefCell};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::image::TlsTemplate;

pub const TEB_SIZE: usize = 0x2000;
pub const OFF_STACK_BASE: usize = 0x08;
pub const OFF_STACK_LIMIT: usize = 0x10;
pub const OFF_SELF: usize = 0x30;
pub const OFF_PROCESS_ID: usize = 0x40;
pub const OFF_THREAD_ID: usize = 0x48;
pub const OFF_TLS_ARRAY: usize = 0x58;
pub const OFF_PEB: usize = 0x60;
pub const OFF_LAST_ERROR: usize = 0x68;
pub const OFF_TLS_SLOTS: usize = 0x1480;
pub const TLS_SLOT_COUNT: usize = 64;
/// Ours, in the part of the block Windows leaves unused: the emergency exception-dispatch
/// stack `[OFF_EMERGENCY_LIMIT, OFF_EMERGENCY_BASE)` used when a title fault occurs with
/// `rsp` outside `[OFF_STACK_LIMIT, OFF_STACK_BASE)`.
pub const OFF_EMERGENCY_BASE: usize = 0x1F30;
pub const OFF_EMERGENCY_LIMIT: usize = 0x1F38;
const EMERGENCY_STACK_SIZE: usize = 256 << 10;
/// Modules with static TLS one thread can hold (the array's length).
pub const MAX_TLS_MODULES: usize = 64;
const PEB_SIZE: usize = 0x800;
const OFF_PEB_IMAGE_BASE: usize = 0x10;

struct LiveThread {
    teb: usize,
    tls_array: usize,
    /// TLS blocks allocated after this thread started (for late-loaded DLLs),
    /// freed when its TEB is dropped.
    late_blocks: Vec<(usize, Layout)>,
}

/// Every live thread with a TEB. Lock order with `TLS_MODULES`: always lock
/// `TLS_MODULES` before `LIVE`.
static LIVE: Mutex<Vec<LiveThread>> = Mutex::new(Vec::new());

static TLS_MODULES: Mutex<Vec<TlsTemplate>> = Mutex::new(Vec::new());
static PEB: AtomicUsize = AtomicUsize::new(0);

fn alloc_tls_block(t: &TlsTemplate) -> (*mut u8, Layout) {
    let layout = Layout::from_size_align(t.block_len().max(1), 64).expect("layout");
    // SAFETY: a non-zero layout; the template is in a mapped image.
    let block = unsafe { alloc_zeroed(layout) };
    assert!(!block.is_null(), "out of memory for a TLS block");
    let init = t.end.saturating_sub(t.start);
    if init > 0 {
        // SAFETY: the template's initial data is `init` readable bytes.
        unsafe { std::ptr::copy_nonoverlapping(t.start as *const u8, block, init) };
    }
    (block, layout)
}

/// Gives a mapped image its TLS index, writes it where the image reads
/// `_tls_index`, populates a block in every already-live thread's TLS array,
/// and arranges for every thread started from now on to get a block. Call
/// before [`super::NativeImage::finalize`] makes that word read-only.
pub fn register_tls(template: TlsTemplate) -> u32 {
    let mut modules = TLS_MODULES.lock().unwrap_or_else(|e| e.into_inner());
    let index = modules.len();
    assert!(index < MAX_TLS_MODULES, "too many modules with static TLS");
    modules.push(template);
    // SAFETY: the template's index word is in the image the caller mapped.
    unsafe { (template.index_at as *mut u32).write(index as u32) };
    let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    for thread in live.iter_mut() {
        let (block, layout) = alloc_tls_block(&template);
        // SAFETY: `tls_array` has `MAX_TLS_MODULES` entries and stays alive until
        // `ThreadTeb::drop` removes this entry under `LIVE`.
        unsafe {
            let slot = (thread.tls_array as *const AtomicUsize).add(index);
            (*slot).store(block as usize, Ordering::Release);
        }
        thread.late_blocks.push((block as usize, layout));
    }
    index as u32
}

fn peb() -> usize {
    let p = PEB.load(Ordering::Acquire);
    if p != 0 {
        return p;
    }
    let layout = Layout::from_size_align(PEB_SIZE, 0x1000).expect("layout");
    // SAFETY: a non-zero layout.
    let fresh = unsafe { alloc_zeroed(layout) } as usize;
    match PEB.compare_exchange(0, fresh, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => fresh,
        Err(winner) => {
            // SAFETY: ours, never shared.
            unsafe { dealloc(fresh as *mut u8, layout) };
            winner
        }
    }
}

/// Records the title's main image in the PEB (`ImageBaseAddress`).
pub fn set_image_base(base: usize) {
    // SAFETY: inside our PEB block.
    unsafe { ((peb() + OFF_PEB_IMAGE_BASE) as *mut usize).write(base) };
}

/// The title's main image as [`set_image_base`] recorded it (0 before).
pub fn image_base() -> usize {
    match PEB.load(Ordering::Acquire) {
        0 => 0,
        // SAFETY: inside our PEB block.
        p => unsafe { ((p + OFF_PEB_IMAGE_BASE) as *const usize).read() },
    }
}

/// For a fault report: the calling thread's TEB and static TLS blocks, and whether any TEB or TLS block is held
/// by two live threads (each thread makes its own, so one shared would mean two threads use one block: one
/// per-thread cache, one allocator's thread state). Reads without waiting: "busy" if a list is being changed.
pub fn tls_check() -> String {
    let mine = CURRENT
        .try_with(|c| c.try_borrow().ok().and_then(|t| t.as_ref().map(|t| (t.teb as usize, t.tls_array.as_ptr() as usize))))
        .ok()
        .flatten();
    let Ok(live) = LIVE.try_lock() else {
        return "busy".to_string();
    };
    let blocks_of = |array: usize| -> Vec<usize> {
        (0..MAX_TLS_MODULES)
            // SAFETY: `array` has `MAX_TLS_MODULES` entries and lives while its thread is in `LIVE`, which is locked.
            .map(|i| unsafe { (*(array as *const AtomicUsize).add(i)).load(Ordering::Acquire) })
            .filter(|&b| b != 0)
            .collect()
    };
    let mut owners: std::collections::HashMap<usize, Vec<usize>> = std::collections::HashMap::new();
    for t in live.iter() {
        owners.entry(t.teb).or_default().push(t.teb);
        for b in blocks_of(t.tls_array) {
            owners.entry(b).or_default().push(t.teb);
        }
    }
    let shared: Vec<String> = owners
        .iter()
        .filter(|(_, tebs)| tebs.len() > 1)
        .map(|(at, tebs)| format!("{at:#x} held by the threads of TEBs {tebs:#x?}"))
        .collect();
    let this = match mine {
        Some((teb, array)) => format!("this thread: TEB {teb:#x}, TLS blocks {:#x?}", blocks_of(array)),
        None => "this thread: no TEB of ours".to_string(),
    };
    let verdict = if shared.is_empty() {
        format!("{} live threads, {} TEBs and TLS blocks, none shared", live.len(), owners.len())
    } else {
        format!("{} live threads, SHARED: {}", live.len(), shared.join("; "))
    };
    format!("{this}; {verdict}")
}

struct ThreadTeb {
    teb: *mut u8,
    tls_array: Box<[AtomicUsize; MAX_TLS_MODULES]>,
    /// Initial TLS blocks.
    blocks: Vec<(*mut u8, Layout)>,
    /// The guest stack and the emergency stack ([`zeroed`]).
    stacks: [Zeroed; 2],
}

impl ThreadTeb {
    /// Builds the calling thread's TEB. Must run with the host GS base.
    fn new() -> ThreadTeb {
        let layout = Layout::from_size_align(TEB_SIZE, 0x1000).expect("layout");
        // SAFETY: a non-zero layout.
        let teb = unsafe { alloc_zeroed(layout) };
        assert!(!teb.is_null(), "out of memory for a TEB");
        let emergency = zeroed(EMERGENCY_STACK_SIZE, "an SEH emergency stack");
        let emergency_stack = emergency.at;
        let tls_array: Box<[AtomicUsize; MAX_TLS_MODULES]> =
            Box::new(std::array::from_fn(|_| AtomicUsize::new(0)));
        let mut blocks = Vec::new();
        let modules = TLS_MODULES.lock().unwrap_or_else(|e| e.into_inner());
        for (i, t) in modules.iter().enumerate() {
            let (block, layout) = alloc_tls_block(t);
            tls_array[i].store(block as usize, Ordering::Relaxed);
            blocks.push((block, layout));
        }
        let len = guest_stack_len(REQUESTED.with(Cell::take));
        let guest = zeroed(len, "a guest stack");
        // The guard below the stack: no access, so a stack that runs past its limit faults (on the
        // emergency stack: the limit is above it) instead of writing into the mapping below.
        // SAFETY: the bottom of the mapping just made, ours alone.
        let guarded = guest.mapped
            && unsafe {
                baremetal_platform::mem::protect(
                    guest.at,
                    GUEST_GUARD,
                    baremetal_platform::mem::Protect::NO_ACCESS,
                )
            }
            .is_ok();
        let low = guest.at as usize;
        let limit = if guarded { low + GUEST_GUARD } else { low };
        let (top, size) = (low + len, low + len - limit);
        note_stack(
            low,
            limit,
            top,
            guarded,
            (emergency_stack as usize, EMERGENCY_STACK_SIZE),
        );
        let put = |off: usize, v: usize| {
            // SAFETY: inside the TEB block.
            unsafe { teb.add(off).cast::<usize>().write(v) }
        };
        put(OFF_STACK_BASE, top);
        put(OFF_STACK_LIMIT, top - size);
        put(OFF_SELF, teb as usize);
        put(OFF_PROCESS_ID, std::process::id() as usize);
        put(
            OFF_THREAD_ID,
            baremetal_platform::thread::current_id() as usize,
        );
        put(OFF_TLS_ARRAY, tls_array.as_ptr() as usize);
        put(OFF_PEB, peb());
        put(
            OFF_EMERGENCY_BASE,
            emergency_stack as usize + EMERGENCY_STACK_SIZE,
        );
        put(OFF_EMERGENCY_LIMIT, emergency_stack as usize);
        LIVE.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(LiveThread {
                teb: teb as usize,
                tls_array: tls_array.as_ptr() as usize,
                late_blocks: Vec::new(),
            });
        drop(modules);
        // Every thread that runs title code, once: two threads must never hold one block.
        tracing::info!(
            "tls: thread {:?} (host id {}): TEB {:#x}, TLS array {:#x}, blocks {:#x?}",
            std::thread::current().name().unwrap_or("?"),
            baremetal_platform::thread::current_id(),
            teb as usize,
            tls_array.as_ptr() as usize,
            blocks.iter().map(|(b, _)| *b as usize).collect::<Vec<_>>(),
        );
        ThreadTeb {
            teb,
            tls_array,
            blocks,
            stacks: [guest, emergency],
        }
    }
}

impl Drop for ThreadTeb {
    fn drop(&mut self) {
        let _ = &self.tls_array;
        let late_blocks = {
            let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(pos) = live.iter().position(|t| t.teb == self.teb as usize) {
                live.swap_remove(pos).late_blocks
            } else {
                Vec::new()
            }
        };
        for (block, layout) in late_blocks {
            // SAFETY: allocated by `alloc_tls_block` in `register_tls`.
            unsafe { dealloc(block as *mut u8, layout) };
        }
        for (block, layout) in self.blocks.drain(..) {
            // SAFETY: allocated in `new` with this layout.
            unsafe { dealloc(block, layout) };
        }
        forget_stack(self.stacks[0].at as usize, self.stacks[1].at as usize);
        for stack in &self.stacks {
            // SAFETY: made in `new` this way and with this length; the thread that ran on it has ended.
            unsafe {
                if stack.mapped {
                    let _ = baremetal_platform::mem::release(stack.at, stack.len);
                } else {
                    dealloc(stack.at, stack_layout(stack.len));
                }
            }
        }
        let layout = Layout::from_size_align(TEB_SIZE, 0x1000).expect("layout");
        // SAFETY: allocated in `new`.
        unsafe { dealloc(self.teb, layout) };
    }
}

thread_local! {
    static CURRENT: RefCell<Option<ThreadTeb>> = const { RefCell::new(None) };
}

/// The calling thread's TEB, made on first use. Call it from host code
/// (the host GS base).
pub fn current() -> *mut u8 {
    CURRENT.with(|c| c.borrow_mut().get_or_insert_with(ThreadTeb::new).teb)
}

/// `GetLastError`'s variable for the calling thread.
pub fn last_error_slot() -> *mut u32 {
    // SAFETY: inside the TEB block.
    unsafe { current().add(OFF_LAST_ERROR).cast() }
}

/// Zeroes TLS slot `index` (of the 64 `TlsAlloc` hands out) in every live thread, as `TlsFree`
/// does on Windows: a slot handed out again reads 0 everywhere.
pub fn clear_tls_slot(index: usize) {
    assert!(index < TLS_SLOT_COUNT);
    for thread in LIVE.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        let slot = (thread.teb + OFF_TLS_SLOTS + index * 8) as *const AtomicUsize;
        // SAFETY: inside a TEB that stays alive while it is in `LIVE`, which is locked.
        unsafe { (*slot).store(0, Ordering::Relaxed) };
    }
}

/// The 64 slots `TlsAlloc` hands out, for the calling thread.
pub fn tls_slots() -> *mut usize {
    // SAFETY: inside the TEB block.
    unsafe { current().add(OFF_TLS_SLOTS).cast() }
}

/// Lifted code uses a separate stack, owned by the thread along with its TEB: this long at least, or what the
/// title asked for (`CreateThread`'s size), plus [`GUEST_GUARD`].
const GUEST_STACK: usize = 16 << 20;

/// Bytes at the bottom of every guest stack mapping left without access. On an iPhone the guest stacks and
/// the title's heaps are all large "anywhere" mappings near 0x70_0000_0000, side by side: a stack that ran
/// past its limit with nothing below it wrote into a heap (build 202612151609 and earlier: call frames over
/// title objects).
pub const GUEST_GUARD: usize = 64 << 10;

thread_local! {
    /// The guest stack the calling thread's TEB gets at least, when it is made ([`request_guest_stack`]).
    static REQUESTED: Cell<usize> = const { Cell::new(0) };
}

/// Asks for at least `size` bytes of guest stack in the TEB this thread makes next (`CreateThread`'s size;
/// 0 for the default).
pub fn request_guest_stack(size: usize) {
    REQUESTED.with(|r| r.set(size));
}

/// The length of a guest stack mapping for a request: the request rounded up to 64 KiB, at least
/// [`GUEST_STACK`], and the guard.
pub fn guest_stack_len(requested: usize) -> usize {
    requested.next_multiple_of(64 << 10).max(GUEST_STACK) + GUEST_GUARD
}

/// A live guest stack: its thread, its mapping's start, its limit (above the guard) and its base (top).
#[derive(Clone, Debug)]
pub struct StackRange {
    /// "guest stack" or "SEH emergency stack".
    pub what: &'static str,
    pub id: u64,
    pub name: String,
    pub low: usize,
    pub limit: usize,
    pub base: usize,
}

static STACKS: Mutex<Vec<StackRange>> = Mutex::new(Vec::new());

/// What can tell whether a range overlaps memory the title holds (the HLE's regions and pools).
static OVERLAP: std::sync::OnceLock<fn(usize, usize) -> Option<String>> =
    std::sync::OnceLock::new();

/// Has every guest stack made from now on checked against the title's memory: `check(start, len)` says what of
/// the title's it overlaps, if anything.
pub fn set_stack_overlap_check(check: fn(usize, usize) -> Option<String>) {
    let _ = OVERLAP.set(check);
}

unsafe extern "C" {
    fn pthread_self() -> usize;
    fn pthread_get_stackaddr_np(thread: usize) -> usize;
    fn pthread_get_stacksize_np(thread: usize) -> usize;
}

/// The calling thread's host (pthread) stack: its lowest and highest address.
fn host_stack_range() -> (usize, usize) {
    // SAFETY: plain queries about the calling thread.
    unsafe {
        let me = pthread_self();
        let top = pthread_get_stackaddr_np(me);
        (top.saturating_sub(pthread_get_stacksize_np(me)), top)
    }
}

fn note_stack(low: usize, limit: usize, base: usize, guarded: bool, emergency: (usize, usize)) {
    let id = baremetal_platform::thread::current_id();
    let name = std::thread::current().name().unwrap_or("").to_owned();
    let (host_low, host_top) = host_stack_range();
    let check = |at: usize, len: usize| OVERLAP.get().and_then(|check| check(at, len));
    for (what, at, len) in [
        ("guest stack", low, base - low),
        ("SEH emergency stack", emergency.0, emergency.1),
    ] {
        if let Some(overlap) = check(at, len) {
            tracing::error!(
                "{what} of thread {name:?} id {id} [{at:#x}, {:#x}) overlaps the title's memory: {overlap}",
                at + len
            );
        }
    }
    tracing::info!(
        "guest stack of thread {name:?} id {id}: [{limit:#x}, {base:#x}), {} KiB, {}; host stack [{host_low:#x}, {host_top:#x}); emergency stack [{:#x}, {:#x})",
        (base - limit) >> 10,
        if guarded {
            "a 64 KiB guard below"
        } else {
            "no guard (a heap block)"
        },
        emergency.0,
        emergency.0 + emergency.1,
    );
    let mut stacks = STACKS.lock().unwrap_or_else(|e| e.into_inner());
    stacks.push(StackRange {
        what: "guest stack",
        id: id as u64,
        name: name.clone(),
        low,
        limit,
        base,
    });
    stacks.push(StackRange {
        what: "SEH emergency stack",
        id: id as u64,
        name,
        low: emergency.0,
        limit: emergency.0,
        base: emergency.0 + emergency.1,
    });
}

fn forget_stack(low: usize, emergency: usize) {
    STACKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|s| s.low != low && s.low != emergency);
}

/// Whose guest stack (or its guard) holds `at`, in `stacks`: in words, or `None`.
pub fn stack_holding_in(stacks: &[StackRange], at: usize) -> Option<String> {
    let s = stacks.iter().find(|s| (s.low..s.base).contains(&at))?;
    Some(if at < s.limit {
        format!(
            "the guard below the {} of thread {:?} id {} [{:#x}, {:#x}) (an overflow)",
            s.what, s.name, s.id, s.limit, s.base
        )
    } else {
        format!(
            "the {} of thread {:?} id {} [{:#x}, {:#x}) at +{:#x} below its base",
            s.what,
            s.name,
            s.id,
            s.limit,
            s.base,
            s.base - at
        )
    })
}

/// The live guest stack that overlaps `[at, at + len)`, if any, in words: what must never be mapped over,
/// decommitted or released by a call on the title's behalf (our stacks carry no VM tag, so the platform's own
/// check for foreign memory cannot see them). `None` also if another thread holds the list.
pub fn stack_overlapping(at: usize, len: usize) -> Option<String> {
    let stacks = match STACKS.try_lock() {
        Ok(stacks) => stacks,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return None,
    };
    let end = at.saturating_add(len);
    let s = stacks.iter().find(|s| s.low < end && at < s.base)?;
    Some(format!(
        "the {} of thread {:?} id {} [{:#x}, {:#x})",
        s.what, s.name, s.id, s.low, s.base
    ))
}

/// Whose guest stack holds `at`, for a fault report: `None` if none does, or if another thread holds the list
/// (the faulting thread must not wait for a thread that may be suspended with the lock held).
pub fn stack_holding(at: usize) -> Option<String> {
    let stacks = match STACKS.try_lock() {
        Ok(stacks) => stacks,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return None,
    };
    stack_holding_in(&stacks, at)
}

/// Zeroed memory of a thread: where it is, and whether it is a mapping of its own or a heap block.
struct Zeroed {
    at: *mut u8,
    len: usize,
    mapped: bool,
}

fn stack_layout(len: usize) -> Layout {
    Layout::from_size_align(len, 0x4000).expect("stack layout")
}

/// `len` bytes of zeroed memory: a mapping of its own, whose pages cost nothing until they are
/// written.
///
/// Not the heap, unless `BAREMETAL_LAZY_BLOCKS=0` asks for it as it was: a zeroed block aligned past
/// 16 bytes is written over whole there (`alloc_zeroed` can only use `calloc` up to that alignment),
/// so every thread's 16 MiB guest stack counted in full in the footprint from its first instruction,
/// 928 MiB for the 58 threads of a title in its world.
fn zeroed(len: usize, what: &str) -> Zeroed {
    if baremetal_core::switches::LAZY_BLOCKS.on() {
        // SAFETY: a fresh mapping wherever the system has room.
        match unsafe {
            baremetal_platform::mem::alloc(None, len, baremetal_platform::mem::Protect::READ_WRITE)
        } {
            Ok(at) => {
                return Zeroed {
                    at,
                    len,
                    mapped: true,
                };
            }
            Err(error) => {
                tracing::warn!(%error, len, "no mapping for {what}: it comes from the host heap")
            }
        }
    }
    // SAFETY: a nonzero layout. ThreadTeb::drop frees it after removing the thread from LIVE.
    let at = unsafe { alloc_zeroed(stack_layout(len)) };
    assert!(!at.is_null(), "out of memory for {what}");
    Zeroed {
        at,
        len,
        mapped: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_register_tls_populates_already_live_threads() {
        // A registration lasts as long as the process: every thread that makes its TEB later
        // copies `INIT`, in this test binary too. So the template's data must outlive this test
        // (#148: on this test's stack, other tests' new threads read a freed stack and crashed).
        static INIT: [u8; 8] = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
        let teb = current();
        let template = TlsTemplate {
            start: INIT.as_ptr() as usize,
            end: INIT.as_ptr() as usize + INIT.len(),
            zero_fill: 8,
            index_at: Box::leak(Box::new(u32::MAX)) as *mut u32 as usize,
        };
        let index = register_tls(template);
        // SAFETY: `register_tls` wrote the index through `index_at`.
        assert_eq!(unsafe { (template.index_at as *const u32).read() }, index);

        // SAFETY: `teb` is this thread's live TEB and `OFF_TLS_ARRAY` points to its TLS array.
        let block = unsafe {
            let array = *(teb.add(OFF_TLS_ARRAY) as *const *const AtomicUsize);
            (*array.add(index as usize)).load(Ordering::Acquire) as *const u8
        };
        assert!(
            !block.is_null(),
            "live thread must receive a TLS block for late-loaded DLL"
        );
        // SAFETY: `block` has `INIT.len() + zero_fill` bytes allocated by `alloc_tls_block`.
        let bytes = unsafe { std::slice::from_raw_parts(block, 16) };
        assert_eq!(&bytes[..8], &INIT);
        assert_eq!(&bytes[8..16], &[0u8; 8]);
    }

    #[test]
    fn a_guest_stack_is_what_was_asked_for_and_never_less_than_the_default() {
        assert_eq!(guest_stack_len(0), GUEST_STACK + GUEST_GUARD);
        assert_eq!(guest_stack_len(1 << 20), GUEST_STACK + GUEST_GUARD);
        assert_eq!(guest_stack_len(32 << 20), (32 << 20) + GUEST_GUARD);
        assert_eq!(
            guest_stack_len((32 << 20) + 1),
            (32 << 20) + (64 << 10) + GUEST_GUARD
        );
    }

    #[test]
    fn an_address_is_placed_in_a_stack_or_its_guard() {
        let stacks = [StackRange {
            what: "guest stack",
            id: 7,
            name: "title-thread".into(),
            low: 0x79_cb00_0000,
            limit: 0x79_cb01_0000,
            base: 0x79_cc01_0000,
        }];
        let at = |a: usize| stack_holding_in(&stacks, a);
        assert!(
            at(0x79_cb06_bcc8)
                .unwrap()
                .starts_with("the guest stack of thread \"title-thread\" id 7")
        );
        assert!(at(0x79_cb00_8000).unwrap().starts_with("the guard below"));
        assert_eq!(at(0x79_caff_fff8), None);
        assert_eq!(at(0x79_cc01_0000), None);
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn a_range_over_a_live_guest_stack_is_named() {
        std::thread::spawn(|| {
            request_guest_stack(0);
            let teb = current();
            // SAFETY: this thread's TEB.
            let base = unsafe { *(teb.add(OFF_STACK_BASE) as *const usize) };
            assert!(stack_overlapping(base - 0x10000, 0x8000).is_some());
            assert!(
                stack_overlapping(base - 8, 0x10_0000).is_some(),
                "straddling its top"
            );
            assert!(
                stack_overlapping(base, 0x1000).is_none_or(|s| !s.contains(&format!("{base:#x})")))
            );
        })
        .join()
        .unwrap();
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn a_thread_s_guest_stack_has_its_guard_and_is_listed_while_it_lives() {
        std::thread::spawn(|| {
            request_guest_stack(0);
            let teb = current();
            // SAFETY: this thread's TEB.
            let (base, limit) = unsafe {
                (
                    *(teb.add(OFF_STACK_BASE) as *const usize),
                    *(teb.add(OFF_STACK_LIMIT) as *const usize),
                )
            };
            assert!(stack_holding(base - 8).is_some_and(|s| s.starts_with("the guest stack")));
            if baremetal_core::switches::LAZY_BLOCKS.on() {
                assert_eq!(base - limit, GUEST_STACK);
                let low = limit - GUEST_GUARD;
                assert!(stack_holding(low).is_some_and(|s| s.starts_with("the guard below")));
                assert_eq!(
                    baremetal_platform::mem::query(low).map(|r| r.protect),
                    Some(baremetal_platform::mem::Protect::NO_ACCESS)
                );
            }
        })
        .join()
        .unwrap();
    }

    #[test]
    fn alloc_tls_block_accepts_zero_init_template_with_null_start() {
        let template = TlsTemplate {
            start: 0,
            end: 0,
            zero_fill: 16,
            index_at: 0,
        };
        let (block, layout) = alloc_tls_block(&template);
        assert!(!block.is_null());
        // SAFETY: `alloc_tls_block` allocated and zeroed `layout.size() >= 16` bytes.
        unsafe {
            assert_eq!(std::slice::from_raw_parts(block, 16), &[0u8; 16]);
            dealloc(block, layout);
        }
    }
}
