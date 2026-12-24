//! `BAREMETAL_POOL_RUNS_IDLE=<frames>` (phase 2 of the pool views, step 3): with views over runs of
//! pages (`BAREMETAL_POOL_PAIRS=pages`) a page that no page-table lookup marked (`use_marks`) for
//! that many frames is not shown, so a run all of whose pages are idle goes as a run whose pages
//! the GPU can no longer reach goes (`NativeHost::follow_runs`): its pair once the work that may
//! name it has finished, its buffer with the last thing that names it (with
//! `BAREMETAL_POOL_RELEASE_GONE_RUNS`, through `gone_runs`).
//!
//! * Grace: a page is idle only `frames` frames after it was first seen shown (the GPU can reach it
//!   and it would have a run), so nothing goes at boot; a page that stops being shown starts again
//!   when it comes back, and so does a page a mapping change in the pool table's log went over
//!   since the runs were last followed (`PoolTable::changed_since`): a page the pager hands out
//!   again, also between two page tables, is written by the GPU through a run.
//! * Back: the page table keeps the level-2 block of every 256 MiB region the title mapped for the
//!   GPU (`addr::build_regions_keeping`), so a lookup into a page no run holds still stores its
//!   mark at an entry that names the page. A sweep that finds an idle page marked with no run over it
//!   makes the runs be followed again ([`RunsIdle::stamp`]); the page, and those of its MiB, are
//!   shown again and get runs as new pages do (`Regions::cover`, and a buffer through `wrap_pool`,
//!   never the old one). Until then lookups there read zeros: some frames after a camera cut.
//! * A range a command names (`NativeHost::run_for`: buffer views mirrored into heap entries,
//!   vertex, index and indirect buffers, root views) counts as a mark of its first page: those
//!   accesses are not marked by lookups. Runs made for such a range, and those made over them, keep
//!   their own aging besides (`Regions::collect`).
//! * The runs are followed again at the latest every `frames / 4` frames, so that drops happen where
//!   nothing else makes the page table again.
//! * Frames count only while the GPU draws ([`Clock::Drawn`]): from the first sweep that finds many
//!   pages marked, and not on loading screens or while the title's frame count stands. What a
//!   loading screen streams in is not marked until the world's first frame, which reads it all at
//!   once (launch 1797398109 loaded for hundreds of frames before frame 1807).
//!   `BAREMETAL_POOL_RUNS_IDLE_LOADING=1` counts every frame instead: the loading screens mark next
//!   to nothing, and at a 3,977 MiB stream pool the loading alone wired 8.4 GB and iOS ended the app
//!   (launch 1797403672). What it lets go there, the world's first frame reads as zeros where its
//!   lookups land, and it comes back as any idle page does.
//!
//! shortcut: a run goes only when all its pages are idle; one page in use keeps the whole run.
//! shortcut: a page-table store into an idle page is dropped, as its loads read zeros: what the GPU
//! writes there after `frames` frames with no lookup, command or mapping change over the page is
//! lost, not only late.
//! shortcut: a heap entry the title wrote over a run that went keeps naming the run's buffer, which
//! then stays (reading the pool as it is) until `BAREMETAL_POOL_RELEASE_GONE_RUNS` nulls the entry;
//! one a shader reads at an index it computes, which no table names, then reads zeros until it is
//! mirrored again (`gone_runs`).

use super::regions::{PAGE, bit};
use std::collections::BTreeMap;

/// A page not shown at the last look ([`Pool::first`]).
const NEVER: u64 = u64::MAX;
/// The fewest frames a page may go unmarked: a sweep reads the marks every
/// [`super::use_marks::SWEEP_FRAMES`] frames, a mark stored while it reads is seen at the next, and
/// work runs a frame or more after it was recorded, so a page used every frame may look unmarked
/// for about two sweeps.
pub(crate) const LEAST: u64 = 4 * super::use_marks::SWEEP_FRAMES;
/// The most frames between two looks at the runs, at the fewest frames.
const LOOK_EVERY: u64 = 8;
/// Pages that come back together: those of the page's MiB (as long as a run of a paged pool,
/// `regions::LONGEST_PAGED`). The pages of a pool a pager hands out are not in the order they are
/// used, and runs made of single pages would take a view pair each.
const TOGETHER: u64 = (1 << 20) / PAGE;

/// What is known of the pages of one pool.
struct Pool {
    base: usize,
    len: u64,
    /// Per page, the frame since which it has been shown ([`NEVER`]: not shown at the last look).
    first: Vec<u64>,
    /// Per page, the last frame a sweep found it marked or a command named it (0: never).
    last: Vec<u64>,
    /// A bit per page: shown at the last look.
    shown: Vec<u64>,
    /// A bit per page a store or an atomic of the GPU's reached through the page table since a
    /// mapping last changed over it ([`RunsIdle::wrote`]): never idle, since a store into a page
    /// let go is lost.
    wrote: Vec<u64>,
    /// What decided which pages were shown at the last look: the pages the GPU could reach (a bit
    /// per page), the chunks that held data (`None`: all), the title's count of texture pages; and
    /// whether there was a look.
    reach: Vec<u64>,
    alive: Option<Vec<u64>>,
    counted: u64,
    looked: bool,
}

impl Pool {
    fn new(base: usize, len: u64) -> Pool {
        let pages = len.div_ceil(PAGE) as usize;
        let words = pages.div_ceil(64);
        Pool {
            base,
            len,
            first: vec![NEVER; pages],
            last: vec![0; pages],
            shown: vec![0; words],
            wrote: vec![0; words],
            reach: vec![0; words],
            alive: None,
            counted: 0,
            looked: false,
        }
    }

    /// The pages over bytes `[offset, offset + n)` count as marked in frame `frame`.
    fn fresh(&mut self, offset: u64, n: u64, frame: u64) {
        let end = (offset + n).div_ceil(PAGE).min(self.last.len() as u64);
        for last in self
            .last
            .iter_mut()
            .take(end as usize)
            .skip((offset / PAGE) as usize)
        {
            *last = (*last).max(frame);
        }
    }

    /// The pages over bytes `[offset, offset + n)` that are shown start their grace again in frame
    /// `frame` (a mapping change went over them): from then, as if shown anew. Not a mark, so
    /// that [`Self::revoke`] can take it back.
    fn regrace(&mut self, offset: u64, n: u64, frame: u64) {
        let end = (offset + n).div_ceil(PAGE).min(self.first.len() as u64);
        for first in self.first.iter_mut().take(end as usize).skip((offset / PAGE) as usize) {
            if *first != NEVER {
                *first = (*first).max(frame);
            }
        }
    }

    /// No page's grace lasts past `ended` (a frame whose grace is over at the follow): only marks
    /// and commands' ranges keep pages from then ([`RunsIdle::wired`]).
    fn revoke(&mut self, ended: u64) {
        for first in &mut self.first {
            if *first != NEVER && *first > ended {
                *first = ended;
            }
        }
    }

    /// The pages over bytes `[offset, offset + n)` are no longer known as written by the GPU.
    fn unwrite(&mut self, offset: u64, n: u64) {
        let end = (offset + n).div_ceil(PAGE).min(self.last.len() as u64);
        for page in offset / PAGE..end {
            if let Some(w) = self.wrote.get_mut((page / 64) as usize) {
                *w &= !(1 << (page % 64));
            }
        }
    }

    /// Whether page `page`, shown since a frame, has gone `frames` frames unmarked at `frame`.
    #[cfg(test)]
    fn idle(&self, page: u64, frame: u64, frames: u64) -> bool {
        self.idle_cut(page, frame, frames, None)
    }

    /// [`Self::idle`], where with `cut` (the clock's time when the world was first drawn, once the
    /// cut is due: [`RunsIdle::cut_due`]) a page nothing showed, mapped or marked since is idle at
    /// once.
    fn idle_cut(&self, page: u64, frame: u64, frames: u64, cut: Option<u64>) -> bool {
        let i = page as usize;
        match self.first.get(i) {
            Some(&first) if first != NEVER && !bit(&self.wrote, page) => {
                let since = first.max(self.last[i]);
                frame > since.saturating_add(frames) || cut.is_some_and(|armed| since < armed)
            }
            _ => false,
        }
    }

    /// Notes which pages `shown` says are shown in frame `frame` (only pages `reach` has can be): a
    /// page shown anew starts its grace, one not shown loses it. Unless `whole`, only the pages of
    /// words of `reach` that changed since the last look are asked about.
    fn look(&mut self, reach: &[u64], whole: bool, shown: &dyn Fn(u64) -> bool, frame: u64) {
        let pages = self.first.len() as u64;
        for w in 0..self.shown.len() {
            let r = reach.get(w).copied().unwrap_or(0);
            if !whole && r == self.reach[w] {
                continue;
            }
            self.reach[w] = r;
            let (mut now, mut of) = (0u64, r);
            while of != 0 {
                let b = of.trailing_zeros();
                of &= of - 1;
                let page = w as u64 * 64 + u64::from(b);
                if page < pages && shown(page) {
                    now |= 1 << b;
                }
            }
            let mut changed = now ^ self.shown[w];
            while changed != 0 {
                let b = changed.trailing_zeros();
                changed &= changed - 1;
                self.first[w * 64 + b as usize] = if now >> b & 1 != 0 { frame } else { NEVER };
            }
            self.shown[w] = now;
        }
    }
}

/// What went and came back since the last line.
#[derive(Default, Debug, PartialEq, Eq)]
struct Counts {
    dropped: u64,
    dropped_bytes: u64,
    back: u64,
    back_bytes: u64,
    pages: u64,
    /// Follows with no grace for pages shown anew or remapped ([`RunsIdle::wired`]).
    graceless: u64,
    /// Changed title ranges found remapped as they were ([`RunsIdle::remaps_keep_age`]).
    same: u64,
    checkpoints: u64,
    history_misses: u64,
}

/// Pages a sweep must find marked for the frames after it to count ([`Clock::Drawn`]): a loading
/// screen marks a handful (3 runs, under 1 MiB of pages, in frames 1593-1795 of launch 1797398109;
/// its world's first frame, 1807, binds 1,144 pipelines).
const DRAWING: u64 = 64;

/// What a page's frames are counted in ([`RunsIdle::now`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Clock {
    /// The title's frames, as they come.
    Frames,
    /// Only frames after a sweep that found the GPU drawing ([`DRAWING`] pages marked or more): `time`
    /// at frame `at`, going on from there while `running`. It stands at boot, on loading screens and
    /// while the title's frame count stands, so that what a loading screen streams in is not let go
    /// before the GPU first draws with it (the world's first frame records all its reads at once,
    /// and a page let go then reads zeros for the whole of it).
    Drawn { at: u64, time: u64, running: bool },
}

