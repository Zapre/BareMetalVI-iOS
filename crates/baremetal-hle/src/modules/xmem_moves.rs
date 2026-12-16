//! `BAREMETAL_TRACE_PAGE_MOVES`: where the physical pages that show in watched title memory were shown before,
//! and when those addresses let go of them.
//!
//! The title recycles physical pages: it takes pages back from one use, maps them at a new address at once and
//! unmaps the old address later, in batches (`XMemMapPhysicalPagesScatter`). On the console a GPU view names a
//! title address and goes through the same page tables, so once the old address is unmapped nothing reaches the
//! page through it. Here a GPU view is a range of a pool's own mapping: one made for the old address and still
//! used would write into the page after it shows the title's new data. This trace gives, for each page that comes
//! to show in a watched range or stops showing there, the other addresses that show it now and the ones that
//! showed it before (with when they let go and in which call), so a GPU trace line that names a view of the old
//! address can be matched to it.
//!
//! Off by default; off, the hooks cost one read of a value made once. On, every page that leaves any address is
//! kept in a ring (the last [`KEPT`]), and lines are written for watched addresses only, at most
//! [`LINES_PER_SECOND`] a second.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

/// Pages that left an address, kept. The recycling of a heap's pages takes a few hundred a frame at most.
const KEPT: usize = 1 << 16;
/// At most this many earlier addresses of a page are named, newest first.
const NAMED: usize = 4;
/// At most this many watched spans.
const MOST_SPANS: usize = 8;
/// Lines written at most each second; the rest are counted and the count is said in the next line written.
const LINES_PER_SECOND: u64 = 20;

/// A physical page: its key in the page table's books, its pool, its 64 KiB page in the pool, and where its bytes
/// are in the pool's own mapping (what GPU views are made of).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Page {
    pub(super) key: (usize, usize),
    pub(super) pool: usize,
    pub(super) index: usize,
    pub(super) pool_at: usize,
}

/// A page that stopped showing at a title address.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Left {
    page: Page,
    at: usize,
    when: Instant,
    call: &'static str,
}

/// `BAREMETAL_TRACE_PAGE_MOVES`: spans `<address>:<len>` (hex, `0x` optional) separated by commas; unset, empty,
/// `0` or `off` is none.
pub(super) fn parse(raw: Option<&str>) -> Result<Vec<(usize, usize)>, String> {
    let Some(raw) = raw
        .map(str::trim)
        .filter(|r| !matches!(*r, "" | "0" | "off"))
    else {
        return Ok(Vec::new());
    };
    let hex = |text: &str| {
        let text = text.trim();
        let digits = text
            .strip_prefix("0x")
            .or_else(|| text.strip_prefix("0X"))
            .unwrap_or(text);
        usize::from_str_radix(digits, 16).map_err(|_| format!("{text:?} is not a hex number"))
    };
    let mut spans = Vec::new();
    for item in raw.split(',').map(str::trim).filter(|i| !i.is_empty()) {
        let (at, len) = item
            .split_once(':')
            .ok_or_else(|| format!("{item:?}: expected <address>:<len>"))?;
        let (at, len) = (hex(at)?, hex(len)?);
        let end = at
            .checked_add(len)
            .filter(|_| len > 0)
            .ok_or_else(|| format!("{item:?}: an empty or overflowing span"))?;
        spans.push((at, end));
    }
    if spans.len() > MOST_SPANS {
        return Err(format!("{MOST_SPANS} spans at most"));
    }
    Ok(spans)
}

static SPANS: LazyLock<Vec<(usize, usize)>> = LazyLock::new(|| {
    let raw = baremetal_core::switches::TRACE_PAGE_MOVES.var().ok();
    match parse(raw.as_deref()) {
        Ok(spans) => {
            if !spans.is_empty() {
                let shown: Vec<String> = spans
                    .iter()
                    .map(|(a, b)| format!("{a:#x}..{b:#x}"))
                    .collect();
                tracing::info!("page moves: watching {}", shown.join(", "));
            }
            spans
        }
        Err(error) => {
            tracing::warn!("BAREMETAL_TRACE_PAGE_MOVES: {error}; not watching");
            Vec::new()
        }
    }
});

/// Kept on by the stripe watch (`BAREMETAL_STRIPE_WATCH`), which asks for a page's earlier addresses
/// ([`earlier_text`]) without watched spans: the ring is kept, no line is written.
static ALWAYS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Keeps the ring of pages that left an address from now on, with or without watched spans.
pub(super) fn keep_always() {
    ALWAYS.store(true, Ordering::Relaxed);
}

/// Whether the trace is on: spans are watched, or the ring is kept for the stripe watch.
pub(super) fn on() -> bool {
    !SPANS.is_empty() || ALWAYS.load(Ordering::Relaxed)
}

