//! `BAREMETAL_STRIPE_WATCH`: finds title memory written over with `{x, 1, 1}` words, and says when the title
//! took and gave back that memory and what the GPU side last wrote there.
//!
//! The GPU's dispatch arguments, `{x, 1, 1}` in 32-byte records, have turned up in a vtable (launch
//! 1797390108), over a job ring's sequence words (1797401838, workers spinning in the push) and over a link of
//! a command page's list of fence nodes (1797404838, +0x4e9b480 reading address 1). Each time the fault came
//! long after the write. This watch reads, never writes:
//!
//! * the title's GPU command pages ([`super::command_pages`]): every [`STEP`] each page's state and count of
//!   uses, kept as its last [`KEPT`] changes (taken, recording, given back to wait for a fence value of a
//!   queue, free) with the time and the title's frame; every [`LISTS_EVERY`] steps their lists of fence
//!   nodes, and a link that is neither 0 nor a node of its page is a victim;
//! * the title's job rings ([`crate::stall::sub_queues`]): every [`RINGS_EVERY`] steps the sequence words of
//!   every sub-queue up to its queue's highest, and words of 0 or 1 off the ring's pattern on two looks in a
//!   row are a victim;
//! * the title's pool of small objects ([`OBJECT_POOL`]): its head every step, its slab with the rings, and a
//!   block in use (one its free list does not reach) whose first word is no vtable, on two looks, is a victim.
//!
//! For a victim it writes one line: what was found and the words around it, how many `{x, 1, 1}` records the
//! 64 KiB page holds, the command page's changes with their ages, the physical page under it and the title
//! addresses that showed that page before (`xmem_moves`, kept while this watch runs), and what the GPU side
//! says of its writes there (`baremetal_core::stripe`). At most [`LINES_PER_MINUTE`] lines a minute, one per
//! victim.
//!
//! Each second it also says which pieces of the pools' own mappings only the title's CPU code writes (the
//! command pages, the job rings' sub-queues up to each queue's highest), for a GPU write guard
//! (`baremetal_core::stripe::cpu_only`).

use super::command_pages::{DESCRIPTOR, FREE, IN_USE, STATE, USES};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// How often the command pages' states are read.
const STEP: Duration = Duration::from_millis(10);
/// Steps between two walks of the command pages' lists, and between two looks at the job rings.
const LISTS_EVERY: u32 = 2;
const RINGS_EVERY: u32 = 100;
/// Changes kept per command page.
const KEPT: usize = 8;
/// Lines written at most each minute.
const LINES_PER_MINUTE: u32 = 20;
/// A title page, as the physical-page views count them.
const PAGE: usize = 0x1_0000;

/// `BAREMETAL_STRIPE_WATCH`: `on`/`1` or `off`/`0`; unset or empty is off. It was on on iOS while the stripes
/// were hunted (12 to 17 Dec 2026): its thread reads the command pages every 10 ms, 3 to 18 % of a core for as
/// long as the title runs, which a build meant to play does not pay unasked.
pub fn parse(raw: Option<&str>) -> Result<bool, String> {
    match raw.map(str::trim) {
        None | Some("") | Some("off" | "0") => Ok(false),
        Some("on" | "1") => Ok(true),
        Some(other) => Err(format!("BAREMETAL_STRIPE_WATCH={other}: expected on or off; off")),
    }
}

/// What a command page did, as the watch saw it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    /// Taken again: its count of uses became this.
    Taken(u32),
    /// A thread records into it.
    Recording,
    /// Given back: it waits for this fence value of this queue before it is taken again.
    GivenBack { queue: u8, value: u64 },
    /// It can be taken.
    Free,
}

fn change_of(state: u64) -> Change {
    match state {
        IN_USE => Change::Recording,
        FREE => Change::Free,
        value => Change::GivenBack { queue: (value >> 56) as u8, value: value & 0x00ff_ffff_ffff_ffff },
    }
}

#[derive(Clone, Copy, Debug)]
struct Seen {
    when: Instant,
    frame: Option<u64>,
    change: Change,
}