/// The pages' marks and grace, and when the runs are to be followed again.
pub(crate) struct RunsIdle {
    /// Frames a page may go unmarked; 0: off (`off` and `measure` change nothing).
    frames: u64,
    /// What `frames` counts ([`Self::now`]); every frame below is a frame of this clock.
    clock: Clock,
    /// Pages the sweep under way found marked ([`Self::swept`]).
    swept_pages: u64,
    /// `BAREMETAL_POOL_RUNS_CUT_AT_WORLD`: the cut of what the loading left ([`Cut`]).
    cut: Option<Cut>,
    /// Sweeps before it ([`Self::looks_every`]).
    cut_sweeps: u32,
    /// `BAREMETAL_POOL_RUNS_IDLE_LOADING`: a burst of first binds makes every page's run again
    /// ([`Self::first_binds`]); and the count of pipelines first bound at the last look.
    burst_restore: bool,
    binds: u64,
    pools: baremetal_core::fast_hash::FxHashMap<usize, Pool>,
    /// Bumped when the runs are to be followed again ([`Self::stamp`]).
    stamp: u64,
    /// The frame the runs were last followed.
    looked: u64,
    /// The texture page map's generation, even when the number of pages hasn't changed.
    counted: u64,
    /// Bytes represented by each bit of a pool's live chunks.
    chunk: u64,
    /// Pages a sweep found marked while idle with no run over them, by pool, until the runs follow.
    back: Vec<(usize, u64)>,
    /// The pool table's generation the runs were last followed at ([`Self::mapped_since`]).
    generation: Option<u64>,
    /// Complete, coalesced edits from the last follow up to this generation.
    /// Table reuse can skip hundreds of follows while hot addresses change.
    pending: Option<(u64, Vec<(usize, usize)>)>,
    /// Rate limit checkpoints even if the merged set was too large.
    attempted: u64,
    counts: Counts,
    /// `BAREMETAL_POOL_RUNS_IDLE=<frames>,wired`: while the phone's wired memory is past its
    /// ceiling (`pressed`, said at each follow, [`Self::wired`]), no page has grace (a page shown
    /// anew or under a mapping change, and one whose grace began before the pressure): it keeps or
    /// gets a run only once a lookup marks it or a command names it. In launch 1797691267 the
    /// remap came right after a GPU idle, wired at 1.5 GB, and the pressure only after. After a title remapped its GPU pools, the grace made runs over all their
    /// pages (1,384 to 4,395 MiB in launch 1797691267's frames 4712-4723, 2329's 3536-3541, while
    /// the frames' lookups marked under 140 MiB), which the GPU wires, and the phone paged.
    graceless: bool,
    pressed: bool,
    /// `BAREMETAL_POOL_RUNS_IDLE=<frames>,same`: a changed title range whose mappings are as they
    /// were at the follow before (`seen`, by address: length, pool, offset) keeps its pages' age.
    /// The title unmaps and maps its GPU memory again just as it was, frame after frame: each time,
    /// every page under it started its grace again and never went (launch 1797696052: 4.4 GB of
    /// runs while lookups marked 51 MiB; 0237 with `,wired`: 3.1 GB let go and made again each
    /// frame, until the kernel stopped taking command buffers).
    same_keeps: bool,
    seen: BTreeMap<usize, (usize, usize, usize)>,
    /// Ranges found remapped as they were since the start (the line's count is since the last line).
    same_total: u64,
    /// For the line: the pages lookups found without a run ([`Holes`]).
    holes: Holes,
}

/// The most pages the line names ([`Holes::first`]).
const NAMED: usize = 8;

/// One of the first pages of a line's window a sweep found marked while idle with no run.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Named {
    pool: usize,
    page: u64,
    /// The title's frame of the sweep that found it.
    frame: u64,
    /// The title address a lookup reached it at, and whether a buffer view of the title lay over
    /// that (`None`: views are not followed), once [`RunsIdle::name`] was told; `sought`: it was
    /// asked.
    place: Option<(u64, Option<bool>)>,
    sought: bool,
}

/// For the line: where lookups by address read zeros since the last one. A lookup into a page no
/// run holds reads zeros from then until the runs are followed and the page tables made again.
/// How long that was is not known to the frame: the mark is found by the sweep after the lookup,
/// which may have come at any time since the sweep before. So a page counts from that sweep's
/// frame to the frame of the follow that made its run again: the longest it can have read zeros.
/// With the marks read every frame (`BAREMETAL_POOL_RUNS_LOOK=1`) that is 1 frame, or 2 where the
/// follow came a frame later; with eight frames between two reads it was up to 9. (A mark the GPU
/// stored while a sweep read the marks is found by the next one: then it was one look longer, which
/// nothing here can tell.)
#[derive(Debug, Default, PartialEq, Eq)]
struct Holes {
    /// The title's frame of the last sweep that was done, and of the follow under way.
    swept: u64,
    following: u64,
    /// Idle pages asked back and not followed yet: pool, page, the frame they count from.
    open: Vec<(usize, u64, u64)>,
    /// The longest stretch in frames, with its pool and page; pages that had no run after the
    /// follow either.
    longest: Option<(u64, usize, u64)>,
    unmade: u64,
    /// Idle pages asked back in the sweep under way; the most in one, with its frame.
    now: u64,
    most: (u64, u64),
    /// The MiB blocks asked back in the sweep under way, by pool, and the pages marked in them after
    /// the one that asked: they come back with it ([`TOGETHER`]) and read zeros as it did.
    blocks: std::collections::HashSet<(usize, u64)>,
    beside: u64,
    /// Pages marked with no run that were not idle: not shown (the GPU cannot reach them, they
    /// hold no data, or they are counted as a texture's), and shown but not followed yet (mapped
    /// since the last follow).
    hidden: u64,
    fresh: u64,
    /// Follows at which the views kept no pages, the phone's wired memory being past their most
    /// (`viewed_pages`).
    no_room: u64,
    first: Vec<Named>,
}

impl Holes {
    /// A sweep in frame `frame` found idle page `page` of pool `pool` marked with no run.
    fn asked_back(&mut self, pool: usize, page: u64, frame: u64) {
        // No sweep before this one: the lookup came in this frame at the earliest.
        let from = if self.swept == 0 { frame } else { self.swept.min(frame) };
        self.open.push((pool, page, from));
        self.now += 1;
        self.blocks.insert((pool, page / TOGETHER));
        if self.first.len() < NAMED {
            self.first.push(Named { pool, page, frame, place: None, sought: false });
        }
    }

    /// A sweep found shown page `page` of pool `pool` marked with no run, and not idle: one of a MiB
    /// asked back in this sweep, or one mapped since the runs were followed.
    fn not_idle(&mut self, pool: usize, page: u64) {
        if self.blocks.contains(&(pool, page / TOGETHER)) {
            self.beside += 1;
            self.now += 1;
        } else {
            self.fresh += 1;
        }
    }

    /// The sweep in frame `frame` is done.
    fn swept(&mut self, frame: u64) {
        let now = std::mem::take(&mut self.now);
        if now > self.most.0 {
            self.most = (now, frame);
        }
        self.blocks.clear();
        self.swept = frame;
    }

    /// Pool `pool`'s runs were followed: each of its pages asked back has its run again
    /// (`has_run`), or has none.
    fn followed(&mut self, pool: usize, has_run: &dyn Fn(u64) -> bool) {
        let following = self.following;
        let (mut longest, mut unmade) = (self.longest, self.unmade);
        self.open.retain(|&(p, page, from)| {
            if p != pool {
                return true;
            }
            if has_run(page) {
                let frames = following.saturating_sub(from);
                if longest.is_none_or(|(most, ..)| frames > most) {
                    longest = Some((frames, pool, page));
                }
            } else {
                unmade += 1;
            }
            false
        });
        (self.longest, self.unmade) = (longest, unmade);
    }

    /// What the line says, since the last one; `pages`: idle pages asked back in that time;
    /// `stream`: the stream pool's id. What is still to be followed stays for the next line.
    fn say(&mut self, pages: u64, stream: Option<usize>) -> String {
        let next = Holes {
            swept: self.swept,
            following: self.following,
            open: std::mem::take(&mut self.open),
            now: self.now,
            blocks: std::mem::take(&mut self.blocks),
            ..Holes::default()
        };
        let was = std::mem::replace(self, next);
        let no_room = match was.no_room {
            0 => String::new(),
            n => format!("; the views kept no pages at {n} follows (the phone's wired memory past their most)"),
        };
        if pages == 0 && was.hidden == 0 && was.fresh == 0 && was.longest.is_none() && was.unmade == 0 {
            return format!("no lookup read zeros{no_room}");
        }
        let longest = match was.longest {
            Some((frames, pool, page)) => format!(
                "at the longest {frames} frames from the look before a lookup with no run to its run made again ({}page {page:#x})",
                pool_name(pool, stream)
            ),
            None => "none of them has its run again yet".to_owned(),
        };
        let idle = match pages {
            0 if was.unmade == 0 && was.longest.is_none() => "no idle page".to_owned(),
            _ => format!(
                "{pages} idle pages and {} more of their MiB, {longest}, at the most {} at one look (frame {}), {} got no run",
                was.beside, was.most.0, was.most.1, was.unmade
            ),
        };
        let first: Vec<String> = was
            .first
            .iter()
            .map(|n| {
                let place = match n.place {
                    Some((address, viewed)) => format!(
                        "{address:#x} {}",
                        match viewed {
                            Some(true) => "under a view",
                            Some(false) => "under no view",
                            None => "(views are not followed)",
                        }
                    ),
                    None if n.sought => "mapped nowhere now".to_owned(),
                    None => "not named yet".to_owned(),
                };
                format!("{}page {:#x} frame {} {place}", pool_name(n.pool, stream), n.page, n.frame)
            })
            .collect();
        let first = if first.is_empty() { String::new() } else { format!("; the first: {}", first.join(", ")) };
        format!(
            "lookups read zeros: {idle}; marked with no run besides: {} not shown, {} not followed yet{no_room}{first}",
            was.hidden, was.fresh
        )
    }
}

/// What the line calls pool `pool`.
fn pool_name(pool: usize, stream: Option<usize>) -> String {
    if stream == Some(pool) { "stream pool ".to_owned() } else { format!("pool {pool} ") }
}

/// Whether pages of one pool may be shown, for [`super::regions::Regions::collect`] and `cover`.
pub(crate) struct Keeper<'a> {
    pages: Option<&'a Pool>,
    frame: u64,
    frames: u64,
    cut: Option<u64>,
}

impl Keeper<'_> {
    /// Visibility before idle filtering, as computed by this follow's look at the pool.
    /// Without idle tracking, or past the pool (e.g. an old run of a larger pool),
    /// the caller must evaluate the original visibility predicate.
    pub fn shown(&self, page: u64) -> Option<bool> {
        let p = self.pages?;
        (page < p.first.len() as u64).then(|| bit(&p.shown, page))
    }

    /// The complete visibility map for the current pool, before idle filtering.
    pub fn shown_words(&self, len: u64) -> Option<&[u64]> {
        self.pages.filter(|p| p.len == len).map(|p| p.shown.as_slice())
    }

    /// Whether page `page` is not idle (always, with the switch off).
    pub fn keeps(&self, page: u64) -> bool {
        self.pages
            .is_none_or(|p| !p.idle_cut(page, self.frame, self.frames, self.cut))
    }
}

/// Drawn frames and sweeps after the world was first drawn before the cut
/// (`BAREMETAL_POOL_RUNS_CUT_AT_WORLD`): a page the world uses every frame is marked by then.
const CUT_FRAMES: u64 = 8;
/// Of [`super::use_marks::SWEEP_FRAMES`] frames each; more where the marks are read more often
/// ([`RunsIdle::looks_every`]).
const CUT_SWEEPS: u32 = 3;
/// Pipelines bound for the first time between two looks at the runs that make a burst
/// ([`RunsIdle::first_binds`]): the world's first frame bound 1,144 to 1,200 (launches 1797398109,
/// 1797396464), a loading-screen frame 2 to 9.
const WORLD_BINDS: u64 = 64;

