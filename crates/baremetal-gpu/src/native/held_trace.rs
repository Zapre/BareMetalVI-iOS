//! `BAREMETAL_TRACE_HELD_WRITES`: where the writes are that held queues wait for.
//!
//! A queue head held on a memory value goes on once a list writes the value
//! (`Write32/64BitValueBottomOfPipeX`, recorded as byte fills in order with the list). When a head
//! has been held on a value for [`AFTER`], this logs, once for each set of held heads:
//!
//! - for each address a held head waits on, where a write to it is: behind the head of a held
//!   queue (which queue, which item, the value, whether it would satisfy the wait, and what that
//!   queue's head waits on), in work given to the GPU that has not finished, or nowhere the host
//!   holds;
//! - a cycle, where each head waits on a value written only behind the next one's head, and by no
//!   work given to the GPU that would satisfy it once it finishes (the
//!   console would not run past it either: then the order the title submitted in is what to
//!   look at);
//! - each held queue's backlog: its segments with their waits and value writes, its signals and
//!   fence waits (runs of segments with neither are counted, not listed).
//!
//! Work given to the GPU is noted at each submitted piece ([`submitted`]) and let go once the
//! backend reports it finished, so the trace costs nothing but a switch read when it is off.

use std::collections::BTreeSet;
use std::sync::Mutex;
use std::time::Duration;

use crate::hold::{Held, Item, ValueWait};

/// How long a head must have been held on a value before its queues are logged.
pub(crate) const AFTER: Duration = Duration::from_secs(3);
/// Lines a report may take: the backlogs are cut short past it (where the writes are comes first).
const MOST_LINES: usize = 240;

/// A bottom-of-pipe value write: `bytes` at `address`, little endian.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Write {
    pub(crate) address: u64,
    pub(crate) value: u64,
    pub(crate) bytes: u8,
}

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| baremetal_core::switches::TRACE_HELD_WRITES.on())
}

/// The value writes among a list's commands: `fills` gives each command's byte fill (address,
/// length, byte), `None` for any other command. A value write is a run of one-byte fills at
/// consecutive addresses, recorded together (`NativeList::write_value`); two 32-bit writes side
/// by side read as one 64-bit write.
pub(crate) fn writes_in(fills: impl Iterator<Item = Option<(u64, usize, u8)>>) -> Vec<Write> {
    let mut out: Vec<Write> = Vec::new();
    let mut run: Option<Write> = None;
    let end = |run: &mut Option<Write>, out: &mut Vec<Write>| {
        if let Some(w) = run.take()
            && matches!(w.bytes, 4 | 8)
        {
            out.push(w);
        }
    };
    for fill in fills {
        match fill {
            Some((address, 1, byte)) => match &mut run {
                Some(w) if w.bytes < 8 && w.address + u64::from(w.bytes) == address => {
                    w.value |= u64::from(byte) << (8 * u32::from(w.bytes));
                    w.bytes += 1;
                }
                _ => {
                    end(&mut run, &mut out);
                    run = Some(Write { address, value: u64::from(byte), bytes: 1 });
                }
            },
            _ => end(&mut run, &mut out),
        }
    }
    end(&mut run, &mut out);
    out
}

/// The value writes recorded in `list`.
pub(crate) fn writes_of<B: baremetal_backend::resources::GraphicsBackend>(list: &super::list::NativeList<B>) -> Vec<Write> {
    writes_in(list.cmds.iter().map(|c| match c {
        super::list::Cmd::Fill { dst, len, value } => Some((*dst, *len, *value)),
        _ => None,
    }))
}

/// Value writes in pieces given to the GPU: the backend's work mark after each, its queue and
/// the writes.
static IN_FLIGHT: Mutex<Vec<(u64, usize, Vec<Write>)>> = Mutex::new(Vec::new());

/// Notes the value writes of a piece of `queue` just given to the GPU (`mark`: the backend's
/// work mark after it; none where the backend cannot tell when work finished).
pub(crate) fn submitted<B: baremetal_backend::resources::GraphicsBackend>(
    mark: Option<u64>,
    queue: usize,
    lists: &[std::rc::Rc<super::list::NativeList<B>>],
) {
    if !on() {
        return;
    }
    let Some(mark) = mark else { return };
    let writes: Vec<Write> = lists.iter().flat_map(|l| writes_of(l)).collect();
    if !writes.is_empty() {
        IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner()).push((mark, queue, writes));
    }
}

/// One held item, as the report sees it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Entry {
    /// A list segment: an id (its address), its command count, the waits at its start and the
    /// value writes in it.
    Segment { id: usize, cmds: usize, waits: Vec<ValueWait>, writes: Vec<Write> },
    /// A fence Signal or a present, by its action token.
    Signal(usize),
    /// A fence Wait: its text (fence, value, how far the GPU got).
    FenceWait(String),
}

