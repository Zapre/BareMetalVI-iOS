//! A phone whose system takes every page it may, under a driver that wires as Metal's does. Each
//! script is played twice: without the rule the driver has to read pages in itself, which is what
//! can stand for good, and with it it never does. The Metal code only builds for Apple, so that it
//! asks the rule at each place is checked as text ([`the_metal_code_asks_before_it_wires`]).

use super::*;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

const PAGE: usize = 16 << 10;
const NO_LINE: Count = Count { buffers: 0, pages: 0, missing: 0, old: 0, unmapped: 0, ns: 0, longest: 0 };

#[derive(Clone, Copy, Default)]
struct Page {
    unmapped: bool,
    in_memory: bool,
    used: bool,
    wired: u32,
    /// The system does not take it before this: what the rule assumes, and no more.
    stays: u64,
}

struct Phone {
    now: Cell<u64>,
    pages: RefCell<BTreeMap<usize, Page>>,
    /// Kernel calls that asked, and pages read.
    asked: Cell<u64>,
    read: Cell<u64>,
    refuses: Cell<bool>,
}

impl Pages for Phone {
    fn now(&self) -> u64 {
        self.now.get()
    }

    fn page_size(&self) -> usize {
        PAGE
    }

    fn states(&self, at: usize, out: &mut [u8]) -> bool {
        self.asked.set(self.asked.get() + 1);
        if self.refuses.get() {
            return false;
        }
        assert!(at.is_multiple_of(PAGE));
        let mut pages = self.pages.borrow_mut();
        for (i, b) in out.iter_mut().enumerate() {
            let page = pages.entry(at / PAGE + i).or_insert(Page { unmapped: true, ..Default::default() });
            *b = if page.in_memory { IN_MEMORY } else { 0 } | if page.used { USED } else { 0 };
            if page.in_memory && page.used {
                page.stays = page.stays.max(self.now.get() + STAYS);
            }
        }
        true
    }

    fn read(&self, at: usize) -> bool {
        self.read.set(self.read.get() + 1);
        let mut pages = self.pages.borrow_mut();
        let Some(page) = pages.get_mut(&(at / PAGE)).filter(|p| !p.unmapped) else { return false };
        if !page.in_memory {
            self.now.set(self.now.get() + MS / 5);
        }
        (page.in_memory, page.used) = (true, true);
        page.stays = page.stays.max(self.now.get() + STAYS);
        true
    }
}

impl Phone {
    fn new() -> Phone {
        Phone { now: Cell::new(20_000 * MS), pages: RefCell::default(), asked: Cell::new(0), read: Cell::new(0), refuses: Cell::new(false) }
    }

    /// The driver wires `[at, at + len)`: how many pages it reads in itself.
    fn wire(&self, at: usize, len: usize) -> u64 {
        let mut pages = self.pages.borrow_mut();
        let mut read = 0;
        for i in at / PAGE..(at + len).div_ceil(PAGE) {
            let page = pages.get_mut(&i).unwrap();
            read += u64::from(!page.in_memory && !page.unmapped);
            page.in_memory = true;
            page.wired += 1;
        }
        read
    }

    fn unwire(&self, at: usize, len: usize, stays: u64) {
        for i in at / PAGE..(at + len).div_ceil(PAGE) {
            let mut pages = self.pages.borrow_mut();
            let page = pages.get_mut(&i).unwrap();
            page.wired -= 1;
            page.stays = page.stays.max(stays);
        }
    }
}

struct Buffer {
    at: usize,
    len: usize,
    /// Joins the queues' set; else encoders name it.
    pool: bool,
    title: Arc<Range>,
    /// Its draws are left out by the encoding (an empty scissor, both faces culled): the host lists
    /// it, and no encoder names it.
    left_out: bool,
    gone: Arc<AtomicBool>,
}

/// The host, with the calls of `metal.rs` and `gfx.rs` in their order, and the driver.
struct World {
    ready: Ready<Phone>,
    /// Whether the host asks the rule.
    rule: bool,
    buffers: BTreeMap<usize, Buffer>,
    next: usize,
    queue_set: BTreeSet<usize>,
    /// The buffers the heap's entries name, and what its set holds of them.
    entries: BTreeSet<usize>,
    heap_set: BTreeSet<usize>,
    /// Kept out of the heap's set (the wired pressure: the passes name them).
    shed: BTreeSet<usize>,
    changed: bool,
    used: Cell<u64>,
    named_next: Cell<u64>,
    /// The driver: pages it read in itself, whether it holds the sets wired, since when nothing
    /// used them, and what command buffers in flight wired.
    driver_read: u64,
    wired: [bool; 2],
    active: [u64; 2],
    in_flight: Vec<usize>,
}

const QUEUE: usize = 0;
const HEAP: usize = 1;

impl World {
    fn new(rule: bool) -> World {
        let ready = Ready::new(Phone::new());
        // No line, which starts the counts again: the scripts read them at their end.
        ready.line_due.store(u64::MAX, Relaxed);
        let used = ready.heap_made();
        World {
            ready,
            rule,
            buffers: BTreeMap::new(),
            next: 1,
            queue_set: BTreeSet::new(),
            entries: BTreeSet::new(),
            heap_set: BTreeSet::new(),
            shed: BTreeSet::new(),
            changed: false,
            used,
            named_next: Cell::new(0),
            driver_read: 0,
            wired: [false; 2],
            active: [0; 2],
            in_flight: Vec::new(),
        }
    }