/// `BAREMETAL_POOL_RUNS_CUT_AT_WORLD`: the world's first frame names every run at once, and in the
/// measure run (launch 1797399860) its lookups marked about 53 MiB of pages, in runs of 1.6 GB of
/// 5.6 GB, while the drop's grace kept the rest for `frames` drawn frames, and iOS ended the app in
/// that window (launch 1797403526). With the cut, a page whose last showing, mapping or mark came
/// before the world was first drawn (what the loading screens left) is idle once [`CUT_FRAMES`]
/// drawn frames and [`CUT_SWEEPS`] sweeps have passed since, unless marked in them. One the world
/// needs later comes back as any idle page does: lookups there read zeros until then.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Cut {
    /// The clock's time when a sweep first found the GPU drawing (it starts at 1 then, so that
    /// everything before it is earlier).
    armed: Option<u64>,
    /// Sweeps since.
    sweeps: u32,
    /// Said, and the runs asked to follow.
    done: bool,
}

impl RunsIdle {
    /// `frames`: what the switch asked for ([`baremetal_core::pool_runs::RunsIdle::drop_after`]),
    /// fewer than [`LEAST`] taken as that.
    pub fn new(frames: Option<u32>) -> RunsIdle {
        RunsIdle {
            frames: frames.map_or(0, |f| u64::from(f).max(LEAST)),
            clock: Clock::Frames,
            swept_pages: 0,
            cut: None,
            cut_sweeps: CUT_SWEEPS,
            burst_restore: false,
            binds: 0,
            pools: Default::default(),
            stamp: 0,
            looked: 0,
            counted: 0,
            chunk: 0,
            back: Vec::new(),
            generation: None,
            pending: None,
            attempted: 0,
            counts: Counts::default(),
            graceless: false,
            pressed: false,
            same_keeps: false,
            seen: BTreeMap::new(),
            same_total: 0,
            holes: Holes::default(),
        }
    }

    /// Title ranges found remapped as they were so far ([`Self::remaps_keep_age`]).
    pub fn remaps_kept(&self) -> u64 {
        self.same_total
    }

    /// [`Self::same_keeps`], as `BAREMETAL_POOL_RUNS_IDLE`'s `,same` asks.
    pub fn remaps_keep_age(mut self, on: bool) -> RunsIdle {
        self.same_keeps = on;
        self
    }

    /// Whether the mappings over title range `[start, end)` are now (`now`, whole mappings in
    /// address order) as they were at the follow before, and what was seen there becomes `now`.
    fn remapped_as_it_was(&mut self, start: usize, end: usize, now: &[(usize, usize, usize, usize)]) -> bool {
        let before = self.seen.range(..start).next_back().filter(|&(&at, &(len, _, _))| at + len > start).map(|(&at, _)| at);
        let was: Vec<(usize, usize, usize, usize)> = before
            .into_iter()
            .chain(self.seen.range(start..end).map(|(&at, _)| at))
            .collect::<Vec<_>>()
            .into_iter()
            .map(|at| {
                let (len, pool, offset) = self.seen.remove(&at).expect("listed");
                (at, len, pool, offset)
            })
            .collect();
        for &(at, len, pool, offset) in now {
            self.seen.insert(at, (len, pool, offset));
        }
        !now.is_empty() && was == now
    }

    /// [`Self::graceless`], as `BAREMETAL_POOL_RUNS_IDLE`'s `,wired` asks.
    pub fn graceless_when_wired(mut self, on: bool) -> RunsIdle {
        self.graceless = on;
        self
    }