/// A held queue: its key, how long its head has been held, its items in order.
#[derive(Clone, Debug)]
pub(crate) struct Queue {
    pub(crate) queue: usize,
    pub(crate) held_for: Option<Duration>,
    pub(crate) items: Vec<Entry>,
}

/// The held queues of `held`: `fence` gives a fence Wait's text from its token and value.
pub(crate) fn queues_of<B: baremetal_backend::resources::GraphicsBackend>(
    held: &Held<std::rc::Rc<super::list::NativeList<B>>>,
    fence: &dyn Fn(usize, u64) -> String,
) -> Vec<Queue> {
    held.backlogs()
        .into_iter()
        .map(|(queue, held_for, items)| Queue {
            queue,
            held_for,
            items: items
                .into_iter()
                .map(|item| match item {
                    Item::Segment(list, waits) => Entry::Segment {
                        id: std::rc::Rc::as_ptr(list) as usize,
                        cmds: list.cmds.len(),
                        waits: waits.clone(),
                        writes: writes_of(list),
                    },
                    Item::Signal(token, _) => Entry::Signal(*token),
                    Item::FenceWait(token, value) => Entry::FenceWait(fence(*token, *value)),
                })
                .collect(),
        })
        .collect()
}

/// Logs the report when the trace is on and a head has been held on a value for [`AFTER`], once
/// for each set of held heads. `done` tells whether work up to a mark has finished.
pub(crate) fn report(queues: &[Queue], read: &dyn Fn(u64, u8) -> Option<u64>, done: &dyn Fn(u64) -> bool) {
    if !on() {
        return;
    }
    let flying: Vec<(u64, usize, Vec<Write>)> = {
        let mut f = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        f.retain(|(mark, ..)| !done(*mark));
        f.clone()
    };
    let due = queues.iter().any(|q| {
        q.held_for.is_some_and(|t| t >= AFTER)
            && matches!(q.items.first(), Some(Entry::Segment { waits, .. }) if waits.iter().any(|w| w.holds(read) == Some(false)))
    });
    if !due {
        return;
    }
    /// Each held queue and its head's waits that do not hold.
    type Heads = Vec<(usize, Vec<ValueWait>)>;
    static LAST: Mutex<Option<Heads>> = Mutex::new(None);
    let heads: Heads = queues.iter().map(|q| (q.queue, unmet_head(q, read))).collect();
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.as_ref() == Some(&heads) {
            return;
        }
        *last = Some(heads);
    }
    for line in lines(queues, &flying, read) {
        tracing::warn!("held writes: {line}");
    }
}

/// The head's waits that do not hold (none for a head that is not a segment).
fn unmet_head(q: &Queue, read: &dyn Fn(u64, u8) -> Option<u64>) -> Vec<ValueWait> {
    match q.items.first() {
        Some(Entry::Segment { waits, .. }) => waits.iter().filter(|w| w.holds(read) == Some(false)).copied().collect(),
        _ => Vec::new(),
    }
}

/// Whether `w` writes what `wait` reads, and if so whether the value written satisfies it.
fn satisfies(w: &Write, wait: &ValueWait) -> Option<bool> {
    (w.address == wait.address && w.bytes >= wait.bytes).then(|| {
        let value = if wait.bytes >= 8 { w.value } else { w.value & ((1u64 << (8 * u32::from(wait.bytes))) - 1) };
        wait.holds(&|_, _| Some(value)) != Some(false)
    })
}

fn wait_text(w: &ValueWait, read: &dyn Fn(u64, u8) -> Option<u64>) -> String {
    let now = read(w.address, w.bytes).map_or("unreadable".to_string(), |v| format!("{v:#x}"));
    format!("{:#x} cmp {} ref {:#x} (now {now})", w.address, w.comparison, w.reference)
}

fn writes_text(writes: &[Write]) -> String {
    let each: Vec<String> = writes.iter().map(|w| format!("{:#x}={:#x}", w.address, w.value)).collect();
    each.join(" ")
}