/// The addresses that showed `page` before, newest first, with how long ago they let go of it and in which
/// call: for a line about memory written over.
pub(super) fn earlier_text(page: &Page, now: Instant) -> String {
    let earlier = earlier(&RECENT.lock().unwrap_or_else(|e| e.into_inner()), page);
    if earlier.is_empty() {
        return format!("{}: no earlier address kept", page_text(page));
    }
    let named: Vec<String> = earlier
        .iter()
        .map(|l| format!("{:#x} until {:.3} s ago{}", l.at, now.saturating_duration_since(l.when).as_secs_f64(), by(l.call)))
        .collect();
    format!("{}: earlier at {}", page_text(page), named.join(", "))
}

fn watched(spans: &[(usize, usize)], at: usize) -> bool {
    spans.iter().any(|&(start, end)| (start..end).contains(&at))
}

static RECENT: Mutex<VecDeque<Left>> = Mutex::new(VecDeque::new());

fn keep(recent: &mut VecDeque<Left>, left: Left) {
    if recent.len() == KEPT {
        recent.pop_front();
    }
    recent.push_back(left);
}

/// The addresses that let go of `page` before, newest first, at most [`NAMED`].
fn earlier(recent: &VecDeque<Left>, page: &Page) -> Vec<Left> {
    recent
        .iter()
        .rev()
        .filter(|l| l.page.key == page.key)
        .take(NAMED)
        .copied()
        .collect()
}

/// Whether a line may be written now ([`LINES_PER_SECOND`]), and how many were held back before it.
fn may_write(start: Instant) -> Option<u64> {
    static SECOND: AtomicU64 = AtomicU64::new(0);
    static WRITTEN: AtomicU64 = AtomicU64::new(0);
    static HELD: AtomicU64 = AtomicU64::new(0);
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    let second = start.saturating_duration_since(*START).as_secs() + 1;
    if SECOND.swap(second, Ordering::Relaxed) != second {
        WRITTEN.store(0, Ordering::Relaxed);
    }
    if WRITTEN.fetch_add(1, Ordering::Relaxed) < LINES_PER_SECOND {
        Some(HELD.swap(0, Ordering::Relaxed))
    } else {
        HELD.fetch_add(1, Ordering::Relaxed);
        None
    }
}

fn page_text(page: &Page) -> String {
    format!(
        "pool {} page {:#x} (pool address {:#x})",
        page.pool, page.index, page.pool_at
    )
}

fn addresses_text(spans: &[(usize, usize)], addresses: &[usize]) -> String {
    let named: Vec<String> = addresses
        .iter()
        .map(|&a| {
            if watched(spans, a) {
                format!("{a:#x} (watched)")
            } else {
                format!("{a:#x}")
            }
        })
        .collect();
    named.join(", ")
}

fn by(call: &str) -> String {
    if call.is_empty() {
        String::new()
    } else {
        format!(" by {call}")
    }
}

/// The line for `page` coming to show at `at`.
fn came_text(
    spans: &[(usize, usize)],
    page: &Page,
    at: usize,
    others: &[usize],
    earlier: &[Left],
    call: &str,
    now: Instant,
) -> String {
    let mut text = format!(
        "page moves: {} now shows at {}{}",
        page_text(page),
        addresses_text(spans, &[at]),
        by(call)
    );
    if !others.is_empty() {
        text.push_str(&format!(
            "; also shown at {}",
            addresses_text(spans, others)
        ));
    }
    if earlier.is_empty() {
        text.push_str("; no earlier address kept");
    } else {
        let named: Vec<String> = earlier
            .iter()
            .map(|l| {
                format!(
                    "{} until {:.3} s ago{}",
                    addresses_text(spans, &[l.at]),
                    now.saturating_duration_since(l.when).as_secs_f64(),
                    by(l.call)
                )
            })
            .collect();
        text.push_str(&format!("; earlier at {}", named.join(", ")));
    }
    text
}

/// The line for `page` no longer showing at `at`.
fn left_text(
    spans: &[(usize, usize)],
    page: &Page,
    at: usize,
    rest: &[usize],
    call: &str,
) -> String {
    let mut text = format!(
        "page moves: {} no longer shows at {}{}",
        page_text(page),
        addresses_text(spans, &[at]),
        by(call)
    );
    if rest.is_empty() {
        text.push_str("; shown nowhere now");
    } else {
        text.push_str(&format!("; still shown at {}", addresses_text(spans, rest)));
    }
    text
}

fn write(line: String, held: u64) {
    #[cfg(target_vendor = "apple")]
    let callers = super::command_pages::callers();
    #[cfg(not(target_vendor = "apple"))]
    let callers = String::new();
    if held > 0 {
        tracing::warn!("{line} ({held} lines held back before this one); calls: {callers}");
    } else {
        tracing::warn!("{line}; calls: {callers}");
    }
}

/// `page` now shows at `at` (told after the page table recorded it); `others`: the other addresses that show it.
pub(super) fn came(page: Page, at: usize, others: &[usize], call: &'static str) {
    let spans = &*SPANS;
    if !watched(spans, at) {
        return;
    }
    let now = Instant::now();
    let earlier = earlier(&RECENT.lock().unwrap_or_else(|e| e.into_inner()), &page);
    if let Some(held) = may_write(now) {
        write(
            came_text(spans, &page, at, others, &earlier, call, now),
            held,
        );
    }
}

