//! The search a fault report makes for the pointer the fault read through (`baremetal_core::fault_scan`, which
//! says why and ranks the hits): this module is what it searches and how each hit is described.
//!
//! - **When:** the loader calls [`scan`] at the first two access violations above 64 KiB, on the faulting thread,
//!   before the title's handlers. Nothing runs before a fault.
//! - **What is searched:** the pages in physical memory now ([`mem::resident_runs`]: nothing is brought in from a
//!   pool's file or the compressor) of every pool's own mapping (each physical page once, whatever title
//!   addresses show it), the writable parts of the title's image, and the regions `VirtualAlloc` made that no
//!   pool backs. Not the stacks (they hold spilled copies of the pointer, not its source) and not the host heap's
//!   small blocks.
//! - **How it is read:** through `mach_vm_read_overwrite` into a buffer, so a pool released meanwhile fails the
//!   read and cannot fault the fault report.
//! - **What a hit says:** the pool and offset, every title address that shows that byte, what the title made the
//!   memory for (`title_memory`), whether a buffer of the GPU's covers the page (the GPU side's own answer, as
//!   the give-back asks it), how many neighbours are pointers, the stride of an array writer if one shows, and
//!   0x100 bytes on each side.
//! - **Cost:** about a second per GiB in memory, once; it stops at [`BUDGET`] and says how far it got.

use std::time::{Duration, Instant};

use baremetal_core::fault_scan::{AROUND, Hit, Scan};
use baremetal_platform::mem;

/// Hits described in full.
const KEEP: usize = 48;
/// Read at a time.
const CHUNK: usize = 1 << 20;
/// The longest the search may take.
const BUDGET: Duration = Duration::from_secs(12);
/// Context read around a chunk, so a hit at its end has its neighbours.
const LEAD: usize = AROUND * 8;

pub(crate) fn install() {
    baremetal_loader::native::seh::set_fault_scan(scan);
}

/// What is searched: `(base, length, what it is)`.
fn areas() -> Vec<(usize, usize, String)> {
    let mut out: Vec<(usize, usize, String)> = super::xmem_physical::pools()
        .into_iter()
        .filter(|p| p.base != 0)
        .map(|p| (p.base, p.len, format!("pool {}", p.id)))
        .collect();
    // The title's image: its writable parts (data, bss, TLS template).
    let base = baremetal_loader::native::teb::image_base();
    if base != 0 {
        let mut head = [0u8; 0x400];
        if baremetal_loader::native::read_into(base, &mut head) {
            let pe = u32::from_le_bytes(head[0x3c..0x40].try_into().expect("4 bytes")) as usize;
            if let Some(size) = head.get(pe + 24 + 56..pe + 24 + 60) {
                let end = base + u32::from_le_bytes(size.try_into().expect("4 bytes")) as usize;
                let mut at = base;
                while let Some(r) = mem::next_region(at).filter(|r| r.base < end) {
                    let (from, to) = (r.base.max(base), (r.base + r.len).min(end));
                    if r.protect.0 & mem::Protect::READ_WRITE.0 == mem::Protect::READ_WRITE.0 {
                        out.push((from, to - from, format!("image+{:#x}", from - base)));
                    }
                    at = r.base + r.len;
                }
            }
        }
    }
    // Plain regions: what `VirtualAlloc` made, less the parts a pool backs (searched through the pool).
    for (from, len) in super::xmem_physical::not_views(&crate::host_posix::regions()) {
        out.push((from, len, format!("region {from:#x}")));
    }
    out
}

/// The loader's hook: the lines for a fault at `fault`.
fn scan(fault: usize) -> Vec<String> {
    let started = Instant::now();
    let mut scan = Scan::new(fault as u64, KEEP);
    let mut buf = vec![0u8; CHUNK + 2 * LEAD];
    let areas = areas();
    let (mut stopped, mut unread) = (false, 0usize);
    for &(base, len, _) in &areas {
        mem::resident_runs(base, len, |run, n| {
            let mut done = 0;
            while done < n && !stopped {
                let m = (n - done).min(CHUNK);
                // With what lies around the chunk in the run, as context for the hits at its ends.
                let (lead, tail) = (done.min(LEAD), (n - done - m).min(LEAD));
                let at = run + done - lead;
                let part = &mut buf[..lead + m + tail];
                if baremetal_loader::native::read_into(at, part) {
                    scan.feed_window(at as u64, part, lead, lead + m);
                } else {
                    unread += m;
                }
                done += m;
                stopped = started.elapsed() > BUDGET;
            }
        });
        if stopped {
            break;
        }
    }
    let mut lines = vec![format!(
        "scan for the pointer read at {fault:#x}: {}; {} areas ({} pools){}{}, {} ms",
        scan.summary(),
        areas.len(),
        areas.iter().filter(|a| a.2.starts_with("pool")).count(),
        if unread != 0 { format!("; {} MiB could not be read", unread >> 20) } else { String::new() },
        if stopped { "; STOPPED at the time limit, the rest was not searched" } else { "" },
        started.elapsed().as_millis(),
    )];
    let hits = scan.best();
    let places = super::xmem_physical::pool_bytes(&hits.iter().map(|h| h.at as usize).collect::<Vec<_>>());
    for (k, (hit, place)) in hits.iter().zip(places).enumerate() {
        lines.push(describe(k, hit, place, &areas));
    }
    lines
}

fn describe(k: usize, hit: &Hit, place: Option<super::xmem_physical::PoolByte>, areas: &[(usize, usize, String)]) -> String {
    let at = hit.at as usize;
    let (where_, title) = match &place {
        Some(p) => {
            let shown = match &p.shown {
                None => "the page table was busy".to_string(),
                Some(a) if a.is_empty() => "no title address shows it".to_string(),
                Some(a) => format!("title {}", a.iter().map(|t| format!("{t:#x}")).collect::<Vec<_>>().join(" and ")),
            };
            let gpu = match p.gpu_buffer {
                Some(true) => "a GPU buffer covers it",
                Some(false) => "no GPU buffer covers it",
                None => "GPU buffers not known",
            };
            (
                format!("pool {} +{:#x} ({shown}; {gpu})", p.pool, p.offset),
                p.shown.as_ref().and_then(|a| a.first().copied()),
            )
        }
        None => {
            let area = areas.iter().find(|a| (a.0..a.0 + a.1).contains(&at));
            (area.map_or_else(|| format!("{at:#x}"), |a| format!("{} +{:#x}", a.2, at - a.0)), Some(at))
        }
    };
    let made = title
        .and_then(|t| baremetal_core::title_memory::describe("made", t as u64))
        .map_or_else(String::new, |m| format!("; {m}"));
    let stride = hit.stride().map_or_else(String::new, |s| format!("; the same shape every {s:#x} bytes"));
    format!(
        "scan hit {}: {:#x} at {where_}{made}; {} of 16 neighbours are pointers{stride}; words from {:#x}: {}",
        k + 1,
        hit.value,
        hit.pointers_near,
        hit.context_at,
        hit.words(),
    )
}