    fn phone(&self) -> &Phone {
        &self.ready.pages
    }

    fn now(&self) -> u64 {
        self.phone().now.get()
    }

    /// A no-copy buffer over `pages` pages the title wrote a while ago.
    fn buffer(&mut self, pool: bool, pages: usize) -> usize {
        let key = self.next;
        self.next += 1;
        let (at, len) = (key * 1000 * PAGE, pages * PAGE);
        for i in 0..pages {
            let page = Page { in_memory: true, ..Default::default() };
            self.phone().pages.borrow_mut().insert(at / PAGE + i, page);
        }
        let gone = Arc::new(AtomicBool::new(false));
        let title = self.ready.made(key, places(at, len, &[]), Some(gone.clone()));
        self.buffers.insert(key, Buffer { at, len, pool, title, left_out: false, gone });
        key
    }

    /// Memory runs short: the system takes every page it may.
    fn short_of_memory(&self) {
        let now = self.now();
        for page in self.phone().pages.borrow_mut().values_mut() {
            if page.wired == 0 && now >= page.stays {
                (page.in_memory, page.used) = (false, false);
            }
        }
    }

    fn wire(&mut self, key: usize) {
        let b = &self.buffers[&key];
        self.driver_read += self.ready.pages.wire(b.at, b.len);
    }

    fn unwire(&self, key: usize, stays: u64) {
        let b = &self.buffers[&key];
        self.phone().unwire(b.at, b.len, stays);
    }

    /// The driver has set `which` wired from now on.
    fn wire_set(&mut self, which: usize) {
        self.active[which] = self.now();
        if !std::mem::replace(&mut self.wired[which], true) {
            for key in if which == QUEUE { self.queue_set.clone() } else { self.heap_set.clone() } {
                self.wire(key);
            }
        }
    }

    /// Work in flight finishes, time passes, and the driver lets go of a set nothing used for
    /// [`LET_GO`] (its pages may go at once: they may have been let go of right after the last use).
    fn wait(&mut self, ms: u64) {
        let now = self.now();
        for key in std::mem::take(&mut self.in_flight) {
            self.unwire(key, now + STAYS);
        }
        self.phone().now.set(now + ms * MS);
        for which in [QUEUE, HEAP] {
            if self.wired[which] && self.now() - self.active[which] > LET_GO {
                self.wired[which] = false;
                for &key in if which == QUEUE { &self.queue_set } else { &self.heap_set } {
                    self.unwire(key, 0);
                }
            }
        }
    }

    /// The host lets go of a buffer only it names: the queues' set is committed without it.
    fn drop_buffer(&mut self, key: usize) {
        if self.entries.contains(&key) || self.heap_set.contains(&key) || self.in_flight.contains(&key) {
            return;
        }
        let b = &self.buffers[&key];
        b.gone.store(true, Release);
        if self.queue_set.remove(&key) {
            self.ready.left(&b.title);
            if self.wired[QUEUE] {
                self.unwire(key, 0);
            }
            if self.rule {
                self.ready.set_commit();
            }
            // Not known to wire the others again after a pause, so it does here.
            self.wire_set(QUEUE);
        }
        self.buffers.remove(&key);
    }

    /// `Metal::make_resident`; `relief`: members leave the queues' set first, those it names too.
    fn make_resident(&mut self, named: &[usize], relief: bool) {
        if self.rule {
            let unwired = named.iter().filter(|k| !self.queue_set.contains(k));
            self.ready.submission(unwired.map(|k| (self.buffers[k].pool, &self.buffers[k].title)));
        }
        if relief {
            for key in std::mem::take(&mut self.queue_set) {
                if self.wired[QUEUE] {
                    self.unwire(key, self.now() + STAYS);
                }
                self.ready.left(&self.buffers[&key].title);
            }
        }
        let joining: Vec<usize> = named.iter().copied().filter(|k| self.buffers[k].pool && !self.queue_set.contains(k)).collect();
        if !joining.is_empty() {
            self.wire_set(QUEUE);
            for key in joining {
                self.queue_set.insert(key);
                self.buffers[&key].title.joined();
                self.wire(key);
            }
        }
    }

    /// `Heap::commit_membership`.
    fn commit_heap(&mut self) {
        let wanted: BTreeSet<usize> = self.entries.difference(&self.shed).copied().collect();
        let added: Vec<usize> = wanted.difference(&self.heap_set).copied().collect();
        let removed: Vec<usize> = self.heap_set.difference(&wanted).copied().collect();
        if added.is_empty() && removed.is_empty() {
            return;
        }
        self.changed = true;
        if self.rule {
            self.ready.heap_commit(&self.used, &added, &removed);
        }
        if !added.is_empty() {
            self.wire_set(HEAP);
        }
        for key in removed {
            self.heap_set.remove(&key);
            if self.wired[HEAP] {
                self.unwire(key, self.now() + STAYS);
            }
        }
        for key in added {
            self.heap_set.insert(key);
            self.wire(key);
        }
    }