    /// The runs are followed now with the phone's wired memory past its ceiling (`over`) or not:
    /// with [`Self::graceless`], what this follow shows anew or finds remapped has no grace.
    pub fn wired(&mut self, over: bool) {
        self.pressed = self.graceless && over && self.on();
        if self.pressed {
            self.counts.graceless += 1;
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::info!("pool runs: the phone's wired memory is past its ceiling: pages shown anew or remapped get no grace, a run only once used (BAREMETAL_POOL_RUNS_IDLE=<frames>,wired; first time)");
            });
        }
    }

    /// The frame a page shown anew or under a mapping change counts from at `now`: now, or with no
    /// grace ([`Self::wired`]) one whose grace is over.
    fn grace_from(&self, now: u64) -> u64 {
        if self.pressed { now.saturating_sub(self.frames + 1) } else { now }
    }

    /// From the switch, where views are over runs of pages (`pages`); off elsewhere. Its frames are
    /// those the GPU drew in ([`Clock::Drawn`]).
    pub fn from_switch(pages: bool) -> RunsIdle {
        let frames = baremetal_core::pool_runs::asked()
            .ok()
            .and_then(|r| r.drop_after());
        use baremetal_core::switches::{POOL_RUNS_CUT_AT_WORLD, POOL_RUNS_IDLE_BURST, POOL_RUNS_IDLE_LOADING};
        RunsIdle::with(frames.filter(|_| pages), POOL_RUNS_IDLE_LOADING.on(), POOL_RUNS_CUT_AT_WORLD.on(), POOL_RUNS_IDLE_BURST.on())
            .graceless_when_wired(baremetal_core::pool_runs::graceless_when_wired())
            .remaps_keep_age(baremetal_core::pool_runs::remaps_keep_age())
            .looks_every(super::use_marks::look().0)
    }

    /// The marks are read every `frames` frames (`BAREMETAL_POOL_RUNS_LOOK`): the cut ([`Cut`]) waits
    /// for as many frames as when that was every [`super::use_marks::SWEEP_FRAMES`].
    fn looks_every(mut self, frames: u64) -> RunsIdle {
        self.cut_sweeps = CUT_SWEEPS * super::use_marks::SWEEP_FRAMES.div_ceil(frames.max(1)) as u32;
        self
    }

    /// A policy of `frames` (`None`: off) as the switches would make it, for the host and for a
    /// replay of a capture (`pool_replay`): `every_frame` (`BAREMETAL_POOL_RUNS_IDLE_LOADING`) counts
    /// every frame, the loading screens' too, and then `burst` (`BAREMETAL_POOL_RUNS_IDLE_BURST`)
    /// makes every page's run again for the world's first frame ([`Self::first_binds`]); else only
    /// frames the GPU draws in count ([`Clock::Drawn`]), and `cut_at_world`
    /// (`BAREMETAL_POOL_RUNS_CUT_AT_WORLD`) lets go what the loading left soon after the world is
    /// drawn ([`Cut`]). Off, `burst` lets the world's first frame read zeros where its lookups land
    /// on pages the loading let go (build 202612161757: with every run back, its batch passed
    /// Metal's working set and failed for memory).
    pub fn with(frames: Option<u32>, every_frame: bool, cut_at_world: bool, burst: bool) -> RunsIdle {
        if every_frame {
            return RunsIdle { burst_restore: burst, ..RunsIdle::new(frames) };
        }
        RunsIdle { cut: cut_at_world.then(Cut::default), ..RunsIdle::drawn(frames) }
    }

    /// The clock's time when the world was first drawn, once the cut is due ([`Cut`]).
    fn cut_due(&self, now: u64) -> Option<u64> {
        let cut = self.cut.as_ref()?;
        cut.armed.filter(|&armed| cut.sweeps >= self.cut_sweeps && now >= armed + CUT_FRAMES)
    }

    /// [`Self::new`], counting only frames the GPU drew in ([`Clock::Drawn`]), from a standing start.
    fn drawn(frames: Option<u32>) -> RunsIdle {
        RunsIdle {
            clock: Clock::Drawn { at: 0, time: 0, running: false },
            ..RunsIdle::new(frames)
        }
    }

    pub fn on(&self) -> bool {
        self.frames != 0
    }

    /// The idle clock in the title's frame `frame`.
    fn now(&self, frame: u64) -> u64 {
        match self.clock {
            Clock::Frames => frame,
            Clock::Drawn { at, time, running: true } => time + frame.saturating_sub(at),
            Clock::Drawn { time, .. } => time,
        }
    }

    /// The part of the runs' stamp (`NativeHost::runs_stamp`) this adds: it only grows, and only
    /// with the switch on.
    pub fn stamp(&self) -> u64 {
        self.stamp
    }

    /// Frames between two looks at the runs at the most.
    fn look_every(&self) -> u64 {
        (self.frames / 4).max(LOOK_EVERY)
    }

    /// The runs are followed in frame `frame`, with texture page generation `counted` and `chunk`
    /// bytes per live bit, over `pools`, the pools there are, `(id, base, length)`.
    /// What is known of other pools goes.
    pub fn begin(&mut self, frame: u64, counted: u64, chunk: u64, pools: &[(usize, usize, u64)]) {
        if !self.on() {
            return;
        }
        self.looked = self.now(frame);
        self.holes.following = frame;
        self.counted = counted;
        let resized = std::mem::replace(&mut self.chunk, chunk) != chunk;
        self.pools.retain(|id, p| {
            // The same live bits can now refer to different pages.
            if resized {
                p.looked = false;
            }
            pools
                .iter()
                .any(|&(i, base, len)| i == *id && base == p.base && len == p.len)
        });
        let known = &self.pools;
        self.back.retain(|(pool, _)| known.contains_key(pool));
        self.holes.open.retain(|(pool, ..)| known.contains_key(pool));
    }

    /// Preserve the actual mapping edits, independent of the table's
    /// visibility checks. The shared log holds 16,384 changes. One recorded
    /// frame made over 450,000 edits to fewer than 80 addresses. Never
    /// advance the cursor if coverage is incomplete or too large to retain.
    pub(super) fn checkpoint(
        &mut self,
        through: u64,
        edits: impl FnOnce(u64, u64) -> Option<Vec<(usize, usize)>>,
    ) {
        let Some(last) = self.generation else { return };
        let since = self.pending.as_ref().map_or(last, |p| p.0);
        if through.saturating_sub(since.max(self.attempted)) < 4096 {
            return;
        }
        self.attempted = through;
        let Some(mut ranges) = edits(since, through) else { return };
        if let Some((_, pending)) = &self.pending {
            ranges.extend_from_slice(pending);
        }
        merge_edits(&mut ranges);
        if ranges.len() <= 1024 {
            // Do not retain a 16K-event allocation for a handful of ranges.
            let pending = self.pending.get_or_insert_with(|| (last, Vec::new()));
            pending.1.clear();
            pending.1.extend_from_slice(&ranges);
            pending.0 = through;
            self.counts.checkpoints += 1;
        }
    }

    /// The runs are followed at the pool table's generation `generation`, in frame `frame`: the pool
    /// pages under the title ranges whose mappings changed since they were last followed (`changed`,
    /// `PoolTable::changed_since`; `None` where the log does not reach back that far: every page)
    /// start their grace again (`pages`: the pool ranges `(pool, offset, length)` under a title
    /// range `(address, length)`, `PoolTable::pool_ranges`).
    pub fn mapped_since(
        &mut self,
        generation: u64,
        frame: u64,
        changed: &dyn Fn(u64) -> Option<Vec<(usize, usize)>>,
        pages: &dyn Fn(u64, u64) -> Vec<(usize, u64, u64)>,
        over: &dyn Fn(u64, u64) -> Vec<(usize, usize, usize, usize)>,
    ) {
        if !self.on() {
            return;
        }
        let Some(since) = self
            .generation
            .replace(generation)
            .filter(|&g| g != generation)
        else {
            return;
        };
        let frame = self.grace_from(self.now(frame));
        self.attempted = 0;
        let edits = match self.pending.take() {
            None => changed(since),
            Some((through, saved)) if since <= through && through <= generation => {
                changed(through).map(|mut tail| {
                    tail.extend(saved);
                    merge_edits(&mut tail);
                    tail
                })
            }
            Some(_) => None,
        };
        let Some(ranges) = edits else {
            self.counts.history_misses += 1;
            for p in self.pools.values_mut() {
                p.regrace(0, p.len, frame);
            }
            // What the mappings were is not known past the log: every range is seen anew.
            self.seen.clear();
            return;
        };
        for (start, end) in ranges {
            // Remapped just as it was: the pages' age, and what the GPU wrote there, stay.
            if self.same_keeps && self.remapped_as_it_was(start, end, &over(start as u64, end as u64)) {
                self.counts.same += 1;
                self.same_total += 1;
                continue;
            }
            for (pool, offset, n) in pages(start as u64, (end - start) as u64) {
                if let Some(p) = self.pools.get_mut(&pool) {
                    p.regrace(offset, n, frame);
                    // The title took the page for something else: the GPU's stores before say
                    // nothing of it now.
                    p.unwrite(offset, n);
                }
            }
        }
    }

    /// Pool `(id, base, length)` is followed: its pages are looked at where what decides which are
    /// shown changed (`reach`, a bit per page the GPU can reach; `alive`, a bit per chunk that holds
    /// data, `None` for all; `shown`, the pages that would have a run, all of that and the texture
    /// pages taken into account), and the keeper says which may be shown in frame `frame`.
    pub fn pool(
        &mut self,
        (pool, base, len): (usize, usize, u64),
        reach: &[u64],
        alive: Option<&[u64]>,
        shown: &dyn Fn(u64) -> bool,
        frame: u64,
    ) -> Keeper<'_> {
        if !self.on() {
            return Keeper {
                pages: None,
                frame,
                frames: 0,
                cut: None,
            };
        }
        let frame = self.now(frame);
        let cut = self.cut_due(frame);
        let (grace, pressed) = (self.grace_from(frame), self.pressed);
        let p = self
            .pools
            .entry(pool)
            .or_insert_with(|| Pool::new(base, len));
        // Wired past its ceiling: the grace pages have now (a remap or a show before the pressure
        // came) goes too, and does not come back after it.
        if pressed {
            p.revoke(grace);
        }
        // A change of the chunks or the texture pages may change any page; else only where the
        // pages the GPU can reach changed.
        let whole = !p.looked || p.alive.as_deref() != alive || p.counted != self.counted;
        if whole {
            (p.alive, p.counted, p.looked) = (alive.map(<[u64]>::to_vec), self.counted, true);
        }
        p.look(reach, whole, shown, grace);
        Keeper {
            pages: Some(p),
            frame,
            frames: self.frames,
            cut,
        }
    }

    /// With `BAREMETAL_POOL_RUNS_IDLE_LOADING`: `binds` pipelines were bound for the first time in
    /// all. When [`WORLD_BINDS`] or more came since the last look (the world's first frame binds over
    /// a thousand; a loading screen a few), every page counts as marked just before now, so the runs
    /// of what that frame's tables reach are made before it is prepared: with the loading's runs let
    /// go, the world's first frame read zeros and the title then faulted on the CPU (launch
    /// 1797404838, frame 1704). The cut ([`Cut`]) lets go what it does not reach. Returns whether
    /// it did.
    pub fn first_binds(&mut self, binds: u64, frame: u64) -> bool {
        let new = binds.saturating_sub(std::mem::replace(&mut self.binds, binds));
        if !self.on() || !self.burst_restore || new < WORLD_BINDS {
            return false;
        }
        let now = self.now(frame);
        for p in self.pools.values_mut() {
            p.fresh(0, p.len, now.saturating_sub(1));
        }
        self.cut = Some(Cut { armed: Some(now), sweeps: 0, done: false });
        self.stamp += 1;
        tracing::info!(
            frame,
            pipelines = new,
            "pool runs: pipelines bound for the first time in a burst (the world's first frame, a new scene): every page's run is made again for it, and what it does not reach goes 8 frames later (BAREMETAL_POOL_RUNS_IDLE_LOADING)"
        );
        true
    }

    /// After pool `pool`'s runs were followed: of its own runs that went, `went` (`(from, length)`),
    /// those with a page `shown` says the GPU can reach went for being idle (they would have stayed
    /// with the switch off); the pages sweeps asked back count with the runs that hold them now
    /// (`find`, by byte of the pool).
    pub fn followed(
        &mut self,
        pool: usize,
        went: &[(u64, u64)],
        shown: &dyn Fn(u64) -> bool,
        find: &dyn Fn(u64) -> Option<(u64, u64)>,
    ) {
        if !self.on() {
            return;
        }
        for &(from, n) in went {
            if (from / PAGE..(from + n).div_ceil(PAGE)).any(shown) {
                self.counts.dropped += 1;
                self.counts.dropped_bytes += n;
            }
        }
        self.holes.followed(pool, &|page| find(page * PAGE).is_some());
        let mut runs = std::collections::HashSet::new();
        self.back.retain(|&(p, page)| {
            if p == pool {
                runs.extend(find(page * PAGE));
            }
            p != pool
        });
        for (_, n) in runs {
            self.counts.back += 1;
            self.counts.back_bytes += n;
        }
    }

    /// A command named a range of pool `pool` from byte `at` in frame `frame`: its first page is in
    /// use.
    pub fn asked(&mut self, pool: usize, at: u64, frame: u64) {
        if !self.on() {
            return;
        }
        let frame = self.now(frame);
        if let Some(last) = self
            .pools
            .get_mut(&pool)
            .and_then(|p| p.last.get_mut((at / PAGE) as usize))
        {
            *last = (*last).max(frame);
        }
    }

    /// The pages over bytes `[at, at + n)` of pool `pool` lie under a buffer view of the title's in
    /// frame `frame` ([`super::view_pages`]): they count as used. Returns how many the policy had
    /// let go, or would at its next look.
    pub fn viewed(&mut self, pool: usize, at: u64, n: u64, frame: u64) -> u64 {
        if !self.on() {
            return 0;
        }
        let (frames, frame) = (self.frames, self.now(frame));
        let cut = self.cut_due(frame);
        let Some(p) = self.pools.get_mut(&pool) else { return 0 };
        let end = at.saturating_add(n).div_ceil(PAGE).min(p.last.len() as u64);
        let mut back = 0;
        for page in at / PAGE..end {
            back += u64::from(bit(&p.shown, page) && p.idle_cut(page, frame, frames, cut));
            let last = &mut p.last[page as usize];
            *last = (*last).max(frame);
        }
        back
    }

    /// The runs are to be followed again before the next page table is given out.
    pub fn follow_again(&mut self) {
        self.stamp += 1;
    }

    /// The frames a page may go unused, and frame `frame` by the clock they are counted in.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    pub fn time(&self, frame: u64) -> u64 {
        self.now(frame)
    }

    /// A sweep in frame `frame` found the page at byte `at` of pool `pool` marked (`held`: a run
    /// holds it). Returns whether it was idle with no run over it: it, and the pages of its MiB
    /// ([`TOGETHER`]), are shown again from now, and the runs are to be followed again
    /// ([`Self::swept`]).
    pub fn marked(&mut self, pool: usize, at: u64, held: bool, frame: u64) -> bool {
        if self.on() {
            self.swept_pages += 1;
        }
        let swept_in = frame;
        let (frames, frame) = (self.frames, self.now(frame));
        let cut = self.cut_due(frame);
        let Some(p) = self.pools.get_mut(&pool) else {
            // A pool the runs have not followed yet.
            self.holes.fresh += u64::from(!held && frames != 0);
            return false;
        };
        let page = at / PAGE;
        if page as usize >= p.last.len() {
            return false;
        }
        let shown = bit(&p.shown, page);
        let back = !held && shown && p.idle_cut(page, frame, frames, cut);
        if !held && !back {
            // It reads zeros all the same: beside a page asked back, or for another reason than
            // the idle rule.
            if shown { self.holes.not_idle(pool, page) } else { self.holes.hidden += 1 }
        }
        let with = if back {
            page / TOGETHER * TOGETHER..(page / TOGETHER + 1) * TOGETHER
        } else {
            page..page + 1
        };
        let end = p.last.len().min(with.end as usize);
        for last in &mut p.last[with.start as usize..end] {
            *last = (*last).max(frame);
        }
        if back {
            self.back.push((pool, page));
            self.counts.pages += 1;
            self.holes.asked_back(pool, page, swept_in);
        }
        back
    }

    /// Whether a page the line is to name has no title address yet ([`Self::name`]).
    pub fn unnamed(&self) -> bool {
        self.holes.first.iter().any(|n| !n.sought)
    }

    /// For the line: `place` gives, for byte `at` of pool `pool` a sweep in frame `frame` found
    /// marked, the title address the lookup reached it at and whether a buffer view of the title
    /// lay over that (`None` where views are not followed); `None`: nothing maps the page now.
    /// Each page is asked about once.
    pub fn name(&mut self, place: &dyn Fn(usize, u64, u64) -> Option<(u64, Option<bool>)>) {
        for n in self.holes.first.iter_mut().filter(|n| !n.sought) {
            (n.place, n.sought) = (place(n.pool, n.page * PAGE, n.frame), true);
        }
    }

    /// The line's part on the pages lookups found without a run, for all the time since a line was
    /// last said: for a replay (`pool_replay`), which says none.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn zeros(&mut self, stream: Option<usize>) -> String {
        self.holes.say(self.counts.pages, stream)
    }

    /// The pages the line is to name so far: pool, page, and what [`Self::name`] was told.
    #[cfg(test)]
    pub(crate) fn named(&self) -> Vec<(usize, u64, Option<(u64, Option<bool>)>)> {
        self.holes.first.iter().map(|n| (n.pool, n.page, n.place)).collect()
    }

    /// A follow at which the views kept no pages for the phone's wired memory (`viewed_pages`).
    pub fn views_had_no_room(&mut self) {
        self.holes.no_room += u64::from(self.on());
    }

    /// A sweep found the page at byte `at` of pool `pool` written by a store or an atomic through the
    /// page table: it is kept until a mapping changes over it ([`Pool::wrote`]). Returns whether it
    /// was not known as written before.
    pub fn wrote(&mut self, pool: usize, at: u64) -> bool {
        if !self.on() {
            return false;
        }
        let Some(p) = self.pools.get_mut(&pool) else {
            return false;
        };
        let page = at / PAGE;
        let Some(w) = p.wrote.get_mut((page / 64) as usize) else {
            return false;
        };
        let new = *w >> (page % 64) & 1 == 0;
        *w |= 1 << (page % 64);
        new
    }

    /// Pages known as written by the GPU in all pools ([`Self::wrote`]).
    fn written_pages(&self) -> u64 {
        self.pools.values().map(|p| p.wrote.iter().map(|w| u64::from(w.count_ones())).sum::<u64>()).sum()
    }

    /// A sweep in frame `frame` is done: with [`Clock::Drawn`], the frames from here on count if it
    /// found [`DRAWING`] pages marked. The runs are to be followed again if it asked a page back
    /// (until the runs have followed), or if they were not followed for [`Self::look_every`] frames.
    pub fn swept(&mut self, frame: u64) {
        if !self.on() {
            return;
        }
        self.holes.swept(frame);
        let drawing = std::mem::take(&mut self.swept_pages) >= DRAWING;
        if let Clock::Drawn { .. } = self.clock {
            let mut time = self.now(frame);
            // The cut: the clock starts at 1 past what the loading left.
            if let Some(cut) = self.cut.as_mut() {
                if cut.armed.is_none() && drawing {
                    time += 1;
                    cut.armed = Some(time);
                } else if cut.armed.is_some() {
                    cut.sweeps = cut.sweeps.saturating_add(1);
                }
            }
            self.clock = Clock::Drawn { at: frame, time, running: drawing };
        } else if let Some(cut) = self.cut.as_mut().filter(|c| c.armed.is_some()) {
            cut.sweeps = cut.sweeps.saturating_add(1);
        }
        let now = self.now(frame);
        let cut_now = self.cut_due(now).is_some() && self.cut.is_some_and(|c| !c.done);
        if cut_now {
            if let Some(cut) = self.cut.as_mut() {
                cut.done = true;
            }
            tracing::info!(frame, "pool runs: the world is drawn: pages nothing marked since it began go now (BAREMETAL_POOL_RUNS_CUT_AT_WORLD or _IDLE_LOADING)");
        }
        if cut_now || !self.back.is_empty() || now >= self.looked + self.look_every() {
            self.stamp += 1;
        }
    }

    /// The line, with the measure line (`use_marks`): what went and came back since the last, and
    /// the idle clock.
    pub fn say(&mut self, frame: u64) {
        if self.on() {
            let counts = std::mem::take(&mut self.counts);
            let clock = match self.clock {
                Clock::Drawn { running: false, .. } => "standing: no drawing seen at the last sweep",
                _ => "going",
            };
            let written = (self.written_pages() * PAGE) >> 20;
            let holes = self.holes.say(counts.pages, baremetal_core::pool_runs::stream_pool().map(|s| s.pool));
            tracing::info!(frame, "{}; frames drawn {} ({clock}); kept for the GPU's stores {written} MiB; idle checkpoints={} history misses={}; {holes}", line(&counts, self.frames), self.now(frame), counts.checkpoints, counts.history_misses);
        }
    }
}