/// A command page's last changes ([`KEPT`]), oldest first.
#[derive(Debug, Default)]
struct Life {
    state: Option<u64>,
    uses: u32,
    seen: VecDeque<Seen>,
}

impl Life {
    /// The page's state and count of uses read now.
    fn observe(&mut self, state: u64, uses: u32, when: Instant, frame: Option<u64>) {
        if self.state.is_some() && uses != self.uses {
            self.push(Seen { when, frame, change: Change::Taken(uses) });
        }
        if self.state != Some(state) {
            self.push(Seen { when, frame, change: change_of(state) });
        }
        (self.state, self.uses) = (Some(state), uses);
    }

    fn push(&mut self, seen: Seen) {
        if self.seen.len() == KEPT {
            self.seen.pop_front();
        }
        self.seen.push_back(seen);
    }

    /// The changes, oldest first, with how long ago and at which frame.
    fn text(&self, now: Instant) -> String {
        if self.seen.is_empty() {
            return "no change seen".to_string();
        }
        let changes: Vec<String> = self
            .seen
            .iter()
            .map(|s| {
                let what = match s.change {
                    Change::Taken(uses) => format!("taken (use {uses})"),
                    Change::Recording => "recorded into".to_string(),
                    Change::GivenBack { queue, value } => format!("given back to wait for value {value:#x} of queue {queue}"),
                    Change::Free => "free".to_string(),
                };
                let frame = s.frame.map_or_else(String::new, |f| format!(", frame {f}"));
                format!("{what} {:.3} s ago{frame}", now.saturating_duration_since(s.when).as_secs_f64())
            })
            .collect();
        changes.join("; ")
    }
}

/// The `{x, 1, 1}` records in `words` (dwords): a word then two words of 1, the first under 2^16 (a count of
/// groups). How many, and the dword offset of the first.
fn stripe_records(words: &[u32]) -> (usize, Option<usize>) {
    let mut count = 0;
    let mut first = None;
    for (i, w) in words.windows(3).enumerate() {
        if w[0] < 0x1_0000 && w[1] == 1 && w[2] == 1 {
            count += 1;
            first.get_or_insert(i);
        }
    }
    (count, first)
}

/// Lines written this minute, against [`LINES_PER_MINUTE`].
#[derive(Debug)]
struct Lines {
    minute: Instant,
    written: u32,
    held: u32,
}

impl Lines {
    fn new(now: Instant) -> Lines {
        Lines { minute: now, written: 0, held: 0 }
    }

    /// Whether a line may be written at `now`; if so, how many were held back since the last.
    fn may(&mut self, now: Instant) -> Option<u32> {
        if now.saturating_duration_since(self.minute) >= Duration::from_secs(60) {
            (self.minute, self.written) = (now, 0);
        }
        if self.written < LINES_PER_MINUTE {
            self.written += 1;
            Some(std::mem::take(&mut self.held))
        } else {
            self.held += 1;
            None
        }
    }
}

/// A job ring's words off the pattern as two looks in a row must agree on them: queue, sub-queue, first slot
/// off, and how many are 0 or 1.
type RingMark = (usize, usize, usize, usize);

/// Whether a sub-queue's check is a victim this look: words of 0 or 1 off the pattern, the same as last look.
fn ring_victim(last: Option<&RingMark>, now: &RingMark) -> bool {
    now.3 > 0 && last == Some(now)
}

/// The title's pool of small objects at image offset +0x7c17978 (its executable, version 1.0.2.1; the 0x1c8-byte
/// object whose vtable became 0x100000001 in launch 1797390108 came from it): one slab and a lock-free list of
/// free blocks by index. +0 the head, changed by one compare-and-swap at every take (+0x4e96700) and every free
/// (+0x4eca860): bits 0-31 a count of changes, 32-47 the first free block's index (0xffff: none), 48-63 the
/// count of free blocks. +8 the slab, +0x10 the count of blocks, +0x14 a block's size. A free block's first two
/// bytes are the next free index; the free writes nothing else, so a freed object keeps the rest of its vtable.
const OBJECT_POOL: usize = 0x7C1_7978;
/// No free block.
const NO_BLOCK: u16 = 0xffff;
/// The most of the slab read at one look.
const SLAB_MOST: usize = 64 << 20;

