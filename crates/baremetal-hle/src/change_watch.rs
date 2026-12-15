//! A change sampler for title memory, by reads only: chosen ranges are read every `TICK` and each change is
//! logged with the threads that ran just before it (`BAREMETAL_WATCH_CHANGES`), and chosen spans are scanned at
//! a set rate for 32-byte records of the signature that kept turning up over live objects
//! (`BAREMETAL_WATCH_RECORDS`), or for pointers whose low half became 0 (`BAREMETAL_WATCH_HALVES`).
//!
//! Why. Phone runs ended on title objects (a job, an object behind a vtable call, another in run 3 of build
//! 202612151500) whose memory held records of one kind: a qword 0x0000000100000000, then a qword whose low half
//! is 1, at a 32-byte boundary. The victims move from run to run. A write watch by page protection cannot be used
//! there: the memory is pool-backed and Metal buffers wrap it ([`crate::write_watch`]). This one changes no
//! mapping and no protection.
//!
//! How. A thread reads every fixed range with one kernel copy (`mach_vm_read_overwrite`, so memory that goes away
//! is skipped, not faulted on) every `TICK` and compares it with the last read. It also notes every `SNAPSHOT` the
//! CPU time each thread of the process has used. A change is logged with the qwords before and after, and the
//! threads whose CPU time grew since the snapshot before the change: title threads (named `title-*`) and host
//! threads apart, each with where the kernel last saw it, and a mark when no title thread ran in that window,
//! which points at a writer that is no CPU thread (the GPU). A second thread scans each span in slices, at a rate
//! in MiB/s, resident pages only (`mincore`), with the same kernel copy. The first look at a page notes the
//! records already there; a record that turns up in a page looked at before is logged with its neighbours, and
//! its 96 bytes become a fixed range (up to `MOST_PROMOTED`), so later changes to it are logged with threads.
//!
//! The low-half scan reads the main image's writable sections (`image`) or a range, resident pages only, in
//! mapped regions only (a range may span gaps, as 0x7000000000:0x1000000000 for every heap). It notes per page
//! which qwords hold a pointer: a high half of the image's (1) or a heap's (0x70 to 0x7f) and a low half that is
//! not 0. A qword that held one and reads the same kind of high half with a low half of 0 at the next read of
//! its page is logged with its neighbours, how many in that page at once (a loop or a shader clearing a field
//! of each element of an array zeroes several at a stride), and its 64 bytes become a 1 ms range. A hit whose
//! next qword has low half 1 is a grid hit, the shape of every phone crash (a 32-byte grid that writes only low
//! dwords: 0 at +0, 1 at +8, two hashes at +0x10 and +0x18; IOS_PORT_LIFT.md): it is logged apart, with the
//! grid's first and last slot, its phase, and the page then becomes a 1 ms range that logs only stripe writes
//! (pointers losing their low half) with the threads that ran, up to `MOST_GRID_PAGES`. In the image, a plain hit
//! is told only when the old value was a return address (the bytes before it end a `call`): the image's
//! {u32 x, u32 1} pairs and floats look like image addresses and were most of 0206's hits. Build
//! 202612151609 died on a pointer that read 0x7800000000; 0206's image-pointer watch saw image words go from
//! 0x1_4xxxxxxx to 0x1_00000000 at strides of 0x3e0 and 0x760 within 100 ms.
//!
//! Limits. A change is seen once per `TICK`; several stores in one tick are one change, and a value that changes
//! and changes back between two reads is not seen. The threads named are those that ran in a window of up to
//! `SNAPSHOT` + `TICK`, not the writer itself: with the title busy some title thread almost always ran. Where the
//! kernel last saw a running thread can be stale. A record that appears and goes between two scans of its page is
//! missed. Off by default.

use std::time::Duration;

use crate::write_watch::Place;

/// Between two reads of the fixed ranges.
pub const TICK: Duration = Duration::from_millis(1);
/// Between two notes of the threads' CPU time.
pub const SNAPSHOT: Duration = Duration::from_millis(20);
/// Fixed ranges at most (asked), their bytes at most, changes logged per range by default and at most.
pub const MOST_RANGES: usize = 8;
pub const MOST_LEN: u64 = 0x1000;
pub const MOST_DEFAULT: u32 = 64;
pub const MOST_CHANGES: u32 = 4096;
/// Ranges a new record adds at most, and their bytes: the record, the one before and the one after.
pub const MOST_PROMOTED: usize = 8;
pub const PROMOTED_LEAD: u64 = 0x20;
pub const PROMOTED_LEN: u64 = 0x60;
/// Spans at most, a span's bytes at most, the scan rate (MiB/s) by default and its bounds, a slice's bytes.
pub const MOST_SPANS: usize = 4;
pub const MOST_SPAN: u64 = 4 << 30;
pub const RATE_DEFAULT: u64 = 256;
pub const RATE_BOUNDS: (u64, u64) = (16, 2048);
pub const SLICE: u64 = 4 << 20;
/// New records logged at most, for all spans together.
pub const MOST_RECORDS: u32 = 256;
/// Bytes of a record, and its first qword.
pub const RECORD: u64 = 32;
pub const FIRST: u64 = 0x1_0000_0000;

/// A fixed range: `<place>:<len>[:<changes logged>]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fixed {
    pub at: Place,
    pub len: u64,
    pub most: u32,
}

/// A scanned span: `<place>:<len>[@<MiB per second>]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub at: Place,
    pub len: u64,
    pub rate: u64,
}

fn number(s: &str) -> Option<u64> {
    let s = s.trim();
    match s.strip_prefix("0x") {
        Some(h) => u64::from_str_radix(h, 16).ok(),
        None => s.parse().ok(),
    }
}

fn off(raw: Option<&str>) -> Option<&str> {
    match raw.map(str::trim) {
        None | Some("" | "0" | "off") => None,
        Some(raw) => Some(raw),
    }
}

/// `BAREMETAL_WATCH_CHANGES`: fixed ranges separated by commas; unset, empty, `0` or `off` is none. The length
/// is a multiple of 8 (whole qwords).
pub fn parse_changes(raw: Option<&str>) -> Result<Vec<Fixed>, String> {
    let Some(raw) = off(raw) else {
        return Ok(Vec::new());
    };
    let ranges = raw
        .split(',')
        .map(|item| {
            let mut parts = item.split(':');
            let at = Place::parse(parts.next().unwrap_or(""))?;
            let len = parts
                .next()
                .and_then(number)
                .filter(|l| (8..=MOST_LEN).contains(l) && l % 8 == 0)
                .ok_or_else(|| {
                    format!("{item}: <address>:<len>[:<changes>], len 8 to {MOST_LEN:#x} in qwords")
                })?;
            let most = match parts.next() {
                None => MOST_DEFAULT,
                Some(n) => number(n)
                    .and_then(|n| u32::try_from(n).ok())
                    .filter(|n| (1..=MOST_CHANGES).contains(n))
                    .ok_or_else(|| format!("{item}: changes to log from 1 to {MOST_CHANGES}"))?,
            };
            if parts.next().is_some() {
                return Err(format!("{item}: <address>:<len>[:<changes>]"));
            }
            Ok(Fixed { at, len, most })
        })
        .collect::<Result<Vec<_>, String>>()
        .map_err(|e| format!("BAREMETAL_WATCH_CHANGES: {e}"))?;
    if ranges.len() > MOST_RANGES {
        return Err(format!(
            "BAREMETAL_WATCH_CHANGES: {MOST_RANGES} ranges at most"
        ));
    }
    Ok(ranges)
}

