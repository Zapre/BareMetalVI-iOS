//! A watch on the title's pool of GPU command pages (`BAREMETAL_TRACE_COMMAND_PAGES`): says, within
//! milliseconds, when a link of a page's list is written over.
//!
//! What the title does (its executable, version 1.0.2.1, image offsets). At its graphics start it cuts one
//! buffer (216 pages of 128 KiB on the phone; the third of five regions of one reservation, +0x1e86440,
//! with sizes from the title's own words, no host answer) into pages for the command data its threads record
//! (+0x247ac20: the buffer's address at +0x75df1b8, a descriptor of 0x58 bytes a page at +0x75df1c0, the
//! page count at +0x75df1c8, a page's size at +0x75df1cc). The command allocators whose lists recorded into
//! a page are kept as a list of nodes of 24 bytes, `{next, allocator record, generation}`, inside the page
//! among the data (+0x188430 pushes one, +0x4e9b480 leaves one at the page's end); the list's head is in
//! the page's descriptor at +0x48, and the descriptor's count at +0x24 goes up each time the page is taken
//! again (+0x5c280). A page is given back when its references reach 0 (+0x4da9f80) and can be taken again
//! once the fence value in its descriptor is reached (+0x4dad040: `ID3D12Fence::GetCompletedValue`).
//! Before it is used again +0x4e9b480 walks its list and has each allocator reset that was not since
//! (+0x4e9b530: `ID3D12CommandAllocator::Reset`).
//!
//! On a phone that walk read a link of 1 at the world's first frames, twice in two runs: the title faulted
//! at +0x4e9b480 reading address 9 and took it for a crash. A link is only ever 0 or a node of the same
//! page, so something wrote over the node between the title's write and the walk, and the fault comes long
//! after the write. This watch walks every page's list every few milliseconds, reading only, and logs the
//! first bad link of each node with the words around it: what was written over it says who wrote.
//!
//! The title changes the lists while they are read. A page taken again meanwhile gives a link that is not
//! one: so a bad link counts only if the page's head and count are the same after the walk as before it.

#[cfg(target_vendor = "apple")]
use super::command_page_trap::{Asked, Trap};
use std::collections::HashSet;
#[cfg(target_vendor = "apple")]
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

/// The function that sets the pool up, and its first bytes (compared before anything is read).
const SETUP: usize = 0x247_AC20;
const SETUP_BYTES: [u8; 24] = [
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x44, 0x89, 0xc0, 0x48, 0x89, 0x0d, 0x87, 0x45, 0x16, 0x05, 0x89,
    0x15, 0x91, 0x45, 0x16, 0x05, 0x44,
];
const POOL_BASE: usize = 0x75D_F1B8;
const DESCRIPTORS: usize = 0x75D_F1C0;
const COUNT: usize = 0x75D_F1C8;
const PAGE_SIZE: usize = 0x75D_F1CC;
/// A descriptor, and in it the page's count of uses (four bytes) and its list's head.
pub(super) const DESCRIPTOR: u64 = 0x58;
pub(super) const USES: u64 = 0x24;
const HEAD: u64 = 0x48;
/// What the page waits for (+0x4a5a, +0x5c280, +0x4dad000): [`IN_USE`] while a thread records into it,
/// [`FREE`] when it can be taken, else the fence value of a queue (its number in the top byte) that
/// `GetCompletedValue` must reach before it is taken again. And who holds it: its references (four bytes;
/// the page is given back when they reach 0, +0x4da9f80) and the allocator that took it.
pub(super) const STATE: u64 = 0x18;
pub(super) const REFERENCES: u64 = 0x20;
pub(super) const OWNER: u64 = 0x40;
pub(super) const IN_USE: u64 = u64::MAX - 1;
pub(super) const FREE: u64 = u64::MAX;
/// The longest list walked: a page has a node a command list that used it, a handful.
const LONGEST: u32 = 4096;

/// The pool as the title's words have it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pool {
    pub base: u64,
    pub descriptors: u64,
    pub count: u32,
    pub page: u32,
}