/// The same sorted, disjoint half-open intervals as a single log read.
pub(super) fn merge_edits(ranges: &mut Vec<(usize, usize)>) {
    ranges.sort_unstable();
    ranges.dedup_by(|next, last| {
        if next.0 > last.1 { return false; }
        last.1 = last.1.max(next.1);
        true
    });
}

fn line(c: &Counts, frames: u64) -> String {
    let mib = |b: u64| b >> 20;
    let graceless = if c.graceless > 0 { format!("; {} follows with no grace (wired past its ceiling)", c.graceless) } else { String::new() };
    let graceless = if c.same > 0 { format!("{graceless}; {} ranges remapped as they were kept their age", c.same) } else { graceless };
    format!(
        "pool runs idle {frames} frames: let go {} runs ({} MiB), made again {} runs ({} MiB) for {} pages marked with no run{graceless}, since the last line (BAREMETAL_POOL_RUNS_IDLE)",
        c.dropped,
        mib(c.dropped_bytes),
        c.back,
        mib(c.back_bytes),
        c.pages
    )
}

#[cfg(test)]
mod tests {
    use super::super::regions::Regions;
    use super::{CUT_FRAMES, CUT_SWEEPS, Counts, Cut, DRAWING, Holes, LEAST, NEVER, PAGE, RunsIdle, WORLD_BINDS, line};

    const FRAMES: u32 = 100;
    /// Pool 7, of 16 pages.
    const POOL: (usize, usize, u64) = (7, 0x1000_0000, 16 * PAGE);

    #[test]
    fn shown_falls_back_without_tracking_or_outside_the_actual_page_count() {
        let mut off = RunsIdle::new(None);
        off.begin(1, 0, PAGE, &[POOL]);
        let k = off.pool(POOL, &[1], None, &|_| panic!(), 1);
        assert_eq!(k.shown(0), None);
        assert_eq!(k.shown_words(POOL.2), None);
        let mut on = RunsIdle::new(Some(FRAMES));
        on.begin(1, 0, PAGE, &[POOL]);
        let k = on.pool(POOL, &[1], None, &|_| true, 1);
        assert_eq!(k.shown(0), Some(true));
        assert_eq!(k.shown(15), Some(false));
        assert_eq!(k.shown(16), None, "not the padding in the last word");
        assert_eq!(k.shown(u64::MAX), None);
        assert_eq!(k.shown_words(POOL.2), Some(&[1][..]));
        assert_eq!(k.shown_words(POOL.2 + 1), None, "another pool size");
    }

    /// The runs of [`POOL`] are followed in frame `frame`, the GPU reaching the pages of `reach`, of
    /// which `shown` would have runs.
    fn looked(idle: &mut RunsIdle, frame: u64, reach: u64, shown: &dyn Fn(u64) -> bool) {
        idle.begin(frame, 0, PAGE, &[POOL]);
        idle.pool(POOL, &[reach], None, shown, frame);
    }

    /// Whether page `page` of [`POOL`] is not idle in frame `frame`.
    fn keeps(idle: &RunsIdle, frame: u64, page: u64) -> bool {
        !idle
            .pools
            .get(&7)
            .is_some_and(|p| p.idle(page, frame, idle.frames))
    }

    /// A sweep in frame `frame` that finds `pages` pages marked (page 9 of [`POOL`], which has no
    /// run).
    fn sweep(idle: &mut RunsIdle, frame: u64, pages: u64) {
        for _ in 0..pages {
            idle.marked(7, 9 * PAGE, false, frame);
        }
        idle.swept(frame);
    }

    /// Counting only frames drawn (the switch's clock): nothing is idle through a loading screen
    /// whose sweeps find a handful of pages marked; from a sweep that finds the GPU drawing, frames
    /// count, and a page shown before has its whole grace from there; a frame that stands adds
    /// nothing, and the next loading screen stops the clock again.
    #[test]
    fn frames_count_only_while_the_gpu_draws() {
        let frames = u64::from(FRAMES);
        let mut idle = RunsIdle::drawn(Some(FRAMES));
        let first_eight = |p: u64| p < 8;
        looked(&mut idle, 50, 0xff, &first_eight);
        for frame in (58..5_000).step_by(8) {
            sweep(&mut idle, frame, 3);
        }
        assert_eq!(idle.now(5_000), 0);
        assert!(idle.pool(POOL, &[0xff], None, &first_eight, 5_000).keeps(2));
        let end = 5_000 + frames;
        for frame in (5_000..=end).step_by(8) {
            sweep(&mut idle, frame, DRAWING);
        }
        assert_eq!(idle.now(end), frames);
        assert!(idle.pool(POOL, &[0xff], None, &first_eight, end).keeps(2));
        assert!(!idle.pool(POOL, &[0xff], None, &first_eight, end + 1).keeps(2));
        sweep(&mut idle, end, DRAWING);
        sweep(&mut idle, end, DRAWING);
        assert_eq!(idle.now(end), frames);
        sweep(&mut idle, end + 8, 2);
        assert_eq!(idle.now(end + 8_000), frames + 8);
    }

    /// The cut at the world (`BAREMETAL_POOL_RUNS_CUT_AT_WORLD`): what the loading showed and nothing
    /// marked since is idle once 8 drawn frames and 3 sweeps have passed since the world was first
    /// drawn, while a page marked in them keeps the whole grace; the runs are asked to follow then,
    /// once; a page cut and marked later comes back.
    #[test]
    fn the_cut_at_the_world_lets_go_what_the_loading_left() {
        let frames = u64::from(FRAMES);
        let mut idle = RunsIdle { cut: Some(Cut::default()), ..RunsIdle::drawn(Some(FRAMES)) };
        let first_eight = |p: u64| p < 8;
        looked(&mut idle, 50, 0xff, &first_eight);
        for frame in (58..1_000).step_by(8) {
            sweep(&mut idle, frame, 3);
        }
        // The world: the clock starts at 1; page 2 is marked in its first frames, page 3 is not.
        sweep(&mut idle, 1_000, DRAWING);
        assert_eq!(idle.cut.map(|c| c.armed), Some(Some(1)));
        idle.marked(7, 2 * PAGE, true, 1_004);
        let stamp = idle.stamp();
        let mut frame = 1_000;
        for _ in 0..CUT_SWEEPS - 1 {
            frame += 8;
            sweep(&mut idle, frame, DRAWING);
            assert!(idle.pool(POOL, &[0xff], None, &first_eight, frame).keeps(3), "not before {CUT_SWEEPS} sweeps");
        }
        frame += 8;
        sweep(&mut idle, frame, DRAWING);
        assert!(idle.now(frame) > CUT_FRAMES, "past the cut's frames");
        assert!(idle.stamp() > stamp, "the runs follow at the cut");
        assert!(idle.cut.is_some_and(|c| c.done), "said once");
        assert!(!idle.pool(POOL, &[0xff], None, &first_eight, frame).keeps(3), "left by the loading: cut");
        assert!(idle.pool(POOL, &[0xff], None, &first_eight, frame).keeps(2), "marked in the world: kept");
        assert!(idle.pool(POOL, &[0xff], None, &first_eight, frame).keeps(12), "not shown: nothing to cut");
        assert!(idle.pool(POOL, &[0xff], None, &first_eight, 1_004 + frames).keeps(2));
        // Page 3, cut and marked with no run over it, comes back.
        assert!(idle.marked(7, 3 * PAGE, false, frame + 1));
        assert!(idle.pool(POOL, &[0xff], None, &first_eight, frame + 2).keeps(3));
        // Without the switch, the same loading page keeps its grace.
        let mut plain = RunsIdle::drawn(Some(FRAMES));
        looked(&mut plain, 50, 0xff, &first_eight);
        sweep(&mut plain, 1_000, DRAWING);
        for f in (1_008..=frame).step_by(8) {
            sweep(&mut plain, f, DRAWING);
        }
        assert!(plain.pool(POOL, &[0xff], None, &first_eight, frame).keeps(3));
    }

    /// With the marks read every frame the cut comes no sooner: what the world first uses in its
    /// frames 9 to 24 is there.
    #[test]
    fn the_cut_waits_as_long_with_a_look_every_frame() {
        let mut due = Vec::new();
        for every in [8, 1] {
            let mut idle = RunsIdle { cut: Some(Cut::default()), ..RunsIdle::drawn(Some(FRAMES)) }.looks_every(every);
            looked(&mut idle, 50, 0xff, &|p| p < 8);
            let mut frame = 1_000;
            sweep(&mut idle, frame, DRAWING);
            while idle.pool(POOL, &[0xff], None, &|p| p < 8, frame).keeps(3) {
                frame += every;
                sweep(&mut idle, frame, DRAWING);
            }
            due.push(frame);
        }
        assert_eq!(due, [1_024, 1_024]);
    }

