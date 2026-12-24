//! `BAREMETAL_TRACE_GROUND=1` (diagnostics, off by default): what the layers of the ground are when the title
//! composes its pages of them.
//!
//! The near ground is drawn from pages the title composes on the GPU, once each, of textures it picks from the
//! records of a table ([`super::words`]). What was wrong with a layer at that moment stays in the page until it is
//! composed again, however soon the layer is right again. So this looks twice at each layer: when the scan before a
//! submission reads the table ([`Title::ground_before`]), and once the submission is encoded
//! ([`Title::trace_ground`]). Wrong before and right after is what the scan repaired; wrong after is in the page.
//! With `BAREMETAL_TEXTURE_RECORDS=0` it still looks, and the first of the two is what the pages were composed of.
//!
//! Lines: `ground: table` when a table is first seen, `ground: record` when the title writes other numbers into
//! one, `ground: layer` when what is wrong with a layer changes, `ground: pages` for each submission that composed
//! pages while a layer was wrong, at most [`LINES`] a second of them all; every [`SUMMARY`] a count. At the owner's
//! mark every layer that is not right, and what had no line in the [`BEFORE`] before.
//!
//! Which records a page is composed of is in the title's own maps, which are not read here: a page's line counts
//! the layers of the whole table.

use super::*;
use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write;
use std::time::{Duration, Instant};

/// What looking may take of a picture; the layers left over are looked at in the next submission.
const BUDGET: Duration = Duration::from_micros(600);
const LINES: u32 = 6;
const SUMMARY: Duration = Duration::from_secs(10);
const BEFORE: Duration = Duration::from_secs(15);
/// Lines kept for a mark, and layers told at one.
const KEPT: usize = 200;
/// Places of a texture's memory compared, and bytes at each.
const PLACES: usize = 16;

/// What can be wrong with a layer.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum State {
    Right,
    /// Another placement covers its memory: its entry was emptied.
    Emptied,
    /// Given up for room.
    GivenUp,
    NeverMade,
    /// The host has it, and the entry shows nothing.
    EntryEmpty,
    /// The entry shows another texture than its record names.
    Other,
    /// The entry shows the texture that was here before.
    Old,
    Unfilled,
    /// The title wrote its memory, and it was not read again yet: an old picture.
    Written,
    /// Its memory has other bytes than when it was filled, and nobody heard of a write: an old picture.
    Unheard,
}

impl State {
    fn text(self) -> &'static str {
        match self {
            State::Right => "right",
            State::Emptied => "emptied_as_covered",
            State::GivenUp => "given_up",
            State::NeverMade => "never_made",
            State::EntryEmpty => "entry_empty",
            State::Other => "other_texture",
            State::Old => "old_texture",
            State::Unfilled => "unfilled",
            State::Written => "written_not_read",
            State::Unheard => "other_bytes_unheard",
        }
    }
}

struct Layer {
    /// The records that name it, the first of them.
    record: u32,
    key: usize,
    state: State,
    since: Instant,
    /// Which filling the bytes compared with are of, and their hash.
    filled: Option<(u64, u64, u64)>,
    host_bytes: u64,
}

#[derive(Default)]
struct Counts {
    submissions: u64,
    pages: u64,
    /// Submissions with pages while a layer was wrong before the scan, and still after it.
    healed: u64,
    wrong: u64,
    before: BTreeMap<State, u64>,
    after: BTreeMap<State, u64>,
    numbers: u64,
    left_out: u64,
    not_looked: u64,
    spent: Duration,
}

#[derive(Default)]
pub(super) struct Ground {
    /// The numbers of each table, by heap and how many there are.
    tables: HashMap<(u64, usize), Vec<(usize, u32)>>,
    layers: HashMap<(u64, usize), Layer>,
    /// The layers of the tables read since the last submission was encoded, and what was wrong with each then.
    now: BTreeMap<(u64, usize), State>,
    picture: u64,
    spent: Duration,
    counts: Counts,
    said: Option<Instant>,
    second: Option<Instant>,
    lines: u32,
    lately: VecDeque<(Instant, bool, String)>,
    marks: Option<u64>,
}