/// A link that is neither 0 nor a node of its page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Bad {
    pub page: u32,
    /// The node whose `next` is bad (the descriptor's head field itself if the head is bad).
    pub node: u64,
    pub link: u64,
    /// How many nodes of the list came before it.
    pub at: u32,
    /// The page's state, references and uses when the link was read: whether a thread was recording
    /// into the page then or it had been given back.
    pub state: u64,
    pub references: u32,
    pub uses: u32,
}

impl Bad {
    /// What [`Bad::state`] says of the page.
    pub fn held(&self) -> &'static str {
        match self.state {
            IN_USE => "in use: a thread is recording into the page, so its own writes cover a node its list still names",
            FREE => "free: nothing of the title's writes into the page now",
            _ => "given back and waiting for a fence: nothing of the title's writes into the page now",
        }
    }
}

/// Whether `link` can be a node of the page at `[page, page + size)`.
fn a_node(link: u64, page: u64, size: u64) -> bool {
    link.is_multiple_of(8) && link >= page && link - page <= size.saturating_sub(24)
}

/// The bad links of the pool's lists. `read` gives the eight bytes at a title address.
pub fn check(pool: &Pool, read: &dyn Fn(u64) -> u64) -> Vec<Bad> {
    let mut bad = Vec::new();
    let size = u64::from(pool.page);
    for i in 0..pool.count {
        let descriptor = pool.descriptors + u64::from(i) * DESCRIPTOR;
        let page = pool.base + u64::from(i) * size;
        let state = |read: &dyn Fn(u64) -> u64| (read(descriptor + HEAD), read(descriptor + USES) as u32);
        let before = state(read);
        let (mut from, mut link, mut at) = (descriptor + HEAD, before.0, 0);
        let found = loop {
            if link == 0 || at == LONGEST {
                break None;
            }
            if !a_node(link, page, size) {
                let references = read(descriptor + REFERENCES) as u32;
                break Some(Bad { page: i, node: from, link, at, state: read(descriptor + STATE), references, uses: before.1 });
            }
            (from, link, at) = (link, read(link), at + 1);
        };
        // The title took the page again while its list was read: what was read is no list.
        if let Some(found) = found
            && state(read) == before
        {
            bad.push(found);
        }
    }
    bad
}

/// The switch's value: milliseconds between two looks, 1 to 1000; unset, empty, `0` or `off` is off.
pub fn parse(raw: Option<&str>) -> Result<Option<Duration>, String> {
    match raw.map(str::trim) {
        None | Some("" | "0" | "off") => Ok(None),
        Some(v) => match v.parse::<u64>() {
            Ok(ms) if (1..=1000).contains(&ms) => Ok(Some(Duration::from_millis(ms))),
            _ => Err(format!("BAREMETAL_TRACE_COMMAND_PAGES={v}: milliseconds from 1 to 1000, or 0")),
        },
    }
}

/// The pool, once the title has set it up: `None` before, and for another build of the title.
///
/// # Safety
/// `base` is the mapped image of the title.
pub(super) unsafe fn pool_in(base: usize) -> Option<Pool> {
    // SAFETY: the caller's promise; the words lie in the image's data.
    unsafe {
        if std::slice::from_raw_parts((base + SETUP) as *const u8, SETUP_BYTES.len()) != SETUP_BYTES {
            return None;
        }
        let pool = Pool {
            base: ((base + POOL_BASE) as *const u64).read_volatile(),
            descriptors: ((base + DESCRIPTORS) as *const u64).read_volatile(),
            count: ((base + COUNT) as *const u32).read_volatile(),
            page: ((base + PAGE_SIZE) as *const u32).read_volatile(),
        };
        (pool.base != 0 && pool.descriptors != 0 && pool.count != 0 && pool.page >= 64).then_some(pool)
    }
}

/// Whether `[at, at + len)` is mapped and readable.
#[cfg(target_vendor = "apple")]
pub(super) fn readable(at: u64, len: u64) -> bool {
    use baremetal_platform::mem::{self, Protect};
    let (mut next, end) = (at as usize, (at + len) as usize);
    while next < end {
        match mem::query(next) {
            Some(r) if r.protect.0 & Protect::READ.0 != 0 => next = r.base + r.len,
            _ => return false,
        }
    }
    true
}