/// The object pool's head word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Head {
    changes: u32,
    first: u16,
    free: u16,
}

fn head_of(word: u64) -> Head {
    Head { changes: word as u32, first: (word >> 32) as u16, free: (word >> 48) as u16 }
}

/// When the pool's head showed each block freed (it became the first free block) and taken (the first free
/// block left the list). Several changes between two looks show only as their sum, so a block's last change
/// may be missing.
#[derive(Debug, Default)]
struct Blocks {
    last: Option<Head>,
    freed: std::collections::HashMap<u16, (Instant, Option<u64>)>,
    taken: std::collections::HashMap<u16, (Instant, Option<u64>)>,
}

impl Blocks {
    fn observe(&mut self, head: Head, when: Instant, frame: Option<u64>) {
        if let Some(last) = self.last.filter(|last| *last != head) {
            if head.free > last.free && head.first != NO_BLOCK {
                self.freed.insert(head.first, (when, frame));
            } else if head.free < last.free && last.first != NO_BLOCK {
                self.taken.insert(last.first, (when, frame));
            }
        }
        self.last = Some(head);
    }

    fn text(&self, block: u16, now: Instant) -> String {
        let ago = |what: &str, seen: Option<&(Instant, Option<u64>)>| {
            seen.map(|(when, frame)| {
                let frame = frame.map_or_else(String::new, |f| format!(" (frame {f})"));
                format!("{what} {:.3} s ago{frame}", now.saturating_duration_since(*when).as_secs_f64())
            })
        };
        match (ago("freed", self.freed.get(&block)), ago("taken", self.taken.get(&block))) {
            (None, None) => "not seen freed or taken since the watch began".to_string(),
            (Some(one), None) | (None, Some(one)) => one,
            (Some(freed), Some(taken)) => format!("{freed}, {taken}"),
        }
    }
}

/// The blocks on the pool's free list in `slab` (a copy of `count` blocks of `size` bytes), walked from `first` by
/// the index in each free block's first two bytes. A free block keeps whatever lay above those two bytes, old
/// bytes of a fresh slab included (build 1757: blocks of a new slab, the low 16 bits counting 2, 3, 4 under
/// garbage), so only the list says which blocks are free. `None` when the walk is no list (an index past the
/// slab, a block met twice, more steps than blocks): the copy was made while the list changed, or it is broken.
fn free_blocks(slab: &[u8], size: usize, count: usize, first: u16) -> Option<Vec<bool>> {
    let mut free = vec![false; count];
    let mut next = first;
    for _ in 0..=count {
        if next == NO_BLOCK {
            return Some(free);
        }
        let i = usize::from(next);
        if i >= count || free[i] {
            return None;
        }
        free[i] = true;
        let at = i * size;
        next = u16::from_le_bytes([*slab.get(at)?, *slab.get(at + 1)?]);
    }
    None
}

/// Whether a block the free list does not hold (one in use) starts as an object of the pool's does: a vtable in
/// the title's image, or what a take leaves until the constructor writes one (an old vtable whose low 16 bits
/// are a free index).
fn live_word_ok(word: u64, in_image: &dyn Fn(u64) -> bool) -> bool {
    in_image(word) || in_image(word & !0xffff)
}

/// Starts the watch if the switch asks for it (once): a thread that reads.
pub(crate) fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let raw = baremetal_core::switches::STRIPE_WATCH.var().ok();
        let on = parse(raw.as_deref()).unwrap_or_else(|why| {
            tracing::warn!("{why}");
            false
        });
        if !on {
            return;
        }
        // The pages' earlier addresses, for the lines.
        super::xmem_moves::keep_always();
        #[cfg(target_vendor = "apple")]
        {
            let spawned = std::thread::Builder::new().name("stripe watch".into()).spawn(|| {
                crate::thread_class::bookkeeping();
                run();
            });
            if let Err(error) = spawned {
                tracing::warn!(%error, "stripe watch: no thread");
            }
        }
    });
}