/// `BAREMETAL_WATCH_RECORDS`: spans separated by commas; unset, empty, `0` or `off` is none. A span starts at a
/// record boundary.
pub fn parse_records(raw: Option<&str>) -> Result<Vec<Span>, String> {
    let Some(raw) = off(raw) else {
        return Ok(Vec::new());
    };
    let spans = raw
        .split(',')
        .map(|item| {
            let (range, rate) = item.split_once('@').unwrap_or((item, ""));
            let rate = if rate.trim().is_empty() {
                RATE_DEFAULT
            } else {
                number(rate)
                    .filter(|r| (RATE_BOUNDS.0..=RATE_BOUNDS.1).contains(r))
                    .ok_or_else(|| {
                        format!("{item}: MiB/s from {} to {}", RATE_BOUNDS.0, RATE_BOUNDS.1)
                    })?
            };
            let (place, len) = range
                .split_once(':')
                .ok_or_else(|| format!("{item}: <address>:<len>[@<MiB per s>]"))?;
            let at = Place::parse(place)?;
            if let Place::At(a) = at
                && a % RECORD != 0
            {
                return Err(format!(
                    "{item}: the start is not a multiple of {RECORD:#x}"
                ));
            }
            let len = number(len)
                .filter(|l| (RECORD..=MOST_SPAN).contains(l))
                .ok_or_else(|| format!("{item}: a length from {RECORD:#x} to {MOST_SPAN:#x}"))?;
            Ok(Span { at, len, rate })
        })
        .collect::<Result<Vec<_>, String>>()
        .map_err(|e| format!("BAREMETAL_WATCH_RECORDS: {e}"))?;
    if spans.len() > MOST_SPANS {
        return Err(format!(
            "BAREMETAL_WATCH_RECORDS: {MOST_SPANS} spans at most"
        ));
    }
    Ok(spans)
}

/// Whether the 32 bytes `q` are a record: 0x0000000100000000, then a qword whose low half is 1, and not the
/// next element of an array of 16-byte {0x100000000, 1} pairs (the title fills such arrays; image +0x4e31d70).
pub fn is_record(q: &[u64; 4]) -> bool {
    q[0] == FIRST && q[1] as u32 == 1 && q[2] != FIRST
}

/// The qwords that differ between two reads of a range: their indices.
pub fn changed(old: &[u64], new: &[u64]) -> Vec<usize> {
    old.iter()
        .zip(new)
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(i, _)| i)
        .collect()
}

/// The records of one span: which pages were looked at, and which record slots held a record then.
pub struct Records {
    page: u64,
    looked: Vec<u64>,
    held: Vec<u64>,
}

fn bit(bits: &[u64], i: u64) -> bool {
    bits[(i / 64) as usize] >> (i % 64) & 1 == 1
}

fn set(bits: &mut [u64], i: u64, on: bool) {
    let (w, b) = ((i / 64) as usize, i % 64);
    if on {
        bits[w] |= 1 << b;
    } else {
        bits[w] &= !(1 << b);
    }
}

impl Records {
    /// For a span of `len` bytes in pages of `page` bytes.
    pub fn new(len: u64, page: u64) -> Records {
        Records {
            page,
            looked: vec![0; len.div_ceil(page).div_ceil(64) as usize],
            held: vec![0; (len / RECORD).div_ceil(64) as usize],
        }
    }

    /// One look at the page at byte `offset` of the span (a multiple of the page size), its contents `words`:
    /// the byte offsets of the records that are new, found in a page looked at before where none was. The first
    /// look at a page notes what is there and reports nothing.
    pub fn look(&mut self, offset: u64, words: &[u64]) -> Vec<u64> {
        let page = offset / self.page;
        let before = bit(&self.looked, page);
        set(&mut self.looked, page, true);
        let mut new = Vec::new();
        for (k, q) in words.as_chunks::<4>().0.iter().enumerate() {
            let at = offset + k as u64 * RECORD;
            let slot = at / RECORD;
            if (slot / 64) as usize >= self.held.len() {
                break;
            }
            let record = is_record(q);
            if record && !bit(&self.held, slot) && before {
                new.push(at);
            }
            set(&mut self.held, slot, record);
        }
        new
    }

    /// Records held now, as last looked at.
    pub fn count(&self) -> u64 {
        self.held.iter().map(|w| u64::from(w.count_ones())).sum()
    }
}

/// Bytes a low-half scan may cover at most, and pages it notes at most: a bit per qword, so 2 GiB of resident
/// 16 KiB pages cost about 40 MB with the map's own bytes; pages past it are counted, not read.
pub const MOST_HALF_SPAN: u64 = 64 << 30;
pub const MOST_HALF_PAGES: usize = 1 << 17;
/// Pointers that lost their low half logged at most, for all spans together; grid hits logged at most; pages a
/// grid hit adds as 1 ms ranges at most; bytes a grid's extent is followed each way at most.
pub const MOST_HALVES: u32 = 512;
pub const MOST_GRIDS: u32 = 256;
pub const MOST_GRID_PAGES: usize = 4;
pub const GRID_WALK: u64 = 0x1_0000;
/// The grid's stride.
pub const GRID: u64 = 0x20;

/// Whether `q0` and the qword after it, `q1`, are a slot of the overwrite grid of the phone crashes: low dword 0,
/// then low dword 1 (the high dwords are whatever was there).
pub fn grid_slot(q0: u64, q1: u64) -> bool {
    q0 as u32 == 0 && q1 as u32 == 1
}

/// How far the grid through the slot at `at` reaches, at its stride, `most` bytes each way at most: its first and
/// last slot and how many. `read` gives the two qwords at an address, `None` where memory cannot be read.
pub fn grid_extent(at: u64, most: u64, read: &dyn Fn(u64) -> Option<[u64; 2]>) -> (u64, u64, u32) {
    let slot = |a: u64| read(a).is_some_and(|[q0, q1]| grid_slot(q0, q1));
    let (mut first, mut last, mut n) = (at, at, 1u32);
    while at - first < most && first >= GRID && slot(first - GRID) {
        first -= GRID;
        n += 1;
    }
    while last - at < most && slot(last + GRID) {
        last += GRID;
        n += 1;
    }
    (first, last, n)
}