#[cfg(test)]
thread_local! {
    pub(super) static HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static LINES_HERE: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    static GROUND: std::cell::RefCell<Ground> = std::cell::RefCell::default();
}

pub(super) fn on() -> bool {
    #[cfg(test)]
    return HERE.get();
    #[cfg(not(test))]
    baremetal_core::switch_on!(baremetal_core::switches::TRACE_GROUND)
}

#[cfg(test)]
fn with(run: impl FnOnce(&mut Ground, &mut Vec<String>)) {
    GROUND.with_borrow_mut(|g| LINES_HERE.with_borrow_mut(|out| run(g, out)));
}

#[cfg(not(test))]
fn with(run: impl FnOnce(&mut Ground, &mut Vec<String>)) {
    static GROUND: std::sync::Mutex<Option<Ground>> = std::sync::Mutex::new(None);
    let mut out = Vec::new();
    run(GROUND.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default(), &mut out);
    for line in out {
        tracing::info!("{line}");
    }
}

impl Ground {
    fn say(&mut self, line: String, at: Instant, out: &mut Vec<String>) {
        if self.second.is_none_or(|s| at.duration_since(s) >= Duration::from_secs(1)) {
            (self.second, self.lines) = (Some(at), 0);
        }
        self.lines += 1;
        let told = self.lines <= LINES;
        self.counts.left_out += u64::from(!told);
        if self.lately.len() >= KEPT {
            self.lately.pop_front();
        }
        if told {
            out.push(line.clone());
        }
        self.lately.push_back((at, told, line));
    }

    fn summary(&mut self, at: Instant, out: &mut Vec<String>) {
        if self.said.is_some_and(|s| at.duration_since(s) < SUMMARY) {
            return;
        }
        if self.said.replace(at).is_none() {
            return;
        }
        let c = std::mem::take(&mut self.counts);
        out.push(format!(
            "ground: 10 s: pages={} in {} submissions, {} of them with layers the scan repaired ({}), {} with layers still wrong ({}); \
             numbers written={} layers={} host_mib={} cost={} us not_looked_at={} lines_left_out={}",
            c.pages, c.submissions, c.healed, states(&c.before), c.wrong, states(&c.after), c.numbers, self.layers.len(), self.layers.values().map(|l| l.host_bytes).sum::<u64>() >> 20, c.spent.as_micros(), c.not_looked, c.left_out,
        ));
    }

    fn mark(&mut self, at: Instant, out: &mut Vec<String>) {
        let marks = baremetal_core::owner_mark::count();
        if self.marks.replace(marks).is_none_or(|m| m == marks) {
            return;
        }
        let wrong: Vec<_> = self.layers.iter().filter(|(_, l)| l.state != State::Right).collect();
        out.push(format!("ground: the owner's mark in picture {}: {} of {} layers not right", self.picture, wrong.len(), self.layers.len()));
        for ((_, entry), l) in wrong.into_iter().take(KEPT) {
            out.push(format!(
                "ground: at the mark: r={} n={entry} key={:#x} state={} for {:.1} s", l.record, l.key, l.state.text(), at.duration_since(l.since).as_secs_f32(),
            ));
        }
        out.extend(self.lately.iter().filter(|l| !l.1 && at.duration_since(l.0) <= BEFORE).map(|l| format!("{} (before the mark)", l.2)));
        self.lately.clear();
    }
}

fn states(of: &BTreeMap<State, u64>) -> String {
    let mut s = String::new();
    for (state, n) in of {
        let _ = write!(s, "{}{}={n}", if s.is_empty() { "" } else { " " }, state.text());
    }
    if s.is_empty() { "none".to_owned() } else { s }
}