    /// Counting the loading's frames (`BAREMETAL_POOL_RUNS_IDLE_LOADING`): a burst of first binds
    /// makes the runs of every page again (the world's first frame finds them), and the cut lets go
    /// what it does not reach 8 frames and 3 sweeps later; a few binds change nothing, and without
    /// the switch's mode no burst does.
    #[test]
    fn a_burst_of_first_binds_brings_every_page_back_until_the_cut() {
        let frames = u64::from(FRAMES);
        let mut idle = RunsIdle { burst_restore: true, ..RunsIdle::new(Some(FRAMES)) };
        let first_eight = |p: u64| p < 8;
        looked(&mut idle, 50, 0xff, &first_eight);
        let late = 51 + frames;
        assert!(!idle.pool(POOL, &[0xff], None, &first_eight, late).keeps(2), "let go in the loading");
        assert!(!idle.first_binds(10, late), "a few binds: no burst");
        let stamp = idle.stamp();
        assert!(idle.first_binds(10 + WORLD_BINDS, late));
        assert!(idle.stamp() > stamp, "the runs follow for the burst");
        assert!(idle.pool(POOL, &[0xff], None, &first_eight, late).keeps(2), "made again for the burst");
        assert!(idle.pool(POOL, &[0xff], None, &first_eight, late).keeps(3));
        idle.marked(7, 2 * PAGE, true, late + 2);
        let mut frame = late;
        for _ in 0..CUT_SWEEPS {
            frame += 8;
            sweep(&mut idle, frame, 1);
        }
        assert!(frame >= late + CUT_FRAMES);
        assert!(!idle.pool(POOL, &[0xff], None, &first_eight, frame).keeps(3), "not reached since the burst: cut");
        assert!(idle.pool(POOL, &[0xff], None, &first_eight, frame).keeps(2), "reached: kept");
        // Without the mode, a burst changes nothing.
        let mut plain = RunsIdle::new(Some(FRAMES));
        looked(&mut plain, 50, 0xff, &first_eight);
        assert!(!plain.first_binds(1_000, late));
        assert!(!plain.pool(POOL, &[0xff], None, &first_eight, late).keeps(2));
    }

    /// A page a store or an atomic reached through the page table (`wrote`) is never idle, past any
    /// grace, until a mapping changes over it (a store into a page let go is lost); a page only read
    /// goes as before; once mapped again it goes as any page does.
    #[test]
    fn a_page_the_gpu_wrote_stays_until_it_is_mapped_again() {
        let frames = u64::from(FRAMES);
        let mut idle = RunsIdle::new(Some(FRAMES));
        looked(&mut idle, 50, 0xff, &|p| p < 8);
        assert!(idle.wrote(7, 3 * PAGE + 5));
        assert!(!idle.wrote(7, 3 * PAGE), "known already");
        assert!(!idle.wrote(4, 0), "a pool not followed");
        assert_eq!(idle.written_pages(), 1);
        let late = 10_000;
        assert!(keeps(&idle, late, 3), "written: never idle");
        assert!(!keeps(&idle, late, 2), "only read: idle");
        // A mapping change over page 3: the title's page again, its grace starts anew.
        idle.mapped_since(1, 100, &|_| Some(Vec::new()), &|_, _| Vec::new(), &|_, _| Vec::new());
        idle.mapped_since(2, late, &|_| Some(vec![(0x7000_0000, 0x7001_0000)]), &|_, _| vec![(7, 3 * PAGE, PAGE)], &|_, _| Vec::new());
        assert_eq!(idle.written_pages(), 0);
        assert!(keeps(&idle, late + frames, 3));
        assert!(!keeps(&idle, late + frames + 1, 3));
    }

    /// `,wired`: while wired is past its ceiling, a page under a mapping change gets no grace (idle
    /// at once unless marked since its grace would have run out); a mark brings it back; without the
    /// pressure, or without the setting, the grace is as before. A page the GPU wrote stays until a
    /// mapping changes over it either way.
    #[test]
    fn under_wired_pressure_a_remapped_page_has_no_grace() {
        let frames = u64::from(FRAMES);
        let late = 10_000;
        let remap = |idle: &mut RunsIdle, generation: u64, frame: u64, page: u64| {
            idle.mapped_since(generation, frame, &|_| Some(vec![(0x7000_0000, 0x7001_0000)]), &move |_, _| vec![(7, page * PAGE, PAGE)], &|_, _| Vec::new());
        };
        for (graceless, over, kept) in [(true, true, false), (true, false, true), (false, true, true)] {
            let mut idle = RunsIdle::new(Some(FRAMES)).graceless_when_wired(graceless);
            looked(&mut idle, 50, 0xff, &|p| p < 8);
            idle.mapped_since(1, 100, &|_| Some(Vec::new()), &|_, _| Vec::new(), &|_, _| Vec::new());
            idle.wired(over);
            remap(&mut idle, 2, late, 3);
            assert_eq!(keeps(&idle, late + 1, 3), kept, "graceless {graceless}, over {over}");
            assert_eq!(idle.counts.graceless, u64::from(graceless && over));
        }
        // A mark after the remap keeps it as any mark does.
        let mut idle = RunsIdle::new(Some(FRAMES)).graceless_when_wired(true);
        looked(&mut idle, 50, 0xff, &|p| p < 8);
        idle.mapped_since(1, 100, &|_| Some(Vec::new()), &|_, _| Vec::new(), &|_, _| Vec::new());
        idle.wired(true);
        remap(&mut idle, 2, late, 3);
        idle.marked(7, 3 * PAGE, false, late + 2);
        assert!(keeps(&idle, late + 2 + frames, 3));
        // Written by the GPU before: kept until the next remap, which then takes the bit with it.
        let mut idle = RunsIdle::new(Some(FRAMES)).graceless_when_wired(true);
        looked(&mut idle, 50, 0xff, &|p| p < 8);
        idle.mapped_since(1, 100, &|_| Some(Vec::new()), &|_, _| Vec::new(), &|_, _| Vec::new());
        assert!(idle.wrote(7, 5 * PAGE));
        idle.wired(true);
        remap(&mut idle, 2, late, 4);
        assert!(keeps(&idle, late + 1, 5), "written, not remapped: kept");
    }

    /// `,wired`: grace a remap gave before the pressure goes when it comes, and does not come back
    /// when it ends; a mark keeps the page as before.
    #[test]
    fn grace_given_before_the_pressure_goes_when_it_comes() {
        let mut idle = RunsIdle::new(Some(FRAMES)).graceless_when_wired(true);
        looked(&mut idle, 50, 0xff, &|p| p < 8);
        idle.mapped_since(1, 100, &|_| Some(Vec::new()), &|_, _| Vec::new(), &|_, _| Vec::new());
        let late = 10_000;
        idle.wired(false);
        idle.mapped_since(2, late, &|_| Some(vec![(0x7000_0000, 0x7001_0000)]), &|_, _| vec![(7, 3 * PAGE, 2 * PAGE)], &|_, _| Vec::new());
        idle.marked(7, 4 * PAGE, false, late + 1);
        let follow = |idle: &mut RunsIdle, frame: u64, over: bool| {
            idle.wired(over);
            idle.begin(frame, 0, PAGE, &[POOL]);
            let k = idle.pool(POOL, &[0xff], None, &|p| p < 8, frame);
            (k.keeps(3), k.keeps(4))
        };
        assert_eq!(follow(&mut idle, late + 2, false), (true, true), "remapped: its grace");
        assert_eq!(follow(&mut idle, late + 3, true), (false, true), "the pressure: grace gone, the mark keeps page 4");
        assert_eq!(follow(&mut idle, late + 4, false), (false, true), "after it: no grace again");
    }

    /// `,wired`: a page shown anew under the pressure starts idle (no grace); without it, its grace
    /// runs from the frame it was shown.
    #[test]
    fn under_wired_pressure_a_page_shown_anew_has_no_grace() {
        let mut idle = RunsIdle::new(Some(FRAMES)).graceless_when_wired(true);
        looked(&mut idle, 50, 0x0f, &|p| p < 4);
        idle.wired(true);
        let late = 10_000;
        idle.begin(late, 0, PAGE, &[POOL]);
        assert!(!idle.pool(POOL, &[0xff], None, &|p| p < 8, late).keeps(6), "shown anew under pressure: no grace");
        let mut calm = RunsIdle::new(Some(FRAMES)).graceless_when_wired(true);
        looked(&mut calm, 50, 0x0f, &|p| p < 4);
        calm.wired(false);
        calm.begin(late, 0, PAGE, &[POOL]);
        assert!(calm.pool(POOL, &[0xff], None, &|p| p < 8, late).keeps(6), "shown anew: its grace");
    }

    /// `,same`: a range remapped just as it was keeps its pages' age; remapped otherwise, or
    /// without the setting, its grace starts again.
    #[test]
    fn a_range_remapped_as_it_was_keeps_its_age() {
        let frames = u64::from(FRAMES);
        let range = (0x7000_0000usize, 0x7001_0000usize);
        let page3 = |offset: u64| vec![(0x7000_0000usize, 0x1_0000usize, 7usize, offset as usize)];
        let (first, late, later) = (200, 10_000, 20_000);
        for on in [true, false] {
            let mut idle = RunsIdle::new(Some(FRAMES)).remaps_keep_age(on);
            looked(&mut idle, 50, 0xff, &|p| p < 8);
            idle.mapped_since(1, 100, &|_| Some(Vec::new()), &|_, _| Vec::new(), &|_, _| Vec::new());
            idle.mapped_since(2, first, &|_| Some(vec![range]), &|_, _| vec![(7, 3 * PAGE, PAGE)], &|_, _| page3(3 * PAGE));
            assert!(keeps(&idle, first + frames, 3), "first seen: its grace");
            idle.mapped_since(3, late, &|_| Some(vec![range]), &|_, _| vec![(7, 3 * PAGE, PAGE)], &|_, _| page3(3 * PAGE));
            assert_eq!(keeps(&idle, late + 1, 3), !on, "remapped as it was (setting {on})");
            assert_eq!(idle.counts.same, u64::from(on));
            // Another pool page under the range: a change, so a grace.
            idle.mapped_since(4, later, &|_| Some(vec![range]), &|_, _| vec![(7, 4 * PAGE, PAGE)], &|_, _| page3(4 * PAGE));
            assert!(keeps(&idle, later + 1, 4), "remapped otherwise (setting {on})");
        }
    }

    /// Off (and measure), every page is kept, nothing is noted and the stamp stays.
    #[test]
    fn off_changes_nothing() {
        let mut idle = RunsIdle::new(None);
        assert!(!idle.on());
        looked(&mut idle, 10, 0xffff, &|_| true);
        assert!(
            idle.pool(POOL, &[0xffff], None, &|_| true, 1_000_000)
                .keeps(3)
        );
        assert!(!idle.marked(7, 3 * PAGE, false, 1_000_000));
        idle.asked(7, 0, 5);
        idle.swept(1_000_000);
        assert_eq!(idle.stamp(), 0);
        assert!(idle.pools.is_empty());
    }