/// Whether the 8 bytes before an address (`before[7]` the byte right before it) end a `call`: `E8 rel32`, or
/// `FF /2` through a register, `[reg]`, `[reg+disp8]`, `[reg+disp32]`, `[rip+disp32]` or a SIB form. The address
/// is then a return address.
pub fn follows_call(before: &[u8; 8]) -> bool {
    let b = |back: usize| before[8 - back];
    let ff2 = |back: usize, modrm: u8| b(back) == 0xff && b(back - 1) == modrm;
    let ff2_in = |back: usize, lo: u8| b(back) == 0xff && (lo..lo + 8).contains(&b(back - 1));
    b(5) == 0xe8
        || ff2(6, 0x15)
        || ff2_in(2, 0xd0)
        || (ff2_in(2, 0x10) && !matches!(b(1), 0x14 | 0x15))
        || (ff2_in(3, 0x50) && b(2) != 0x54)
        || (ff2_in(6, 0x90) && b(5) != 0x94)
        || ff2(3, 0x14)
        || ff2(4, 0x54)
        || ff2(7, 0x94)
}

/// What a low-half scan covers: the main image's writable sections, or a range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cover {
    Image,
    Range(Place, u64),
}

/// A low-half scan: `image[@<MiB/s>]` or `<place>:<len>[@<MiB/s>]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HalfSpan {
    pub cover: Cover,
    pub rate: u64,
}

/// `BAREMETAL_WATCH_HALVES`: spans separated by commas; unset, empty, `0` or `off` is none.
pub fn parse_halves(raw: Option<&str>) -> Result<Vec<HalfSpan>, String> {
    let Some(raw) = off(raw) else {
        return Ok(Vec::new());
    };
    let spans = raw
        .split(',')
        .map(|item| {
            let (what, rate) = item.split_once('@').unwrap_or((item, ""));
            let rate = if rate.trim().is_empty() {
                RATE_DEFAULT
            } else {
                number(rate)
                    .filter(|r| (RATE_BOUNDS.0..=RATE_BOUNDS.1).contains(r))
                    .ok_or_else(|| {
                        format!("{item}: MiB/s from {} to {}", RATE_BOUNDS.0, RATE_BOUNDS.1)
                    })?
            };
            let cover = if what.trim() == "image" {
                Cover::Image
            } else {
                let (place, len) = what.split_once(':').ok_or_else(|| {
                    format!("{item}: image or <address>:<len>, then [@<MiB per s>]")
                })?;
                let len = number(len)
                    .filter(|l| (8..=MOST_HALF_SPAN).contains(l))
                    .ok_or_else(|| format!("{item}: a length from 8 to {MOST_HALF_SPAN:#x}"))?;
                Cover::Range(Place::parse(place)?, len)
            };
            Ok(HalfSpan { cover, rate })
        })
        .collect::<Result<Vec<_>, String>>()
        .map_err(|e| format!("BAREMETAL_WATCH_HALVES: {e}"))?;
    if spans.len() > MOST_SPANS {
        return Err(format!(
            "BAREMETAL_WATCH_HALVES: {MOST_SPANS} spans at most"
        ));
    }
    Ok(spans)
}

/// Whether `high` is the high half of an address the title's pointers hold: the image's (`image_high`) or a
/// heap's (0x70 to 0x7f).
pub fn address_high(high: u32, image_high: u32) -> bool {
    high == image_high || (0x70..=0x7f).contains(&high)
}

/// The qwords of pages, as last read: which held a pointer (an address high half and a low half not 0).
pub struct Halves {
    pages: std::collections::HashMap<u64, Vec<u64>>,
    /// The low half of each qword that holds a pointer, by address, when asked for (the image's words: a hit is
    /// told only when the old value was a return address).
    lows: Option<std::collections::HashMap<u64, u32>>,
    image_high: u32,
    /// Pages not noted because `MOST_HALF_PAGES` were.
    pub full: u64,
}

impl Halves {
    pub fn new(image_high: u32, keep_lows: bool) -> Halves {
        Halves {
            pages: std::collections::HashMap::new(),
            lows: keep_lows.then(std::collections::HashMap::new),
            image_high,
            full: 0,
        }
    }

    /// One look at the page at `at`, its contents `words`: the indices of the qwords that held a pointer at the
    /// look before and now hold the same kind of high half with a low half of 0, each with its old low half when
    /// kept. The first look at a page notes what is there and reports nothing.
    pub fn look(&mut self, at: u64, words: &[u64]) -> Vec<(usize, Option<u32>)> {
        let image_high = self.image_high;
        let high = |v: u64| address_high((v >> 32) as u32, image_high);
        let pointer = |v: u64| v as u32 != 0 && high(v);
        let mut lost = Vec::new();
        let Some(bits) = self.pages.get_mut(&at) else {
            if self.pages.len() >= MOST_HALF_PAGES {
                self.full += 1;
                return lost;
            }
            let mut bits = vec![0u64; words.len().div_ceil(64)];
            for (i, &v) in words.iter().enumerate() {
                if pointer(v) {
                    bits[i / 64] |= 1 << (i % 64);
                    if let Some(lows) = self.lows.as_mut() {
                        lows.insert(at + 8 * i as u64, v as u32);
                    }
                }
            }
            self.pages.insert(at, bits);
            return lost;
        };
        for (i, &v) in words.iter().enumerate() {
            let was = bits[i / 64] >> (i % 64) & 1 == 1;
            let addr = at + 8 * i as u64;
            if was && v as u32 == 0 && high(v) {
                lost.push((i, self.lows.as_ref().and_then(|l| l.get(&addr).copied())));
            }
            if pointer(v) {
                bits[i / 64] |= 1 << (i % 64);
                if let Some(lows) = self.lows.as_mut() {
                    lows.insert(addr, v as u32);
                }
            } else {
                bits[i / 64] &= !(1 << (i % 64));
                if was && let Some(lows) = self.lows.as_mut() {
                    lows.remove(&addr);
                }
            }
        }
        lost
    }

    /// Pages noted.
    pub fn pages(&self) -> usize {
        self.pages.len()
    }
}

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
mod sys {
    use super::*;
    use std::collections::HashMap;
    use std::fmt::Write as _;
    use std::sync::Mutex;
    use std::time::Instant;

    const THREAD_EXTENDED_INFO: u32 = 5;
    const THREAD_EXTENDED_INFO_COUNT: u32 = 28;
    const THREAD_IDENTIFIER_INFO: u32 = 4;
    const THREAD_IDENTIFIER_INFO_COUNT: u32 = 6;
    const ARM_THREAD_STATE64: i32 = 6;
    const ARM_THREAD_STATE64_COUNT: u32 = 68;

