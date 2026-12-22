//! What the memory layer decides before it asks the kernel (`BAREMETAL_MAP_FAST`), apart from the
//! asking, so that the decisions run against a model of an address space in tests on any host.
//!
//! The title's pager maps and unmaps single 64 KiB pages up to 23,000 times a second. Replacing one
//! page took five kernel calls: ask whether the range is foreign, allocate over it, take its access
//! away, ask again, map over it. The last of them does all that is needed:
//!
//! * [`Held`] knows the ranges this host reserved and has not given back. Nothing foreign can be
//!   inside one (the kernel places nobody else's memory over a mapping, and nothing in this host
//!   overwrites a range that is not its own), so the kernel need not be asked about it. Any range
//!   not wholly inside is asked about as before.
//! * [`decommit`] puts fresh no-access memory in place with one call.
//! * [`Cut`] remembers what an unmap would have taken from the kernel, so that a mapping put over
//!   the same range right after replaces it in one step. What nothing replaced is taken then.
//!
//! The kernel's side (XNU 12377.121.6, `osfmk/vm`): a fixed mapping with the overwrite flag takes
//! out what is there and puts the new mapping in as one step (`vm_map.c`, 2870-2906), and puts the
//! old one back if it fails (4133-4177). `mach_vm_allocate` enters a null object with read-write
//! protection, every right as the most, and default inheritance (`vm_kern.c`, 1456-1467);
//! `mach_vm_map` without an object enters the same with the protection asked for
//! (`mach_kernelrpc.c`, 122-124), so no protection call has to follow.
use std::collections::BTreeMap;

/// A `kern_return_t`.
pub(crate) type Kern = i32;
pub(crate) const DONE: Kern = 0;

/// The largest page of the hosts: what the kernel may round a range out to.
const PAGE: usize = 0x4000;

/// A mapped region as the kernel tells it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Seen {
    pub base: usize,
    pub len: usize,
    pub tag: u32,
    pub submap: bool,
}

/// The kernel calls the decisions here lead to. Each is one call.
pub(crate) trait Space {
    /// The first region that ends above `at`; `None` if there is none.
    fn region(&self, at: usize) -> Option<Seen>;
    /// Fresh zero pages, read-write, over whatever is there. The answer is where they begin: the
    /// kernel truncates an address inside a page and counts the length from there.
    fn allocate_over(&self, at: usize, len: usize) -> Result<usize, Kern>;
    /// Takes all access away.
    fn no_access(&self, at: usize, len: usize) -> Kern;
    /// Fresh zero pages, no access, over whatever is there.
    fn empty_over(&self, at: usize, len: usize) -> Kern;
}

/// The address ranges this host reserved and still has: page-aligned, joined where they touch.
///
/// Rules for whoever keeps it: a range goes in after the kernel gave it, and comes out before the
/// kernel takes it back. So a range is never in here while someone else could be given it.
#[derive(Debug, Default)]
pub(crate) struct Held(BTreeMap<usize, usize>);

impl Held {
    pub const fn new() -> Self {
        Held(BTreeMap::new())
    }

    /// The kernel gave `[at, at + len)`. Only whole pages of it are taken in.
    pub fn insert(&mut self, at: usize, len: usize) {
        let Some(end) = at.checked_add(len) else { return };
        let Some(mut from) = at.checked_next_multiple_of(PAGE) else { return };
        let mut to = end / PAGE * PAGE;
        if from >= to {
            return;
        }
        if let Some((&a, &b)) = self.0.range(..=from).next_back()
            && b >= from
        {
            self.0.remove(&a);
            (from, to) = (a, to.max(b));
        }
        while let Some((&a, &b)) = self.0.range(from..=to).next() {
            self.0.remove(&a);
            to = to.max(b);
        }
        self.0.insert(from, to);
    }