/// The report's lines: where each waited-on value is written, cycles, then the backlogs.
pub(crate) fn lines(queues: &[Queue], flying: &[(u64, usize, Vec<Write>)], read: &dyn Fn(u64, u8) -> Option<u64>) -> Vec<String> {
    let mut out = Vec::new();
    // Which queues each held queue's head waits on, through a write behind their heads.
    let mut behind: Vec<(usize, BTreeSet<usize>)> = Vec::new();
    for q in queues {
        let mut needs = BTreeSet::new();
        for wait in unmet_head(q, read) {
            let mut found = Vec::new();
            // A value unfinished GPU work writes goes when that work finishes: no edge of a cycle
            // (run 1797429432 named four cycles whose waits were written by work in flight, and
            // went on).
            let in_flight = flying.iter().any(|(_, _, writes)| writes.iter().any(|w| satisfies(w, &wait) == Some(true)));
            for other in queues {
                for (i, item) in other.items.iter().enumerate() {
                    let Entry::Segment { writes, .. } = item else { continue };
                    for w in writes {
                        let Some(ok) = satisfies(w, &wait) else { continue };
                        let head = match unmet_head(other, read).as_slice() {
                            [] => "its head is not held on a value".to_string(),
                            waits => {
                                let each: Vec<String> = waits.iter().map(|w| wait_text(w, read)).collect();
                                format!("its head waits on {}", each.join(", "))
                            }
                        };
                        let held = if i == 0 { "at its head" } else { "behind its head" };
                        found.push(format!(
                            "queue {:#x} item {i} writes {:#x} ({}) {held}; {head}",
                            other.queue,
                            w.value,
                            if ok { "holds" } else { "does not hold" }
                        ));
                        if ok && i > 0 && other.queue != q.queue && !in_flight {
                            needs.insert(other.queue);
                        }
                    }
                }
            }
            for (mark, queue, writes) in flying {
                for w in writes.iter().filter(|w| satisfies(w, &wait).is_some()) {
                    found.push(format!("given to the GPU on queue {queue:#x} (work mark {mark}), not finished: writes {:#x}", w.value));
                }
            }
            if found.is_empty() {
                found.push("written by nothing the host holds (not held, not in unfinished work)".to_string());
            }
            out.push(format!("queue {:#x}'s head waits on {}: {}", q.queue, wait_text(&wait, read), found.join(" | ")));
        }
        behind.push((q.queue, needs));
    }
    for cycle in cycles(&behind) {
        let path: Vec<String> = cycle.iter().map(|q| format!("{q:#x}")).collect();
        out.push(format!(
            "cycle: queue {} -> back to the first: each head waits on a value written only behind the next queue's head",
            path.join(" -> queue ")
        ));
    }
    for q in queues {
        let held = q.held_for.map_or("not held".to_string(), |t| format!("head held {t:.1?}"));
        out.push(format!("queue {:#x}: {} items, {held}", q.queue, q.items.len()));
        let mut plain = 0usize;
        let flush = |plain: &mut usize, out: &mut Vec<String>| {
            if *plain > 0 {
                out.push(format!("  {plain} segment(s) with no waits and no value writes"));
                *plain = 0;
            }
        };
        for (i, item) in q.items.iter().enumerate() {
            match item {
                Entry::Segment { waits, writes, .. } if waits.is_empty() && writes.is_empty() => plain += 1,
                Entry::Segment { id, cmds, waits, writes } => {
                    flush(&mut plain, &mut out);
                    let waits: Vec<String> = waits.iter().map(|w| wait_text(w, read)).collect();
                    out.push(format!(
                        "  item {i}: segment {id:#x}, {cmds} commands; waits [{}]; writes [{}]",
                        waits.join(", "),
                        writes_text(writes)
                    ));
                }
                Entry::Signal(token) => {
                    flush(&mut plain, &mut out);
                    out.push(format!("  item {i}: signal or present (action {token})"));
                }
                Entry::FenceWait(text) => {
                    flush(&mut plain, &mut out);
                    out.push(format!("  item {i}: fence wait: {text}"));
                }
            }
        }
        flush(&mut plain, &mut out);
    }
    for (mark, queue, writes) in flying {
        out.push(format!("given to the GPU, not finished: queue {queue:#x} (work mark {mark}) writes [{}]", writes_text(writes)));
    }
    if out.len() > MOST_LINES {
        let cut = out.len() - MOST_LINES;
        out.truncate(MOST_LINES);
        out.push(format!("({cut} more lines not shown)"));
    }
    out
}