    unsafe extern "C" {
        static mach_task_self_: u32;
        fn task_threads(task: u32, list: *mut *mut u32, count: *mut u32) -> i32;
        fn thread_info(thread: u32, flavor: u32, info: *mut i32, count: *mut u32) -> i32;
        fn thread_get_state(thread: u32, flavor: i32, state: *mut u64, count: *mut u32) -> i32;
        fn mach_port_deallocate(task: u32, name: u32) -> i32;
        fn vm_deallocate(task: u32, address: usize, size: usize) -> i32;
        fn mach_thread_self() -> u32;
    }

    /// A thread as one snapshot saw it.
    struct Thread {
        name: String,
        /// User and system time, nanoseconds.
        cpu: u64,
        /// Where the kernel last saw it.
        pc: u64,
    }

    /// Every thread of the process but this one, by id. `pc` only when `where_` (the change's snapshot).
    fn snapshot(where_: bool) -> HashMap<u64, Thread> {
        let mut out = HashMap::new();
        let (mut list, mut count) = (std::ptr::null_mut::<u32>(), 0u32);
        // SAFETY: the kernel allocates the list and tells its length; each call fills a local of the size it is
        // told, or fails; the ports are ours to release.
        unsafe {
            if task_threads(mach_task_self_, &mut list, &mut count) != 0 || list.is_null() {
                return out;
            }
            let me = mach_thread_self();
            for &port in std::slice::from_raw_parts(list, count as usize) {
                if port != me {
                    let mut ident = [0u64; THREAD_IDENTIFIER_INFO_COUNT as usize / 2];
                    let mut n = THREAD_IDENTIFIER_INFO_COUNT;
                    let mut words = [0i32; THREAD_EXTENDED_INFO_COUNT as usize];
                    let mut m = THREAD_EXTENDED_INFO_COUNT;
                    if thread_info(
                        port,
                        THREAD_IDENTIFIER_INFO,
                        ident.as_mut_ptr().cast(),
                        &mut n,
                    ) == 0
                        && thread_info(port, THREAD_EXTENDED_INFO, words.as_mut_ptr(), &mut m) == 0
                    {
                        let time = |i: usize| {
                            (words[i] as u32 as u64) | ((words[i + 1] as u32 as u64) << 32)
                        };
                        let name: Vec<u8> = words[12..]
                            .iter()
                            .flat_map(|w| w.to_ne_bytes())
                            .take_while(|&b| b != 0)
                            .collect();
                        let mut pc = 0;
                        if where_ {
                            let mut regs = [0u64; ARM_THREAD_STATE64_COUNT as usize / 2];
                            let mut k = ARM_THREAD_STATE64_COUNT;
                            if thread_get_state(port, ARM_THREAD_STATE64, regs.as_mut_ptr(), &mut k)
                                == 0
                            {
                                pc = regs[32];
                            }
                        }
                        out.insert(
                            ident[0],
                            Thread {
                                name: String::from_utf8_lossy(&name).into_owned(),
                                cpu: time(0) + time(2),
                                pc,
                            },
                        );
                    }
                }
                mach_port_deallocate(mach_task_self_, port);
            }
            mach_port_deallocate(mach_task_self_, me);
            vm_deallocate(
                mach_task_self_,
                list as usize,
                count as usize * std::mem::size_of::<u32>(),
            );
        }
        out
    }

    /// The threads that ran between two snapshots, in words: title threads, then host threads, and a mark when
    /// no title thread ran.
    fn ran(before: &HashMap<u64, Thread>, now: &HashMap<u64, Thread>, window: Duration) -> String {
        let mut title = Vec::new();
        let mut host = Vec::new();
        for (id, t) in now {
            let used = t
                .cpu
                .saturating_sub(before.get(id).map_or(t.cpu, |b| b.cpu));
            if used == 0 {
                continue;
            }
            let mut text = format!("{id} {:?} {} us", t.name, used / 1000);
            if t.pc != 0 {
                text.push_str(" last seen at ");
                crate::stall::host_frame(&mut text, t.pc);
            }
            if t.name.starts_with("title") {
                title.push(text)
            } else {
                host.push(text)
            }
        }
        let mut line = format!("in the {} ms before: ", window.as_millis());
        if title.is_empty() {
            line.push_str("NO title thread ran (a writer that is no CPU thread, as the GPU); ");
        } else {
            let _ = write!(
                line,
                "{} title threads ran [{}]; ",
                title.len(),
                title.join("; ")
            );
        }
        let _ = write!(
            line,
            "{} host threads ran [{}]",
            host.len(),
            host.join("; ")
        );
        line
    }

    /// A fixed range being read.
    struct Range {
        name: String,
        at: Place,
        len: u64,
        most: u32,
        start: Option<u64>,
        last: Option<Vec<u64>>,
        logged: u32,
        changes: u64,
        /// Only stripe writes are logged: pointers whose low half became 0 (a grid hit's page).
        stripes: bool,
    }

    /// A range a scan adds to the 1 ms reads.
    struct Promoted {
        name: String,
        at: u64,
        len: u64,
        stripes: bool,
    }

    static PROMOTE: Mutex<Vec<Promoted>> = Mutex::new(Vec::new());
    /// Pages grid hits added, for all spans.
    static GRID_PAGES: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    static GRIDS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

    fn image() -> Option<u64> {
        crate::runtime::main_image().map(|b| b as u64)
    }