    /// `[at, at + len)` is about to go back to the kernel: every page it touches is let go.
    pub fn remove(&mut self, at: usize, len: usize) {
        if len == 0 {
            return;
        }
        let from = at / PAGE * PAGE;
        let to = at.saturating_add(len).checked_next_multiple_of(PAGE).unwrap_or(usize::MAX);
        if let Some((&a, &b)) = self.0.range(..from).next_back()
            && b > from
        {
            self.0.insert(a, from);
            if b > to {
                self.0.insert(to, b);
            }
        }
        while let Some((&a, &b)) = self.0.range(from..to).next() {
            self.0.remove(&a);
            if b > to {
                self.0.insert(to, b);
            }
        }
    }

    /// Whether all of `[at, at + len)` is held.
    pub fn covers(&self, at: usize, len: usize) -> bool {
        let Some(end) = at.checked_add(len) else { return false };
        self.0.range(..=at).next_back().is_some_and(|(_, &b)| end <= b)
    }
}

/// The first region in `[at, at + len)` with a VM tag or that is a submap: one this host did not
/// map (malloc, thread stacks, Metal, libraries all tag theirs). Asks the kernel region by region.
pub(crate) fn foreign(space: &impl Space, at: usize, len: usize) -> Option<Seen> {
    let end = at.saturating_add(len);
    let mut next = at;
    while next < end {
        let r = space.region(next).filter(|r| r.base < end)?;
        if r.tag != 0 || r.submap {
            return Some(r);
        }
        next = r.base + r.len.max(1);
    }
    None
}

/// Returns the range to reserved: nothing behind it, no access. `fast`: with one call; if the
/// kernel refuses that, as without. The error is the call that failed and what it returned.
pub(crate) fn decommit(space: &impl Space, at: usize, len: usize, fast: bool) -> Result<(), (&'static str, Kern)> {
    if fast && space.empty_over(at, len) == DONE {
        return Ok(());
    }
    // The protection goes where the allocation went: that call rounds a range outwards, so from the
    // caller's address inside a page it would also take the page after the range.
    let at = space.allocate_over(at, len).map_err(|kr| ("mach_vm_allocate", kr))?;
    match space.no_access(at, len) {
        DONE => Ok(()),
        kr => Err(("mach_vm_protect", kr)),
    }
}

/// Ranges whose mappings are gone from the books but still in the kernel, in the order they were
/// cut. A mapping over one takes its place there; [`Cut::left`] says what is still to be taken.
#[derive(Debug, Default)]
pub struct Cut(Vec<(usize, usize)>);

impl Cut {
    /// `[from, to)` was cut.
    pub fn cut(&mut self, from: usize, to: usize) {
        if from < to {
            self.0.push((from, to));
        }
    }

    /// The kernel has a new mapping over `[from, to)`.
    pub fn replaced(&mut self, from: usize, to: usize) {
        // Nearly always the one range cut for it.
        if let [only] = self.0.as_slice()
            && *only == (from, to)
        {
            self.0.clear();
            return;
        }
        let mut kept = Vec::with_capacity(self.0.len() + 1);
        for &(a, b) in &self.0 {
            if b <= from || to <= a {
                kept.push((a, b));
                continue;
            }
            if a < from {
                kept.push((a, from));
            }
            if to < b {
                kept.push((to, b));
            }
        }
        self.0 = kept;
    }