/// The pool once [`watch`] has found it, for [`host_write`]: its address (0 until then), its descriptors, the
/// page count and a page's size.
#[cfg(target_vendor = "apple")]
static KNOWN: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// A write into title memory that goes through the host: `[at, at + len)`, by `what` (a storage read's
/// destination, `ReadFile`'s buffer, the title's own `memcpy`). If it lands in the command pages it is
/// logged with the state of the page it starts in and the calls it came from: a write into a page that
/// was given back is what covers the nodes of its list. `title` says the bytes are the title's own (its
/// `memcpy`): those are logged only for a page that is not in use, where the title should not be writing.
/// One atomic load while the watch is off or the pool not yet known.
#[cfg(target_vendor = "apple")]
pub(crate) fn host_write(what: &'static str, at: usize, len: usize, title: bool) {
    let base = KNOWN[0].load(Ordering::Relaxed);
    if base == 0 || len == 0 {
        return;
    }
    let (descriptors, count, page) = (KNOWN[1].load(Ordering::Relaxed), KNOWN[2].load(Ordering::Relaxed), KNOWN[3].load(Ordering::Relaxed));
    let (at, len) = (at as u64, len as u64);
    if at >= base + count * page || at + len <= base {
        return;
    }
    if !title {
        // The kernel does this write: into a page the trap has made read-only it would fail.
        super::command_page_trap::host_opens(at, len);
    }
    let first = at.saturating_sub(base) / page;
    let descriptor = descriptors + first * DESCRIPTOR;
    // SAFETY: the descriptors were seen readable when the pool was found, and the title never frees them.
    let (state, uses) = unsafe { (((descriptor + STATE) as *const u64).read_unaligned(), ((descriptor + USES) as *const u32).read_unaligned()) };
    if title && state == IN_USE {
        return;
    }
    static SAID: AtomicU32 = AtomicU32::new(0);
    let n = SAID.fetch_add(1, Ordering::Relaxed) + 1;
    if n > 64 && !n.is_power_of_two() {
        return;
    }
    let held = match state {
        IN_USE => "in use",
        FREE => "free",
        _ => "given back and waiting for a fence",
    };
    let end = (at + len - 1).saturating_sub(base) / page;
    tracing::warn!(
        "command pages: {what} writes {len} bytes at {at:#x} into them: page {first} ({:#x} into it) to page {end}; page {first} is {held} (state {state:#x}, taken {uses} times); thread {:?}; called from {} (write {n})",
        at.saturating_sub(base) % page,
        std::thread::current().name().unwrap_or("?"),
        callers(),
    );
}

/// The calls the current thread is in, innermost first, named as the stall report names them.
#[cfg(target_vendor = "apple")]
pub(crate) fn callers() -> String {
    #[cfg(target_arch = "aarch64")]
    {
        let fp: u64;
        // SAFETY: reads the frame pointer register.
        unsafe { std::arch::asm!("mov {}, x29", out(reg) fp, options(nomem, nostack, preserves_flags)) };
        let mut frames = [0u64; crate::guest_stack::MAX_FRAMES];
        let n = crate::guest_stack::walk_some(fp, &mut frames, 14);
        let mut text = String::new();
        for (i, &frame) in frames[..n].iter().enumerate() {
            if i > 0 {
                text.push_str(" < ");
            }
            crate::stall::host_frame(&mut text, frame);
        }
        text
    }
    #[cfg(not(target_arch = "aarch64"))]
    String::new()
}

/// The other title addresses that show the memory of `[at, at + len)`, if there are any: how many 64 KiB
/// pieces, and the first few as `address also at address`.
#[cfg(target_vendor = "apple")]
fn other_views(at: u64, len: u64) -> Option<String> {
    let mut others = Vec::new();
    super::xmem_physical::aliases(at as usize, len as usize, &mut others);
    if others.is_empty() {
        return None;
    }
    let first: Vec<String> = others.iter().take(8).map(|(page, other)| format!("{page:#x} also at {other:#x}")).collect();
    Some(format!("{} pieces of 64 KiB ({})", others.len(), first.join(", ")))
}