/// `page` no longer shows at `at`; `rest`: the addresses that still show it.
pub(super) fn left(page: Page, at: usize, rest: &[usize], call: &'static str) {
    let spans = &*SPANS;
    let now = Instant::now();
    keep(
        &mut RECENT.lock().unwrap_or_else(|e| e.into_inner()),
        Left {
            page,
            at,
            when: now,
            call,
        },
    );
    if (watched(spans, at) || rest.iter().any(|&a| watched(spans, a)))
        && let Some(held) = may_write(now)
    {
        write(left_text(spans, &page, at, rest, call), held);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn page(index: usize) -> Page {
        Page {
            key: (0xabc0, index),
            pool: 3,
            index,
            pool_at: 0x1_2000_0000 + index * 0x1_0000,
        }
    }

    #[test]
    fn spans_read_as_address_and_length() {
        assert_eq!(parse(None), Ok(vec![]));
        for none in ["", " ", "0", "off"] {
            assert_eq!(parse(Some(none)), Ok(vec![]));
        }
        assert_eq!(
            parse(Some("0x7004d4e000:0x4a000, 7100000000:10000")),
            Ok(vec![
                (0x70_04d4_e000, 0x70_04d9_8000),
                (0x71_0000_0000, 0x71_0001_0000)
            ])
        );
        assert!(
            parse(Some("0x7004d4e000")).is_err(),
            "a span needs a length"
        );
        assert!(parse(Some("0x7004d4e000:0")).is_err(), "an empty span");
        assert!(parse(Some("zz:10")).is_err(), "not hex");
        assert!(
            parse(Some(&["1:1"; MOST_SPANS + 1].join(","))).is_err(),
            "too many spans"
        );
    }

    #[test]
    fn a_page_that_comes_names_where_it_was_and_still_is() {
        let spans = [(0x70_04d4_e000, 0x70_04d9_8000)];
        let now = Instant::now();
        let then = now.checked_sub(Duration::from_millis(1500)).unwrap_or(now);
        let mut recent = VecDeque::new();
        // The page left two addresses before; another page's departure is not named.
        keep(
            &mut recent,
            Left {
                page: page(7),
                at: 0x72_0000_0000,
                when: then,
                call: "XMemMapPhysicalPages",
            },
        );
        keep(
            &mut recent,
            Left {
                page: page(8),
                at: 0x73_0000_0000,
                when: then,
                call: "",
            },
        );
        keep(
            &mut recent,
            Left {
                page: page(7),
                at: 0x72_0001_0000,
                when: then,
                call: "XMemMapPhysicalPagesScatter",
            },
        );
        let earlier = earlier(&recent, &page(7));
        assert_eq!(
            earlier.iter().map(|l| l.at).collect::<Vec<_>>(),
            [0x72_0001_0000, 0x72_0000_0000]
        );
        let text = came_text(
            &spans,
            &page(7),
            0x70_04d5_0000,
            &[0x71_0000_0000],
            &earlier,
            "XMemMapPhysicalPagesScatter",
            now,
        );
        assert!(text.starts_with(
            "page moves: pool 3 page 0x7 (pool address 0x120070000) now shows at 0x7004d50000 (watched) by \
             XMemMapPhysicalPagesScatter; also shown at 0x7100000000; earlier at 0x7200010000 until 1."
        ), "{text}");
        assert!(text.ends_with(" s ago by XMemMapPhysicalPages"), "{text}");
        let fresh = came_text(&spans, &page(9), 0x70_04d5_0000, &[], &[], "", now);
        assert_eq!(
            fresh,
            "page moves: pool 3 page 0x9 (pool address 0x120090000) now shows at 0x7004d50000 (watched); no earlier \
             address kept"
        );
    }

    #[test]
    fn a_page_that_leaves_says_where_it_still_shows() {
        let spans = [(0x70_04d4_e000, 0x70_04d9_8000)];
        assert_eq!(
            left_text(
                &spans,
                &page(7),
                0x72_0000_0000,
                &[0x70_04d5_0000],
                "XMemMapPhysicalPagesScatter"
            ),
            "page moves: pool 3 page 0x7 (pool address 0x120070000) no longer shows at 0x7200000000 by \
             XMemMapPhysicalPagesScatter; still shown at 0x7004d50000 (watched)"
        );
        assert_eq!(
            left_text(&spans, &page(7), 0x70_04d5_0000, &[], ""),
            "page moves: pool 3 page 0x7 (pool address 0x120070000) no longer shows at 0x7004d50000 (watched); \
             shown nowhere now"
        );
    }

    #[test]
    fn the_ring_keeps_the_newest() {
        let mut recent = VecDeque::new();
        let now = Instant::now();
        for k in 0..KEPT + 3 {
            keep(
                &mut recent,
                Left {
                    page: page(k),
                    at: k,
                    when: now,
                    call: "",
                },
            );
        }
        assert_eq!(recent.len(), KEPT);
        assert_eq!(recent.front().map(|l| l.at), Some(3));
        assert!(earlier(&recent, &page(0)).is_empty(), "the oldest went");
    }
}