    /// A submission whose passes name `named` and reach the heap. `gap`: the heap's set was
    /// committed moments ago, so new entries wait and the passes name them. One command buffer for
    /// each of `stops`, whose encoding stands for so many milliseconds while memory runs short.
    fn submit_after(&mut self, named: &[usize], gap: bool, relief: bool, stops: &[u64]) {
        self.make_resident(named, relief);
        if self.rule {
            self.ready.heap_used(&self.used);
        }
        if !gap {
            self.commit_heap();
        }
        for (piece, &ms) in stops.iter().enumerate() {
            let outside: Vec<usize> = self.entries.difference(&self.heap_set).copied().collect();
            let named: Vec<usize> = named.iter().copied().filter(|k| !self.buffers[k].left_out).collect();
            if self.rule {
                // `Metal::names`, for two draws.
                for key in named.iter().chain(&named) {
                    self.ready.named(&self.buffers[key].title);
                }
                // `Heap::with_slices` for one pass, `emit_scoped_ranges` for another.
                let changed = std::mem::take(&mut self.changed);
                self.ready.entries(&self.named_next, changed, || outside.iter().copied());
                self.ready.some_entries(outside.iter().copied().take(1));
            }
            if ms != 0 {
                self.wait(ms / 2);
                self.short_of_memory();
                if ms % 2 == 0 {
                    self.present();
                }
                self.wait(ms - ms / 2);
                self.short_of_memory();
            }
            if self.rule {
                self.ready.commit(piece + 1 < stops.len());
            }
            self.wire_set(QUEUE);
            self.wire_set(HEAP);
            for key in named.iter().chain(&outside).copied() {
                if !self.queue_set.contains(&key) {
                    self.wire(key);
                    self.in_flight.push(key);
                }
            }
        }
    }

    fn submit(&mut self, named: &[usize]) {
        self.submit_after(named, false, false, &[0]);
    }

    /// A present: its command buffer goes to the title's queue, which has the queues' set.
    fn present(&mut self) {
        if self.rule {
            self.ready.present();
        }
        self.wire_set(QUEUE);
    }

    fn name(&mut self, key: usize) {
        self.changed |= self.entries.insert(key);
    }

    fn unname(&mut self, key: usize) {
        self.changed |= self.entries.remove(&key);
    }

    fn count(&self, path: Path) -> Count {
        lock(&self.ready.tally).by[path as usize]
    }
}

/// Plays `script` without the rule, where the driver must have read pages in itself (else it shows
/// nothing), and with it, where it must never have.
fn never_left_to_the_driver(script: impl Fn(&mut World)) -> World {
    let mut without = World::new(false);
    script(&mut without);
    assert!(without.driver_read > 0, "the driver had nothing to read in even without the rule");
    let mut with = World::new(true);
    script(&mut with);
    assert_eq!(with.driver_read, 0, "the driver read pages in itself");
    assert_eq!(with.count(Path::Unlisted), NO_LINE, "an encoder named what the submission did not list");
    with
}

#[test]
fn a_buffer_that_joins_the_queues_set() {
    let w = never_left_to_the_driver(|w| {
        let run = w.buffer(true, 10);
        w.short_of_memory();
        w.submit(&[run]);
    });
    assert_eq!((w.count(Path::QueueSet).buffers, w.count(Path::QueueSet).missing), (1, 10));
}

#[test]
fn a_buffer_that_left_the_queues_set_and_joins_it_again() {
    never_left_to_the_driver(|w| {
        let (run, other) = (w.buffer(true, 10), w.buffer(true, 3));
        w.submit(&[run, other]);
        w.driver_read = 0;
        w.wait(20);
        w.submit_after(&[other], false, true, &[0]);
        for _ in 0..8 {
            w.wait(300);
            w.short_of_memory();
            w.present();
        }
        w.submit(&[run, other]);
    });
}

#[test]
fn a_buffer_the_heap_names_joins_its_set() {
    let w = never_left_to_the_driver(|w| {
        let (run, other) = (w.buffer(true, 10), w.buffer(true, 1));
        w.name(run);
        w.short_of_memory();
        w.submit(&[other]);
    });
    assert_eq!((w.count(Path::HeapSet).buffers, w.count(Path::HeapSet).missing), (1, 10));
}

#[test]
fn a_member_the_heaps_set_gave_to_the_passes_and_takes_back() {
    never_left_to_the_driver(|w| {
        let run = w.buffer(true, 10);
        w.name(run);
        w.submit(&[]);
        w.driver_read = 0;
        for _ in 0..3 {
            w.shed.insert(run);
            w.submit(&[]);
            w.wait(400);
            w.short_of_memory();
            w.submit(&[]);
            w.wait(1500);
            w.short_of_memory();
            w.present();
            w.wait(100);
            w.shed.clear();
            w.submit(&[]);
        }
    });
}

#[test]
fn a_span_or_an_alias_its_encoders_name() {
    let w = never_left_to_the_driver(|w| {
        let span = w.buffer(false, 4);
        for _ in 0..5 {
            w.short_of_memory();
            w.submit(&[span]);
            w.wait(1500);
        }
    });
    assert_eq!((w.count(Path::Named).buffers, w.count(Path::Named).missing), (5, 20));
}