impl<B: PresentBackend + DescriptorBackend> Title<B> {
    /// The scan read a table of records that names these entries, and has not yet repaired what it names.
    pub(super) fn ground_before(&self, memory: &PoolTable, heap: &NativeHeap<B>, layers: &[(usize, u32)]) {
        if layers.is_empty() {
            return;
        }
        with(|g, out| {
            let at = Instant::now();
            let picture = crate::frame::current();
            if g.picture != picture {
                (g.picture, g.spent) = (picture, Duration::ZERO);
            }
            self.ground_numbers(g, heap, layers, at, out);
            for &(index, record) in layers {
                let place = (heap.start, index);
                if g.now.contains_key(&place) {
                    continue;
                }
                if g.spent + at.elapsed() > BUDGET {
                    g.counts.not_looked += 1;
                    continue;
                }
                if let Some(state) = self.ground_look(g, memory, heap, index, record, at, "before", out) {
                    g.now.insert(place, state);
                }
            }
            let spent = at.elapsed();
            g.spent += spent;
            g.counts.spent += spent;
        });
    }

    /// The numbers of a table, when it is new or the title wrote others.
    fn ground_numbers(&self, g: &mut Ground, heap: &NativeHeap<B>, layers: &[(usize, u32)], at: Instant, out: &mut Vec<String>) {
        let table = (heap.start, layers.len());
        let before = g.tables.insert(table, layers.to_vec());
        let Some(before) = before else {
            let mut entries: Vec<_> = layers.iter().map(|l| l.0).collect();
            entries.sort_unstable();
            entries.dedup();
            let records = layers.iter().map(|l| l.1 + 1).max().unwrap_or(0);
            g.say(format!("ground: table picture={} heap={:#x} records={records} numbers={} textures={}", g.picture, heap.start, layers.len(), entries.len()), at, out);
            return;
        };
        let new: Vec<_> = before.iter().zip(layers).filter(|(a, b)| a != b).collect();
        if !new.is_empty() {
            g.counts.numbers += new.len() as u64;
            let mut line = format!("ground: record picture={} numbers={}", g.picture, new.len());
            for (old, new) in new.iter().take(6) {
                let _ = write!(line, " r={}:{}->{}", new.1, old.0, new.0);
            }
            g.say(line, at, out);
        }
    }

    /// What is wrong with the texture of entry `index`, with a line when that changed; none if its record names none.
    #[allow(clippy::too_many_arguments)]
    fn ground_look(
        &self, g: &mut Ground, memory: &PoolTable, heap: &NativeHeap<B>, index: usize, record: u32, at: Instant, when: &str, out: &mut Vec<String>,
    ) -> Option<State> {
        let (key, _) = self.host.entry_texture(heap, index)?;
        let place = (heap.start, index);
        let known = g.layers.get(&place).filter(|l| l.key == key);
        let t = self.tracked(key);
        let mut filled = known.and_then(|l| l.filled);
        let state = match (heap.shows_at(index), t) {
            (None, _) if self.host.is_covered(key) => State::Emptied,
            (None, _) if self.host.is_evicted(key) => State::GivenUp,
            (None, None) => State::NeverMade,
            (None, Some(_)) => State::EntryEmpty,
            (Some(shown), _) if shown != key && self.owner_of(shown) != self.owner_of(key) => State::Other,
            (Some(_), None) => State::Old,
            // What the chip writes is not filled from memory.
            (Some(_), Some(t)) if t.gpu_written || t.barrier_owned || t.info.render_target() => State::Right,
            (Some(_), Some(t)) if t.uploads == 0 => State::Unfilled,
            (Some(_), Some(_)) if self.marks.suspects.contains_key(&key) => State::Written,
            (Some(_), Some(t)) => {
                let bytes = some_of(memory, t.info.memory as u64, t.info.size);
                match filled {
                    Some((serial, uploads, was)) if (serial, uploads) == (t.serial, t.uploads) && was != bytes => State::Unheard,
                    _ => {
                        filled = Some((t.serial, t.uploads, bytes));
                        State::Right
                    }
                }
            }
        };
        let since = known.filter(|l| l.state == state).map_or(at, |l| l.since);
        let was = known.map_or(State::Right, |l| l.state);
        let changed = known.is_none_or(|l| l.state != state);
        g.layers.insert(place, Layer { record, key, state, since, filled, host_bytes: t.map_or(0, |t| t.host_bytes) });
        if changed && (state != State::Right || was != State::Right) {
            let of = t.map(|t| &t.info).or_else(|| self.pending.get(&key));
            let (size, address) = of.map_or(((0, 0, 0), 0), |i| ((i.width, i.height, i.format), i.memory as u64));
            let line = format!(
                "ground: layer picture={} {when} r={record} n={index} key={key:#x} address={address:#x} {}x{} f{} dropped={} uploads={} state={} was={}",
                g.picture, size.0, size.1, size.2, t.map_or(0, |t| t.dropped), t.map_or(0, |t| t.uploads), state.text(), was.text(),
            );
            g.say(line, at, out);
        }
        Some(state)
    }