    /// Takes what no mapping replaced: runs of ranges that touch, each with the ranges it is made
    /// of (for whoever has to try them one by one).
    pub fn left(&mut self) -> Vec<((usize, usize), Vec<(usize, usize)>)> {
        let mut pieces = std::mem::take(&mut self.0);
        pieces.sort_unstable();
        let mut runs: Vec<((usize, usize), Vec<(usize, usize)>)> = Vec::new();
        for (a, b) in pieces {
            match runs.last_mut() {
                Some((run, parts)) if run.1 == a => {
                    run.1 = b;
                    parts.push((a, b));
                }
                _ => runs.push(((a, b), vec![(a, b)])),
            }
        }
        runs
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// The title's page, four of the kernel's.
    const BIG: usize = 4 * PAGE;
    /// Where the model's address space starts, and its kernel pages.
    const LOW: usize = 0x70_0000_0000;
    const PAGES: usize = 512;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Behind {
        Zero,
        /// Page `.1` of memory entry `.0`.
        Entry(usize, usize),
        Foreign(u32),
    }

    /// One kernel page: what is behind it and its protection (bits 1 read, 2 write).
    type Entry = Option<(Behind, u32)>;

    /// An address space that answers as XNU does.
    struct Model {
        pages: RefCell<Vec<Entry>>,
        calls: Cell<usize>,
        /// Addresses a mapping over is refused at (a kernel that fails), and whether the one-call
        /// decommit is.
        poison: RefCell<Vec<usize>>,
        no_empty: Cell<bool>,
    }

    impl Model {
        fn new() -> Self {
            Model {
                pages: RefCell::new(vec![None; PAGES]),
                calls: Cell::new(0),
                poison: RefCell::new(Vec::new()),
                no_empty: Cell::new(false),
            }
        }

        fn span(&self, at: usize, len: usize) -> Option<std::ops::Range<usize>> {
            self.calls.set(self.calls.get() + 1);
            assert!(at.is_multiple_of(PAGE) && len.is_multiple_of(PAGE), "whole pages");
            let from = at.checked_sub(LOW)? / PAGE;
            let to = from + len / PAGE;
            (len != 0 && to <= PAGES).then_some(from..to)
        }

        fn put(&self, at: usize, len: usize, entry: impl Fn(usize) -> Entry) -> Kern {
            let Some(span) = self.span(at, len) else { return 4 };
            let mut pages = self.pages.borrow_mut();
            for (k, i) in span.enumerate() {
                pages[i] = entry(k);
            }
            DONE
        }

        fn free(&self, at: usize, len: usize) -> bool {
            self.span(at, len).is_some_and(|s| self.pages.borrow()[s].iter().all(Option::is_none))
        }

        /// A fixed reservation: fails if anything is there.
        fn reserve(&self, at: usize, len: usize) -> Kern {
            if self.free(at, len) { self.put(at, len, |_| Some((Behind::Zero, 0))) } else { 3 }
        }

        /// Someone else's memory in free space (malloc, a thread's stack).
        fn stranger(&self, at: usize, len: usize, tag: u32) -> bool {
            self.free(at, len) && self.put(at, len, |_| Some((Behind::Foreign(tag), 3))) == DONE
        }

        /// A mapping over whatever is there: all of it or, refused, nothing.
        fn map_over(&self, at: usize, len: usize, entry: usize, first: usize) -> Kern {
            if self.poison.borrow().iter().any(|p| (at..at + len).contains(p)) {
                self.calls.set(self.calls.get() + 1);
                return 5;
            }
            self.put(at, len, |k| Some((Behind::Entry(entry, first + k), 3)))
        }

        fn deallocate(&self, at: usize, len: usize) -> Kern {
            self.put(at, len, |_| None)
        }

        fn protect(&self, at: usize, len: usize, prot: u32) -> Kern {
            let Some(span) = self.span(at, len) else { return 1 };
            let mut pages = self.pages.borrow_mut();
            if pages[span.clone()].iter().any(Option::is_none) {
                return 1;
            }
            for page in &mut pages[span] {
                page.as_mut().expect("mapped").1 = prot;
            }
            DONE
        }
    }

    /// The pages a fixed allocation or mapping takes: the address is truncated first and the end
    /// counted from there (`VM_SANITIZE_FLAGS_REALIGN_START`, `vm_sanitize.c`, 575-593).
    fn realigned(at: usize, len: usize) -> (usize, usize) {
        (at / PAGE * PAGE, len.next_multiple_of(PAGE))
    }

    /// The pages a protection call takes: every page the range touches (`vm_map.c`, 5680).
    fn rounded_out(at: usize, len: usize) -> (usize, usize) {
        let from = at / PAGE * PAGE;
        (from, (at + len).next_multiple_of(PAGE) - from)
    }

    impl Space for Model {
        fn region(&self, at: usize) -> Option<Seen> {
            self.calls.set(self.calls.get() + 1);
            let pages = self.pages.borrow();
            let first = (at.max(LOW) - LOW) / PAGE;
            let i = (first..PAGES).find(|&i| pages[i].is_some())?;
            let tag = match pages[i]?.0 {
                Behind::Foreign(tag) => tag,
                _ => 0,
            };
            // One region as far as one mapping goes.
            let goes_on = |k: usize| match (pages[i], pages.get(i + k).copied().flatten()) {
                (Some((Behind::Entry(e, p), a)), Some((Behind::Entry(f, q), b))) => (e, p + k, a) == (f, q, b),
                (Some(x), Some(y)) => x == y,
                _ => false,
            };
            let n = (1..).take_while(|&k| goes_on(k)).count() + 1;
            Some(Seen { base: LOW + i * PAGE, len: n * PAGE, tag, submap: false })
        }
        fn allocate_over(&self, at: usize, len: usize) -> Result<usize, Kern> {
            let (at, len) = realigned(at, len);
            match self.put(at, len, |_| Some((Behind::Zero, 3))) {
                DONE => Ok(at),
                kr => Err(kr),
            }
        }
        fn no_access(&self, at: usize, len: usize) -> Kern {
            let (at, len) = rounded_out(at, len);
            self.protect(at, len, 0)
        }
        fn empty_over(&self, at: usize, len: usize) -> Kern {
            if self.no_empty.get() {
                self.calls.set(self.calls.get() + 1);
                return 4;
            }
            let (at, len) = realigned(at, len);
            self.put(at, len, |_| Some((Behind::Zero, 0)))
        }
    }

    /// One way of doing things: an address space, the ranges held in it, and the views of
    /// `xmem_physical` (one entry per title page: the page of the pool it shows).
    struct World {
        fast: bool,
        space: Model,
        held: Held,
        views: BTreeMap<usize, usize>,
        /// Whether a range the registry vouched for had something foreign in it.
        wrong: Cell<bool>,
    }

    impl World {
        fn new(fast: bool) -> Self {
            World { fast, space: Model::new(), held: Held::new(), views: BTreeMap::new(), wrong: Cell::new(false) }
        }

        fn refused(&self, at: usize, len: usize) -> bool {
            if self.fast && self.held.covers(at, len) {
                let calls = self.space.calls.get();
                if foreign(&self.space, at, len).is_some() {
                    self.wrong.set(true);
                }
                self.space.calls.set(calls);
                return false;
            }
            foreign(&self.space, at, len).is_some()
        }

        fn reserve(&mut self, at: usize, len: usize) -> bool {
            let ok = self.space.reserve(at, len) == DONE;
            if ok {
                self.held.insert(at, len);
            }
            ok
        }

        fn decommit(&self, at: usize, len: usize) -> bool {
            !self.refused(at, len) && decommit(&self.space, at, len, self.fast).is_ok()
        }

        fn map_over(&self, at: usize, len: usize, page: usize) -> bool {
            !self.refused(at, len) && self.space.map_over(at, len, 9, page * 4) == DONE
        }

        fn release(&mut self, at: usize, len: usize) -> bool {
            if self.refused(at, len) {
                return false;
            }
            self.held.remove(at, len);
            self.space.deallocate(at, len) == DONE
        }

        /// `xmem_physical::cut_views`.
        fn cut_views(&mut self, at: usize, n: usize, cut: &mut Cut) {
            for k in 0..n {
                let from = at + k * BIG;
                if self.views.remove(&from).is_some() {
                    if self.fast {
                        cut.cut(from, from + BIG);
                    } else {
                        self.decommit(from, BIG);
                    }
                }
            }
        }

        /// `xmem_physical::Gone`'s drop.
        fn finish(&self, cut: &mut Cut) {
            for ((from, to), parts) in cut.left() {
                if !self.decommit(from, to - from) && parts.len() > 1 {
                    for (a, b) in parts {
                        self.decommit(a, b - a);
                    }
                }
            }
        }

        /// The title maps `pages` from `at` on (0 is no such page: the call ends there); fast, runs
        /// of consecutive pages go in one call, and page by page if that is refused.
        fn map_pages(&mut self, at: usize, pages: &[usize]) -> bool {
            let mut cut = Cut::default();
            self.cut_views(at, pages.len(), &mut cut);
            let (mut k, mut batch, mut ok) = (0, self.fast, true);
            while k < pages.len() {
                if pages[k] == 0 {
                    ok = false;
                    break;
                }
                let to = at + k * BIG;
                let n = 1 + (1..pages.len() - k).take_while(|&i| pages[k + i] == pages[k] + i).count();
                let n = if batch { n } else { 1 };
                if self.map_over(to, n * BIG, pages[k]) {
                    cut.replaced(to, to + n * BIG);
                    for i in 0..n {
                        self.views.insert(to + i * BIG, pages[k] + i);
                    }
                    k += n;
                } else if n > 1 {
                    batch = false;
                } else {
                    ok = false;
                    break;
                }
            }
            self.finish(&mut cut);
            ok
        }

        fn unmap_pages(&mut self, at: usize, n: usize) {
            let mut cut = Cut::default();
            self.cut_views(at, n, &mut cut);
            self.finish(&mut cut);
        }
    }

    struct Dice(u64);
    impl Dice {
        fn below(&mut self, n: usize) -> usize {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 33) as usize) % n
        }
    }

    /// Random calls of every kind, with reservations, thread stacks and other people's memory
    /// coming and going beside each other: the old way and the new end in the same address space
    /// after every single call, and answer the same.
    #[test]
    fn both_ways_end_in_the_same_address_space() {
        let (mut slow_calls, mut fast_calls, mut refusals, mut failures) = (0, 0, 0, 0);
        for seed in 0..400u64 {
            let mut dice = Dice(seed * 7919 + 1);
            let mut worlds = [World::new(false), World::new(true)];
            // Reservations made, by the title or for a thread's stack: address and length.
            let mut regions: Vec<(usize, usize)> = Vec::new();
            for step in 0..400 {
                let big = |d: &mut Dice| LOW + d.below(PAGES / 4) * BIG;
                let within = |at: usize, n: usize| n.min((LOW + PAGES * PAGE - at) / BIG).max(1);
                let answers: Vec<bool> = match dice.below(12) {
                    0 | 1 => {
                        let at = big(&mut dice);
                        let len = within(at, 1 + dice.below(24)) * BIG;
                        let a: Vec<bool> = worlds.iter_mut().map(|w| w.reserve(at, len)).collect();
                        if a[0] {
                            regions.push((at, len));
                        }
                        a
                    }
                    2 => {
                        // Someone else is given free space, often right where something just went.
                        let at = LOW + dice.below(PAGES) * PAGE;
                        let len = (1 + dice.below(6)).min((LOW + PAGES * PAGE - at) / PAGE) * PAGE;
                        let tag = 1 + dice.below(90) as u32;
                        worlds.iter().map(|w| w.space.stranger(at, len, tag)).collect()
                    }
                    3 if !regions.is_empty() => {
                        let i = dice.below(regions.len());
                        let (at, len) = regions.swap_remove(i);
                        // Whole, or its head or tail only (`reserve_granular` gives back the ends).
                        let cut = dice.below(len / BIG + 1) * BIG;
                        let (from, n) = match dice.below(3) {
                            0 if cut != 0 && cut < len => {
                                regions.push((at + cut, len - cut));
                                (at, cut)
                            }
                            1 if cut != 0 && cut < len => {
                                regions.push((at, cut));
                                (at + cut, len - cut)
                            }
                            _ => (at, len),
                        };
                        worlds
                            .iter_mut()
                            .map(|w| {
                                w.unmap_pages(from, n / BIG);
                                w.release(from, n)
                            })
                            .collect()
                    }
                    4 => {
                        // A range nobody vouches for: it may be free, foreign, or ours in part, and
                        // need not begin or end with a page of the kernel.
                        let at = LOW + dice.below(PAGES) * PAGE;
                        let len = (1 + dice.below(20)).min((LOW + PAGES * PAGE - at) / PAGE) * PAGE;
                        let (skip, short) = (dice.below(4) * (PAGE / 4), dice.below(4) * (PAGE / 4));
                        let (at, len) = if at + skip + len <= LOW + PAGES * PAGE { (at + skip, len - short) } else { (at, len) };
                        // Views stay in the books only while the title's calls go through them.
                        if worlds[0].views.range(at.saturating_sub(BIG - 1)..at + len).next().is_some() {
                            continue;
                        }
                        worlds.iter().map(|w| w.decommit(at, len)).collect()
                    }
                    5 => {
                        // The title protects a page it sees.
                        let Some((&at, _)) = worlds[0].views.range(big(&mut dice)..).next() else { continue };
                        let prot = dice.below(4) as u32;
                        worlds.iter().map(|w| w.space.protect(at, BIG, prot) == DONE).collect()
                    }
                    6 => {
                        let at = big(&mut dice);
                        let n = within(at, 1 + dice.below(12));
                        worlds.iter_mut().for_each(|w| w.unmap_pages(at, n));
                        continue;
                    }
                    7 => {
                        // Now and then the kernel refuses mappings at an address, or the one-call way.
                        let poison = if dice.below(2) == 0 { vec![big(&mut dice)] } else { Vec::new() };
                        let no_empty = dice.below(4) == 0;
                        for w in &worlds {
                            w.space.poison.replace(poison.clone());
                            w.space.no_empty.set(no_empty);
                        }
                        continue;
                    }
                    _ => {
                        let at = big(&mut dice);
                        let n = within(at, 1 + dice.below(12));
                        let mut page = 1 + dice.below(200);
                        let pages: Vec<usize> = (0..n)
                            .map(|_| {
                                page = if dice.below(3) == 0 { dice.below(200) } else { page + 1 };
                                page
                            })
                            .collect();
                        let a: Vec<bool> = worlds.iter_mut().map(|w| w.map_pages(at, &pages)).collect();
                        failures += usize::from(!a[0]);
                        a
                    }
                };
                assert_eq!(answers[0], answers[1], "seed {seed} step {step}: the answers differ");
                refusals += usize::from(!answers[0]);
                let [old, new] = &worlds;
                assert_eq!(*old.space.pages.borrow(), *new.space.pages.borrow(), "seed {seed} step {step}");
                assert_eq!(old.views, new.views, "seed {seed} step {step}");
                assert!(!new.wrong.get(), "seed {seed} step {step}: vouched for foreign memory");
            }
            slow_calls += worlds[0].space.calls.get();
            fast_calls += worlds[1].space.calls.get();
        }
        assert!(refusals > 1000 && failures > 1000, "the refusing paths were walked: {refusals} {failures}");
        assert!(fast_calls * 2 < slow_calls, "{fast_calls} calls against {slow_calls}");
    }

    /// An address inside a kernel page: both ways empty the pages the allocation took, and the page
    /// after them keeps its access. The protection call has to follow the allocation's own address
    /// for that; with the caller's it reaches one page further.
    #[test]
    fn a_decommit_from_inside_a_page_leaves_the_next_page_alone() {
        for fast in [false, true] {
            for skip in (0..PAGE).step_by(0x1000) {
                for len in (0x1000..=3 * PAGE).step_by(0x1000) {
                    let space = Model::new();
                    assert_eq!(space.map_over(LOW, 8 * PAGE, 9, 0), DONE);
                    assert_eq!(decommit(&space, LOW + PAGE + skip, len, fast), Ok(()));
                    let n = len.div_ceil(PAGE);
                    for (i, page) in space.pages.borrow()[..8].iter().enumerate() {
                        let shown = if (1..1 + n).contains(&i) { (Behind::Zero, 0) } else { (Behind::Entry(9, i), 3) };
                        assert_eq!(*page, Some(shown), "fast {fast}, {skip:#x} into a page, {len:#x} long: page {i}");
                    }
                }
            }
        }
    }

    /// The loop of the phone's recordings: a page replaced at one address, shown at a second one,
    /// taken from the second. Ten kernel calls before, three now.
    #[test]
    fn the_pagers_loop_takes_three_calls_instead_of_ten() {
        for (fast, calls) in [(false, 10), (true, 3)] {
            let mut w = World::new(fast);
            assert!(w.reserve(LOW, 64 * BIG));
            assert!(w.map_pages(LOW, &[7]));
            let before = w.space.calls.get();
            assert!(w.map_pages(LOW, &[8]));
            assert!(w.map_pages(LOW + 32 * BIG, &[8]));
            w.unmap_pages(LOW + 32 * BIG, 1);
            assert_eq!(w.space.calls.get() - before, calls, "fast: {fast}");
        }
    }

    /// [`Held`] against a set of pages, one by one.
    #[test]
    fn held_ranges_are_the_pages_given_and_not_taken_back() {
        let mut dice = Dice(5);
        for _ in 0..200 {
            let (mut held, mut pages) = (Held::new(), vec![false; 64]);
            for _ in 0..200 {
                // Also ranges that are not whole pages: only what is surely held is.
                let at = LOW + dice.below(64 * 4) * (PAGE / 4);
                let len = dice.below(20 * 4) * (PAGE / 4);
                let end = (at + len).min(LOW + 64 * PAGE);
                let len = end.saturating_sub(at);
                if dice.below(2) == 0 {
                    held.insert(at, len);
                    for (i, p) in pages.iter_mut().enumerate() {
                        let page = LOW + i * PAGE;
                        *p |= at <= page && page + PAGE <= end;
                    }
                } else {
                    held.remove(at, len);
                    for (i, p) in pages.iter_mut().enumerate() {
                        let page = LOW + i * PAGE;
                        *p &= !(len != 0 && at < page + PAGE && page < end);
                    }
                }
                for _ in 0..20 {
                    let from = dice.below(64);
                    let n = 1 + dice.below(64 - from);
                    let all = pages[from..from + n].iter().all(|&p| p);
                    assert_eq!(held.covers(LOW + from * PAGE, n * PAGE), all);
                }
                let ends: Vec<(usize, usize)> = held.0.iter().map(|(&a, &b)| (a, b)).collect();
                assert!(ends.iter().all(|(a, b)| a < b), "no empty range");
                assert!(ends.windows(2).all(|w| w[0].1 < w[1].0), "joined where they touch");
            }
        }
    }

    #[test]
    fn a_range_at_the_end_of_the_address_space_is_not_held_by_wrapping() {
        let mut held = Held::new();
        held.insert(usize::MAX - PAGE, 4 * PAGE);
        assert!(!held.covers(usize::MAX - PAGE, 4 * PAGE));
        held.insert(LOW, 4 * PAGE);
        held.remove(LOW + PAGE, usize::MAX);
        assert!(held.covers(LOW, PAGE) && !held.covers(LOW, 2 * PAGE));
    }

    #[test]
    fn a_cut_leaves_what_no_mapping_replaced() {
        let mut cut = Cut::default();
        for (a, b) in [(10, 20), (20, 30), (40, 50), (60, 60)] {
            cut.cut(a, b);
        }
        cut.replaced(24, 44);
        assert_eq!(
            cut.left(),
            [((10, 24), vec![(10, 20), (20, 24)]), ((44, 50), vec![(44, 50)])]
        );
        assert!(cut.is_empty());
        cut.cut(10, 20);
        cut.replaced(10, 20);
        assert!(cut.left().is_empty());
    }
}