    /// A page is idle `frames` frames after its last mark or, never marked, after it was first seen
    /// shown; a page shown anew starts again; too few frames are taken as the least.
    #[test]
    fn a_page_is_idle_only_after_its_grace_and_its_last_mark() {
        assert_eq!(RunsIdle::new(Some(2)).frames, LEAST);
        let frames = u64::from(FRAMES);
        let mut idle = RunsIdle::new(Some(FRAMES));
        let first_eight = |p: u64| p < 8;
        looked(&mut idle, 50, 0xff, &first_eight);
        // Not before 50 + frames: the grace.
        assert!(keeps(&idle, 50 + frames, 2));
        assert!(!keeps(&idle, 51 + frames, 2));
        // A page not shown is never idle: it has no run to lose.
        assert!(keeps(&idle, 10_000, 12));
        // Marked at 120 (by a sweep) and named by a command at 130.
        assert!(!idle.marked(7, 2 * PAGE + 9, true, 120));
        idle.asked(7, 3 * PAGE + 9, 130);
        assert!(keeps(&idle, 120 + frames, 2) && !keeps(&idle, 121 + frames, 2));
        assert!(keeps(&idle, 130 + frames, 3) && !keeps(&idle, 131 + frames, 3));
        // An older mark does not move the last one back.
        idle.asked(7, 3 * PAGE, 60);
        assert!(keeps(&idle, 130 + frames, 3));
        // Page 4 stops being reachable at 300 and is again at 400: its grace starts again, the
        // others' stay.
        looked(&mut idle, 300, 0xef, &first_eight);
        assert_eq!(idle.pools[&7].first[4], NEVER);
        looked(&mut idle, 400, 0xff, &first_eight);
        assert!(keeps(&idle, 400 + frames, 4) && !keeps(&idle, 401 + frames, 4));
        assert_eq!(idle.pools[&7].first[3], 50);
        // Where neither the reachable pages, the chunks with data nor the texture pages changed,
        // no page is asked about: page 5 keeps its start.
        looked(&mut idle, 500, 0xff, &|p| first_eight(p) && p != 5);
        assert_eq!(idle.pools[&7].first[5], 50);
        // Where the chunks with data changed, every page is.
        idle.begin(600, 0, PAGE, &[POOL]);
        idle.pool(
            POOL,
            &[0xff],
            Some(&[1]),
            &|p| first_eight(p) && p != 5,
            600,
        );
        assert_eq!(idle.pools[&7].first[5], NEVER);
        // And where the texture pages did.
        idle.begin(700, 1, PAGE, &[POOL]);
        idle.pool(POOL, &[0xff], Some(&[1]), &first_eight, 700);
        assert_eq!(idle.pools[&7].first[5], 700);
    }

    /// A page comes back when a sweep finds it marked while idle and in no run: not when a run holds
    /// it, not when it is not shown, not when it is not idle; the pages of its MiB come back with it.
    /// Each asks the runs to follow; the runs made then count with the pages.
    #[test]
    fn a_marked_idle_page_with_no_run_comes_back() {
        let frames = u64::from(FRAMES);
        let mut idle = RunsIdle::new(Some(FRAMES));
        // A pool of 4 MiB whose page 12 the GPU cannot reach.
        let pool = (7, 0x1000_0000, 64 * PAGE);
        idle.begin(0, 0, PAGE, &[pool]);
        idle.pool(pool, &[u64::MAX], None, &|p| p != 12, 0);
        let late = 1 + frames;
        assert!(!idle.marked(7, 2 * PAGE, true, late), "a run holds it");
        assert!(!idle.marked(7, 12 * PAGE, false, late), "not shown");
        assert!(
            !idle.marked(7, 2 * PAGE + 5, false, late),
            "marked just now: not idle"
        );
        assert!(!idle.marked(3, 0, false, late), "a pool not followed");
        assert!(!idle.marked(7, 99 * PAGE, false, late), "past the pool");
        assert!(idle.marked(7, 5 * PAGE + 1, false, late));
        assert!(
            !idle.marked(7, 6 * PAGE, false, late),
            "back with page 5, of its MiB"
        );
        assert!(keeps(&idle, late + frames, 15) && !keeps(&idle, late + frames, 16));
        assert!(idle.marked(7, 20 * PAGE, false, late), "another MiB");
        let stamp = idle.stamp();
        idle.swept(late);
        assert_eq!(idle.stamp(), stamp + 1);
        // Until the runs follow, every sweep asks again.
        idle.swept(late + 8);
        assert_eq!(idle.stamp(), stamp + 2);
        // They did: pages 5 and 6 are in a run of two pages, page 20 in one of its own; of the runs
        // that went, one with a page the GPU reaches was let go, one with none was not.
        idle.begin(late + 9, 0, PAGE, &[pool]);
        let went = [(0, 2 * PAGE), (12 * PAGE, PAGE)];
        let find = |at: u64| match at / PAGE {
            5 | 6 => Some((5 * PAGE, 2 * PAGE)),
            20 => Some((20 * PAGE, PAGE)),
            _ => None,
        };
        idle.followed(7, &went, &|p| p != 12, &find);
        assert_eq!(
            idle.counts,
            Counts {
                dropped: 1,
                dropped_bytes: 2 * PAGE,
                back: 2,
                back_bytes: 3 * PAGE,
                pages: 2,
                graceless: 0,
                same: 0,
                checkpoints: 0,
                history_misses: 0,
            }
        );
        idle.swept(late + 10);
        assert_eq!(idle.stamp(), stamp + 2, "nothing more to ask");
        let text = line(&idle.counts, idle.frames);
        assert!(
            text.contains("let go 1 runs (0 MiB), made again 2 runs (0 MiB) for 2 pages"),
            "{text}"
        );
    }

    /// A pool of 4 MiB whose page 12 the GPU cannot reach, followed at frame 0, for the tests of the
    /// line's pages.
    fn holes_pool() -> ((usize, usize, u64), RunsIdle) {
        let pool = (7, 0x1000_0000, 64 * PAGE);
        let mut idle = RunsIdle::new(Some(FRAMES));
        idle.begin(0, 0, PAGE, &[pool]);
        idle.pool(pool, &[u64::MAX], None, &|p| p != 12, 0);
        (pool, idle)
    }

    /// The line says how long lookups can have read zeros: from the look before the one that found
    /// the mark to the follow that made the run again. With the marks read every eight frames that
    /// is up to nine frames; it names the pages, and counts apart those that read zeros for
    /// another reason than the idle rule.
    #[test]
    fn the_line_says_how_long_and_where_lookups_read_zeros() {
        let (pool, mut idle) = holes_pool();
        let late = 1 + u64::from(FRAMES);
        idle.swept(late);
        let look = late + 8;
        assert!(!idle.marked(7, 2 * PAGE, true, look), "a run holds it");
        assert!(!idle.marked(7, 2 * PAGE + 5, false, look), "shown, marked just now: not followed yet");
        assert!(!idle.marked(7, 12 * PAGE, false, look), "not shown");
        assert!(!idle.marked(3, 0, false, look), "a pool not followed");
        assert!(idle.marked(7, 5 * PAGE + 1, false, look));
        // Two more of page 5's MiB, which came back with it: they read zeros as it did.
        assert!(!idle.marked(7, 6 * PAGE, false, look) && !idle.marked(7, 15 * PAGE, false, look));
        assert!(idle.marked(7, 40 * PAGE, false, look));
        assert!(idle.unnamed());
        idle.swept(look);
        assert!(idle.marked(7, 20 * PAGE, false, look + 1), "the next look finds one more");
        idle.swept(look + 1);
        // The pages are named before the follow: one under a view, one that nothing maps now, one
        // where views are not followed.
        idle.name(&|pool, at, frame| match (pool, at / PAGE) {
            (7, 5) => Some((0x7_0005_0000, Some(frame == look))),
            (7, 20) => Some((0x7_0014_0000, None)),
            _ => None,
        });
        assert!(!idle.unnamed());
        idle.name(&|_, _, _| panic!("each page is asked about once"));
        // The follow comes a frame after the second look: pages 5 and 20 have runs again, 40 has none.
        idle.begin(look + 2, 0, PAGE, &[pool]);
        idle.followed(7, &[], &|p| p != 12, &|at| matches!(at / PAGE, 5 | 20).then_some((at, PAGE)));
        assert_eq!(idle.holes.longest, Some((10, 7, 5)), "from the look at {late} to the follow at {}", look + 2);
        assert_eq!((idle.holes.unmade, idle.holes.most, idle.holes.hidden, idle.holes.fresh), (1, (4, look), 1, 2));
        assert_eq!(idle.holes.beside, 2);
        assert!(idle.holes.open.is_empty());
        let pages = idle.counts.pages;
        assert_eq!(
            idle.holes.say(pages, Some(7)),
            format!(
                "lookups read zeros: 3 idle pages and 2 more of their MiB, at the longest 10 frames from the look before a lookup with no run to its run made again (stream pool page 0x5), at the most 4 at one look (frame {look}), 1 got no run; marked with no run besides: 1 not shown, 2 not followed yet; the first: stream pool page 0x5 frame {look} 0x700050000 under a view, stream pool page 0x28 frame {look} mapped nowhere now, stream pool page 0x14 frame {} 0x700140000 (views are not followed)",
                look + 1
            )
        );
        // The next line starts anew.
        assert_eq!(idle.holes.say(0, Some(7)), "no lookup read zeros");
        idle.views_had_no_room();
        assert_eq!(idle.holes.say(0, None), "no lookup read zeros; the views kept no pages at 1 follows (the phone's wired memory past their most)");
    }

    /// With the marks read every frame, as `BAREMETAL_POOL_RUNS_LOOK` has them unless told
    /// otherwise, a page reads zeros for one frame, or two where the follow comes a frame after the
    /// look; a page asked back and not followed when a line is said counts in the next one.
    #[test]
    fn with_a_look_every_frame_a_lookup_reads_zeros_for_one_frame_or_two() {
        let (pool, mut idle) = holes_pool();
        let late = 1 + u64::from(FRAMES);
        for frame in late - 4..late {
            idle.swept(frame);
        }
        assert!(idle.marked(7, 5 * PAGE, false, late));
        idle.swept(late);
        idle.begin(late, 0, PAGE, &[pool]);
        idle.followed(7, &[], &|_| true, &|at| Some((at, PAGE)));
        assert_eq!(idle.holes.longest, Some((1, 7, 5)));
        assert!(idle.marked(7, 30 * PAGE, false, late + 1));
        idle.swept(late + 1);
        // A line before the follow: the page is not lost to the next.
        let said = idle.holes.say(2, None);
        assert!(said.starts_with("lookups read zeros: 2 idle pages and 0 more of their MiB, at the longest 1 frames from the look before"), "{said}");
        assert!(said.contains("(pool 7 page 0x5), at the most 1 at one look"), "{said}");
        assert_eq!(idle.holes.open, [(7, 30, late)]);
        idle.begin(late + 2, 0, PAGE, &[pool]);
        idle.followed(7, &[], &|_| true, &|at| Some((at, PAGE)));
        assert_eq!(idle.holes.longest, Some((2, 7, 30)));
        let said = idle.holes.say(0, None);
        assert!(said.starts_with("lookups read zeros: 0 idle pages and 0 more of their MiB, at the longest 2 frames"), "{said}");
        // A pool that went takes its pages along, and a page the follow gives no run is counted so.
        assert!(idle.marked(7, 45 * PAGE, false, late + 3));
        idle.swept(late + 3);
        idle.begin(late + 3, 0, PAGE, &[]);
        assert!(idle.holes.open.is_empty());
        // The first sweep of all: the page counts from that sweep's own frame.
        let (pool, mut first) = holes_pool();
        assert!(first.marked(7, 5 * PAGE, false, late));
        first.swept(late);
        first.begin(late + 1, 0, PAGE, &[pool]);
        first.followed(7, &[], &|_| true, &|_| None);
        assert_eq!((first.holes.longest, first.holes.unmade), (None, 1));
        assert_eq!(first.holes.say(1, None), "lookups read zeros: 1 idle pages and 0 more of their MiB, none of them has its run again yet, at the most 1 at one look (frame 101), 1 got no run; marked with no run besides: 0 not shown, 0 not followed yet; the first: pool 7 page 0x5 frame 101 not named yet");
    }