    /// Looks again at the layers whose table was read for what was just encoded, if pages were composed of them.
    #[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
    pub(crate) fn trace_ground(&self, executed: &[Vec<Rc<NativeList<B>>>]) {
        if !on() {
            return;
        }
        let composes = |cmd: &Cmd<B>| match cmd {
            Cmd::Draw { binding: Some(b), targets, heaps: (Some(heap), _), .. } => {
                (targets.depth.is_none() && b.ps.as_ref().is_some_and(|p| !p.texture_records.indices.is_empty())).then(|| heap.clone())
            }
            _ => None,
        };
        let pages: Vec<_> = executed.iter().flatten().flat_map(|l| &l.cmds).filter_map(composes).collect();
        with(|g, out| {
            let at = Instant::now();
            let mut now = std::mem::take(&mut g.now);
            if let Some(heap) = pages.first() {
                if !now.keys().any(|place| place.0 == heap.start) {
                    // The list waited for another queue: its table was read with an earlier submission.
                    now.extend(g.layers.iter().filter(|(place, _)| place.0 == heap.start).map(|(&place, l)| (place, l.state)));
                }
                let memory = self.host.memory();
                let (mut before, mut after) = (BTreeMap::new(), BTreeMap::new());
                for (&(_, index), &state) in now.iter().filter(|(place, _)| place.0 == heap.start) {
                    let record = g.layers.get(&(heap.start, index)).map_or(0, |l| l.record);
                    let then = self.ground_look(g, &memory, heap, index, record, at, "after", out).unwrap_or(State::Right);
                    if then != State::Right {
                        *after.entry(then).or_insert(0) += 1;
                    } else if state != State::Right {
                        *before.entry(state).or_insert(0) += 1;
                    }
                }
                g.counts.submissions += 1;
                g.counts.pages += pages.len() as u64;
                g.counts.healed += u64::from(!before.is_empty());
                g.counts.wrong += u64::from(!after.is_empty());
                if !before.is_empty() || !after.is_empty() {
                    let line = format!(
                        "ground: pages picture={} submission={} pages={} layers={} repaired: {}; wrong: {}",
                        crate::frame::current(), self.sync_serial, pages.len(), now.len(), states(&before), states(&after),
                    );
                    g.say(line, at, out);
                }
                before.into_iter().for_each(|(s, n)| *g.counts.before.entry(s).or_insert(0) += n);
                after.into_iter().for_each(|(s, n)| *g.counts.after.entry(s).or_insert(0) += n);
            }
            g.mark(at, out);
            g.counts.spent += at.elapsed();
            g.summary(at, out);
        });
    }
}

/// A hash of [`PLACES`] places of `size` bytes of title memory at `address`.
fn some_of(memory: &PoolTable, address: u64, size: usize) -> u64 {
    let mut h = 0;
    for n in 0..PLACES {
        let mut bytes = [0u8; 64];
        let from = (size / PLACES * n) & !63;
        let len = bytes.len().min(size - from);
        if !read_title_bytes(memory, address + from as u64, &mut bytes[..len]) {
            h = super::fold(h, 1);
        }
        h = bytes.as_chunks::<8>().0.iter().fold(h, |h, w| super::fold(h, u64::from_le_bytes(*w)));
    }
    h
}

#[cfg(test)]
#[path = "ground_tests.rs"]
mod tests;