/// The host lists the buffers of draws the encoding leaves out, too. No command buffer wires those,
/// so to be listed again and again does not keep their pages in memory.
#[test]
fn a_buffer_only_draws_left_out_name_is_not_taken_for_wired() {
    never_left_to_the_driver(|w| {
        let (span, other) = (w.buffer(false, 4), w.buffer(true, 1));
        w.buffers.get_mut(&span).unwrap().left_out = true;
        for _ in 0..10 {
            w.submit(&[span, other]);
            w.wait(300);
            w.short_of_memory();
        }
        // The draw is on screen again.
        w.buffers.get_mut(&span).unwrap().left_out = false;
        w.submit(&[span, other]);
    });
}

/// The net under it all: a buffer an encoder names without the submission having listed it is looked
/// at there and then, and counted apart, where nothing should ever be counted.
#[test]
fn a_buffer_not_on_the_submissions_list() {
    let mut w = World::new(true);
    let (span, listed) = (w.buffer(false, 4), w.buffer(false, 2));
    w.submit(&[listed]);
    for (looks, missing, then) in [(1, 4, 300), (1, 4, 1500), (2, 8, 20)] {
        w.make_resident(&[listed], false);
        w.short_of_memory();
        for key in [listed, span, span] {
            w.ready.named(&w.buffers[&key].title);
        }
        w.wire(span);
        w.in_flight.push(span);
        w.ready.commit(false);
        let c = w.count(Path::Unlisted);
        assert_eq!((c.buffers, c.missing, w.driver_read), (looks, missing, 0));
        w.wait(then);
    }
    // One its encoding stood long over is still looked at again before the command buffer goes.
    let late = w.buffer(false, 3);
    w.make_resident(&[], false);
    w.ready.named(&w.buffers[&late].title);
    w.wait(1200);
    w.short_of_memory();
    w.ready.commit(false);
    w.wire(late);
    assert_eq!(w.driver_read, 0);
    // The queues' set holds it: nothing to look at.
    let run = w.buffer(true, 3);
    w.submit(&[run]);
    let before = w.count(Path::Unlisted);
    w.wait(900);
    w.ready.named(&w.buffers[&run].title);
    assert_eq!(w.count(Path::Unlisted), before);
}

/// An alias of the title's mapping keeps the pages it was made over when the title maps others at
/// its address, and a heap entry may still name it then: its pages are looked at in the pools.
#[test]
fn an_alias_is_looked_at_where_its_pages_are() {
    let mut w = World::new(true);
    let (pool, title) = (w.buffer(true, 8), w.buffer(true, 4));
    let (pool, title) = (w.buffers[&pool].at, w.buffers[&title].at);
    let pieces = [(pool + 5 * PAGE, 3 * PAGE), (pool, PAGE)];
    let alias = w.ready.made(900, places(title, 4 * PAGE, &pieces), None);
    w.short_of_memory();
    w.ready.submission([(false, &alias)].into_iter());
    let read: u64 = pieces.iter().map(|&(at, len)| w.phone().wire(at, len)).sum();
    assert_eq!((read, w.count(Path::Named).missing), (0, 4));
    assert_eq!(w.phone().wire(title, 4 * PAGE), 4, "the title's address is another's by now");
    // Not all of it known: at its own address.
    assert_eq!(*places(title, 4 * PAGE, &pieces[..1]), [(title, 4 * PAGE)]);
    assert_eq!(*places(title, 4 * PAGE, &[]), [(title, 4 * PAGE)]);
}

/// The first commit of a new heap's set is not one after a pause: what the other heaps hold is left
/// alone.
#[test]
fn a_new_heap_has_nothing_looked_at() {
    let mut w = World::new(true);
    for _ in 0..50 {
        let run = w.buffer(true, 10);
        w.name(run);
    }
    w.submit(&[]);
    w.wait(900);
    w.present();
    let asked = w.phone().asked.get();
    w.ready.heap_commit(&w.ready.heap_made(), &[], &[]);
    assert_eq!(w.phone().asked.get(), asked);
}

#[test]
fn an_entry_too_new_for_the_heaps_set() {
    let w = never_left_to_the_driver(|w| {
        let (old, new) = (w.buffer(true, 1), w.buffer(true, 10));
        w.name(old);
        w.submit(&[]);
        w.driver_read = 0;
        w.name(new);
        w.short_of_memory();
        w.submit_after(&[], true, false, &[0]);
    });
    assert_eq!((w.count(Path::Entry).buffers, w.count(Path::Entry).missing), (1, 10));
}

#[test]
fn everything_the_sets_hold_after_a_pause() {
    for back in [|w: &mut World| w.present(), |w: &mut World| w.submit(&[]), |w: &mut World| {
        // Work of the title's threads comes first: a heap's set, then the queues'.
        let new = w.buffer(true, 1);
        w.name(new);
        w.commit_heap();
        w.submit(&[new]);
    }] {
        let w = never_left_to_the_driver(|w| {
            let (run, entry) = (w.buffer(true, 10), w.buffer(true, 5));
            w.name(entry);
            w.submit(&[run]);
            w.wait(30_000);
            w.short_of_memory();
            w.driver_read = 0;
            back(w);
            w.submit(&[run]);
        });
        assert!(w.count(Path::Pause).missing >= 15);
    }
}