    /// Off, nothing of the line's pages is noted.
    #[test]
    fn off_notes_no_pages_for_the_line() {
        let mut idle = RunsIdle::new(None);
        idle.begin(1, 0, PAGE, &[POOL]);
        assert!(!idle.marked(7, 3 * PAGE, false, 1_000));
        assert!(!idle.marked(9, 0, false, 1_000));
        idle.swept(1_000);
        idle.views_had_no_room();
        idle.followed(7, &[], &|_| true, &|_| None);
        assert_eq!(idle.holes, Holes::default());
        assert!(!idle.unnamed());
    }

    #[test]
    fn early_and_late_remaps_restart_only_their_own_pages() {
        let page = PAGE as usize;
        let mut idle = RunsIdle::new(Some(FRAMES));
        looked(&mut idle, 0, 0xffff, &|_| true);
        let pages = |at, n| vec![(7, at, n)];
        let over = |_, _| Vec::new();
        idle.mapped_since(1, 1, &|_| None, &pages, &over);
        idle.checkpoint(4097, |a, b| {
            assert_eq!((a, b), (1, 4097));
            Some(vec![(3 * page, 4 * page); 4096])
        });
        idle.checkpoint(8193, |a, b| {
            assert_eq!((a, b), (4097, 8193));
            Some(vec![(4 * page, 5 * page), (3 * page, 4 * page)])
        });
        assert_eq!(idle.pending, Some((8193, vec![(3 * page, 5 * page)])));
        // Too many disjoint ranges: retain the last exact checkpoint.
        idle.checkpoint(12289, |_, _| Some((0..1025).map(|i| (2 * i, 2 * i + 1)).collect()));
        idle.checkpoint(12290, |_, _| panic!("checkpoint retried too soon"));
        idle.mapped_since(12291, 150, &|since| {
            assert_eq!(since, 8193);
            Some(vec![(9 * page, 10 * page)])
        }, &pages, &over);
        for p in 0..16 {
            assert_eq!(keeps(&idle, 151, p), matches!(p, 3 | 4 | 9));
        }
        assert!(idle.pending.is_none());
        assert_eq!(idle.counts.checkpoints, 2);
        assert_eq!(idle.counts.history_misses, 0);
        // A missing tail still requires a full refresh, even with a saved prefix.
        idle.checkpoint(16387, |_, _| Some(vec![(page, 2 * page)]));
        idle.mapped_since(40960, 350, &|since| {
            assert_eq!(since, 16387);
            None
        }, &pages, &over);
        assert!((0..16).all(|p| keeps(&idle, 351, p)));
        assert!(idle.pending.is_none());
        assert_eq!(idle.counts.history_misses, 1);
    }

    /// A page the title maps again starts its grace again, even when it was shown all along (freed
    /// and handed out again between two page tables); the first look and the same generation again
    /// change nothing; with the log gone, every page does.
    #[test]
    fn a_page_mapped_again_starts_its_grace_again() {
        let frames = u64::from(FRAMES);
        let mut idle = RunsIdle::new(Some(FRAMES));
        looked(&mut idle, 0, 0xffff, &|_| true);
        // Title range 0x5000_0000.. shows pool 7 from page 3; the log has two changes after 10.
        let changed = |since: u64| {
            (since >= 10).then(|| vec![(0x5000_0000, 0x5000_0000 + 2 * PAGE as usize)])
        };
        let pages = |at: u64, n: u64| {
            assert_eq!(at, 0x5000_0000);
            vec![(7, 3 * PAGE, n), (9, 0, n)]
        };
        let never = |_: u64| -> Option<Vec<(usize, usize)>> { panic!("not asked") };
        idle.mapped_since(10, 50, &never, &pages, &|_, _| Vec::new());
        idle.mapped_since(10, 60, &never, &pages, &|_, _| Vec::new());
        idle.mapped_since(12, 150, &changed, &pages, &|_, _| Vec::new());
        assert!(keeps(&idle, 250, 3) && keeps(&idle, 250, 4) && !keeps(&idle, 251, 4));
        assert!(!keeps(&idle, frames + 1, 5), "not under the range");
        // The log no longer reaches back: every page.
        idle.mapped_since(14, 300, &|_| None, &pages, &|_, _| Vec::new());
        assert!(keeps(&idle, 400, 0) && keeps(&idle, 400, 15) && !keeps(&idle, 401, 15));
    }

    /// The runs are followed again at the latest every quarter of the frames (8 at the fewest).
    #[test]
    fn the_stamp_moves_when_the_runs_were_not_followed_for_a_while() {
        let mut idle = RunsIdle::new(Some(FRAMES));
        assert_eq!(idle.look_every(), 25);
        assert_eq!(RunsIdle::new(Some(2)).look_every(), 8);
        looked(&mut idle, 40, 0xffff, &|_| true);
        idle.swept(64);
        assert_eq!(idle.stamp(), 0);
        idle.swept(65);
        assert_eq!(idle.stamp(), 1);
        // Followed meanwhile: not again before its time.
        looked(&mut idle, 70, 0xffff, &|_| true);
        idle.swept(80);
        assert_eq!(idle.stamp(), 1);
        idle.swept(95);
        assert_eq!(idle.stamp(), 2);
    }

    /// What is known of a pool goes with it, and with a pool made anew under its number.
    #[test]
    fn a_pool_released_or_made_anew_is_forgotten() {
        let mut idle = RunsIdle::new(Some(FRAMES));
        looked(&mut idle, 0, 0xffff, &|_| true);
        assert!(idle.marked(7, PAGE, false, 1000));
        let anew = (7, 0x2000_0000, 16 * PAGE);
        idle.begin(1001, 0, PAGE, &[anew]);
        assert!(idle.pools.is_empty() && idle.back.is_empty());
        idle.pool(anew, &[0xffff], None, &|_| true, 1001);
        assert!(keeps(&idle, 1001 + u64::from(FRAMES), 1), "a new grace");
        idle.begin(1002, 0, PAGE, &[]);
        assert!(idle.pools.is_empty());
    }

    /// The runs of [`POOL`] are followed in frame `frame` as `follow_runs` does, with runs of four
    /// pages at the most, the GPU reaching all pages and `shown` those that would have runs: the
    /// runs that went.
    fn follow(
        idle: &mut RunsIdle,
        runs: &mut Regions,
        shown: &dyn Fn(u64) -> bool,
        frame: u64,
    ) -> Vec<(u64, u64)> {
        idle.begin(frame, 0, PAGE, &[POOL]);
        let keeper = idle.pool(POOL, &[0xffff], None, shown, frame);
        let kept = |p: u64| shown(p) && keeper.keeps(p);
        let went = runs.collect(7, &kept, frame);
        runs.cover(7, POOL.2, 4 * PAGE, &kept);
        went
    }

    /// With the runs: a run whose pages are all idle goes, as one the GPU cannot reach; one with a
    /// page in use stays whole; an idle page that is marked gets a run again, with the pages of its
    /// MiB.
    #[test]
    fn a_run_goes_when_all_its_pages_are_idle() {
        let frames = u64::from(FRAMES);
        let mut idle = RunsIdle::new(Some(FRAMES));
        let mut runs = Regions::new(0, 10);
        let shown = |p: u64| p < 12;
        assert!(follow(&mut idle, &mut runs, &shown, 0).is_empty());
        assert_eq!(runs.census().runs, 3);
        // Page 6 is in use; the others are not.
        idle.marked(7, 6 * PAGE, true, frames);
        assert!(
            follow(&mut idle, &mut runs, &shown, frames).is_empty(),
            "the grace"
        );
        assert_eq!(
            follow(&mut idle, &mut runs, &shown, frames + 5),
            [(0, 4 * PAGE), (8 * PAGE, 4 * PAGE)]
        );
        assert_eq!(
            runs.find(7, 6 * PAGE),
            Some((4 * PAGE, 4 * PAGE)),
            "whole while a page of it is in use"
        );
        assert_eq!(runs.find(7, PAGE), None, "an idle page gets no run");
        // Page 1 is marked with no run over it: it comes back with the pages of its MiB.
        assert!(idle.marked(7, PAGE, false, frames + 8));
        assert!(follow(&mut idle, &mut runs, &shown, frames + 9).is_empty());
        assert_eq!(
            (runs.find(7, PAGE), runs.find(7, 9 * PAGE)),
            (Some((0, 4 * PAGE)), Some((8 * PAGE, 4 * PAGE)))
        );
        // All go again once idle.
        assert!(follow(&mut idle, &mut runs, &shown, 2 * frames + 8).is_empty());
        assert_eq!(
            follow(&mut idle, &mut runs, &shown, 2 * frames + 9),
            [(0, 4 * PAGE), (4 * PAGE, 4 * PAGE), (8 * PAGE, 4 * PAGE)]
        );
        assert_eq!(runs.census().runs, 0);
    }

    /// A run a command names (`run_for`) stays while commands name it: one of the pool's, and one
    /// made for the command's range, past that one's own aging (10 frames).
    #[test]
    fn a_run_a_command_names_stays_while_it_is_named() {
        let frames = u64::from(FRAMES);
        let mut idle = RunsIdle::new(Some(FRAMES));
        let mut runs = Regions::new(0, 10);
        let shown = |p: u64| p < 4;
        assert!(follow(&mut idle, &mut runs, &shown, 0).is_empty());
        assert_eq!(runs.held(7, 2 * PAGE + 8, 64), Some((0, 4 * PAGE)));
        idle.asked(7, 2 * PAGE + 8, 50);
        assert!(follow(&mut idle, &mut runs, &shown, 50 + frames).is_empty());
        assert_eq!(
            follow(&mut idle, &mut runs, &shown, 51 + frames),
            [(0, 4 * PAGE)]
        );
        // Named again: a run made for the range.
        let at = 51 + frames;
        assert_eq!(runs.hold(7, POOL.2, 2 * PAGE + 8, 64, at), (2 * PAGE, PAGE));
        idle.asked(7, 2 * PAGE + 8, at);
        assert!(
            follow(&mut idle, &mut runs, &shown, at + 11).is_empty(),
            "past its own aging"
        );
        assert!(follow(&mut idle, &mut runs, &shown, at + frames).is_empty());
        assert_eq!(
            follow(&mut idle, &mut runs, &shown, at + frames + 1),
            [(2 * PAGE, PAGE)]
        );
    }
}