/// The cycles in `edges` (a queue and the queues its head waits on), each once, from its
/// smallest key.
fn cycles(edges: &[(usize, BTreeSet<usize>)]) -> Vec<Vec<usize>> {
    fn walk(at: usize, start: usize, path: &mut Vec<usize>, edges: &[(usize, BTreeSet<usize>)], out: &mut Vec<Vec<usize>>) {
        let Some((_, next)) = edges.iter().find(|(q, _)| *q == at) else { return };
        for &n in next {
            if n == start {
                out.push(path.clone());
            } else if n > start && !path.contains(&n) {
                path.push(n);
                walk(n, start, path, edges, out);
                path.pop();
            }
        }
    }
    let mut out = Vec::new();
    for (q, _) in edges {
        walk(*q, *q, &mut vec![*q], edges, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(address: u64, reference: u64) -> ValueWait {
        ValueWait { address, bytes: 8, comparison: 7, reference, mask: u64::MAX }
    }

    fn write(address: u64, value: u64) -> Write {
        Write { address, value, bytes: 8 }
    }

    fn segment(waits: Vec<ValueWait>, writes: Vec<Write>) -> Entry {
        Entry::Segment { id: 0x1000, cmds: 3, waits, writes }
    }

    #[test]
    fn a_value_write_is_a_run_of_one_byte_fills() {
        let mut fills: Vec<Option<(u64, usize, u8)>> = 0xc22u64.to_le_bytes().iter().enumerate().map(|(i, b)| Some((0x7000 + i as u64, 1, *b))).collect();
        // A fill of a range and another command end a run; a lone byte is no value write.
        fills.push(Some((0x9000, 64, 0)));
        fills.extend(7u32.to_le_bytes().iter().enumerate().map(|(i, b)| Some((0x8000 + i as u64, 1, *b))));
        fills.push(None);
        fills.push(Some((0xa000, 1, 5)));
        assert_eq!(writes_in(fills.into_iter()), vec![write(0x7000, 0xc22), Write { address: 0x8000, value: 7, bytes: 4 }]);
    }

    #[test]
    fn a_wait_whose_write_is_behind_another_held_head_is_named_and_a_cycle_found() {
        let (x, y) = (0x7004_17f988, 0x7004_17fa78);
        let queues = vec![
            Queue { queue: 0xa, held_for: Some(Duration::from_secs(5)), items: vec![segment(vec![wait(x, 0xc22)], vec![]), segment(vec![], vec![write(y, 0xc22)])] },
            Queue { queue: 0xb, held_for: Some(Duration::from_secs(5)), items: vec![segment(vec![wait(y, 0xc22)], vec![]), Entry::Signal(4), segment(vec![], vec![write(x, 0xc22)])] },
        ];
        let read = |_: u64, _: u8| Some(0);
        let lines = lines(&queues, &[], &read);
        assert!(lines[0].starts_with("queue 0xa's head waits on 0x700417f988"), "{lines:?}");
        assert!(lines[0].contains("queue 0xb item 2 writes 0xc22 (holds) behind its head; its head waits on 0x700417fa78"), "{lines:?}");
        assert!(lines.iter().any(|l| l.starts_with("cycle: queue 0xa -> queue 0xb")), "{lines:?}");
        assert_eq!(lines.iter().filter(|l| l.starts_with("cycle")).count(), 1);
        assert!(lines.iter().any(|l| l == "  item 1: signal or present (action 4)"), "{lines:?}");
    }

    /// Run 1797429432's report: queue a's head waits on x, whose next value is written behind queue b's
    /// head, and b's head on y, written behind a's; but x's value is also written by work given to
    /// the GPU, which a goes on with once it finishes. Not a cycle.
    #[test]
    fn a_wait_unfinished_work_satisfies_is_no_edge_of_a_cycle() {
        let (x, y) = (0x7852_b7f980, 0x7852_b7f988);
        let queues = vec![
            Queue { queue: 0xa, held_for: Some(Duration::from_secs(5)), items: vec![segment(vec![wait(x, 0x6ac)], vec![]), segment(vec![], vec![write(y, 0x6ac)])] },
            Queue { queue: 0xb, held_for: Some(Duration::from_secs(5)), items: vec![segment(vec![wait(y, 0x6ac)], vec![]), segment(vec![], vec![write(x, 0x6ad)])] },
        ];
        let read = |_: u64, _: u8| Some(0x6ab);
        let lines = lines(&queues, &[(8643, 0xb, vec![write(x, 0x6ac)])], &read);
        assert!(lines[0].contains("given to the GPU on queue 0xb (work mark 8643), not finished: writes 0x6ac"), "{lines:?}");
        assert!(!lines.iter().any(|l| l.starts_with("cycle")), "{lines:?}");
        // Without the work in flight it is one.
        assert!(super::lines(&queues, &[], &read).iter().any(|l| l.starts_with("cycle: queue 0xa -> queue 0xb")));
    }

    #[test]
    fn a_wait_written_by_unfinished_work_or_by_nothing_says_so() {
        let queues = vec![Queue {
            queue: 0xa,
            held_for: Some(Duration::from_secs(5)),
            items: vec![segment(vec![wait(0x10, 3), wait(0x20, 3)], vec![]), segment(vec![], vec![]), segment(vec![], vec![])],
        }];
        let read = |_: u64, _: u8| Some(0);
        let lines = lines(&queues, &[(12, 0xc, vec![write(0x10, 3)])], &read);
        assert!(lines[0].contains("given to the GPU on queue 0xc (work mark 12), not finished: writes 0x3"), "{lines:?}");
        assert!(lines[1].contains("written by nothing the host holds"), "{lines:?}");
        assert!(lines.iter().any(|l| l == "  2 segment(s) with no waits and no value writes"), "{lines:?}");
        assert!(!lines.iter().any(|l| l.starts_with("cycle")));
    }
}