/// Starts the watch if the switch asks for it, and has the GPU side log the value writes into the command
/// pages if its switch does (`BAREMETAL_TRACE_VALUE_WRITES`: only this module knows where the pages are).
/// Once; it costs a thread that reads.
#[cfg(target_vendor = "apple")]
pub fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let raw = baremetal_core::switches::TRACE_COMMAND_PAGES.var().ok();
        let every = parse(raw.as_deref()).unwrap_or_else(|why| {
            tracing::warn!("command pages: {why}; not watched");
            None
        });
        let values = baremetal_core::switches::TRACE_VALUE_WRITES.var().is_ok_and(|v| !matches!(v.trim(), "" | "0"));
        let raw = baremetal_core::switches::TRAP_COMMAND_PAGES.var().ok();
        let trap = super::command_page_trap::parse(raw.as_deref()).unwrap_or_else(|why| {
            tracing::warn!("command pages: {why}; no trap");
            Asked::Off
        });
        // The trap is the watch's work too: it looks every 5 ms if the watch was not asked for itself.
        let every = every.or((trap != Asked::Off).then_some(Duration::from_millis(5)));
        if every.is_none() && !values {
            return;
        }
        let spawned = std::thread::Builder::new().name("command pages".into()).spawn(move || {
            crate::thread_class::bookkeeping();
            watch(every, values, trap)
        });
        if let Err(error) = spawned {
            tracing::warn!(%error, "command pages: no thread for the watch");
        }
    });
}