/// What lies under title address `at` for a line: the physical page and its earlier addresses, and what the
/// GPU side says of its writes over `[at, at + len)`.
#[cfg(target_vendor = "apple")]
fn under(at: usize, len: usize, now: Instant) -> String {
    let physical = super::xmem_physical::page_under(at).map_or_else(
        || "no physical-page view shows it".to_string(),
        |page| super::xmem_moves::earlier_text(&page, now),
    );
    let gpu = super::xmem_physical::in_pool(at, len).map_or_else(
        || "GPU side: not pool memory".to_string(),
        |pool_at| baremetal_core::stripe::gpu_history(pool_at, len),
    );
    format!("{physical}; {gpu}")
}

/// The `{x, 1, 1}` records of the 64 KiB page `at` lies in, for a line.
#[cfg(target_vendor = "apple")]
fn page_records(at: usize) -> String {
    let start = at & !(PAGE - 1);
    let mut bytes = vec![0u8; PAGE];
    if !baremetal_loader::native::read_into(start, &mut bytes) {
        return "its 64 KiB page unreadable".to_string();
    }
    let words: Vec<u32> = bytes.as_chunks::<4>().0.iter().map(|w| u32::from_le_bytes(*w)).collect();
    match stripe_records(&words) {
        (0, _) => format!("no {{x,1,1}} record in its 64 KiB page at {start:#x}"),
        (n, first) => format!(
            "{n} {{x,1,1}} records in its 64 KiB page at {start:#x}, the first at +{:#x}",
            first.unwrap_or(0) * 4
        ),
    }
}

/// The eight bytes words of `[at, at + 8 * n)`, read by the kernel: `-` where unreadable.
#[cfg(target_vendor = "apple")]
fn words_at(at: usize, n: usize) -> String {
    let words: Vec<String> = (0..n)
        .map(|k| baremetal_loader::native::read_word(at + 8 * k).map_or_else(|| "-".to_string(), |w| format!("{w:x}")))
        .collect();
    words.join(" ")
}

/// The pieces of pools' own mappings under title memory `[at, at + len)`, 64 KiB at a time (the title's pages
/// may lie anywhere in a pool, or in several), for `baremetal_core::stripe::set_cpu_only`.
#[cfg(target_vendor = "apple")]
fn pool_ranges(at: usize, len: usize, out: &mut Vec<(usize, usize)>) {
    let end = at.saturating_add(len);
    let mut from = at;
    while from < end {
        let to = ((from & !(PAGE - 1)) + PAGE).min(end);
        if let Some(pool_at) = super::xmem_physical::in_pool(from, to - from) {
            out.push((pool_at, to - from));
        }
        from = to;
    }
}