    fn words(n: &[u64]) -> String {
        n.iter()
            .map(|v| format!("{v:#x}"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The fixed ranges' thread: a read every `TICK`, a CPU-time snapshot every `SNAPSHOT`.
    fn fixed(mut ranges: Vec<Range>) {
        let mut before = HashMap::new();
        let mut taken = Instant::now();
        let mut summary = Instant::now();
        loop {
            std::thread::sleep(TICK);
            for p in PROMOTE.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
                ranges.push(Range {
                    name: p.name,
                    at: Place::At(p.at),
                    len: p.len,
                    most: MOST_DEFAULT,
                    start: Some(p.at),
                    last: None,
                    logged: 0,
                    changes: 0,
                    stripes: p.stripes,
                });
            }
            if ranges.is_empty() {
                // Nothing to read yet (spans only, nothing promoted): no snapshots either.
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            if before.is_empty() {
                before = snapshot(false);
                taken = Instant::now();
            }
            let mut window = None;
            for r in &mut ranges {
                if r.start.is_none() {
                    r.start = r.at.resolve(image());
                }
                let Some(start) = r.start else { continue };
                let mut now = vec![0u64; (r.len / 8) as usize];
                if !crate::guest_stack::read_words(start, &mut now) {
                    r.last = None;
                    continue;
                }
                let Some(last) = r.last.replace(now.clone()) else {
                    continue;
                };
                let which = changed(&last, &now);
                if which.is_empty() {
                    continue;
                }
                if r.stripes {
                    let image_high = image().map_or(1, |b| (b >> 32) as u32);
                    let lost: Vec<usize> = which
                        .iter()
                        .copied()
                        .filter(|&i| {
                            let (o, n) = (last[i], now[i]);
                            o as u32 != 0
                                && address_high((o >> 32) as u32, image_high)
                                && n as u32 == 0
                                && n >> 32 == o >> 32
                        })
                        .collect();
                    let Some(&i) = lost.first() else { continue };
                    r.changes += 1;
                    if r.logged >= r.most {
                        continue;
                    }
                    r.logged += 1;
                    let threads = window
                        .get_or_insert_with(|| ran(&before, &snapshot(true), taken.elapsed()))
                        .clone();
                    let after = now.get(i + 1).copied();
                    tracing::warn!(
                        "change watch: stripe write {} in {}: {} pointers lost their low half, first at {:#x}: {:#x} -> {:#x}, the qword after now {}{}; {}",
                        r.changes,
                        r.name,
                        lost.len(),
                        start + 8 * i as u64,
                        last[i],
                        now[i],
                        after.map_or("-".to_string(), |v| format!("{v:#x}")),
                        if after.is_some_and(|q1| grid_slot(now[i], q1)) {
                            " (a grid slot)"
                        } else {
                            ""
                        },
                        threads,
                    );
                    continue;
                }
                r.changes += 1;
                if r.logged >= r.most {
                    continue;
                }
                r.logged += 1;
                let threads = window
                    .get_or_insert_with(|| ran(&before, &snapshot(true), taken.elapsed()))
                    .clone();
                let first = which[0];
                let lo = first.saturating_sub(1);
                let hi = (first + 3).min(now.len());
                tracing::warn!(
                    "change watch: change {} of {} at {:#x} (+{:#x}): {} qwords changed, first {:#x} -> {:#x}; words from +{:#x} before [{}] now [{}]; {}",
                    r.changes,
                    r.name,
                    start + 8 * first as u64,
                    8 * first,
                    which.len(),
                    last[first],
                    now[first],
                    8 * lo,
                    words(&last[lo..hi]),
                    words(&now[lo..hi]),
                    threads,
                );
            }
            if taken.elapsed() >= SNAPSHOT {
                before = snapshot(false);
                taken = Instant::now();
            }
            if summary.elapsed() >= Duration::from_secs(30) {
                summary = Instant::now();
                let total: u64 = ranges.iter().map(|r| r.changes).sum();
                if total > 0 {
                    tracing::info!(
                        ranges = ranges.len(),
                        changes = total,
                        "change watch: so far"
                    );
                }
            }
        }
    }

    /// The spans' thread: each span in slices, at its rate.
    fn scan(spans: Vec<Span>) {
        // SAFETY: plain query.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64;
        let mut state: Vec<(Span, Option<u64>, Records, u64)> = spans
            .into_iter()
            .map(|s| (s, None, Records::new(s.len, page), 0))
            .collect();
        let (mut logged, mut found) = (0u32, 0u64);
        let mut summary = Instant::now();
        let mut buf = vec![0u64; (SLICE / 8) as usize];
        loop {
            let began = Instant::now();
            let mut bytes = 0u64;
            let mut rate = u64::MAX;
            for (span, start, records, next) in &mut state {
                if start.is_none() {
                    *start = span.at.resolve(image());
                }
                let Some(base) = *start else { continue };
                rate = rate.min(span.rate);
                let offset = *next;
                let len = SLICE.min(span.len - offset);
                *next = if offset + len >= span.len {
                    0
                } else {
                    offset + len
                };
                bytes += len;
                // Resident pages only: the scan must not make memory resident.
                let first = (base + offset) & !(page - 1);
                let pages = (base + offset + len)
                    .next_multiple_of(page)
                    .saturating_sub(first)
                    / page;
                let mut resident = vec![0u8; pages as usize];
                // SAFETY: `resident` has a byte per page of the range; the call only reports.
                if unsafe {
                    libc::mincore(
                        first as *const libc::c_void,
                        (pages * page) as usize,
                        resident.as_mut_ptr().cast(),
                    )
                } != 0
                {
                    continue;
                }
                for (i, r) in resident.iter().enumerate() {
                    let at = first + i as u64 * page;
                    if r & 1 == 0 || at < base || at + page > base + span.len {
                        continue;
                    }
                    let contents = &mut buf[..(page / 8) as usize];
                    if !crate::guest_stack::read_words(at, contents) {
                        continue;
                    }
                    for new in records.look(at - base, contents) {
                        found += 1;
                        if logged >= MOST_RECORDS {
                            continue;
                        }
                        logged += 1;
                        let at = base + new;
                        let mut around = [0u64; 12];
                        let near = crate::guest_stack::read_words(at - RECORD, &mut around);
                        tracing::warn!(
                            "change watch: record {found} appeared at {at:#x} ({}+{new:#x}): [{}]; the 32 bytes before [{}], after [{}]",
                            span.at,
                            if near {
                                words(&around[4..8])
                            } else {
                                "-".into()
                            },
                            if near {
                                words(&around[..4])
                            } else {
                                "-".into()
                            },
                            if near {
                                words(&around[8..])
                            } else {
                                "-".into()
                            },
                        );
                        let mut promote = PROMOTE.lock().unwrap_or_else(|e| e.into_inner());
                        if PROMOTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                            < MOST_PROMOTED as u32
                        {
                            promote.push(Promoted {
                                name: format!("record at {at:#x}"),
                                at: at - PROMOTED_LEAD,
                                len: PROMOTED_LEN,
                                stripes: false,
                            });
                        }
                    }
                }
            }
            if summary.elapsed() >= Duration::from_secs(30) {
                summary = Instant::now();
                let held: u64 = state.iter().map(|s| s.2.count()).sum();
                tracing::info!(
                    records_now = held,
                    new_so_far = found,
                    "change watch: records so far"
                );
            }
            if rate == u64::MAX {
                rate = RATE_DEFAULT;
            }
            // At the rate asked: `bytes` take bytes / (rate MiB/s).
            let due = Duration::from_secs_f64(bytes as f64 / (rate as f64 * (1u64 << 20) as f64));
            std::thread::sleep(
                due.saturating_sub(began.elapsed())
                    .max(Duration::from_millis(1)),
            );
        }
    }

    static PROMOTED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    /// Pointers that lost their low half, for all spans.
    static LOST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

    /// Pieces of memory: address and length.
    type Pieces = Vec<(u64, u64)>;

    /// The main image's base, size and writable sections, from its headers.
    fn image_layout() -> Option<(u64, u64, Pieces)> {
        let base = crate::runtime::main_image()?;
        // SAFETY: the mapped image's headers.
        let read32 = |off: u32| unsafe { ((base + off as usize) as *const u32).read_unaligned() };
        let (size, sections) = crate::modules::image_pointers::layout(&read32)?;
        let pieces = sections
            .iter()
            .map(|s| (base as u64 + u64::from(s.rva), u64::from(s.len)))
            .collect();
        Some((base as u64, u64::from(size), pieces))
    }

    /// Whether `value` is a return address into the image: in it, right after a `call`.
    fn return_address(value: u64, image_base: u64, image_size: u64) -> bool {
        if !(image_base + 8..image_base + image_size).contains(&value) {
            return false;
        }
        let from = (value - 8) & !7;
        let mut q = [0u64; 2];
        if !crate::guest_stack::read_words(from, &mut q) {
            return false;
        }
        let bytes: Vec<u8> = q.iter().flat_map(|w| w.to_le_bytes()).collect();
        let at = (value - 8 - from) as usize;
        follows_call(bytes[at..at + 8].try_into().expect("eight bytes"))
    }

    /// One low-half scan's thread: its pieces in slices, resident pages only, at its rate.
    fn halves(span: HalfSpan) {
        use baremetal_platform::mem::next_region;
        // SAFETY: plain query.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64;
        let (image_base, image_size, pieces) = loop {
            std::thread::sleep(Duration::from_millis(200));
            let Some((base, size, sections)) = image_layout() else {
                continue;
            };
            let pieces = match span.cover {
                Cover::Image => sections,
                Cover::Range(place, len) => match place.resolve(Some(base)) {
                    Some(at) => vec![(at, len)],
                    None => continue,
                },
            };
            break (base, size, pieces);
        };
        let named = |at: u64| {
            if (image_base..image_base + image_size).contains(&at) {
                format!(" (image+{:#x})", at - image_base)
            } else {
                String::new()
            }
        };
        let mut halves = Halves::new((image_base >> 32) as u32, span.cover == Cover::Image);
        let mut filtered = 0u64;
        let mut seen: HashMap<u64, Instant> = HashMap::new();
        let mut buf = vec![0u64; (page / 8) as usize];
        let began = Instant::now();
        let mut summary = Instant::now();
        let mut found = 0u64;
        let bytes_per_s = span.rate as f64 * (1u64 << 20) as f64;
        loop {
            let (pass, mut bytes) = (Instant::now(), 0u64);
            for &(start, len) in &pieces {
                let end = start.saturating_add(len);
                let mut at = start & !(page - 1);
                while at < end {
                    let Some(region) = next_region(at as usize) else {
                        break;
                    };
                    let (rb, re) = (region.base as u64, (region.base + region.len) as u64);
                    if rb >= end {
                        break;
                    }
                    let (from, to) = (at.max(rb), re.min(end).next_multiple_of(page));
                    at = to;
                    if region.protect.0 & 1 == 0 {
                        continue;
                    }
                    let mut s = from;
                    while s < to {
                        let e = (s + SLICE).min(to);
                        let pages = (e - s) / page;
                        let mut resident = vec![0u8; pages as usize];
                        // SAFETY: `resident` has a byte per page of the range; the call only reports.
                        let ok = unsafe {
                            libc::mincore(
                                s as *const libc::c_void,
                                (e - s) as usize,
                                resident.as_mut_ptr().cast(),
                            )
                        } == 0;
                        for (i, r) in resident.iter().enumerate().filter(|_| ok) {
                            if r & 1 == 0 {
                                continue;
                            }
                            let p = s + i as u64 * page;
                            if !crate::guest_stack::read_words(p, &mut buf) {
                                continue;
                            }
                            bytes += page;
                            let lost = halves.look(p, &buf);
                            let before = seen.insert(p, Instant::now());
                            // Grids already reported at this read of the page: first and last slot.
                            let mut extents: Vec<(u64, u64)> = Vec::new();
                            for &(k, old_lo) in &lost {
                                found += 1;
                                let addr = p + 8 * k as u64;
                                let after = buf.get(k + 1).copied().or_else(|| {
                                    let mut q = [0u64];
                                    crate::guest_stack::read_words(addr + 8, &mut q).then_some(q[0])
                                });
                                if after.is_some_and(|q1| grid_slot(buf[k], q1)) {
                                    if extents.iter().any(|&(a, b)| (a..=b).contains(&addr)) {
                                        continue;
                                    }
                                    let read2 = |a: u64| {
                                        let mut q = [0u64; 2];
                                        crate::guest_stack::read_words(a, &mut q).then_some(q)
                                    };
                                    let (first, last, count) = grid_extent(addr, GRID_WALK, &read2);
                                    extents.push((first, last));
                                    let g =
                                        GRIDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    if g < MOST_GRIDS {
                                        let lo = k.saturating_sub(2);
                                        let hi = (k + 6).min(buf.len());
                                        tracing::warn!(
                                            "change watch: grid hit {} at {addr:#x}{}: a pointer's low half is 0 ({:#x} now) and the qword after has low half 1; the grid runs from {first:#x} to {last:#x} ({count} slots, stride {GRID:#x}, phase {:#x}); its page was read {} ms before; words from {:#x} [{}]; {} ms into the scan",
                                            g + 1,
                                            named(addr),
                                            buf[k],
                                            first % GRID,
                                            before.map_or(0, |t| t.elapsed().as_millis()),
                                            p + 8 * lo as u64,
                                            words(&buf[lo..hi]),
                                            began.elapsed().as_millis(),
                                        );
                                    }
                                    // The page's other pointers are read every 1 ms from now on, for the next stripe.
                                    let mut pages =
                                        GRID_PAGES.lock().unwrap_or_else(|e| e.into_inner());
                                    if pages.len() < MOST_GRID_PAGES && !pages.contains(&p) {
                                        pages.push(p);
                                        PROMOTE.lock().unwrap_or_else(|e| e.into_inner()).push(
                                            Promoted {
                                                name: format!("grid page {p:#x}"),
                                                at: p,
                                                len: page,
                                                stripes: true,
                                            },
                                        );
                                    }
                                    continue;
                                }
                                // The image's words: only when the old value was a return address (the rest is
                                // pairs of 32-bit numbers and floats that look like image addresses).
                                let old = old_lo.map(|lo| (buf[k] & !0xffff_ffff) | u64::from(lo));
                                if let Some(old) = old
                                    && !return_address(old, image_base, image_size)
                                {
                                    filtered += 1;
                                    continue;
                                }
                                let n = LOST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                if n >= MOST_HALVES {
                                    continue;
                                }
                                let lo = k.saturating_sub(2);
                                let hi = (k + 3).min(buf.len());
                                tracing::warn!(
                                    "change watch: pointer {} lost its low half at {addr:#x}{}: reads {:#x} now{}; it held a pointer with that high half when its page was read {} ms before ({} in this page at this read); words from {:#x} [{}]; {} ms into the scan",
                                    n + 1,
                                    named(addr),
                                    buf[k],
                                    old.map_or(String::new(), |o| format!(
                                        ", was {o:#x}, a return address (image+{:#x})",
                                        o - image_base
                                    )),
                                    before.map_or(0, |t| t.elapsed().as_millis()),
                                    lost.len(),
                                    p + 8 * lo as u64,
                                    words(&buf[lo..hi]),
                                    began.elapsed().as_millis(),
                                );
                                let mut promote = PROMOTE.lock().unwrap_or_else(|e| e.into_inner());
                                if PROMOTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                                    < MOST_PROMOTED as u32
                                {
                                    promote.push(Promoted {
                                        name: format!("pointer at {addr:#x}"),
                                        at: addr - PROMOTED_LEAD,
                                        len: PROMOTED_LEN,
                                        stripes: false,
                                    });
                                }
                            }
                        }
                        s = e;
                        // At the rate asked.
                        let due = Duration::from_secs_f64(bytes as f64 / bytes_per_s);
                        if let Some(wait) = due.checked_sub(pass.elapsed()) {
                            std::thread::sleep(wait);
                        }
                    }
                }
            }
            if summary.elapsed() >= Duration::from_secs(30) {
                summary = Instant::now();
                tracing::info!(
                    pages = halves.pages(),
                    not_noted = halves.full,
                    lost_so_far = found,
                    not_after_a_call = filtered,
                    grids = GRIDS.load(std::sync::atomic::Ordering::Relaxed),
                    pass_ms = pass.elapsed().as_millis(),
                    "change watch: low halves so far ({:?})",
                    span.cover
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// At boot: the fixed ranges of `BAREMETAL_WATCH_CHANGES` and the spans of `BAREMETAL_WATCH_RECORDS`.
    pub fn start() {
        static STARTED: std::sync::Once = std::sync::Once::new();
        STARTED.call_once(|| {
            let changes = parse_changes(baremetal_core::switches::WATCH_CHANGES.var().ok().as_deref());
            let records = parse_records(baremetal_core::switches::WATCH_RECORDS.var().ok().as_deref());
            let halving = parse_halves(baremetal_core::switches::WATCH_HALVES.var().ok().as_deref());
            let (changes, records, halving) = match (changes, records, halving) {
                (Ok(a), Ok(b), Ok(c)) => (a, b, c),
                (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
                    return tracing::warn!("change watch: {e}; nothing watched");
                }
            };
            if changes.is_empty() && records.is_empty() && halving.is_empty() {
                return;
            }
            let ranges: Vec<Range> = changes
                .iter()
                .map(|f| Range {
                    name: format!("{}:{:#x}", f.at, f.len),
                    at: f.at,
                    len: f.len,
                    most: f.most,
                    start: None,
                    last: None,
                    logged: 0,
                    changes: 0,
                    stripes: false,
                })
                .collect();
            // The fixed ranges' thread also serves the records the scan promotes.
            let spawned = std::thread::Builder::new().name("change watch".into()).spawn(move || {
                crate::thread_class::bookkeeping();
                fixed(ranges)
            });
            if let Err(error) = spawned {
                return tracing::warn!(%error, "change watch: no thread; nothing watched");
            }
            let spans = records.len();
            if !records.is_empty() {
                let n = records.len();
                let spawned = std::thread::Builder::new().name("record scan".into()).spawn(move || {
                    crate::thread_class::bookkeeping();
                    scan(records)
                });
                if let Err(error) = spawned {
                    tracing::warn!(%error, spans = n, "change watch: no thread for the record scan");
                }
            }
            let halves_n = halving.len();
            for span in halving {
                let spawned = std::thread::Builder::new().name("halves scan".into()).spawn(move || {
                    crate::thread_class::bookkeeping();
                    halves(span)
                });
                if let Err(error) = spawned {
                    tracing::warn!(%error, "change watch: no thread for a low-half scan");
                }
            }
            tracing::info!(
                ranges = changes.len(),
                spans,
                halves = halves_n,
                "change watch: ranges read every 1 ms, spans scanned (BAREMETAL_WATCH_CHANGES, BAREMETAL_WATCH_RECORDS, BAREMETAL_WATCH_HALVES)"
            );
        });
    }
}

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub use sys::start;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_changes_switch() {
        assert_eq!(parse_changes(None), Ok(vec![]));
        assert_eq!(parse_changes(Some("off")), Ok(vec![]));
        assert_eq!(
            parse_changes(Some("0x70062eba40:0x80,image+0x10:8:5")),
            Ok(vec![
                Fixed {
                    at: Place::At(0x70_062e_ba40),
                    len: 0x80,
                    most: MOST_DEFAULT
                },
                Fixed {
                    at: Place::Image(0x10),
                    len: 8,
                    most: 5
                },
            ])
        );
        assert!(
            parse_changes(Some("0x70062eba40:12")).is_err(),
            "not whole qwords"
        );
        assert!(parse_changes(Some("0x70062eba40:0x1008")).is_err());
        assert!(parse_changes(Some("0x70062eba40")).is_err());
        assert!(parse_changes(Some("0x70062eba40:8:0")).is_err());
        assert!(parse_changes(Some(&["0x10:8"; MOST_RANGES + 1].join(","))).is_err());
    }

    #[test]
    fn the_records_switch() {
        assert_eq!(parse_records(Some("")), Ok(vec![]));
        assert_eq!(
            parse_records(Some("0x7000000000:0x48a00000,0x7100000000:0x100000@64")),
            Ok(vec![
                Span {
                    at: Place::At(0x70_0000_0000),
                    len: 0x48a0_0000,
                    rate: RATE_DEFAULT
                },
                Span {
                    at: Place::At(0x71_0000_0000),
                    len: 0x10_0000,
                    rate: 64
                },
            ])
        );
        assert!(
            parse_records(Some("0x7000000010:0x100")).is_err(),
            "not at a record boundary"
        );
        assert!(
            parse_records(Some("0x7000000000:0x100@8")).is_err(),
            "rate too low"
        );
        assert!(
            parse_records(Some("0x7000000000:0x100000001")).is_err(),
            "longer than 4 GiB"
        );
        assert!(parse_records(Some("0x7000000000")).is_err());
    }

    #[test]
    fn the_record_signature() {
        // As in build 202612121022 over the object at 0x7004d97a40.
        assert!(is_record(&[
            0x1_0000_0000,
            0x70_0000_0001,
            0x23_0002_0cff,
            1
        ]));
        assert!(is_record(&[
            0x1_0000_0000,
            0x333f_62e0_0000_0001,
            0x3f71_8fa3_3ea9_8513,
            0x3d8d_6c00_0000_0000
        ]));
        assert!(!is_record(&[0x1_0000_0000, 0x70_0000_0002, 0, 0]));
        assert!(!is_record(&[0x1_0000_0001, 1, 0, 0]));
        // An array of 16-byte {0x100000000, 1} pairs is not one.
        assert!(!is_record(&[0x1_0000_0000, 1, 0x1_0000_0000, 1]));
    }

    #[test]
    fn changes_are_the_qwords_that_differ() {
        assert_eq!(changed(&[1, 2, 3], &[1, 9, 3]), vec![1]);
        assert_eq!(changed(&[1, 2, 3], &[0, 2, 0]), vec![0, 2]);
        assert!(changed(&[1, 2], &[1, 2]).is_empty());
    }

    #[test]
    fn the_halves_switch() {
        assert_eq!(parse_halves(Some("off")), Ok(vec![]));
        assert_eq!(
            parse_halves(Some("image,0x7000000000:0x1000000000@512")),
            Ok(vec![
                HalfSpan {
                    cover: Cover::Image,
                    rate: RATE_DEFAULT
                },
                HalfSpan {
                    cover: Cover::Range(Place::At(0x70_0000_0000), 0x10_0000_0000),
                    rate: 512
                },
            ])
        );
        assert!(parse_halves(Some("image@4096")).is_err());
        assert!(
            parse_halves(Some("0x7000000000:0x1000000008")).is_err(),
            "past 64 GiB"
        );
        assert!(parse_halves(Some("0x7000000000")).is_err());
    }

    #[test]
    fn a_pointer_that_loses_its_low_half_is_found_at_the_next_read() {
        let mut h = Halves::new(1, false);
        let mut page = vec![0u64; 16];
        page[2] = 0x1_44fa_c3d7; // into the image (based at 0x140000000)
        page[3] = 0x78_5f70_0630; // into a heap
        page[4] = 0x1_0000_0000; // a number, not a pointer
        page[5] = 0x7_0000_0001; // no address high half
        // The first read notes, reports nothing.
        assert!(h.look(0x1000, &page).is_empty());
        // Both pointers lose their low half; the number and the other value change in other ways.
        page[2] = 0x1_0000_0000;
        page[3] = 0x78_0000_0000;
        page[5] = 0x7_0000_0000;
        assert_eq!(h.look(0x1000, &page), vec![(2, None), (3, None)]);
        // Once zeroed they are no pointers: not reported again.
        assert!(h.look(0x1000, &page).is_empty());
        // A pointer that becomes another pointer, or 0, is not reported.
        page[2] = 0x1_4000_1000;
        assert!(h.look(0x1000, &page).is_empty());
        page[2] = 0;
        assert!(h.look(0x1000, &page).is_empty());
        // A heap pointer whose low half goes to 0 under another heap high half counts too.
        page[6] = 0x70_0000_0040;
        assert!(h.look(0x1000, &page).is_empty());
        page[6] = 0x71_0000_0000;
        assert_eq!(h.look(0x1000, &page), vec![(6, None)]);
        assert_eq!(h.pages(), 1);
        assert!(
            address_high(1, 1)
                && address_high(0x7f, 1)
                && !address_high(0x80, 1)
                && !address_high(0, 1)
        );
    }

    #[test]
    fn the_image_s_old_low_halves_are_kept() {
        let mut h = Halves::new(1, true);
        let mut page = vec![0u64; 4];
        page[1] = 0x1_44fa_c3d7;
        assert!(h.look(0x2000, &page).is_empty());
        page[1] = 0x1_0000_0000;
        assert_eq!(h.look(0x2000, &page), vec![(1, Some(0x44fa_c3d7))]);
    }

    #[test]
    fn a_grid_is_low_dwords_0_then_1_every_0x20() {
        assert!(grid_slot(0x78_0000_0000, 0x78_0000_0001));
        assert!(grid_slot(0, 1));
        assert!(!grid_slot(0x78_0000_0000, 0x78_0000_0002));
        assert!(!grid_slot(0x78_0000_0010, 1));
        // Five slots at 0x1010, 0x1030, .. 0x1090 (phase 0x10), over other data.
        let mem: std::collections::HashMap<u64, [u64; 2]> = (0..5u64)
            .map(|i| (0x1010 + 0x20 * i, [0x78_0000_0000, 0x40_0000_0001]))
            .collect();
        let read = |a: u64| Some(*mem.get(&a).unwrap_or(&[0x78_5f70_0630, 0x14_3f6e_b30]));
        assert_eq!(grid_extent(0x1050, GRID_WALK, &read), (0x1010, 0x1090, 5));
        // At most `most` bytes each way.
        assert_eq!(grid_extent(0x1050, 0x20, &read), (0x1030, 0x1070, 3));
        // Memory that cannot be read ends it.
        let none = |a: u64| if a == 0x1070 { None } else { read(a) };
        assert_eq!(grid_extent(0x1050, GRID_WALK, &none), (0x1010, 0x1050, 3));
    }

    #[test]
    fn return_addresses_follow_a_call() {
        let ends = |tail: &[u8]| {
            let mut b = [0x90u8; 8];
            b[8 - tail.len()..].copy_from_slice(tail);
            follows_call(&b)
        };
        assert!(ends(&[0xe8, 1, 2, 3, 4])); // call rel32
        assert!(ends(&[0xff, 0x15, 1, 2, 3, 4])); // call [rip+disp32]
        assert!(ends(&[0xff, 0xd0])); // call rax
        assert!(ends(&[0x41, 0xff, 0xd3])); // call r11
        assert!(ends(&[0xff, 0x10])); // call [rax]
        assert!(ends(&[0xff, 0x50, 0x18])); // call [rax+0x18]
        assert!(ends(&[0xff, 0x90, 1, 2, 3, 4])); // call [rax+disp32]
        assert!(ends(&[0xff, 0x14, 0x24])); // call [rsp]
        assert!(ends(&[0xff, 0x54, 0x24, 0x08])); // call [rsp+8]
        // A float pair and plain data are not.
        assert!(!ends(&[0x00, 0x00, 0x80, 0x3f]));
        assert!(!ends(&[0xff, 0xe0])); // jmp rax
        assert!(!ends(&[0xff, 0x60, 0x18])); // jmp [rax+0x18]
    }

    #[test]
    fn new_records_only_in_pages_looked_at_before() {
        let page = 0x4000;
        let mut r = Records::new(2 * page, page);
        let mut words = vec![0u64; (page / 8) as usize];
        // A record already there at the first look: noted, not new.
        words[4..8].copy_from_slice(&[FIRST, 0x70_0000_0001, 5, 1]);
        assert!(r.look(0, &words).is_empty());
        assert_eq!(r.count(), 1);
        // Another appears: new. The old one is not new again.
        words[8..12].copy_from_slice(&[FIRST, 0x1234_0000_0001, 6, 1]);
        assert_eq!(r.look(0, &words), vec![0x40]);
        assert!(r.look(0, &words).is_empty());
        // One goes and comes back: new again.
        words[4] = 0;
        assert!(r.look(0, &words).is_empty());
        words[4] = FIRST;
        assert_eq!(r.look(0, &words), vec![0x20]);
        // The second page, never looked at: its records are noted, not new.
        assert!(r.look(page, &words).is_empty());
        assert_eq!(r.count(), 4);
    }
}