#[cfg(target_vendor = "apple")]
fn watch(every: Option<Duration>, values: bool, asked: Asked) {
    // The title's image, then its pool: both come during the boot.
    let pool = loop {
        std::thread::sleep(Duration::from_millis(200));
        let Some(image) = super::stream_budget::image() else {
            continue;
        };
        let Some(image) = image else {
            tracing::warn!("command pages: the title is not the build whose pool is known; not watched");
            return;
        };
        // SAFETY: the known build's mapped image.
        if let Some(pool) = unsafe { pool_in(image) } {
            break pool;
        }
    };
    let (all, lists) = (u64::from(pool.count) * u64::from(pool.page), u64::from(pool.count) * DESCRIPTOR);
    tracing::info!(
        pages = pool.count,
        page_kib = pool.page >> 10,
        base = format_args!("{:#x}", pool.base),
        mib = all >> 20,
        "command pages: the title's GPU command pages"
    );
    // How far the pool's own mapping of the pages is from the title's addresses, once the GPU side keeps
    // what it sets up over them (it speaks of title memory by the pools' own mappings).
    let mut in_pool = None;
    let mut own_mapping = None;
    if values || asked == Asked::Both {
        own_mapping = super::xmem_physical::in_pool(pool.base as usize, all as usize).map(|at| (at as u64).wrapping_sub(pool.base));
    }
    if values {
        match super::xmem_physical::in_pool(pool.base as usize, all as usize) {
            Some(at) => {
                in_pool = Some((at as u64).wrapping_sub(pool.base));
                baremetal_gpu::native::watch_value_writes(at, all as usize);
                tracing::info!(
                    title = format_args!("{:#x}", pool.base),
                    pool = format_args!("{at:#x}"),
                    "command pages: the GPU side logs the value writes into them (BAREMETAL_TRACE_VALUE_WRITES); its addresses are the pool's, {:#x} from the title's",
                    (at as u64).wrapping_sub(pool.base)
                );
            }
            None => tracing::warn!(
                "command pages: their buffer is not one run of a pool's pages; the GPU side is not told where they are (BAREMETAL_TRACE_VALUE_WRITES)"
            ),
        }
    }
    let Some(every) = every else {
        return;
    };
    // From here on the host's own writes into the pages are logged too (`host_write`).
    let mut trap = None::<Trap>;
    if readable(pool.descriptors, lists) {
        KNOWN[1].store(pool.descriptors, Ordering::Relaxed);
        KNOWN[2].store(u64::from(pool.count), Ordering::Relaxed);
        KNOWN[3].store(u64::from(pool.page), Ordering::Relaxed);
        // The address last: it is what `host_write` asks first.
        KNOWN[0].store(pool.base, Ordering::Release);
        // `BAREMETAL_TRAP_COMMAND_PAGES`: a given-back page is read-only until it is taken again.
        if readable(pool.base, all) {
            trap = Trap::start(asked, pool.base, pool.descriptors, pool.count, pool.page, own_mapping);
        }
    }
    tracing::info!(
        every_ms = every.as_millis() as u64,
        "command pages: their lists are watched (BAREMETAL_TRACE_COMMAND_PAGES)"
    );
    // A store through another view of the same memory goes by an address nobody watches or traps.
    match other_views(pool.base, all) {
        None => tracing::info!("command pages: no other title address shows their memory: a store by the title's code goes by the addresses watched"),
        Some(others) => tracing::warn!("command pages: their memory is shown at other title addresses too, and a store through those is not trapped: {others}"),
    }
    // A descriptor's count of uses is not at a multiple of eight: unaligned reads.
    // SAFETY: both ranges are seen readable before each look, and a node is read only where `check` found
    // it inside a page.
    let read = |at: u64| unsafe { (at as *const u64).read_unaligned() };
    let mut said: HashSet<Bad> = HashSet::new();
    let (began, mut looks) = (std::time::Instant::now(), 0u64);
    loop {
        std::thread::sleep(every);
        if !readable(pool.base, all) || !readable(pool.descriptors, lists) {
            tracing::warn!("command pages: the pool or its descriptors are no longer readable; the watch ends");
            if let Some(trap) = trap.as_mut() {
                trap.end();
            }
            return;
        }
        looks += 1;
        if let Some(trap) = trap.as_mut() {
            trap.look(&read);
        }
        for bad in check(&pool, &read) {
            if said.len() >= 64 || !said.insert(bad) {
                continue;
            }
            let page = pool.base + u64::from(bad.page) * u64::from(pool.page);
            // The node and what lies before it: the end of whatever was written over it.
            let inside = bad.node >= page && bad.node < page + u64::from(pool.page);
            let around = |from: i64, n: i64| -> Vec<String> {
                (0..n)
                    .map(|k| bad.node.wrapping_add_signed(from + 8 * k))
                    // Past the page's end too: what was written may run on into the next page.
                    .map(|at| if inside && at >= pool.base && at + 8 <= pool.base + all { format!("{:x}", read(at)) } else { "-".into() })
                    .collect()
            };
            tracing::error!(
                "command pages: a link of page {}'s list was written over: node {:#x} ({:#x} into its page at {:#x}, number {} of the list) has next={:#x}; the page is {} (state {:#x}, {} references, taken {} times, owner {:#x}); the 16 words before the node {:?}, the node and 5 words after {:?}; look {} at {} ms, {} ms since the look before",
                bad.page,
                bad.node,
                bad.node.wrapping_sub(page),
                page,
                bad.at,
                bad.link,
                bad.held(),
                bad.state,
                bad.references,
                bad.uses,
                read(pool.descriptors + u64::from(bad.page) * DESCRIPTOR + OWNER),
                around(-128, 16),
                around(0, 8),
                looks,
                began.elapsed().as_millis(),
                every.as_millis(),
            );
            if let Some(others) = other_views(page, u64::from(pool.page)) {
                tracing::error!("command pages: page {}'s memory is shown at other title addresses too: {others}", bad.page);
            }
            // What the GPU side has set up over the page before, this page and the page after: a view
            // that ends just before the bytes written over is the one to look for.
            if let Some(shift) = in_pool {
                let size = u64::from(pool.page);
                let (from, to) = (page.saturating_sub(size).max(pool.base), (page + 2 * size).min(pool.base + all));
                tracing::error!(
                    "command pages: over pages {} to {} (title {:#x} to {:#x}, pool {:#x} to {:#x}) the GPU side has: {}",
                    (from - pool.base) / size,
                    (to - pool.base) / size - 1,
                    from,
                    to,
                    from.wrapping_add(shift),
                    to.wrapping_add(shift),
                    baremetal_gpu::native::what_covers(from.wrapping_add(shift) as usize, (to - from) as usize),
                );
            } else {
                tracing::error!(
                    "command pages: what the GPU side has over the page is not asked (BAREMETAL_TRACE_VALUE_WRITES is off, or the pages are not one run of a pool)"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    const POOL: Pool = Pool { base: 0x7000_0000, descriptors: 0x5000_0000, count: 3, page: 0x1_0000 };

    fn memory(words: &[(u64, u64)]) -> RefCell<HashMap<u64, u64>> {
        RefCell::new(words.iter().copied().collect())
    }

    #[test]
    fn a_link_that_is_no_node_of_its_page_is_found() {
        let (d, p) = (POOL.descriptors, POOL.base);
        // Page 0: two nodes, sound. Page 1: its second node's link is 1. Page 2: empty.
        let m = memory(&[
            (d + HEAD, p + 0x100),
            (p + 0x100, p + 0xffe8),
            (p + 0xffe8, 0),
            (d + DESCRIPTOR + HEAD, p + 0x1_0200),
            (p + 0x1_0200, p + 0x1_0400),
            (p + 0x1_0400, 1),
        ]);
        let read = |at: u64| m.borrow().get(&at).copied().unwrap_or(0);
        let found = check(&POOL, &read);
        assert_eq!(found, [Bad { page: 1, node: p + 0x1_0400, link: 1, at: 2, state: 0, references: 0, uses: 0 }]);
        assert!(found[0].held().starts_with("given back"));
        // A head that points into another page, and a link that is not a multiple of 8.
        m.borrow_mut().insert(d + 2 * DESCRIPTOR + HEAD, p + 0x100);
        m.borrow_mut().insert(p + 0x1_0400, p + 0x1_0404);
        // Page 1 is in use, with two references, taken five times.
        m.borrow_mut().insert(d + DESCRIPTOR + STATE, IN_USE);
        m.borrow_mut().insert(d + DESCRIPTOR + REFERENCES, 2);
        m.borrow_mut().insert(d + DESCRIPTOR + USES, 5);
        let found = check(&POOL, &read);
        assert_eq!(
            found,
            [
                Bad { page: 1, node: p + 0x1_0400, link: p + 0x1_0404, at: 2, state: IN_USE, references: 2, uses: 5 },
                Bad { page: 2, node: d + 2 * DESCRIPTOR + HEAD, link: p + 0x100, at: 0, state: 0, references: 0, uses: 0 },
            ]
        );
        assert!(found[0].held().starts_with("in use"));
        // A node must leave room for its 24 bytes at the page's end.
        assert!(a_node(p + 0xffe8, p, 0x1_0000) && !a_node(p + 0xfff0, p, 0x1_0000) && !a_node(p - 8, p, 0x1_0000));
    }

    #[test]
    fn a_page_taken_again_while_its_list_is_read_is_not_reported() {
        let (d, p) = (POOL.descriptors, POOL.base);
        let m = memory(&[(d + HEAD, p + 0x100), (p + 0x100, 0x4242)]);
        // The title takes the page again right after the bad link is read: its count goes up.
        let reads = std::cell::Cell::new(0);
        let read = |at: u64| {
            reads.set(reads.get() + 1);
            if at == p + 0x100 {
                m.borrow_mut().insert(d + USES, 7 << 32 >> 32);
            }
            m.borrow().get(&at).copied().unwrap_or(0)
        };
        assert_eq!(check(&POOL, &read), []);
        // Unchanged the next time round, it is reported.
        assert_eq!(check(&POOL, &read), [Bad { page: 0, node: p + 0x100, link: 0x4242, at: 1, state: 0, references: 0, uses: 7 }]);
    }

    #[test]
    fn the_switch_is_a_number_of_milliseconds() {
        assert_eq!(parse(None), Ok(None));
        assert_eq!(parse(Some("0")), Ok(None));
        assert_eq!(parse(Some(" off ")), Ok(None));
        assert_eq!(parse(Some("5")), Ok(Some(Duration::from_millis(5))));
        assert!(parse(Some("1001")).is_err() && parse(Some("fast")).is_err());
    }
}