#[cfg(target_vendor = "apple")]
fn run() {
    use std::collections::{HashMap, HashSet};
    // The title's image, then its command pages: both come during the boot.
    let (image, pool) = loop {
        std::thread::sleep(Duration::from_millis(200));
        let Some(image) = super::stream_budget::image() else {
            continue;
        };
        let Some(image) = image else {
            tracing::warn!("stripe watch: the title is not the build whose structures are known; not watched");
            return;
        };
        // SAFETY: the known build's mapped image.
        if let Some(pool) = unsafe { super::command_pages::pool_in(image) } {
            break (image, pool);
        }
    };
    let (all, lists) = (u64::from(pool.count) * u64::from(pool.page), u64::from(pool.count) * DESCRIPTOR);
    tracing::info!(
        pages = pool.count,
        step_ms = STEP.as_millis() as u64,
        "stripe watch: on: the title's GPU command pages and their lists, and its job rings every second (BAREMETAL_STRIPE_WATCH)"
    );
    let mut lives: Vec<Life> = (0..pool.count).map(|_| Life::default()).collect();
    let mut said_links: HashSet<(u32, u64, u64)> = HashSet::new();
    let mut rings: HashMap<(usize, usize), RingMark> = HashMap::new();
    let mut said_rings: HashSet<RingMark> = HashSet::new();
    let mut lines = Lines::new(Instant::now());
    let mut blocks = Blocks::default();
    let mut said_blocks: HashSet<(usize, u64)> = HashSet::new();
    let mut last_suspects: HashSet<(usize, u64)> = HashSet::new();
    let mut slab: Vec<u8> = Vec::new();
    let mut published: Vec<(usize, usize)> = Vec::new();
    let read_word = |at: usize| baremetal_loader::native::read_word(at);
    let in_image = |word: u64| baremetal_loader::native::seh::unwind::image_base_of(word as usize) == Some(image);
    let mut step = 0u32;
    loop {
        std::thread::sleep(STEP);
        step = step.wrapping_add(1);
        let (now, frame) = (Instant::now(), crate::stall::title_frame());
        // SAFETY: the object pool's head lies in the known build's image data, read whole as the title reads it.
        blocks.observe(head_of(unsafe { ((image + OBJECT_POOL) as *const u64).read_volatile() }), now, frame);
        let descriptors = super::command_pages::readable(pool.descriptors, lists);
        for (i, life) in lives.iter_mut().enumerate().filter(|_| descriptors) {
            let descriptor = pool.descriptors + i as u64 * DESCRIPTOR;
            // SAFETY: the descriptors were found readable just before; the title never frees them. A count of
            // uses is not at a multiple of eight: unaligned reads.
            let (state, uses) = unsafe {
                (
                    ((descriptor + STATE) as *const u64).read_unaligned(),
                    ((descriptor + USES) as *const u32).read_unaligned(),
                )
            };
            life.observe(state, uses, now, frame);
        }
        if step.is_multiple_of(LISTS_EVERY) && descriptors && super::command_pages::readable(pool.base, all) {
            // SAFETY: both ranges were seen readable just before, and `check` reads a node only inside a page.
            let read = |at: u64| unsafe { (at as *const u64).read_unaligned() };
            for bad in super::command_pages::check(&pool, &read) {
                if said_links.len() >= 256 || !said_links.insert((bad.page, bad.node, bad.link)) {
                    continue;
                }
                let Some(held) = lines.may(now) else { continue };
                let node = bad.node as usize;
                tracing::error!(
                    "stripe watch: command page {} at {:#x}: node {node:#x} (number {} of its list) links to {:#x}{}; the page is {} (state {:#x}, {} references, taken {} times); words from the node {}; {}; its changes: {}; {}{}",
                    bad.page,
                    pool.base + u64::from(bad.page) * u64::from(pool.page),
                    bad.at,
                    bad.link,
                    if bad.link <= 1 { ", a word of 0 or 1 as the {x,1,1} stripe leaves" } else { "" },
                    bad.held(),
                    bad.state,
                    bad.references,
                    bad.uses,
                    words_at(node, 6),
                    page_records(node),
                    lives[bad.page as usize].text(now),
                    under(node, 24, now),
                    if held > 0 { format!(" ({held} lines held back before this one)") } else { String::new() },
                );
            }
        }
        if step.is_multiple_of(RINGS_EVERY) {
            let subs = crate::stall::sub_queues(&read_word, image);
            // What only the title's CPU code writes, for a GPU write guard: the command pages and the job
            // rings' sub-queues up to each queue's highest, as pieces of the pools' own mappings.
            let mut cpu_only = Vec::new();
            pool_ranges(pool.base as usize, all as usize, &mut cpu_only);
            for sub in subs.iter().filter(|s| !s.above) {
                pool_ranges(sub.base, 0x6008, &mut cpu_only);
            }
            if cpu_only != published {
                if published.is_empty() {
                    tracing::info!(
                        pieces = cpu_only.len(),
                        mib = cpu_only.iter().map(|r| r.1).sum::<usize>() >> 20,
                        "stripe watch: the command pages and job rings are said to be written by the title's CPU only (baremetal_core::stripe::cpu_only)"
                    );
                }
                baremetal_core::stripe::set_cpu_only(cpu_only.clone());
                published = cpu_only;
            }
            // Sub-queues above a queue's highest are no rings the title uses (memory past the last, garbage or 0
            // as put and taken, build 1757): the stall report shows them, they are no victims.
            for sub in subs.into_iter().filter(|s| !s.above) {
                let mut bytes = [0u8; crate::stall::RING_SLOTS * 4];
                if !baremetal_loader::native::read_into(sub.base + 8, &mut bytes) {
                    continue;
                }
                let words: Vec<u32> = bytes.as_chunks::<4>().0.iter().map(|w| u32::from_le_bytes(*w)).collect();
                let check = crate::stall::check_sequence(&words, sub.put, sub.taken);
                let first = check.first.map_or(0, |f| f.0);
                let mark = (sub.queue, sub.sub, first, check.zero_or_one);
                let victim = ring_victim(rings.get(&(sub.queue, sub.sub)), &mark);
                rings.insert((sub.queue, sub.sub), mark);
                if !victim || said_rings.len() >= 256 || !said_rings.insert(mark) {
                    continue;
                }
                let Some(held) = lines.may(now) else { continue };
                let (slot, value, wants) = check.first.unwrap_or_default();
                let at = sub.base + 8 + slot * 4;
                tracing::error!(
                    "stripe watch: job ring {} sub-queue {}{} at {:#x}: put {:#x}, taken {:#x}; {} of {} sequence words off the pattern, {} are 0 or 1 ({} a push or take under way); the first seq[{slot:#x}] {value:#x} wants {wants:#x}, at {at:#x}; words from it {}; {}; {}{}",
                    sub.queue,
                    sub.sub,
                    if sub.above { " (above the highest)" } else { "" },
                    sub.base,
                    sub.put,
                    sub.taken,
                    check.off,
                    crate::stall::RING_SLOTS,
                    check.zero_or_one,
                    check.in_flight,
                    words_at(at & !7, 4),
                    page_records(at),
                    under(at, 32, now),
                    if held > 0 { format!(" ({held} lines held back before this one)") } else { String::new() },
                );
            }
        }
            // The object pool's slab: a block in use (not on the free list) whose first word is no vtable of the
            // title's, the same on two looks, was written over.
            let header = |at: usize| read_word(image + OBJECT_POOL + at);
            if let (Some(base), Some(sizes)) = (header(8), header(0x10)) {
                let (count, size) = (sizes as u32 as usize, (sizes >> 32) as u32 as usize);
                let total = count.saturating_mul(size);
                slab.resize(total.min(SLAB_MOST), 0);
                let before = header(0);
                let read = base != 0
                    && count != 0
                    && size >= 8
                    && total <= SLAB_MOST
                    && baremetal_loader::native::read_into(base, &mut slab);
                // The list as it was while the slab was read: the head the same before and after.
                let free = (read && before.is_some() && header(0) == before)
                    .then(|| free_blocks(&slab, size, count, head_of(before.unwrap_or_default() as u64).first))
                    .flatten();
                let mut suspects = HashSet::new();
                if let Some(free) = free {
                    for (i, block) in slab.chunks_exact(size).enumerate() {
                        let word = u64::from_le_bytes(<[u8; 8]>::try_from(&block[..8]).unwrap_or_default());
                        if free[i] || live_word_ok(word, &in_image) {
                            continue;
                        }
                        suspects.insert((i, word));
                        if !last_suspects.contains(&(i, word)) || said_blocks.len() >= 256 || !said_blocks.insert((i, word)) {
                            continue;
                        }
                        let Some(held) = lines.may(now) else { continue };
                        let at = base + i * size;
                        let head = blocks.last.unwrap_or(head_of(0));
                        tracing::error!(
                            "stripe watch: object pool (title+0x7c17978) block {i} of {count} ({size:#x} bytes) at {at:#x}: in use (not on the free list) and its first word {word:#x} is no vtable of the title on two looks{}; words from it {}; the block {}; the pool's head: {} changes, {} free; {}; {}{}",
                            if word >> 32 == 1 && (word as u32) < 0x1_0000 { ", as the {x,1,1} stripe leaves" } else { "" },
                            words_at(at, 6),
                            blocks.text(i as u16, now),
                            head.changes,
                            head.free,
                            page_records(at),
                            under(at, 16, now),
                            if held > 0 { format!(" ({held} lines held back before this one)") } else { String::new() },
                        );
                    }
                }
                last_suspects = suspects;
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_off_unless_asked_for() {
        assert_eq!(parse(None), Ok(false));
        assert_eq!(parse(Some(" ")), Ok(false));
        assert_eq!(parse(Some("off")), Ok(false));
        assert_eq!(parse(Some("0")), Ok(false));
        assert_eq!(parse(Some("on")), Ok(true));
        assert_eq!(parse(Some(" 1 ")), Ok(true));
        assert!(parse(Some("yes")).is_err());
    }

    #[test]
    fn a_pages_changes_are_kept_with_their_ages() {
        let t = Instant::now();
        let at = |ms: u64| t + Duration::from_millis(ms);
        let mut life = Life::default();
        life.observe(FREE, 16, at(0), Some(1800));
        life.observe(FREE, 16, at(10), Some(1800));
        life.observe(IN_USE, 17, at(20), Some(1801));
        life.observe((2 << 56) | 0xa5, 17, at(30), Some(1802));
        life.observe(FREE, 17, at(40), Some(1803));
        let changes: Vec<Change> = life.seen.iter().map(|s| s.change).collect();
        assert_eq!(
            changes,
            [Change::Free, Change::Taken(17), Change::Recording, Change::GivenBack { queue: 2, value: 0xa5 }, Change::Free]
        );
        assert_eq!(
            life.text(at(1040)),
            "free 1.040 s ago, frame 1800; taken (use 17) 1.020 s ago, frame 1801; recorded into 1.020 s ago, frame 1801; \
             given back to wait for value 0xa5 of queue 2 1.010 s ago, frame 1802; free 1.000 s ago, frame 1803"
        );
        // Only the last few are kept.
        for n in 0..20u32 {
            life.observe(if n % 2 == 0 { IN_USE } else { FREE }, 18 + n, at(50 + u64::from(n)), None);
        }
        assert_eq!(life.seen.len(), KEPT);
        assert_eq!(life.seen.back().map(|s| s.change), Some(Change::Free));
    }

    #[test]
    fn stripe_records_are_a_count_then_two_ones() {
        let mut words = vec![0x55u32; 64];
        for r in [8usize, 16, 24] {
            words[r..r + 3].copy_from_slice(&[0x40, 1, 1]);
        }
        // A large first word is no count of groups.
        words[40..43].copy_from_slice(&[0x7000_0000, 1, 1]);
        assert_eq!(stripe_records(&words), (3, Some(8)));
        assert_eq!(stripe_records(&[1, 1]), (0, None));
    }

    #[test]
    fn a_ring_is_a_victim_on_the_second_look_alike() {
        let mark = (0, 4, 0x105, 3);
        assert!(!ring_victim(None, &mark));
        assert!(ring_victim(Some(&mark), &mark));
        assert!(!ring_victim(Some(&(0, 4, 0x106, 3)), &mark));
        assert!(!ring_victim(Some(&(0, 4, 0x105, 0)), &(0, 4, 0x105, 0)), "no 0 or 1 words: nothing to say");
    }

    #[test]
    fn the_object_pools_head_says_which_block_was_freed_and_taken() {
        assert_eq!(head_of(0x0005_0007_0000_0010), Head { changes: 0x10, first: 7, free: 5 });
        let t = Instant::now();
        let at = |ms: u64| t + Duration::from_millis(ms);
        let mut blocks = Blocks::default();
        blocks.observe(head_of(0x0005_0007_0000_0010), at(0), Some(10));
        // Block 9 freed: it is the first free block now, one more free.
        blocks.observe(head_of(0x0006_0009_0000_0011), at(10), Some(11));
        // Block 9 taken again: the first is 7 again, one fewer free.
        blocks.observe(head_of(0x0005_0007_0000_0012), at(20), Some(12));
        assert_eq!(blocks.text(9, at(1020)), "freed 1.010 s ago (frame 11), taken 1.000 s ago (frame 12)");
        assert_eq!(blocks.text(7, at(1020)), "not seen freed or taken since the watch began");
        // The pool emptied: nothing to name as freed.
        blocks.observe(head_of(0x0000_ffff_0000_0013), at(30), None);
        assert_eq!(blocks.text(7, at(1030)), "taken 1.000 s ago");
    }

    #[test]
    fn only_the_free_list_says_which_blocks_are_free() {
        // Eight blocks of 16 bytes. The free list 2 -> 5 -> 7; free blocks keep garbage above their index, as a
        // fresh slab's do; blocks 0, 1, 3, 4 and 6 are in use.
        let (count, size) = (8, 16);
        let mut slab = vec![0u8; count * size];
        let mut put = |i: usize, word: u64| slab[i * size..i * size + 8].copy_from_slice(&word.to_le_bytes());
        put(2, 0xba18_0afb_232d_0005);
        put(5, 0xba18_0afb_232d_0007);
        put(7, 0xba18_0afb_232d_ffff);
        for live in [0, 1, 3, 6] {
            put(live, 0x1_4633_1a28);
        }
        put(4, 0x1_0000_0001);
        let free = free_blocks(&slab, size, count, 2).unwrap();
        assert_eq!(free, [false, false, true, false, false, true, false, true]);
        let image = 0x1_4000_0000u64;
        let in_image = |w: u64| (image..image + 0xb10_0000).contains(&w);
        let word = |i: usize| u64::from_le_bytes(slab[i * size..i * size + 8].try_into().unwrap());
        let suspects: Vec<usize> = (0..count).filter(|&i| !free[i] && !live_word_ok(word(i), &in_image)).collect();
        assert_eq!(suspects, [4], "only the live block with the stripe's {{1, 1}}, not the free ones with garbage");
        // An empty list; a list that loops; an index past the slab.
        assert_eq!(free_blocks(&slab, size, count, NO_BLOCK), Some(vec![false; count]));
        let mut looped = slab.clone();
        looped[7 * size..7 * size + 2].copy_from_slice(&2u16.to_le_bytes());
        assert_eq!(free_blocks(&looped, size, count, 2), None);
        assert_eq!(free_blocks(&slab, size, count, 9), None);
    }

    #[test]
    fn a_live_blocks_first_word_is_a_vtable_or_what_a_take_leaves() {
        let image = 0x1_4000_0000u64;
        let in_image = |w: u64| (image..image + 0xb10_0000).contains(&w);
        assert!(live_word_ok(0x1_4633_1a28, &in_image), "a vtable");
        assert!(live_word_ok(0x1_4633_0007, &in_image), "taken, its constructor not yet run");
        assert!(!live_word_ok(0x1_0000_0001, &in_image), "the stripe's {{1, 1}}");
        assert!(!live_word_ok(0x0042, &in_image), "a bare index in a block in use");
        assert!(!live_word_ok(0x7_0040_0000, &in_image), "a heap address");
    }

    #[test]
    fn at_most_twenty_lines_a_minute_and_the_rest_counted() {
        let t = Instant::now();
        let mut lines = Lines::new(t);
        for _ in 0..LINES_PER_MINUTE {
            assert_eq!(lines.may(t), Some(0));
        }
        assert_eq!(lines.may(t + Duration::from_secs(1)), None);
        assert_eq!(lines.may(t + Duration::from_secs(2)), None);
        assert_eq!(lines.may(t + Duration::from_secs(61)), Some(2));
    }
}