#[test]
fn a_heap_no_command_buffer_used_while_others_went_on() {
    // Its set wires everything again for the next command buffer, or as it is committed itself: by
    // the submission, or by one of the title's threads before it.
    for (new_entry, by_the_title) in [(false, false), (true, false), (true, true)] {
        never_left_to_the_driver(|w| {
            let (entry, new) = (w.buffer(true, 5), w.buffer(true, 1));
            w.name(entry);
            w.submit(&[]);
            w.driver_read = 0;
            for _ in 0..30 {
                w.wait(100);
                w.short_of_memory();
                w.present();
            }
            if new_entry {
                w.name(new);
            }
            if by_the_title {
                w.commit_heap();
            }
            w.submit(&[]);
        });
    }
}

/// What was looked at when a submission began is looked at again before its command buffer goes, if
/// encoding stood so long that its pages may have gone: a pipeline to compile, presents or not.
#[test]
fn encoding_that_stands_for_long() {
    for stop in [400, 401, 1100, 1101, 5000, 5001] {
        let w = never_left_to_the_driver(|w| {
            let (span, run, entry, new) = (w.buffer(false, 4), w.buffer(true, 10), w.buffer(true, 5), w.buffer(true, 3));
            w.name(entry);
            w.submit(&[span, run]);
            // Named every 650 ms: its pages stay, so far, for 350 ms more.
            w.wait(650);
            w.driver_read = 0;
            w.name(new);
            w.submit_after(&[span, run], true, false, &[stop, 0, stop]);
        });
        assert!(w.count(Path::Late).buffers >= 2);
    }
    // New to the driver, and encoding took a little long: that much again, and no more.
    let mut w = World::new(true);
    let spans: Vec<usize> = (0..9).map(|_| w.buffer(false, 4)).collect();
    w.submit(&spans[1..]);
    w.submit_after(&spans, false, false, &[60, 60, 0, 50, 90]);
    assert_eq!((w.count(Path::Named).buffers, w.count(Path::Late).buffers), (9, 2));
}

#[test]
fn the_queues_set_is_committed_without_a_buffer_after_a_pause() {
    never_left_to_the_driver(|w| {
        let (run, gone) = (w.buffer(true, 10), w.buffer(true, 1));
        w.submit(&[run, gone]);
        w.wait(30_000);
        w.short_of_memory();
        w.driver_read = 0;
        w.drop_buffer(gone);
    });
}

/// A load that commits sets but no command buffer: everything is looked at again only when it may
/// have gone.
#[test]
fn a_long_pause_is_not_spent_looking() {
    let mut w = World::new(true);
    let runs: Vec<usize> = (0..200).map(|_| w.buffer(true, 10)).collect();
    w.submit(&runs);
    w.wait(2000);
    for _ in 0..100 {
        let new = w.buffer(true, 1);
        w.name(new);
        w.commit_heap();
        w.wait(20);
    }
    let c = w.count(Path::Pause);
    assert!((200..=3 * 300).contains(&c.buffers), "{c:?}");
}

/// Reading everything back takes longer than a look is good for. It is not done twice for that.
#[test]
fn everything_read_back_is_looked_at_once() {
    let mut w = World::new(true);
    let runs: Vec<usize> = (0..200).map(|_| w.buffer(true, 40)).collect();
    w.submit(&runs);
    w.wait(2000);
    w.short_of_memory();
    let before = w.now();
    w.submit(&runs);
    let c = w.count(Path::Pause);
    assert_eq!((c.buffers, c.missing, w.driver_read), (200, 200 * 40, 0));
    assert!(w.now() - before > STAYS);
}

/// Any order of all of it, with memory short most of the time.
#[test]
fn any_order_of_it_all() {
    fn play(w: &mut World, seed: u64) {
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut next = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 20) as usize % n
        };
        for _ in 0..1500 {
            let keys: Vec<usize> = w.buffers.keys().copied().collect();
            let some = |n: usize| keys.iter().copied().filter(|k| k % (n + 2) == 0).take(8).collect::<Vec<_>>();
            match next(17) {
                0 | 1 if keys.len() < 60 => {
                    let (pool, pages) = (next(3) != 0, 1 + next(20));
                    w.buffer(pool, pages);
                }
                2 | 3 if !keys.is_empty() => w.name(keys[next(keys.len())]),
                4 if !keys.is_empty() => w.unname(keys[next(keys.len())]),
                5 if !keys.is_empty() => {
                    let key = keys[next(keys.len())];
                    if !w.shed.remove(&key) {
                        w.shed.insert(key);
                    }
                }
                6 | 7 => w.short_of_memory(),
                8 => w.wait(1 + next(400) as u64),
                9 if next(6) == 0 => w.wait(1100 + next(20_000) as u64),
                10 => w.present(),
                11 => w.commit_heap(),
                12 if !keys.is_empty() && next(3) == 0 => w.drop_buffer(keys[next(keys.len())]),
                16 if !keys.is_empty() => {
                    let b = w.buffers.get_mut(&keys[next(keys.len())]).unwrap();
                    b.left_out = !b.left_out;
                }
                _ => {
                    let named = some(next(5));
                    let (gap, relief) = (next(2) == 0, next(10) == 0);
                    let stops: Vec<u64> = (0..1 + next(4))
                        .map(|_| {
                            let longest = [50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 500, 3000][next(12)];
                            next(longest) as u64
                        })
                        .collect();
                    w.submit_after(&named, gap, relief, &stops);
                    w.wait(next(40) as u64);
                }
            }
        }
    }
    for seed in 1..=60 {
        never_left_to_the_driver(|w| play(w, seed));
    }
}

/// The picture rate is the submit thread's: the same buffers picture after picture ask the system
/// nothing, however the system ages their pages, whether every submission names them or one of each
/// picture (17 a picture of 207 to 395 ms on the phone).
#[test]
fn steady_play_asks_the_system_nothing() {
    for between in [17, 210, 395, 600] {
        let mut w = World::new(true);
        let runs: Vec<usize> = (0..300).map(|_| w.buffer(true, 10)).collect();
        let spans: Vec<usize> = (0..60).map(|_| w.buffer(false, 4)).collect();
        for &key in &runs[..200] {
            w.name(key);
        }
        let named: Vec<usize> = runs[100..].iter().chain(&spans).copied().collect();
        w.submit(&named);
        let asked = w.phone().asked.get();
        for _ in 0..200 {
            w.wait(between);
            w.short_of_memory();
            w.submit_after(&named, false, false, &[10, 10, 20]);
        }
        assert_eq!((w.phone().asked.get(), w.driver_read), (asked, 0), "{between} ms");
    }
}

/// The rule's own work for a picture in steady play, with the phone's counts of 23 December: 18
/// submissions, 42 command buffers, 200 passes over the heap, 1,100 buffers named 10 times each and, at worst,
/// none of them in the queues' set, 170 entries its set leaves to the passes, 7,000 runs.
#[test]
#[ignore = "a measurement: run it alone with --release --nocapture"]
fn what_a_picture_costs() {
    let ready = Ready::new(Process);
    let all: Vec<Arc<Range>> = (0..7000).map(|key| ready.made(key, places(key * 64 * PAGE, 10 * PAGE, &[]), None)).collect();
    let (used, next) = (Cell::new(ready.pages.now()), Cell::new(0));
    ready.heap_commit(&used, &(0..5000).collect::<Vec<_>>(), &[]);
    let picture = || {
        for s in 0..18 {
            ready.submission(all[s * 61..(s + 1) * 61].iter().map(|r| (false, r)));
            ready.heap_used(&used);
            // Each by 10 draws.
            for r in (0..10).flat_map(|_| &all[s * 61..(s + 1) * 61]) {
                ready.named(r);
            }
            for pass in 0..11 {
                ready.entries(&next, false, || 5000..5170);
                ready.some_entries(5000 + pass * 10..5010 + pass * 10);
            }
            ready.commit(true);
            ready.commit(false);
        }
        (0..6).for_each(|_| ready.present());
    };
    picture();
    let looked = lock(&ready.tally).by.iter().map(|c| c.buffers).sum::<u64>();
    let begun = std::time::Instant::now();
    (0..1000).for_each(|_| picture());
    eprintln!("{:.1} us a picture", begun.elapsed().as_secs_f64() * 1e3);
    assert_eq!(lock(&ready.tally).by.iter().map(|c| c.buffers).sum::<u64>(), looked);
}

#[test]
fn a_page_nothing_is_mapped_at_is_left_alone() {
    let mut w = World::new(true);
    let span = w.buffer(false, 6);
    let at = w.buffers[&span].at / PAGE;
    for i in [at + 2, at + 3] {
        *w.phone().pages.borrow_mut().get_mut(&i).unwrap() = Page { unmapped: true, ..Default::default() };
    }
    w.submit(&[span]);
    let c = w.count(Path::Named);
    assert_eq!((c.pages, c.missing, c.old, c.unmapped), (6, 0, 4, 2));
}

#[test]
fn a_system_that_does_not_say_has_every_page_read() {
    let mut w = World::new(true);
    let span = w.buffer(false, 300);
    w.short_of_memory();
    w.phone().refuses.set(true);
    w.submit(&[span]);
    assert_eq!((w.phone().read.get(), w.driver_read), (300, 0));
}

#[test]
fn a_page_not_used_lately_is_read_once_so_that_it_stays() {
    let mut w = World::new(true);
    let span = w.buffer(false, 4);
    // In memory, but the next the system takes.
    w.make_resident(&[span], false);
    w.short_of_memory();
    w.wire(span);
    assert_eq!((w.count(Path::Named).old, w.driver_read), (4, 0));
}

/// Another thread that finds the range good has it wired at once, so it is good only when read.
#[test]
fn a_range_is_good_only_once_its_pages_are_there() {
    struct Slow(Mutex<Option<Arc<Range>>>, AtomicU64);
    impl Pages for Slow {
        fn now(&self) -> u64 {
            self.1.load(Acquire)
        }
        fn page_size(&self) -> usize {
            PAGE
        }
        fn states(&self, _: usize, out: &mut [u8]) -> bool {
            out.fill(0);
            true
        }
        fn read(&self, _: usize) -> bool {
            let now = self.1.fetch_add(MS, AcqRel);
            assert!(!lock(&self.0).as_ref().unwrap().good(now));
            true
        }
    }
    let ready = Ready::new(Slow(Mutex::new(None), AtomicU64::new(5000 * MS)));
    let range = ready.made(1, places(0, 20 * PAGE, &[]), None);
    *lock(&ready.pages.0) = Some(range.clone());
    ready.submission([(true, &range)].into_iter());
    assert!(range.good(ready.pages.now()));
}

#[test]
fn a_look_that_takes_long_is_repeated_but_not_for_ever() {
    struct Losing(AtomicU64, AtomicU64);
    impl Pages for Losing {
        fn now(&self) -> u64 {
            self.0.load(Acquire)
        }
        fn page_size(&self) -> usize {
            PAGE
        }
        fn states(&self, _: usize, out: &mut [u8]) -> bool {
            self.1.fetch_add(1, AcqRel);
            out.fill(0);
            true
        }
        fn read(&self, _: usize) -> bool {
            self.0.fetch_add(30 * MS, AcqRel);
            true
        }
    }
    let ready = Ready::new(Losing(AtomicU64::new(5000 * MS), AtomicU64::new(0)));
    let (long, short) = (ready.made(1, places(0, 5 * PAGE, &[]), None), ready.made(2, places(0, PAGE, &[]), None));
    ready.submission([(true, &long)].into_iter());
    assert_eq!(ready.pages.1.load(Acquire), PASSES as u64);
    ready.submission([(true, &short)].into_iter());
    assert_eq!(ready.pages.1.load(Acquire), PASSES as u64 + 1);
}

#[test]
fn a_buffer_metal_let_go_of_is_forgotten() {
    let mut w = World::new(true);
    let (run, other) = (w.buffer(true, 2), w.buffer(true, 2));
    w.name(run);
    w.buffers[&run].gone.store(true, Release);
    // Its address may be another allocation's by now, one that is not title memory.
    w.ready.heap_commit(&w.used, &[run, 77], &[]);
    assert_eq!(w.count(Path::HeapSet), NO_LINE);
    for _ in 0..SWEEP_FROM {
        w.buffer(true, 1);
    }
    let all = lock(&w.ready.ranges);
    assert!(all.by_key.get(&run).is_none() && all.by_key.get(&other).is_some());
}

#[test]
fn a_buffer_nobody_watches_is_gone_with_its_owner() {
    let ready = Ready::new(Phone::new());
    let watched = Arc::new(AtomicBool::new(false));
    let (a, b) = (ready.made(1, places(0, PAGE, &[]), None), ready.made(2, places(0, PAGE, &[]), Some(watched)));
    a.dropped();
    b.dropped();
    assert!(a.gone() && !b.gone());
}

#[test]
fn a_line_every_ten_seconds_if_there_was_something() {
    let mut tally = Tally::default();
    assert_eq!(tally.line(5 * MS), None);
    tally.line_at = 4_000 * MS;
    tally.by[Path::HeapSet as usize] = Count { buffers: 12, pages: 130, missing: 3, old: 40, unmapped: 0, ns: 2 * MS, longest: MS };
    tally.by[Path::Named as usize].add(&Count { buffers: 1, pages: 4, missing: 0, old: 0, unmapped: 1, ns: MS / 2, longest: MS / 2 });
    assert_eq!(
        tally.line(14_000 * MS).unwrap(),
        "wiring: looked at 13 buffers over title memory before the driver wires them (134 pages): 3 pages were missing and read in, 40 not used lately read too, 1 not mapped; 2.5 ms in all, longest 1.0 ms; joined a heap's set 12 (3 missing, 2.0 ms), named by encoders 1 (0 missing, 0.5 ms); 10 s (BAREMETAL_WIRE_READY)"
    );
    assert_eq!(tally.line(24_000 * MS), None);
    // The paths' places in the tally are their order in the list.
    assert!(PATHS.iter().enumerate().all(|(i, (path, _))| *path as usize == i));

    let mut w = World::new(true);
    w.ready.line_due.store(0, Relaxed);
    let span = w.buffer(false, 1);
    w.submit(&[span]);
    assert!(!w.ready.counted.load(Relaxed), "the first commit writes the first line");
    w.wait(1500);
    w.submit(&[span]);
    assert!(w.ready.counted.load(Relaxed), "the next is not due yet");
    w.wait(9000);
    w.present();
    assert!(!w.ready.counted.load(Relaxed));
}

#[test]
fn on_on_a_phone_unless_it_is_0() {
    assert!(asked(None, true) && !asked(None, false));
    assert!(!asked(Some("0"), true) && !asked(Some(" 0 "), true));
    assert!(asked(Some("1"), false) && asked(Some(""), true));
}

/// The text of `function` in `source`: from its line to the line that closes it.
fn text_of<'a>(source: &'a str, function: &str) -> &'a str {
    let at = source.find(function).unwrap_or_else(|| panic!("no `{function}`"));
    let start = source[..at].rfind('\n').map_or(0, |n| n + 1);
    let indent = source[start..].len() - source[start..].trim_start_matches(' ').len();
    let close = format!("\n{}}}", " ".repeat(indent));
    let len = source[start..].find(&close).unwrap_or_else(|| panic!("`{function}` has no end"));
    &source[start..start + len]
}

/// `source` without any white space, so that a check of it does not depend on the line breaks.
fn packed(source: &str) -> String {
    source.split_whitespace().collect()
}

/// The places where the driver may wire title memory (measured, see the module's text), and the
/// call that comes first in each. A new such place belongs in this list. The calls stand here whole:
/// a wrong argument (`b.is_resident()` for `!b.is_resident()`) takes the rule away as well as no call.
#[test]
fn the_metal_code_asks_before_it_wires() {
    let metal = include_str!("metal.rs");
    let gfx = include_str!("gfx.rs");
    let own = include_str!("gfx/own_pass.rs");
    let make_resident = "fn make_resident(&self, queue: &Queue";
    let submission = "let unwired = buffers.iter().filter(|b| !b.is_resident());
        crate::wire_ready::submission(unwired.filter_map(|b| Some((b.pool && self.pool_sets, b.title.as_ref()?))));";
    let places = [
        (metal, make_resident, submission, "if !self.pool_sets"),
        (metal, make_resident, submission, "set.commit();"),
        (metal, make_resident, "b.resident.borrow_mut().take(); crate::wire_ready::left(b.title.as_ref());", "m.gone(key);"),
        (metal, make_resident, "if let Some(title) = &b.title { title.joined(); }", "if joined {"),
        (metal, "impl Drop for Buffer", "crate::wire_ready::left(self.title.as_ref());", "set.commit()"),
        (metal, "impl Drop for Buffer", "crate::wire_ready::set_commit();", "set.commit()"),
        (gfx, "fn commit_membership(", "added.borrow_mut().push(key(allocation));", "set.addAllocation(ProtocolObject::from_ref(&**allocation))"),
        (gfx, "fn commit_membership(", "removed.borrow_mut().push(key(allocation));", "set.removeAllocation("),
        (gfx, "fn commit_membership(", "crate::wire_ready::heap_commit(&self.used, &added.borrow(), &removed.borrow());", "self.publish_set("),
        (gfx, "fn with_slices<", "self.ready_to_name(changed, &slices);", "return f(&slices.0, &slices.1);"),
        (gfx, "fn ready_to_name(", "crate::wire_ready::entries(&self.named_next, changed,", "|| ro.iter().chain(rw).map(key)"),
        (gfx, "fn emit_scoped_ranges(", "crate::wire_ready::some_entries(items.iter().map(|x| x.0));", "use_batch(&batch"),
        (gfx, "fn names(&self, b: &Buffer", "if needed {", "b.named();"),
        (gfx, "fn encode_blit(", "[src, dst].iter().for_each(|b| b.0.named());", "e.copyFromBuffer_sourceOffset_toBuffer_"),
        (gfx, "fn encode_blit(", "dst.0.named();", "e.fillBuffer_range_value("),
        (gfx, "fn encode_blit(", "src.0.named();", "&src.0.buf, src_off,"),
        (gfx, "fn encode_blit(", "&src.format); dst.0.named();", "&dst.0.buf, dst_off,"),
        (own, "fn try_encode_own(", "pass.buffers.iter().for_each(|b| b.0.named());", "e.setBuffer_offset_atIndex("),
        (gfx, "fn commit_piece(", "crate::wire_ready::commit(true);", "cb.commit()"),
        (gfx, "fn submit_passes(&self, queue: &Queue", "crate::wire_ready::commit(false);", "cb.commit()"),
        (include_str!("gfx/prepare.rs"), "fn prepare_submission(", "crate::wire_ready::heap_used(&h.used);", "self.commit_heap(h);"),
        (include_str!("present.rs"), "fn try_present(", "crate::wire_ready::present();", "cb.commit();"),
        (include_str!("smooth.rs"), "fn take(\n", "crate::wire_ready::present();", "cb.commit();"),
    ];
    for (source, function, asks, wires) in places {
        let source = source.replace("\r\n", "\n");
        let text = packed(text_of(&source, function));
        let wires = text.find(&packed(wires)).unwrap_or_else(|| panic!("`{function}` has no `{wires}` any more"));
        assert!(text.find(&packed(asks)).is_some_and(|at| at < wires), "`{function}`: `{asks}` does not come first");
    }
    // The kernel's and the draw's buffers of a pass of our own.
    assert_eq!(own.matches("pass.buffers.iter().for_each(|b| b.0.named());").count(), own.matches("zip(&pass.buffers)").count());
    assert!(gfx.contains("used: crate::wire_ready::heap_made(),"));
    // Every no-copy buffer over title memory is known to the rule, with its whole length.
    let made = metal.matches("newBufferWithBytesNoCopy_length_options_deallocator(").count();
    assert_eq!(metal.matches("title: title_range(&buf, ptr, len, ").count(), made);
    let metal = packed(metal);
    for whole in [
        "crate::wire_ready::made(allocation_of(buf), || crate::wire_ready::places(at as usize, len, in_pools), gone.cloned())",
        "in_pools = pages;",
        "title: title_range(&buf, ptr, len, in_pools, Some(&gone)),",
    ] {
        assert!(metal.contains(&packed(whole)), "`{whole}`");
    }
}
