//! Replays a pool trace (`pool_trace`, `BAREMETAL_POOL_TRACE` on the phone) through the pool runs'
//! own policy code (`runs_idle::RunsIdle`, `regions::Regions`) under a policy of choice, on any
//! machine, and says per frame what the phone would hold and what the GPU would have missed:
//!
//! * runs: how many, and their bytes;
//! * the working set: every buffer over pool memory that is alive (runs, buffers of gone runs the
//!   host still holds, the trace's other buffers), each counted whole, overlaps counted per buffer;
//! * wired, estimated: [`WIRED_BASE_MIB`] plus Metal's allocation as the replay has it: the working
//!   set (before the trace's first sweep only the buffers something used: the host wraps a run when
//!   it is used, and once page tables are in use every run has its buffer), and the texture copies
//!   and spans of the trace's last sample (the policy does not change them). On the phone wired was Metal's allocation plus 1,268 MiB (sd 37, the 4 samples of
//!   capture 1 before its memory warning; the logs of 9 launches gave 1,314, sd 516), and Metal's
//!   allocation was the live runs, the gone runs' buffers still held, the texture copies and the
//!   spans to within ±0.3 GB: every live buffer whole, used or not, overlaps counted per buffer;
//! * violations: a page a sweep found marked (a lookup of the GPU's through the page table) or a
//!   command named, which the replayed policy had let go: its loads read zeros, and its stores are
//!   lost if the mark says it was written. A page stays violated until a run holds it again.
//!
//! The access stream (marks, commands' ranges) does not depend on the policy the trace was made
//! under: a lookup into a page no run holds still stores its mark (`runs_idle`), and the host still
//! asks for a command's range. What does depend on it is what the GPU and the title did after a
//! miss of the trace's own run (zeros read can change later work), so the replay counts the trace's
//! own misses (a mark not held on a page the GPU could reach) and the frame of the first: past it, a
//! comparison is only as good as those misses were harmless. Best made with few drops (`measure`,
//! or drops kept to the stream pool).
//!
//! `BAREMETAL_POOL_REPLAY=<trace> cargo test -p baremetal-gpu --lib pool_replay::replay_a_trace -- --ignored --nocapture`
//! replays a trace under the policies in `BAREMETAL_POOL_REPLAY_POLICIES` (see [`Policy::parse`];
//! a set of the usual ones if unset) and prints a line per policy, and with
//! `BAREMETAL_POOL_REPLAY_ROWS=1` the rows of each.
//!
//! shortcut: the follows the trace has happen in the replay at the same frames, and others when the
//! replayed policy's stamp moves after a sweep (as the host makes the page table again then); a
//! range a command names gets a run at once ([`Regions::hold`]), as `run_for` makes one, so it is
//! never a violation.

use super::follow::{FollowInputs, FollowOpts, PoolIn, follow_pools};
use super::pool_trace::{BufferEvent, BufferKind, Header, Mark, PoolSeen, Record, Sample, WriteSource, bits_of_runs, id_place};
use super::regions::{PAGE, Regions, bit};
use super::runs_idle::RunsIdle;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Wired memory the phone had besides the pool's buffers, in MiB (see the module's notes).
pub(crate) const WIRED_BASE_MIB: u64 = 1268;
/// What `NativeHost` gives `Regions::new` as the frames a command's run stays (`RUN_IDLE`).
const RUN_IDLE: u64 = 600;
const MIB: u64 = 1 << 20;

/// A policy to replay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Policy {
    pub name: String,
    /// `BAREMETAL_POOL_RUNS_IDLE=<frames>`; `None`: off.
    pub frames: Option<u32>,
    /// `BAREMETAL_POOL_RUNS_IDLE_LOADING`: every frame counts, the loading screens' too; else only
    /// frames the GPU draws in.
    pub loading: bool,
    /// `BAREMETAL_POOL_RUNS_CUT_AT_WORLD` (with the drawn clock).
    pub cut: bool,
    /// `BAREMETAL_POOL_RUNS_IDLE_BURST` (with `loading`).
    pub burst: bool,
    /// `BAREMETAL_POOL_RUNS_IDLE_STREAM_ONLY`: only the stream pool's pages go.
    pub stream_only: bool,
    /// `BAREMETAL_POOL_PAGES_KEEP`: no run goes.
    pub keep_runs: bool,
    /// A cap on the runs' length, in bytes, under the host's (`LONGEST`, `LONGEST_PAGED` for a paged
    /// pool); `None`: the host's.
    pub longest: Option<u64>,
    /// `BAREMETAL_POOL_PAGES_GAP_KB`, in bytes.
    pub gap: u64,
    /// `BAREMETAL_POOL_RELEASE_GONE_RUNS`: the frames a gone run's buffer is still held; `None`:
    /// held to the end (the heap entries that name it keep it).
    pub release_after: Option<u64>,
    /// Without the switch: a gone run's buffer no command ever named is let go
    /// ([`UNNAMED_GOES_AFTER`] frames on), since only a command's range puts a run in a heap entry;
    /// one a command named is held to the end (its entries may still name it). Nothing is nulled.
    pub release_unnamed: bool,
    /// `BAREMETAL_POOL_RUNS_IDLE=<frames>,wired` with this ceiling, MiB: while the trace's last
    /// measured wired memory is past it, pages shown anew or remapped get no grace.
    pub wired: Option<u64>,
    /// `BAREMETAL_POOL_RUNS_IDLE=<frames>,same`: a title range remapped as it was keeps its pages'
    /// age. Mapping changes are then taken from the trace's own [`Record::Map`] and [`Record::Unmap`]
    /// (title ranges, as the host's change log gives them), not its follows' pool ranges.
    pub same: bool,
    /// Mapping changes from the trace's records as `same` takes them, without its comparison: the
    /// like-for-like baseline.
    pub titlemap: bool,
    /// `BAREMETAL_POOL_RUNS_VIEWED`: pages under the title's buffer views ([`Record::View`]) are
    /// never idle (`view_pages`): those of the stream pool (`Some(true)`) or of all pools. Takes
    /// mapping changes as `titlemap` does.
    pub viewed: Option<bool>,
    /// Pages only textures lie on are shown too, as on a phone with `BAREMETAL_POOL_TEXTURE_PAGES=0`.
    pub textures: bool,
}

/// Frames a gone run's buffer that no command named stays: the page tables and pairs of the work
/// in flight that may still name it.
const UNNAMED_GOES_AFTER: u64 = 16;

impl Policy {
    pub fn off() -> Policy {
        Policy { name: "off".into(), frames: None, loading: false, cut: false, burst: false, stream_only: false, keep_runs: false, longest: None, gap: 0, release_after: None, release_unnamed: false, wired: None, same: false, titlemap: false, viewed: None, textures: false }
    }

    /// `name:key=value,key,...` with keys `idle=<frames>`, `loading`, `cut`, `burst`, `stream_only`,
    /// `keep`, `longest=<n>[k|m]`, `gap=<n>[k|m]`, `release=<frames>`, `wired=<MiB>`, `same`,
    /// `titlemap`, `viewed`, `viewed_stream`, `textures`.
    pub fn parse(spec: &str) -> Result<Policy, String> {
        let (name, rest) = spec.split_once(':').unwrap_or((spec, ""));
        let mut p = Policy { name: name.trim().to_string(), ..Policy::off() };
        let size = |v: &str| -> Result<u64, String> {
            let v = v.trim().to_ascii_lowercase();
            let (n, mul) = match v.strip_suffix('m') {
                Some(n) => (n.to_string(), MIB),
                None => match v.strip_suffix('k') {
                    Some(n) => (n.to_string(), 1 << 10),
                    None => (v.clone(), 1),
                },
            };
            n.parse::<u64>().map(|n| n * mul).map_err(|e| format!("{v}: {e}"))
        };
        for item in rest.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let (k, v) = item.split_once('=').unwrap_or((item, ""));
            match k {
                "idle" => p.frames = Some(v.parse().map_err(|e| format!("idle: {e}"))?),
                "wired" => p.wired = Some(v.parse().map_err(|e| format!("wired: {e}"))?),
                "same" => p.same = true,
                "titlemap" => p.titlemap = true,
                "viewed" => p.viewed = Some(false),
                "viewed_stream" => p.viewed = Some(true),
                "textures" => p.textures = true,
                "loading" => p.loading = true,
                "cut" => p.cut = true,
                "burst" => p.burst = true,
                "stream_only" => p.stream_only = true,
                "keep" => p.keep_runs = true,
                "longest" => p.longest = Some(size(v)?),
                "gap" => p.gap = size(v)?,
                "release" => p.release_after = Some(v.parse().map_err(|e| format!("release: {e}"))?),
                "release_unnamed" => p.release_unnamed = true,
                _ => return Err(format!("unknown policy key {k}")),
            }
        }
        Ok(p)
    }
}

/// One pool's inputs at the last follow, as bitmaps.
struct PoolNow {
    id: usize,
    base: usize,
    len: u64,
    paged: bool,
    reach: Vec<u64>,
    alive: Option<Vec<u64>>,
    textures: Vec<u64>,
}

impl PoolNow {
    fn of(p: &PoolSeen) -> PoolNow {
        let pages = p.len.div_ceil(PAGE);
        PoolNow {
            id: p.id as usize,
            base: p.base as usize,
            len: p.len,
            paged: p.paged,
            reach: bits_of_runs(&p.reach, pages),
            alive: p.alive.as_ref().map(|a| bits_of_runs(a, 1 << 20)),
            textures: bits_of_runs(&p.textures, pages),
        }
    }

    fn shown(&self, chunk: u64, page: u64) -> bool {
        let c = page * PAGE / chunk;
        bit(&self.reach, page) && self.alive.as_ref().is_none_or(|a| bit(a, c)) && !bit(&self.textures, page)
    }
}

/// A buffer over pool memory: its bytes, and whether work used it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Buf {
    bytes: u64,
    used: bool,
    /// A command named a range of it (`run_for`): heap entries may name it then.
    named: bool,
}

/// What the replay saw at one point.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Row {
    pub frame: u64,
    pub runs: u64,
    pub runs_mib: u64,
    pub working_set_mib: u64,
    /// Of the working set, the buffers a command or a lookup reached since they were made: the host
    /// wraps a run's buffer only when something uses it (capture 2: 24-753 MiB of buffers in loading
    /// while its runs over reachable pages held over 3 GB).
    pub used_mib: u64,
    pub wired_mib: u64,
    /// Of `wired_mib`, the stream pool's runs (live, and gone but held): what a smaller streaming
    /// pool or budget could take off at most.
    pub stream_mib: u64,
    /// The wired memory the trace measured here, if it did, and the rest of what it measured.
    pub measured_mib: Option<u32>,
    pub sample: Sample,
    /// Pages violated now (marked or named while no run held them, not held since).
    pub violated: u64,
}

/// What the replay saw in all.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Summary {
    pub peak_runs_mib: u64,
    pub peak_working_set_mib: u64,
    pub peak_wired_mib: u64,
    /// The stream pool's part of the wired estimate at its peak ([`Row::stream_mib`]).
    pub stream_at_peak_mib: u64,
    /// What Metal let go of in the trace's own run (buffers over title memory whose last reference
    /// went, release or not) and what views kept alive in place of released runs (made again for
    /// entries release mirrored again), MiB since launch at its last sample.
    pub trace_released_mib: Option<u32>,
    pub trace_view_kept_mib: Option<u32>,
    pub end_runs_mib: u64,
    /// Marks of pages no run held: each a frame's loads that read zeros.
    pub touches: u64,
    /// Of them, marks that say the GPU wrote: stores lost.
    pub lost_writes: u64,
    /// Pages that were violated at least once: on builds without write marks each is a possible lost
    /// store too. Of them, the stream pool's; and the frame of the first violation.
    pub pages: u64,
    pub stream_pages: u64,
    pub first_violation: Option<u64>,
    /// Root views whose run (`Regions::reach`) ended before their need: they read zeros past it.
    /// How many, the bytes short in all, and the frame of the first.
    pub short_roots: u64,
    /// Commands' ranges that started in one of the pool's runs and went past its end (a run cap
    /// makes more of them): how many, the frame of the first, and how many by 200 frames.
    pub straddles: u64,
    pub first_straddle: Option<u64>,
    pub straddles_by_frame: BTreeMap<u64, u64>,
    pub short_root_bytes: u64,
    pub first_short_root: Option<u64>,
    /// The longest a page stayed violated, in frames, and the mean: from two sweeps before the one
    /// that found it marked (its lookup came after that) until a run held it.
    pub longest_frames: u64,
    pub mean_frames: u64,
    /// Runs let go, and their bytes; runs made, in all.
    pub dropped: u64,
    pub dropped_bytes: u64,
    pub dropped_mib: u64,
    pub made: u64,
    /// Follows the replay made because the policy's stamp moved.
    pub own_follows: u64,
    /// Marks of the trace's own run on pages no run held there (its own misses), and the frame of
    /// the first: where the stream may differ from what a run without them would have done.
    pub capture_misses: u64,
    /// With `same` or `titlemap`: the changed title ranges the follows were given, and those `same`
    /// found remapped as they were.
    pub derived_ranges: u64,
    pub same_remaps: u64,
    /// What the policy's own line would say of the pages lookups found without a run, over the whole
    /// replay (`RunsIdle::zeros`): its longest stretch counts from the sweep before the one that
    /// found the mark, [`Self::longest_frames`] from the one before that.
    pub zeros: String,
    pub first_capture_miss: Option<u64>,
}

/// A replay in progress.
pub(crate) struct Replay {
    /// The texture copies and spans of the trace's last sample, in bytes.
    copies_spans: u64,
    /// A sweep has run: page tables are in use, and every run has its buffer. Before, the host
    /// wraps only the runs something used.
    swept: bool,
    policy: Policy,
    header: Header,
    idle: RunsIdle,
    runs: Regions,
    pools: Vec<PoolNow>,
    counted: u64,
    first_bound: u64,
    generation: u64,
    stamp: u64,
    frame: u64,
    /// Run buffers by `(pool, from)`.
    bufs: HashMap<(usize, u64), (u64, Buf)>,
    /// Gone runs' buffers still held: the frame each went, and its pool.
    gone: Vec<(u64, usize, Buf)>,
    /// The trace's other buffers.
    other: HashMap<u64, Buf>,
    /// Pages violated now: `(pool, page)` and the frame since.
    open: HashMap<(usize, u64), u64>,
    ever: HashSet<(usize, u64)>,
    closed_frames: Vec<u64>,
    summary: Summary,
    pub rows: Vec<Row>,
    /// The wired memory the trace measured last, MiB.
    wired_now: Option<u32>,
    /// With `same` or `titlemap`: every mapping by title address, and the title ranges a mapping
    /// change went over since the last follow that saw the table's generation move.
    maps: TitleMap,
    touched: Vec<(u64, u64)>,
    followed_generation: Option<u64>,
    /// With `viewed`: the pages under the title's views, and what each heap entry shows.
    views: super::view_pages::ViewPages,
    entries: HashMap<u64, (u64, u64)>,
    passed: Option<u64>,
}

impl Replay {
    pub fn new(header: Header, policy: Policy) -> Replay {
        let idle = RunsIdle::with(policy.frames, policy.loading, policy.cut, policy.burst)
            .graceless_when_wired(policy.wired.is_some())
            .remaps_keep_age(policy.same);
        let runs = Regions::new(policy.gap, RUN_IDLE);
        Replay {
            copies_spans: 0,
            swept: false,
            policy,
            header,
            idle,
            runs,
            pools: Vec::new(),
            counted: 0,
            first_bound: 0,
            generation: 0,
            stamp: 0,
            frame: 0,
            bufs: HashMap::new(),
            gone: Vec::new(),
            other: HashMap::new(),
            open: HashMap::new(),
            ever: HashSet::new(),
            closed_frames: Vec::new(),
            summary: Summary::default(),
            rows: Vec::new(),
            wired_now: None,
            maps: TitleMap::default(),
            touched: Vec::new(),
            followed_generation: None,
            views: Default::default(),
            entries: HashMap::new(),
            passed: None,
        }
    }

    pub fn record(&mut self, r: &Record) {
        // The host gives the pages of views written since the last page table their runs before it
        // hands out the next: here, before whatever comes after a series of views.
        if self.views.has_fresh() && !matches!(r, Record::View { .. } | Record::Map { .. } | Record::Unmap { .. } | Record::Buffer { .. }) {
            let (maps, only) = (&self.maps, self.viewed_pool());
            let back = self.views.take_fresh(&mut self.idle, self.frame, only, &|at, n| maps.pool_ranges(at, n));
            if back != 0 && !self.pools.is_empty() {
                self.summary.own_follows += 1;
                self.follow(self.frame, Some(&[]));
            }
        }
        match r {
            Record::Follow { frame, counted, first_bound, generation, mapped, pools } => {
                self.frame = *frame;
                self.pools = pools.iter().map(PoolNow::of).collect();
                if self.policy.textures {
                    self.pools.iter_mut().for_each(|p| p.textures.clear());
                }
                (self.counted, self.first_bound, self.generation) = (*counted, *first_bound, *generation);
                self.follow(*frame, mapped.as_deref());
            }
            Record::FollowSame { frame, first_bound } => {
                self.frame = *frame;
                self.first_bound = *first_bound;
                if !self.pools.is_empty() {
                    self.follow(*frame, Some(&[]));
                }
            }
            Record::Sweep { frame, marks } => self.sweep(*frame, marks),
            Record::Ask { frame, pool, at, size, root, .. } => self.ask(*frame, *pool as usize, *at, *size, *root),
            // The trace's runs and their pairs are its own policy's; the replay makes its own.
            Record::Buffer { kind: BufferKind::Run | BufferKind::Pair, .. } => {}
            Record::Buffer { frame, event, id, bytes, .. } => {
                self.frame = *frame;
                match event {
                    BufferEvent::Made => {
                        self.other.insert(*id, Buf { bytes: *bytes, used: false, named: false });
                    }
                    BufferEvent::FirstUsed => {
                        self.other.entry(*id).or_insert(Buf { bytes: *bytes, used: true, named: false }).used = true;
                    }
                    // Metal's allocation keeps it until Metal lets go: Freed when the trace has it.
                    BufferEvent::Released | BufferEvent::Freed => {
                        self.other.remove(id);
                    }
                }
            }
            Record::Frame { frame, sample } => {
                self.frame = *frame;
                self.wired_now = sample.wired_mib.or(self.wired_now);
                self.row(*sample);
            }
            // What the title maps does not depend on the policy; `same` and `titlemap` follow it.
            Record::Map { title_at, len, pool, offset, .. } if self.derived() => {
                self.maps.map(*title_at, *len, *pool, *offset);
                self.touched.push((*title_at, title_at + len));
            }
            Record::Unmap { title_at, len, .. } if self.derived() => {
                self.maps.cut(*title_at, title_at + len);
                self.touched.push((*title_at, title_at + len));
            }
            Record::View { frame, entry, title_at, len, .. } if self.policy.viewed.is_some() => {
                self.frame = *frame;
                if self.entries.insert(*entry, (*title_at, *len)) != Some((*title_at, *len)) {
                    self.views.add(*title_at, *len, true);
                }
            }
            // What the title maps and writes does not depend on the policy: `stale` reads them.
            Record::Map { .. } | Record::Unmap { .. } | Record::View { .. } | Record::Write { .. } => {}
        }
    }

    /// The runs are followed with the inputs of the last follow of the trace (`mapped`: the pool
    /// ranges a mapping changed over, for a follow of the trace), by `follow::follow_pools`, the code
    /// `NativeHost::follow_runs` runs.
    /// Whether mapping changes come from the trace's records (`same`, `titlemap`).
    fn derived(&self) -> bool {
        self.policy.same || self.policy.titlemap || self.policy.viewed.is_some()
    }

    /// The pool whose viewed pages count (`viewed_stream`); `None`: every pool's.
    fn viewed_pool(&self) -> Option<usize> {
        self.policy.viewed.filter(|&stream| stream).and(self.header.stream_pool.map(|s| s as usize))
    }

    fn follow(&mut self, frame: u64, mapped: Option<&[(u64, u64, u64)]>) {
        if self.policy.viewed.is_some() && self.views.due(&self.idle, frame) {
            // The host goes through its heaps in 64 frames (`viewed_pages::PASS`).
            if self.passed.is_none_or(|at| frame >= at + 64) {
                for &(at, len) in self.entries.values() {
                    self.views.add(at, len, false);
                }
                self.views.passed();
                self.passed = Some(frame);
            }
            let (maps, only) = (&self.maps, self.viewed_pool());
            self.views.refresh(&mut self.idle, frame, only, &|at, n| maps.pool_ranges(at, n));
        }
        if self.derived() {
            return self.follow_derived(frame);
        }
        let chunk = self.header.chunk.max(1);
        let ranges: Option<Vec<(usize, u64, u64)>> = mapped.map(|m| m.iter().map(|&(p, o, n)| (p as usize, o, n)).collect());
        let all = mapped.is_none();
        let stream = self.header.stream_pool.map(|s| s as usize);
        let went = {
            let pools = &self.pools;
            let texture = |pool: usize, page: u64| pools.iter().any(|p| p.id == pool && bit(&p.textures, page));
            let changed = |_| if all { None } else { Some((0..ranges.as_ref().map_or(0, Vec::len)).map(|i| (i, i + 1)).collect()) };
            let pool_ranges = |at: u64, _| ranges.as_ref().and_then(|r| r.get(at as usize)).copied().into_iter().collect();
            let inp = FollowInputs {
                frame,
                counted: self.counted,
                first_bound: self.first_bound,
                generation: self.generation,
                chunk,
                pools: pools
                    .iter()
                    .map(|p| PoolIn { id: p.id, base: p.base, len: p.len, reach: &p.reach, alive: p.alive.as_deref(), paged: p.paged })
                    .collect(),
                texture: &texture,
                changed: &changed,
                pool_ranges: &pool_ranges,
                over: &|_, _| Vec::new(),
                wired_over: self.policy.wired.is_some_and(|ceiling| self.wired_now.is_some_and(|w| u64::from(w) > ceiling)),
            };
            let opts = FollowOpts { stream_only: self.policy.stream_only, stream, keep_runs: self.policy.keep_runs, recut: false, longest_cap: self.policy.longest };
            follow_pools(&mut self.idle, &mut self.runs, &inp, &opts)
        };
        self.after_follow(frame, went);
    }

    /// What follows a follow: the runs that went, their buffers, the violations that closed.
    fn after_follow(&mut self, frame: u64, went: Vec<(usize, usize, usize)>) {
        for (pool, from, n) in went {
            self.summary.dropped += 1;
            self.summary.dropped_bytes += n as u64;
            if let Some((_, b)) = self.bufs.remove(&(pool, from as u64)) {
                self.gone.push((frame, pool, b));
            }
        }
        self.stamp = self.idle.stamp();
        self.sync_bufs();
        // Pages a run holds again are no longer violated.
        let runs = &self.runs;
        let mut closed = Vec::new();
        self.open.retain(|&(pool, page), since| {
            let held = runs.find(pool, page * PAGE).is_some();
            if held {
                closed.push(frame.saturating_sub(*since));
            }
            !held
        });
        self.closed_frames.extend(closed);
        if let Some(after) = self.policy.release_after {
            self.gone.retain(|&(went, _, _)| frame.saturating_sub(went) < after);
        }
        if self.policy.release_unnamed {
            self.gone.retain(|&(went, _, b)| b.named || frame.saturating_sub(went) < UNNAMED_GOES_AFTER);
        }
    }

    /// [`Self::follow`] with the mapping changes the trace's records made since the last follow
    /// whose generation moved: title ranges (merged, as the host's change log gives them), the pool
    /// ranges under one, and the mappings over one.
    fn follow_derived(&mut self, frame: u64) {
        let moved = self.followed_generation.replace(self.generation) != Some(self.generation);
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        if moved {
            let mut t = std::mem::take(&mut self.touched);
            t.sort_unstable();
            for (a, b) in t {
                match ranges.last_mut() {
                    Some(last) if a as usize <= last.1 => last.1 = last.1.max(b as usize),
                    _ => ranges.push((a as usize, b as usize)),
                }
            }
        }
        let chunk = self.header.chunk.max(1);
        let stream = self.header.stream_pool.map(|s| s as usize);
        let went = {
            let pools = &self.pools;
            let maps = &self.maps;
            let texture = |pool: usize, page: u64| pools.iter().any(|p| p.id == pool && bit(&p.textures, page));
            let changed = |_| Some(ranges.clone());
            let pool_ranges = |at: u64, len: u64| maps.pool_ranges(at, len);
            let over = |start: u64, end: u64| {
                maps.pieces(start, end)
                    .into_iter()
                    .filter_map(|(s, e, pool, off)| Some((s as usize, (e - s) as usize, pool? as usize, off as usize)))
                    .collect()
            };
            let inp = FollowInputs {
                frame,
                counted: self.counted,
                first_bound: self.first_bound,
                generation: self.generation,
                chunk,
                pools: pools
                    .iter()
                    .map(|p| PoolIn { id: p.id, base: p.base, len: p.len, reach: &p.reach, alive: p.alive.as_deref(), paged: p.paged })
                    .collect(),
                texture: &texture,
                changed: &changed,
                pool_ranges: &pool_ranges,
                over: &over,
                wired_over: self.policy.wired.is_some_and(|ceiling| self.wired_now.is_some_and(|w| u64::from(w) > ceiling)),
            };
            let opts = FollowOpts { stream_only: self.policy.stream_only, stream, keep_runs: self.policy.keep_runs, recut: false, longest_cap: self.policy.longest };
            follow_pools(&mut self.idle, &mut self.runs, &inp, &opts)
        };
        self.summary.derived_ranges += ranges.len() as u64;
        self.summary.same_remaps = self.idle.remaps_kept();
        self.after_follow(frame, went);
    }

    /// The run buffers follow the runs there are now.
    fn sync_bufs(&mut self) {
        let mut now: HashMap<(usize, u64), u64> = HashMap::new();
        for p in &self.pools {
            let pages = p.len.div_ceil(PAGE);
            let mut page = 0;
            while page < pages {
                match self.runs.find(p.id, page * PAGE) {
                    Some((from, n)) => {
                        now.insert((p.id, from), n);
                        page = (from + n).div_ceil(PAGE).max(page + 1);
                    }
                    None => page += 1,
                }
            }
        }
        // A run that changed under the same start is a new buffer; the old one is gone.
        let frame = self.frame;
        let gone: Vec<(usize, u64)> = self.bufs.iter().filter(|(k, (n, _))| now.get(k) != Some(n)).map(|(k, _)| *k).collect();
        for k in gone {
            if let Some((_, b)) = self.bufs.remove(&k) {
                self.gone.push((frame, k.0, b));
            }
        }
        for (k, n) in now {
            self.bufs.entry(k).or_insert_with(|| {
                self.summary.made += 1;
                (n, Buf { bytes: n, used: false, named: false })
            });
        }
    }

    fn use_page(&mut self, pool: usize, at: u64) {
        if let Some((from, _)) = self.runs.find(pool, at)
            && let Some((_, b)) = self.bufs.get_mut(&(pool, from))
        {
            b.used = true;
        }
    }

    fn sweep(&mut self, frame: u64, marks: &[Mark]) {
        self.swept = true;
        self.frame = frame;
        let chunk = self.header.chunk.max(1);
        for m in marks {
            let (pool, page) = (m.pool as usize, u64::from(m.page));
            let at = page * PAGE;
            let held = self.runs.find(pool, at).is_some();
            let reachable = self.pools.iter().any(|p| p.id == pool && p.shown(chunk, page));
            if !m.held && reachable {
                self.summary.capture_misses += 1;
                self.summary.first_capture_miss.get_or_insert(frame);
            }
            if held {
                self.use_page(pool, at);
            } else if reachable {
                self.summary.touches += 1;
                self.summary.first_violation.get_or_insert(frame);
                self.summary.lost_writes += u64::from(m.wrote);
                // The lookup happened since the sweep before last (work in flight at a sweep marks
                // for the next): zeros were read from up to then.
                self.open.entry((pool, page)).or_insert(frame.saturating_sub(2 * u64::from(self.header.sweep_frames)));
                self.ever.insert((pool, page));
            }
            self.idle.marked(pool, at, held, frame);
        }
        self.idle.swept(frame);
        if self.idle.stamp() != self.stamp && !self.pools.is_empty() {
            self.summary.own_follows += 1;
            self.follow(frame, Some(&[]));
        }
    }

    /// A command named `[at, at + size)` of pool `pool`, as `NativeHost::run_for` resolves it: the
    /// run that holds it, or one made for it ([`Regions::hold`]); for a root view (`root`, `size` its
    /// need) [`Regions::reach`], whose run may end before the need where the pool's runs stop: the
    /// view then reads zeros past it ([`Summary::short_roots`]).
    fn ask(&mut self, frame: u64, pool: usize, at: u64, size: u64, root: bool) {
        self.frame = frame;
        let Some(len) = self.pools.iter().find(|p| p.id == pool).map(|p| p.len) else { return };
        if self.runs.held(pool, at, size).is_none() {
            // A range that starts in one of the pool's runs and goes past its end: run_for makes a
            // run of its own over those pages (a second buffer over them).
            if self.runs.find(pool, at).is_some() {
                self.summary.straddles += 1;
                self.summary.first_straddle.get_or_insert(frame);
                *self.summary.straddles_by_frame.entry(frame / 200 * 200).or_default() += 1;
            }
            if root {
                let (from, n) = self.runs.reach(pool, len, at, size, frame);
                let wanted = at.saturating_add(size.clamp(1, super::regions::REACH)).min(len.max(at + 1));
                if from + n < wanted {
                    self.summary.short_roots += 1;
                    self.summary.short_root_bytes += wanted - (from + n);
                    self.summary.first_short_root.get_or_insert(frame);
                }
            } else {
                self.runs.hold(pool, len, at, size, frame);
            }
            // A single command can add only one main run, at the page
            // containing its start. Other ranges made by hold/reach are extra
            // runs and counted separately in row(). Only a follow can remove
            // main runs, so avoid searching all pools again for every command.
            // Keep full reconciliation for a request outside the pool.
            let page = at / PAGE * PAGE;
            if at >= len || size == 0 {
                self.sync_bufs();
            } else if let Some((from, n)) = self.runs.find(pool, page) {
                match self.bufs.entry((pool, from)) {
                    std::collections::hash_map::Entry::Occupied(entry) => {
                        if entry.get().0 != n {
                            self.sync_bufs();
                        }
                    }
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        self.summary.made += 1;
                        entry.insert((n, Buf { bytes: n, used: false, named: false }));
                    }
                }
            }
        }
        self.idle.asked(pool, at, frame);
        self.use_page(pool, at);
        if let Some((from, _)) = self.runs.find(pool, at)
            && let Some((_, b)) = self.bufs.get_mut(&(pool, from))
        {
            b.named = true;
        }
    }

    fn row(&mut self, sample: Sample) {
        let mib = |b: u64| b / MIB;
        let census = self.runs.census();
        let stream = self.header.stream_pool.map(|s| s as usize);
        let runs = self.bufs.iter().map(|(k, (_, b))| (Some(k.0), *b));
        let gone = self.gone.iter().map(|&(_, pool, b)| (Some(pool), b));
        let all = runs.chain(gone).chain(self.other.values().map(|&b| (None, b)));
        // Runs made for commands' ranges over the pool's own (`Regions`'s extra runs) are buffers too.
        let (mut ws, mut stream_ws, mut used) = (census.extra_bytes, 0, census.extra_bytes);
        for (pool, b) in all {
            ws += b.bytes;
            if b.used {
                used += b.bytes;
            }
            if pool.is_some() && pool == stream {
                stream_ws += b.bytes;
            }
        }
        if let (Some(c), Some(sp)) = (sample.texture_copies_mib, sample.spans_mib) {
            self.copies_spans = (u64::from(c) + u64::from(sp)) * MIB;
        }
        let s = &mut self.summary;
        s.trace_released_mib = sample.released_mib.or(s.trace_released_mib);
        s.trace_view_kept_mib = sample.view_kept_mib.or(s.trace_view_kept_mib);
        let row = Row {
            frame: self.frame,
            runs: census.runs,
            runs_mib: mib(census.bytes),
            working_set_mib: mib(ws),
            used_mib: mib(used),
            wired_mib: WIRED_BASE_MIB + mib(if self.swept { ws } else { used } + self.copies_spans),
            stream_mib: mib(stream_ws),
            measured_mib: sample.wired_mib,
            sample,
            violated: self.open.len() as u64,
        };
        let s = &mut self.summary;
        s.peak_runs_mib = s.peak_runs_mib.max(row.runs_mib);
        s.peak_working_set_mib = s.peak_working_set_mib.max(row.working_set_mib);
        if row.wired_mib > s.peak_wired_mib {
            s.peak_wired_mib = row.wired_mib;
            s.stream_at_peak_mib = row.stream_mib;
        }
        s.end_runs_mib = row.runs_mib;
        self.rows.push(row);
    }

    pub fn finish(mut self) -> (Summary, Vec<Row>) {
        self.row(Sample::default());
        let frame = self.frame;
        let mut all = std::mem::take(&mut self.closed_frames);
        all.extend(self.open.values().map(|&since| frame.saturating_sub(since)));
        let s = &mut self.summary;
        s.pages = self.ever.len() as u64;
        let stream = self.header.stream_pool.map(|p| p as usize);
        s.stream_pages = self.ever.iter().filter(|(pool, _)| Some(*pool) == stream).count() as u64;
        s.dropped_mib = s.dropped_bytes / MIB;
        s.longest_frames = all.iter().copied().max().unwrap_or(0);
        s.mean_frames = if all.is_empty() { 0 } else { all.iter().sum::<u64>() / all.len() as u64 };
        s.zeros = self.idle.zeros(stream);
        (self.summary, self.rows)
    }
}

/// Replays a whole trace under a policy.
pub(crate) fn replay(header: &Header, records: &[Record], policy: Policy) -> (Summary, Vec<Row>) {
    let mut r = Replay::new(header.clone(), policy);
    for rec in records {
        r.record(rec);
    }
    r.finish()
}

/// A line per policy.
pub(crate) fn table(header: &Header, records: &[Record], policies: &[Policy], rows: bool) -> String {
    use std::fmt::Write;
    let mut out = String::from(
        "policy               peak runs MiB  peak working set MiB  peak wired est MiB  end runs MiB  touches  lost writes  pages  longest/mean frames  dropped (MiB)  made  own follows  trace's misses (first)  stream at peak wired MiB  violated pages stream/other (first)  trace's released/kept by views MiB  short root views (MiB short, first)  ranges past a run's end (first)\n",
    );
    for p in policies {
        let (s, rs) = replay(header, records, p.clone());
        let _ = writeln!(
            out,
            "{:20} {:>13}  {:>20}  {:>18}  {:>12}  {:>7}  {:>11}  {:>5}  {:>9}/{:<9}  {:>6} ({:>5})  {:>5}  {:>11}  {} ({})  {}  {}/{} ({})  {}/{}  {} ({}, {})  {} ({})",
            p.name, s.peak_runs_mib, s.peak_working_set_mib, s.peak_wired_mib, s.end_runs_mib, s.touches, s.lost_writes, s.pages,
            s.longest_frames, s.mean_frames, s.dropped, s.dropped_mib, s.made, s.own_follows,
            s.capture_misses, s.first_capture_miss.map_or("-".to_string(), |f| f.to_string()),
            s.stream_at_peak_mib,
            s.stream_pages,
            s.pages - s.stream_pages,
            s.first_violation.map_or("-".to_string(), |f| f.to_string()),
            s.trace_released_mib.map_or("-".to_string(), |v| v.to_string()),
            s.trace_view_kept_mib.map_or("-".to_string(), |v| v.to_string()),
            s.short_roots,
            s.short_root_bytes / MIB,
            s.first_short_root.map_or("-".to_string(), |f| f.to_string()),
            s.straddles,
            s.first_straddle.map_or("-".to_string(), |f| f.to_string())
        );
        if p.same || p.titlemap {
            let _ = writeln!(out, "  mapping changes from the trace's records: {} title ranges, {} remapped as they were", s.derived_ranges, s.same_remaps);
        }
        if rows {
            let _ = writeln!(out, "  ranges past a run's end by 200 frames: {:?}", s.straddles_by_frame);
            let _ = writeln!(out, "  the policy's own line would say: {}", s.zeros);
        }
        if rows {
            for r in rs {
                let _ = writeln!(
                    out,
                    "  frame {:>6} runs {:>5} ({:>5} MiB) working set {:>5} MiB used {:>5} MiB wired est {:>5} MiB measured {:>5} violated {}",
                    r.frame, r.runs, r.runs_mib, r.working_set_mib, r.used_mib, r.wired_mib,
                    r.measured_mib.map_or("-".to_string(), |m| m.to_string()), r.violated
                );
            }
        }
    }
    out
}

/// The wired memory the trace's own run measured, fitted on what it held: at each [`Record::Frame`]
/// with wired, `live` is the bytes of the buffers over pool memory made and not yet released
/// (every kind, as the trace has them; Metal's allocation counts every live buffer, used or not),
/// with the sample's other terms; and how much of `live` lies over pages another live buffer also
/// covers (`pool_trace::id_place`). A least-squares fit of wired on `live` alone, and on `live` with
/// each other term the trace has, with the residuals.
pub(crate) fn calibrate(records: &[Record]) -> String {
    use std::fmt::Write;
    // Made and not released by the host, and made and not freed by Metal (once the trace has Freed).
    let mut live: HashMap<u64, u64> = HashMap::new();
    let mut metal: HashMap<u64, u64> = HashMap::new();
    let freed = records.iter().any(|r| matches!(r, Record::Buffer { event: BufferEvent::Freed, .. }));
    // (wired, live, spans, texture copies, warm waiting): `live` is Metal's when the trace has Freed.

    let mut rows: Vec<[Option<f64>; 5]> = Vec::new();
    let mut lines = String::new();
    // Ids carry where a buffer lies only from the recorder of 422539f6 on; before, they count up
    // from 1 and say nothing of it.
    let placed = records.iter().any(|r| matches!(r, Record::Buffer { id, .. } if *id >> 32 != 0));
    // The samples fitted stop where wired falls more than 1 GiB below its peak so far: a memory
    // warning, the system taking memory back, the end.
    let (mut peak, mut collapsed) = (0u32, None);
    for r in records {
        match r {
            Record::Buffer { event: BufferEvent::Made, id, bytes, .. } => {
                live.insert(*id, *bytes);
                metal.insert(*id, *bytes);
            }
            Record::Buffer { event: BufferEvent::Released, id, .. } => {
                live.remove(id);
            }
            Record::Buffer { event: BufferEvent::Freed, id, .. } => {
                metal.remove(id);
            }
            Record::Frame { frame, sample } if sample.wired_mib.is_some() => {
                let wired = sample.wired_mib.unwrap_or(0);
                peak = peak.max(wired);
                if collapsed.is_none() && wired + 1024 < peak {
                    collapsed = Some(*frame);
                }
                let host: u64 = live.values().sum();
                let held: u64 = metal.values().sum();
                let (all, buffers) = if freed { (held, &metal) } else { (host, &live) };
                // Distinct pages under the live buffers, by pool.
                let mut spans: HashMap<u64, Vec<(u64, u64)>> = HashMap::new();
                for (&id, &bytes) in buffers {
                    let (pool, page) = id_place(id);
                    spans.entry(pool).or_default().push((page, page + bytes.div_ceil(PAGE)));
                }
                let mut distinct = 0;
                for v in spans.values_mut() {
                    v.sort_unstable();
                    let mut end = 0;
                    for &(a, b) in v.iter() {
                        if b > end {
                            distinct += b - a.max(end);
                            end = b;
                        }
                    }
                }
                let distinct = distinct * PAGE;
                let f = |v: Option<u32>| v.map(f64::from);
                if collapsed.is_none() {
                    rows.push([f(sample.wired_mib), Some((all / MIB) as f64), f(sample.spans_mib), f(sample.texture_copies_mib), f(sample.warm_waiting)]);
                }
                let o = |v: Option<u32>| v.map_or("    -".to_string(), |v| format!("{v:5}"));
                let place = if placed {
                    format!("over distinct pages {:5} (overlap {:5})", distinct / MIB, all.saturating_sub(distinct) / MIB)
                } else {
                    "(ids without places: no overlap)".to_string()
                };
                let _ = writeln!(
                    lines,
                    "  frame {frame:6}: wired {} metal {} live {:5}{} {place} copies {} spans {} warm waiting {} released {} kept by views {}{}",
                    o(sample.wired_mib),
                    o(sample.metal_allocated_mib),
                    all / MIB,
                    if freed { format!(" (host holds {:5}, released not freed {:5})", host / MIB, held.saturating_sub(host) / MIB) } else { String::new() },
                    o(sample.texture_copies_mib),
                    o(sample.spans_mib),
                    o(sample.warm_waiting),
                    o(sample.released_mib),
                    o(sample.view_kept_mib),
                    if collapsed.is_some() { "  (after the collapse: not fitted)" } else { "" }
                );
            }
            _ => {}
        }
    }
    let names = ["live", "spans", "texture copies", "warm waiting"];
    let mut out = format!("calibration: {} samples with wired fitted\n{lines}", rows.len());
    let base: Vec<f64> = rows.iter().filter_map(|r| Some(r[0]? - r[1]? - r[2].unwrap_or(0.0) - r[3].unwrap_or(0.0))).collect();
    if !base.is_empty() {
        let mean = base.iter().sum::<f64>() / base.len() as f64;
        let sd = (base.iter().map(|b| (b - mean).powi(2)).sum::<f64>() / base.len() as f64).sqrt();
        let _ = writeln!(out, "  wired - (live + copies + spans): mean {mean:.0} MiB, sd {sd:.0} (the replay's base is {WIRED_BASE_MIB})");
    }
    // Terms the trace has in every row and that change.
    let have: Vec<usize> = (1..5)
        .filter(|&c| {
            let v: Vec<f64> = rows.iter().filter_map(|r| r[c]).collect();
            v.len() == rows.len() && v.iter().any(|&x| (x - v[0]).abs() > 0.5)
        })
        .collect();
    for cols in [vec![1], have.clone()] {
        if cols.is_empty() || !cols.contains(&1) || rows.len() <= cols.len() + 1 {
            continue;
        }
        let xs: Vec<Vec<f64>> = rows.iter().map(|r| std::iter::once(1.0).chain(cols.iter().map(|&c| r[c].unwrap_or(0.0))).collect()).collect();
        let ys: Vec<f64> = rows.iter().map(|r| r[0].unwrap_or(0.0)).collect();
        let Some(coef) = least_squares(&xs, &ys) else { continue };
        let res: Vec<f64> = xs.iter().zip(&ys).map(|(x, y)| y - x.iter().zip(&coef).map(|(a, b)| a * b).sum::<f64>()).collect();
        let sd = (res.iter().map(|e| e * e).sum::<f64>() / res.len() as f64).sqrt();
        let worst = res.iter().fold(0.0f64, |m, e| m.max(e.abs()));
        let terms: Vec<String> = cols.iter().zip(&coef[1..]).map(|(&c, b)| format!("{b:.3} * {}", names[c - 1])).collect();
        let _ = writeln!(out, "  wired = {:.0} + {}; residual sd {sd:.0} MiB, worst {worst:.0}", coef[0], terms.join(" + "));
    }
    out
}

/// The title's mappings over pool memory, as the trace's [`Record::Map`] and [`Record::Unmap`] say:
/// by title address, `(end, pool, offset in it)` (`pool` None: not over a pool).
#[derive(Default)]
struct TitleMap(BTreeMap<u64, (u64, Option<u64>, u64)>);

impl TitleMap {
    /// Drops what lies in `[at, end)`, keeping the parts of mappings outside it.
    fn cut(&mut self, at: u64, end: u64) {
        let over: Vec<u64> = self.0.range(..end).filter(|(_, (e, _, _))| *e > at).map(|(&s, _)| s).collect();
        for s in over {
            let (e, pool, off) = self.0.remove(&s).unwrap();
            if s < at {
                self.0.insert(s, (at, pool, off));
            }
            if e > end {
                self.0.insert(end, (e, pool, off + (end - s)));
            }
        }
    }

    fn map(&mut self, at: u64, len: u64, pool: Option<u64>, offset: u64) {
        self.cut(at, at + len);
        self.0.insert(at, (at + len, pool, offset));
    }

    /// The mappings that meet `[at, end)`, whole, in address order: `(start, end, pool, offset)`.
    fn pieces(&self, at: u64, end: u64) -> Vec<(u64, u64, Option<u64>, u64)> {
        let first = self.0.range(..at).next_back().filter(|(_, (e, _, _))| *e > at).map(|(&s, _)| s);
        first
            .into_iter()
            .chain(self.0.range(at..end).map(|(&s, _)| s))
            .map(|s| {
                let (e, pool, off) = self.0[&s];
                (s, e, pool, off)
            })
            .collect()
    }

    /// The pool ranges `(pool, offset, length)` under `[at, at + len)`, as `PoolTable::pool_ranges`.
    fn pool_ranges(&self, at: u64, len: u64) -> Vec<(usize, u64, u64)> {
        self.pieces(at, at + len)
            .into_iter()
            .filter_map(|(s, e, pool, off)| {
                let (lo, hi) = (s.max(at), e.min(at + len));
                Some((pool? as usize, off + (lo - s), hi - lo))
            })
            .collect()
    }

    /// The pool and offset title address `at` lies over now; `None`: not mapped.
    fn resolve(&self, at: u64) -> Option<(Option<u64>, u64)> {
        let (&s, &(e, pool, off)) = self.0.range(..=at).next_back()?;
        (at < e).then_some((pool, off + (at - s)))
    }

    /// Whether `[at, at + len)` still lies over `[offset, offset + len)` of `pool`; else what its
    /// first byte that does not lies over now.
    fn check(&self, at: u64, len: u64, pool: u64, offset: u64) -> Result<(), String> {
        let mut t = at;
        let end = at + len.max(1);
        while t < end {
            let want = offset + (t - at);
            match self.0.range(..=t).next_back().filter(|(_, (e, _, _))| t < *e) {
                None => return Err(format!("{t:#x} is not mapped")),
                Some((&s, &(e, p, off))) => {
                    let now = off + (t - s);
                    if p != Some(pool) || now != want {
                        return Err(match p {
                            Some(p) => format!("{t:#x} lies over pool {p} {now:#x}, not pool {pool} {want:#x}"),
                            None => format!("{t:#x} lies over no pool now"),
                        });
                    }
                    t = e;
                }
            }
        }
        Ok(())
    }
}

/// The pool table's signatures (`PoolTable::signature`) under `BAREMETAL_POOL_MAP_SIGNATURE=
/// range-verify` over the trace's mappings: each view's range (16 KiB pages, as the host's wraps)
/// is asked when the trace shows it, and at each frame's end the views over the ranges that frame
/// changed (as `follow_title_pages` asks) and, in turn, up to `per_frame` of the others; every
/// signature the change log keeps is walked again. Returns the line and the misses (a kept
/// signature whose range maps other pages now: must be 0). Tests only: `tools/pool-replay`
/// compiles this file without `memory.rs`.
#[cfg(test)]
pub(crate) fn signatures(records: &[Record], per_frame: usize) -> (String, u64) {
    use super::memory::{Cursor, PoolInfo, PoolObserver, PoolTable, SignatureCache, range_verify_counts};
    const PAGE: u64 = 1 << 14;
    let t = PoolTable::default();
    t.set_signature_cache(SignatureCache::RangeVerify);
    let pool = |id: u64| PoolInfo { id: id as usize, base: 0, len: usize::MAX >> 1, memory_entry: None };
    let range = |at: u64, len: u64| (at & !(PAGE - 1), (at + len).next_multiple_of(PAGE));
    let (kept0, missed0, cuts0) = range_verify_counts();
    let mut views: HashMap<u64, (u64, u64)> = HashMap::new();
    let mut order: Vec<u64> = Vec::new();
    let (mut turn, mut asked, mut frames, mut changes) = (0usize, 0u64, 0u64, 0u64);
    let mut cursor: Cursor = t.cursor();
    let mut frame = None;
    let mut ask = |t: &PoolTable, (a, b): (u64, u64)| {
        let _ = t.signature(a, b - a);
        asked += 1;
    };
    for r in records {
        let f = match *r {
            Record::Map { frame, .. } | Record::Unmap { frame, .. } | Record::View { frame, .. } => frame,
            _ => continue,
        };
        if frame.is_some_and(|last| last != f) {
            frames += 1;
            let changed = t.changes(&mut cursor);
            for &(a, b) in views.values() {
                let met = changed.as_ref().is_none_or(|c| c.iter().any(|&(s, e)| (s as u64) < b && (e as u64) > a));
                if met {
                    ask(&t, (a, b));
                }
            }
            for _ in 0..per_frame.min(order.len()) {
                turn = (turn + 1) % order.len();
                if let Some(&v) = views.get(&order[turn]) {
                    ask(&t, v);
                }
            }
        }
        frame = Some(f);
        match *r {
            Record::Map { title_at, len, pool: Some(p), offset, .. } => {
                t.mapped(title_at as usize, len as usize, &pool(p), offset as usize);
                changes += 1;
            }
            Record::Map { title_at, len, pool: None, .. } | Record::Unmap { title_at, len, .. } => {
                t.unmapped(title_at as usize, len as usize);
                changes += 1;
            }
            Record::View { entry, title_at, len, .. } if title_at != 0 && len != 0 => {
                let v = range(title_at, len);
                if views.insert(entry, v).is_none() {
                    order.push(entry);
                }
                ask(&t, v);
            }
            _ => {}
        }
    }
    let (kept, missed, cuts) = range_verify_counts();
    let (kept, missed, cuts) = (kept - kept0, missed - missed0, cuts - cuts0);
    let line = format!(
        "signatures under range-verify: {frames} frames, {changes} mapping changes, {} views, {asked} asked; {kept} kept by the change log and walked again: {missed} said other pages (misses), {cuts} other cuts only",
        views.len()
    );
    (line, missed)
}

/// Writes into memory the title has since reused, from a trace's version-5 records (`--stale`):
/// a [`Record::Write`] or a command's range ([`Record::Ask`] with its title address) whose title
/// address does not lie over the pool range it went to, when it was made (the title unmapped it or
/// mapped it over other memory); and a writable view ([`Record::View`]) whose title range a mapping
/// change moved off its pool range while the entry still had it (until the entry's next view). The
/// first of each kind is named, with the frame. It does not depend on the pool runs' policy.
pub(crate) fn stale(records: &[Record]) -> String {
    use std::fmt::Write;
    let mut map = TitleMap::default();
    // Writable views by entry: (title address, pool, offset, length, the frame it became stale).
    let mut views: HashMap<u64, (u64, u64, u64, u64, Option<u64>)> = HashMap::new();
    // Version 6: the buffer each entry's view is over, and the entries over each buffer.
    let mut entry_buffer: HashMap<u64, u64> = HashMap::new();
    let mut buffer_entries: HashMap<u64, HashSet<u64>> = HashMap::new();
    let (mut freed_named, mut first_freed_named) = (0u64, None);
    let (mut maps, mut writes, mut asks, mut view_count, mut unplaced, mut span_views) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    let mut stale_writes: HashMap<&'static str, u64> = HashMap::new();
    let (mut stale_asks, mut stale_views) = (0u64, 0u64);
    let (mut first_write, mut first_ask, mut first_view) = (None, None, None);
    let source = |s: WriteSource| match s {
        WriteSource::CopyBack => "texture copy back",
        WriteSource::Fill => "fill",
        WriteSource::Gpu => "GPU store",
        WriteSource::Other => "other",
    };
    for r in records {
        match *r {
            Record::Map { frame, title_at, len, .. } | Record::Unmap { frame, title_at, len } => {
                maps += 1;
                match *r {
                    Record::Map { pool, offset, .. } => map.map(title_at, len, pool, offset),
                    _ => map.cut(title_at, title_at + len),
                }
                // Writable views over the range changed lose their pool range.
                for (entry, v) in views.iter_mut() {
                    if v.4.is_none()
                        && v.0 < title_at + len
                        && title_at < v.0 + v.3.max(1)
                        && let Err(why) = map.check(v.0, v.3, v.1, v.2)
                    {
                        v.4 = Some(frame);
                        stale_views += 1;
                        first_view.get_or_insert_with(|| {
                            format!("frame {frame}: entry {entry}'s writable view of title {:#x}+{:#x} (pool {} {:#x}): {why}", v.0, v.3, v.1, v.2)
                        });
                    }
                }
            }
            // A view over a span (pool u64::MAX: its title range crosses mappings; the host follows spans
            // itself): counted, its title range not checked.
            Record::View { pool: u64::MAX, entry, buffer, .. } => {
                view_count += 1;
                span_views += 1;
                views.remove(&entry);
                name_buffer(&mut entry_buffer, &mut buffer_entries, entry, buffer);
            }
            Record::View { frame: _, entry, title_at, pool, offset, len, writable, buffer, .. } => {
                view_count += 1;
                name_buffer(&mut entry_buffer, &mut buffer_entries, entry, buffer);
                if writable {
                    views.insert(entry, (title_at, pool, offset, len, None));
                } else {
                    views.remove(&entry);
                }
            }
            // Metal let go of a buffer: an entry whose latest view is over it names freed memory, and
            // work that reads the entry after this faults on the GPU.
            Record::Buffer { frame, event: BufferEvent::Freed, id, .. } => {
                if let Some(entries) = buffer_entries.remove(&id) {
                    freed_named += entries.len() as u64;
                    first_freed_named.get_or_insert_with(|| {
                        let mut e: Vec<_> = entries.iter().copied().collect();
                        e.sort_unstable();
                        format!("frame {frame}: buffer {id:#x} freed while {} entries' views were over it (first {:#x})", e.len(), e[0])
                    });
                    for e in entries {
                        entry_buffer.remove(&e);
                    }
                }
            }
            // A write whose title address the recorder did not know (u64::MAX): counted, not checked.
            Record::Write { title_at: u64::MAX, .. } => unplaced += 1,
            Record::Write { frame, title_at, len, pool, offset, source: src } => {
                writes += 1;
                if let Err(why) = map.check(title_at, len, pool, offset) {
                    *stale_writes.entry(source(src)).or_default() += 1;
                    first_write.get_or_insert_with(|| {
                        format!("frame {frame}: a {} of title {title_at:#x}+{len:#x} through pool {pool} {offset:#x}: {why}", source(src))
                    });
                }
            }
            Record::Ask { frame, pool, at, size, title_at: Some(t), .. } => {
                asks += 1;
                if let Err(why) = map.check(t, size, pool, at) {
                    stale_asks += 1;
                    first_ask.get_or_insert_with(|| format!("frame {frame}: a command's range of title {t:#x}+{size:#x} (pool {pool} {at:#x}): {why}"));
                }
            }
            _ => {}
        }
    }
    let mut out = format!(
        "stale writes: {maps} mapping changes, {writes} writes ({unplaced} more with no title address), {asks} command ranges with a title address, {view_count} views ({span_views} over spans)\n"
    );
    let mut by: Vec<_> = stale_writes.iter().collect();
    by.sort();
    let total: u64 = stale_writes.values().sum();
    let _ = writeln!(out, "  writes into memory the title had moved: {total} {by:?}");
    let _ = writeln!(out, "  command ranges over memory the title had moved: {stale_asks}");
    let _ = writeln!(out, "  writable views whose title range moved while held: {stale_views}");
    let _ = writeln!(out, "  entries whose view was over a buffer when Metal freed it (version 6): {freed_named}");
    for (what, first) in [("write", first_write), ("command range", first_ask), ("view", first_view), ("freed buffer still named", first_freed_named)] {
        if let Some(f) = first {
            let _ = writeln!(out, "  first stale {what}: {f}");
        }
    }
    out
}

/// Entry `entry`'s view is now over `buffer` (version 6; `None`: none, or the null view).
fn name_buffer(entry_buffer: &mut HashMap<u64, u64>, buffer_entries: &mut HashMap<u64, HashSet<u64>>, entry: u64, buffer: Option<u64>) {
    if let Some(old) = entry_buffer.remove(&entry)
        && let Some(set) = buffer_entries.get_mut(&old)
    {
        set.remove(&entry);
        if set.is_empty() {
            buffer_entries.remove(&old);
        }
    }
    if let Some(b) = buffer {
        entry_buffer.insert(entry, b);
        buffer_entries.entry(b).or_default().insert(entry);
    }
}

/// Page ranges `[from, to)` by pool, made disjoint and sorted.
#[derive(Default)]
struct Pages(HashMap<u64, Vec<(u64, u64)>>);

impl Pages {
    fn add(&mut self, pool: u64, at: u64, bytes: u64) {
        self.0.entry(pool).or_default().push((at / PAGE, (at + bytes.max(1)).div_ceil(PAGE)));
    }

    fn of_buffer(&mut self, id: u64, bytes: u64) {
        let (pool, page) = id_place(id);
        self.add(pool, page * PAGE, bytes);
    }

    fn merged(mut self) -> Pages {
        for v in self.0.values_mut() {
            v.sort_unstable();
            let mut out: Vec<(u64, u64)> = Vec::with_capacity(v.len());
            for &(a, b) in v.iter() {
                match out.last_mut() {
                    Some(last) if a <= last.1 => last.1 = last.1.max(b),
                    _ => out.push((a, b)),
                }
            }
            *v = out;
        }
        self
    }

    /// Bytes of a merged set.
    fn bytes(&self) -> u64 {
        self.0.values().flatten().map(|&(a, b)| b - a).sum::<u64>() * PAGE
    }

    /// Bytes of this merged set that `other` (merged) does not cover; with `block` > 1, each piece
    /// left is first widened to whole blocks of that many pages (a run made for it), still less
    /// what `other` covers.
    fn bytes_outside(&self, other: &Pages, block: u64) -> u64 {
        let mut left = Pages::default();
        for (pool, mine) in &self.0 {
            let theirs = other.0.get(pool).map_or(&[][..], Vec::as_slice);
            let mut i = 0;
            for &(a, b) in mine {
                let mut at = a;
                while i < theirs.len() && theirs[i].1 <= at {
                    i += 1;
                }
                let mut j = i;
                while at < b {
                    match theirs.get(j) {
                        Some(&(ta, tb)) if ta < b => {
                            if ta > at {
                                left.0.entry(*pool).or_default().push((at, ta));
                            }
                            at = at.max(tb);
                            j += 1;
                        }
                        _ => {
                            left.0.entry(*pool).or_default().push((at, b));
                            at = b;
                        }
                    }
                }
            }
        }
        if block <= 1 {
            return left.bytes();
        }
        // Widened pieces may meet one another and what `other` covers: merge, then take that off.
        for v in left.0.values_mut() {
            for p in v.iter_mut() {
                *p = (p.0 / block * block, p.1.div_ceil(block) * block);
            }
        }
        left.merged().bytes_outside(other, 1)
    }
}

/// One sample of [`views`], in bytes but the counts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ViewsRow {
    pub frame: u64,
    /// Heap entries whose latest view is over a buffer the trace has, over a span (its own buffer),
    /// and over none the trace knows.
    pub entries: u64,
    pub span_entries: u64,
    pub unplaced: u64,
    /// The distinct buffers those views name and their bytes, each whole: what a residency set over
    /// the heaps pins of pool memory, and what a pass that names its heaps names today. Of them, the
    /// ones the host has let go of, which only the views (and work in flight) keep.
    pub named: u64,
    pub named_bytes: u64,
    pub named_gone: u64,
    pub named_gone_bytes: u64,
    /// Of the gone ones' bytes, the pages no buffer the host holds covers.
    pub named_gone_alone: u64,
    /// The pages the views themselves lie on, and of them those under no buffer the host holds:
    /// what runs made for the views alone would have to cover; and that with each piece widened to
    /// whole blocks of [`VIEW_RUN`].
    pub view_pages: u64,
    pub view_pages_unheld: u64,
    pub view_runs_unheld: u64,
    /// Every buffer over pool memory Metal holds (made, not freed): how many and their bytes; the
    /// host's part; and the part let go of that no view names (work in flight, pairs).
    pub held: u64,
    pub held_bytes: u64,
    pub host_bytes: u64,
    pub gone_unnamed_bytes: u64,
    pub sample: Sample,
}

impl ViewsRow {
    /// What Metal would hold less with entries mirrored again off gone runs' buffers whenever no work
    /// is in flight: the gone buffers views name go, and runs are made for the views no live run
    /// covers, of their pages alone as `Regions::hold` makes them (capture 4, which mirrored so, had
    /// made 643 MiB of such runs by its end).
    pub fn rewrite_saves(&self) -> u64 {
        self.named_gone_bytes.saturating_sub(self.view_pages_unheld)
    }

    /// [`ViewsRow::rewrite_saves`] if those runs were whole blocks of [`VIEW_RUN`] (the pool's runs
    /// cut at the cap, should the follow make them): the least it saves.
    pub fn rewrite_saves_in_blocks(&self) -> u64 {
        self.named_gone_bytes.saturating_sub(self.view_runs_unheld)
    }

    /// What Metal would hold less had the idle policy kept the runs views name: no run is made a
    /// second time over their pages, so of the gone buffers views name only the pages no live buffer
    /// covers stay.
    pub fn keep_saves(&self) -> u64 {
        self.named_gone_bytes.saturating_sub(self.named_gone_alone)
    }
}

/// The pages of a block a run made for a view alone may be widened to (the phone's cap on a run: 4 MiB).
const VIEW_RUN: u64 = (4 << 20) / PAGE;

/// What live views name, per sample of the trace (`--views`): each heap entry's latest
/// [`Record::View`] says the buffer it is over (version 6; for older traces the newest buffer the
/// host held over the view's range then). A view ends when Metal frees its buffer: the title wrote
/// the entry over with something the trace does not record. Does not depend on the policy.
pub(crate) fn views(records: &[Record]) -> Vec<ViewsRow> {
    let has_ids = records.iter().any(|r| matches!(r, Record::View { buffer: Some(_), .. }));
    let has_freed = records.iter().any(|r| matches!(r, Record::Buffer { event: BufferEvent::Freed, .. }));
    // Buffers Metal holds: bytes, and whether the host let go.
    let mut bufs: HashMap<u64, (u64, bool)> = HashMap::new();
    // Entries: the buffer (None: a span, or none known), and the view's pool range.
    let mut entries: HashMap<u64, (Option<u64>, u64, u64, u64)> = HashMap::new();
    let mut names: HashMap<u64, HashSet<u64>> = HashMap::new();
    let mut rows = Vec::new();
    let unname = |names: &mut HashMap<u64, HashSet<u64>>, entry: u64, old: Option<u64>| {
        if let Some(old) = old
            && let Some(set) = names.get_mut(&old)
        {
            set.remove(&entry);
            if set.is_empty() {
                names.remove(&old);
            }
        }
    };
    for r in records {
        match *r {
            Record::Buffer { event: BufferEvent::Made, id, bytes, .. } => {
                bufs.insert(id, (bytes, false));
            }
            Record::Buffer { event: BufferEvent::Released, id, .. } => {
                if has_freed {
                    if let Some(b) = bufs.get_mut(&id) {
                        b.1 = true;
                    }
                } else {
                    bufs.remove(&id);
                }
            }
            Record::Buffer { event: BufferEvent::Freed, id, .. } => {
                bufs.remove(&id);
                for e in names.remove(&id).unwrap_or_default() {
                    entries.remove(&e);
                }
            }
            Record::View { entry, pool, offset, len, buffer, .. } => {
                let buffer = match buffer {
                    Some(b) => Some(b),
                    None if has_ids || pool == u64::MAX => None,
                    // The newest buffer the host holds that covers the view.
                    None => bufs
                        .iter()
                        .filter(|&(&id, &(bytes, gone))| {
                            let (p, page) = id_place(id);
                            !gone && p == pool & 0xFF && page * PAGE <= offset && offset + len <= page * PAGE + bytes
                        })
                        .map(|(&id, _)| id)
                        .max_by_key(|id| id & 0xFFFF_FFFF),
                };
                let old = entries.insert(entry, (buffer, pool, offset, len)).and_then(|o| o.0);
                unname(&mut names, entry, old);
                if let Some(b) = buffer {
                    names.entry(b).or_default().insert(entry);
                }
            }
            Record::Frame { frame, sample } if sample.wired_mib.is_some() || sample.metal_allocated_mib.is_some() => {
                let mut row = ViewsRow { frame, sample, ..ViewsRow::default() };
                let (mut host, mut gone_named, mut view) = (Pages::default(), Pages::default(), Pages::default());
                for (&id, &(bytes, gone)) in &bufs {
                    row.held += 1;
                    row.held_bytes += bytes;
                    let named = names.contains_key(&id);
                    if named {
                        row.named += 1;
                        row.named_bytes += bytes;
                    }
                    match (gone, named) {
                        (false, _) => {
                            row.host_bytes += bytes;
                            host.of_buffer(id, bytes);
                        }
                        (true, true) => {
                            row.named_gone += 1;
                            row.named_gone_bytes += bytes;
                            gone_named.of_buffer(id, bytes);
                        }
                        (true, false) => row.gone_unnamed_bytes += bytes,
                    }
                }
                for &(buffer, pool, offset, len) in entries.values() {
                    match buffer {
                        Some(b) if bufs.contains_key(&b) => {
                            row.entries += 1;
                            view.add(pool & 0xFF, offset, len);
                        }
                        _ if pool == u64::MAX => row.span_entries += 1,
                        _ => row.unplaced += 1,
                    }
                }
                let (host, gone_named, view) = (host.merged(), gone_named.merged(), view.merged());
                row.named_gone_alone = gone_named.bytes_outside(&host, 1);
                row.view_pages = view.bytes();
                row.view_pages_unheld = view.bytes_outside(&host, 1);
                row.view_runs_unheld = view.bytes_outside(&host, VIEW_RUN);
                rows.push(row);
            }
            _ => {}
        }
    }
    rows
}

/// [`views`] as text: a line per sample (every `every`th, and the last), and the peaks.
pub(crate) fn views_table(records: &[Record], every: usize) -> String {
    use std::fmt::Write;
    let rows = views(records);
    let mib = |b: u64| b / MIB;
    let o = |v: Option<u32>| v.map_or("-".to_string(), |v| v.to_string());
    let mut out = format!(
        "views: {} samples. Per sample: the entries with a view (over a span; over no buffer the trace knows), the buffers they name (each whole), of them the ones the host let go of (and the part of those no live buffer covers), the views' own pages (under no live buffer; in 4 MiB runs), what Metal holds over pool memory (the host's; let go and unnamed), and what Metal would hold less with entries mirrored off gone buffers when quiet (with runs of the views' pages; of 4 MiB blocks), or with named runs kept. MiB.\n",
        rows.len()
    );
    let line = |r: &ViewsRow| {
        format!(
            "  frame {:>6}: entries {:>6} (span {:>4}, none {:>5}) name {:>5} buffers {:>5} MiB, gone {:>5} {:>5} MiB (alone {:>5}); views' pages {:>5} (unheld {:>4}, runs {:>4}); Metal holds {:>5} {:>5} MiB (host {:>5}, gone unnamed {:>5}); rewrite -{:<5} (-{:<5}) keep -{:<5} wired {:>5} metal {:>5} copies {:>5} spans {:>4} footprint {:>5}",
            r.frame, r.entries, r.span_entries, r.unplaced, r.named, mib(r.named_bytes), r.named_gone, mib(r.named_gone_bytes), mib(r.named_gone_alone),
            mib(r.view_pages), mib(r.view_pages_unheld), mib(r.view_runs_unheld), r.held, mib(r.held_bytes), mib(r.host_bytes), mib(r.gone_unnamed_bytes),
            mib(r.rewrite_saves()), mib(r.rewrite_saves_in_blocks()), mib(r.keep_saves()), o(r.sample.wired_mib), o(r.sample.metal_allocated_mib), o(r.sample.texture_copies_mib), o(r.sample.spans_mib), o(r.sample.footprint_mib)
        )
    };
    for (i, r) in rows.iter().enumerate() {
        if i % every.max(1) == 0 || i + 1 == rows.len() {
            let _ = writeln!(out, "{}", line(r));
        }
    }
    for (what, pick) in [
        ("most named", rows.iter().max_by_key(|r| r.named_bytes)),
        ("most buffers named", rows.iter().max_by_key(|r| r.named)),
        ("most wired", rows.iter().max_by_key(|r| r.sample.wired_mib)),
        ("most Metal holds", rows.iter().max_by_key(|r| r.held_bytes)),
        ("most kept by views alone", rows.iter().max_by_key(|r| r.named_gone_bytes)),
    ] {
        if let Some(r) = pick {
            let _ = writeln!(out, " {what}:\n{}", line(r));
        }
    }
    out
}

/// Least squares by the normal equations; `None` when they are singular.
fn least_squares(xs: &[Vec<f64>], ys: &[f64]) -> Option<Vec<f64>> {
    let k = xs.first()?.len();
    let mut a = vec![vec![0.0; k + 1]; k];
    for (x, y) in xs.iter().zip(ys) {
        for i in 0..k {
            for j in 0..k {
                a[i][j] += x[i] * x[j];
            }
            a[i][k] += x[i] * y;
        }
    }
    for c in 0..k {
        let p = (c..k).max_by(|&i, &j| a[i][c].abs().total_cmp(&a[j][c].abs()))?;
        if a[p][c].abs() < 1e-9 {
            return None;
        }
        a.swap(c, p);
        for r in 0..k {
            if r != c {
                let f = a[r][c] / a[c][c];
                for j in c..=k {
                    a[r][j] -= f * a[c][j];
                }
            }
        }
    }
    Some((0..k).map(|i| a[i][k] / a[i][i]).collect())
}

/// The policies replayed when none are asked for.
pub(crate) fn usual() -> Vec<Policy> {
    [
        "off",
        "idle64:idle=64",
        "idle256:idle=256",
        "idle64-cut:idle=64,cut",
        "idle64-loading:idle=64,loading",
        "idle64-loading-burst:idle=64,loading,burst",
        "idle64-stream:idle=64,stream_only",
        "idle64-release:idle=64,release=16",
        "cap16m:longest=16m",
        "cap4m:longest=4m",
        "cap1m:longest=1m",
        "idle64-cap4m-release:idle=64,longest=4m,release=16",
        "idle64-stream-cap4m-release:idle=64,stream_only,longest=4m,release=16",
    ]
        .iter()
        .map(|s| Policy::parse(s).unwrap())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::pool_trace::{self, Mark, Writer};
    use super::*;

    const MB64: u64 = 64 << 20;

    /// A made-up run: two pools of 64 and 32 MiB the GPU reaches whole (pool 1 the stream pool, paged:
    /// runs of 1 MiB; pool 2 not: one run).
    /// Frames 0-199 load (sweeps find nothing marked); from 200 the world marks pages 0-99 of pool 1
    /// every sweep, page 5 written; at frame 400 a camera cut marks pages 600-609 once; pool 2 is
    /// never marked. The host follows every 64 frames (the one at frame 192 after the world's burst of
    /// first binds) and measures wired every 32.
    fn made_up() -> (Header, Vec<Record>) {
        let header = Header { page: PAGE, chunk: MB64, sweep_frames: 8, stream_pool: Some(1) };
        let pool = |id: u64, len: u64| PoolSeen {
            id,
            base: 0x7000_0000 + id * (1 << 30),
            len,
            paged: id == 1,
            reach: vec![(0, (len / PAGE) as u32)],
            alive: None,
            textures: vec![],
        };
        let mut recs = Vec::new();
        for frame in 0..600u64 {
            if frame % 64 != 0 && frame % 8 == 4 {
                recs.push(Record::FollowSame { frame, first_bound: if frame < 192 { 5 } else { 1200 } });
            }
            if frame % 64 == 0 {
                recs.push(Record::Follow {
                    frame,
                    counted: 0,
                    first_bound: if frame < 192 { 5 } else { 1200 },
                    generation: 1,
                    mapped: if frame == 0 { None } else { Some(vec![]) },
                    pools: vec![pool(1, MB64), pool(2, MB64 / 2)],
                });
            }
            if frame % 8 == 0 && frame > 0 {
                let mut marks = Vec::new();
                if frame >= 200 {
                    marks.extend((0..100).map(|page| Mark { pool: 1, page, held: true, wrote: page == 5 }));
                }
                if frame == 400 {
                    // The trace's own run had let these go: its misses.
                    marks.extend((600..610).map(|page| Mark { pool: 1, page, held: false, wrote: false }));
                }
                recs.push(Record::Sweep { frame, marks });
            }
            if frame % 32 == 0 {
                recs.push(Record::Frame { frame, sample: Sample::default() });
            }
        }
        // Through the writer and back, as a trace from the phone comes.
        let mut w = Writer::new(Vec::new(), &header).unwrap();
        for r in &recs {
            w.record(r).unwrap();
        }
        pool_trace::read(&w.into_inner()[..]).unwrap()
    }

    #[test]
    fn command_additions_already_match_a_full_reconciliation() {
        let (header, recs) = made_up();
        let mut replay = Replay::new(header, Policy::parse("test:idle=32,longest=4m").unwrap());
        replay.record(&recs[0]);
        // Age out runs. Include both overlapping extra runs and ordinary main runs.
        replay.follow(300, Some(&[]));
        let mut seed = 17_u64;
        for i in 0..600 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let pool = 1 + i % 2;
            let len = MB64 / pool;
            let at = seed % len;
            let size = (1 + (seed >> 32) % (40 * PAGE)).min(len - at);
            replay.ask(301 + i, pool as usize, at, size, i % 3 == 0);
            let before = (replay.bufs.clone(), replay.gone.len(), replay.summary.made);
            replay.sync_bufs();
            assert_eq!((&replay.bufs, replay.gone.len(), replay.summary.made), (&before.0, before.1, before.2));
            if i % 37 == 0 {
                replay.follow(301 + i, Some(&[]));
            }
        }
        assert!(replay.summary.made > 0);
    }

    #[test]
    fn with_nothing_let_go_nothing_is_missed() {
        let (h, recs) = made_up();
        let (s, rows) = replay(&h, &recs, Policy::off());
        assert_eq!((s.touches, s.lost_writes, s.pages, s.dropped), (0, 0, 0, 0));
        assert_eq!((s.capture_misses, s.first_capture_miss), (10, Some(400)), "the trace's own misses");
        // Pool 1 is the stream pool: 64 of the 96 MiB.
        assert_eq!((s.peak_wired_mib, s.stream_at_peak_mib), (WIRED_BASE_MIB + 96, 64));
        assert_eq!((s.trace_released_mib, s.trace_view_kept_mib), (None, None));
        assert_eq!(s.peak_runs_mib, 96);
        // Wired counts every live buffer whole: all 96 MiB of runs, from the first follow.
        assert_eq!(rows.iter().find(|r| r.frame == 192).unwrap().wired_mib, WIRED_BASE_MIB + 96);
        assert_eq!(rows.last().unwrap().wired_mib, WIRED_BASE_MIB + 96);
        assert_eq!(s.peak_working_set_mib, 96);
    }

    #[test]
    fn letting_idle_pages_go_through_loading_misses_the_world_and_the_cut() {
        let (h, recs) = made_up();
        let (s, _) = replay(&h, &recs, Policy::parse("idle64:idle=64,loading").unwrap());
        assert!(s.dropped > 0, "the loading's pages go");
        // The world's first sweep marks 100 pages no run holds; the cut 10 more.
        assert_eq!(s.pages, 110, "{s:?}");
        assert_eq!((s.stream_pages, s.first_violation), (110, Some(200)), "pool 1 is the stream pool");
        assert!(s.lost_writes >= 1, "page 5 was written while let go");
        assert!(s.longest_frames <= 64, "a marked page comes back at the next follow: {s:?}");
        assert!(s.own_follows > 0);
        // What the world does not use goes again, so the runs end smaller than with nothing let go.
        assert!(s.end_runs_mib < 96, "{s:?}");
    }

    /// Counting only frames drawn, the loading's pages stand until the world draws: the world's
    /// first sweep misses nothing, the camera cut 200 drawn frames later misses its 10 pages.
    #[test]
    fn the_drawn_clock_keeps_what_the_loading_left_until_the_world_draws() {
        let (h, recs) = made_up();
        let (s, _) = replay(&h, &recs, Policy::parse("d:idle=64").unwrap());
        assert_eq!(s.pages, 10, "{s:?}");
        assert!(s.dropped > 0);
    }

    /// Every frame counting, with the burst: the world's first binds bring every page back, so the
    /// world's first sweep misses nothing; the camera cut still misses its pages.
    #[test]
    fn the_burst_brings_the_loading_back_for_the_world() {
        let (h, recs) = made_up();
        let (s, _) = replay(&h, &recs, Policy::parse("b:idle=64,loading,burst").unwrap());
        assert_eq!(s.pages, 10, "{s:?}");
    }

    /// Letting go only gone runs no command named: the made-up run names nothing, so all go, as with
    /// release; once a command names one, it stays.
    #[test]
    fn unnamed_gone_runs_go_named_ones_stay() {
        let (h, recs) = made_up();
        let (_, released) = replay(&h, &recs, Policy::parse("r:idle=64,release=16").unwrap());
        let (_, unnamed) = replay(&h, &recs, Policy::parse("u:idle=64,release_unnamed").unwrap());
        assert_eq!(unnamed.last().unwrap().working_set_mib, released.last().unwrap().working_set_mib);
        let mut named = recs.clone();
        named.insert(10, Record::Ask { frame: 64, pool: 2, at: 0, size: 64, root: false, title_at: None });
        let (_, rows) = replay(&h, &named, Policy::parse("u:idle=64,release_unnamed").unwrap());
        assert_eq!(rows.last().unwrap().working_set_mib, released.last().unwrap().working_set_mib + 32, "pool 2's run was named");
    }

    #[test]
    fn stream_only_keeps_the_other_pools() {
        let (h, recs) = made_up();
        let (all, _) = replay(&h, &recs, Policy::parse("a:idle=64").unwrap());
        let (stream, _) = replay(&h, &recs, Policy::parse("s:idle=64,stream_only").unwrap());
        assert_eq!(stream.pages, all.pages, "pool 2 is never marked, so keeping it misses nothing");
        assert!(stream.end_runs_mib >= all.end_runs_mib + 32, "{stream:?} {all:?}");
    }

    #[test]
    fn gone_buffers_count_until_released() {
        let (h, recs) = made_up();
        let (_, held) = replay(&h, &recs, Policy::parse("h:idle=64").unwrap());
        let (_, released) = replay(&h, &recs, Policy::parse("r:idle=64,release=16").unwrap());
        let (held, released) = (held.last().unwrap(), released.last().unwrap());
        // Held, every buffer made stays: the 96 MiB, and the cut's two runs of 1 MiB made again.
        assert_eq!(held.working_set_mib, 98, "gone runs' buffers held");
        assert!(released.working_set_mib < 32, "{released:?}");
        assert_eq!(held.runs_mib, released.runs_mib);
    }

    #[test]
    fn shorter_runs_are_more_runs() {
        let (h, recs) = made_up();
        let (long, _) = replay(&h, &recs, Policy::off());
        let (short, _) = replay(&h, &recs, Policy::parse("c:longest=8m").unwrap());
        assert_eq!((long.made, short.made), (64 + 1, 64 + 4), "pool 2's one run of 32 MiB, cut in 8 MiB runs");
        assert_eq!(short.peak_runs_mib, long.peak_runs_mib);
    }

    /// `viewed`: ten pages of the made-up run let go before their only use, which read zeros there,
    /// have their runs once a view shows them, before the sweep that finds them used.
    #[test]
    fn pages_under_a_view_are_not_missed() {
        let (header, mut recs) = made_up();
        let at = recs.iter().position(|r| matches!(r, Record::Sweep { frame: 400, .. })).unwrap();
        recs.insert(at, Record::View { frame: 399, entry: 1, title_at: 0x5000_0000 + 600 * PAGE, pool: 1, offset: 600 * PAGE, len: 10 * PAGE, writable: false, again: false, buffer: None });
        recs.insert(0, Record::Map { frame: 0, title_at: 0x5000_0000, len: MB64, pool: Some(1), offset: 0, gpu: true });
        let touches = |policy: &str| replay(&header, &recs, Policy::parse(policy).unwrap()).0.touches;
        assert_eq!(touches("as before:idle=64,titlemap"), 10);
        assert_eq!(touches("all:idle=64,viewed"), 0);
        assert_eq!(touches("the stream pool's:idle=64,viewed_stream"), 0);
    }

    #[test]
    fn policies_parse() {
        assert_eq!(
            Policy::parse("x:idle=64,loading,cut,burst,stream_only,longest=8m,gap=64k,release=16,keep,release_unnamed").unwrap(),
            Policy {
                name: "x".into(),
                frames: Some(64),
                loading: true,
                cut: true,
                burst: true,
                stream_only: true,
                keep_runs: true,
                longest: Some(8 << 20),
                gap: 64 << 10,
                release_after: Some(16),
                release_unnamed: true,
                wired: None,
                same: false,
                titlemap: false,
                viewed: None,
                textures: false,
            }
        );
        assert!(Policy::parse("x:bogus").is_err());
        assert_eq!(Policy::parse("w:idle=32,wired=7168").unwrap().wired, Some(7168));
        assert_eq!(usual().len(), 13);
    }

    /// The usual policies over the made-up run, a line each (`--nocapture` prints the table).
    #[test]
    fn the_usual_table() {
        let (h, recs) = made_up();
        let t = table(&h, &recs, &usual(), false);
        println!("{t}");
        assert_eq!(t.lines().count(), 1 + usual().len());
    }

    /// With Freed in the trace, live is what Metal holds: a buffer released by the host and not yet
    /// freed still counts.
    #[test]
    fn calibration_counts_buffers_until_metal_frees_them() {
        let mut recs = Vec::new();
        for i in 0..8u64 {
            recs.push(Record::Buffer { frame: i, event: BufferEvent::Made, kind: BufferKind::Run, id: i, bytes: 64 * MIB });
        }
        recs.push(Record::Buffer { frame: 8, event: BufferEvent::Released, kind: BufferKind::Run, id: 0, bytes: 64 * MIB });
        recs.push(Record::Buffer { frame: 8, event: BufferEvent::Released, kind: BufferKind::Run, id: 1, bytes: 64 * MIB });
        recs.push(Record::Buffer { frame: 9, event: BufferEvent::Freed, kind: BufferKind::Run, id: 0, bytes: 64 * MIB });
        recs.push(Record::Frame { frame: 10, sample: Sample::wired(2000) });
        let text = calibrate(&recs);
        assert!(text.contains("live   448 (host holds   384, released not freed    64)"), "{text}");
    }

    /// The fit finds wired's terms in a made-up run: wired = 900 + live + 0.25 * warm waiting, every
    /// buffer made counting until released; and the overlap of buffers over the same pages.
    #[test]
    fn calibration_finds_the_terms() {
        let mut recs = Vec::new();
        let id = |pool: u64, page: u64, seq: u64| pool << 56 | page << 32 | seq;
        for i in 0..40u64 {
            // Buffers of 32 MiB, one after another in pool 3, and from i = 30 a second over each
            // (512 pages = 32 MiB further back): 32 MiB of overlap each.
            recs.push(Record::Buffer { frame: i, event: BufferEvent::Made, kind: BufferKind::Run, id: id(3, i * 512, i), bytes: 32 * MIB });
            if i >= 30 {
                recs.push(Record::Buffer { frame: i, event: BufferEvent::Made, kind: BufferKind::Run, id: id(3, (i - 30) * 512, 100 + i), bytes: 32 * MIB });
            }
            let live = (i + 1) * 32 + i.saturating_sub(29) * 32;
            let warm = ((i * 37) % 1024 * 4) as u32;
            recs.push(Record::Frame {
                frame: i,
                sample: Sample {
                    wired_mib: Some((900 + live + u64::from(warm) / 4) as u32),
                    warm_waiting: Some(warm),
                    ..Sample::default()
                },
            });
        }
        let text = calibrate(&recs);
        println!("{text}");
        assert!(text.contains("wired = 900 + 1.000 * live + 0.250 * warm waiting; residual sd 0"), "{text}");
        assert!(text.contains("frame     39: wired  2919 metal     - live  1600 over distinct pages  1280 (overlap   320)"), "{text}");
    }

    /// The trace's runs and pairs are not the replay's: they do not count in its working set.
    #[test]
    fn the_traces_runs_are_not_counted_again() {
        let (h, mut recs) = made_up();
        recs.push(Record::Buffer { frame: 599, event: BufferEvent::Made, kind: BufferKind::Run, id: 1, bytes: 64 * MIB });
        recs.push(Record::Buffer { frame: 599, event: BufferEvent::Made, kind: BufferKind::Window, id: 2, bytes: 32 * MIB });
        let (s, _) = replay(&h, &recs, Policy::off());
        assert_eq!(s.peak_working_set_mib, 96 + 32);
    }

    /// The stale-write rule on a made-up run: a title range is mapped over pool 3, written through
    /// it (fine), unmapped and written again (stale: not mapped), mapped over other pages of pool 3
    /// and written through the old ones (stale: elsewhere); a command's range and a writable view
    /// go stale the same way; a view made again over what is there now is fine.
    #[test]
    fn writes_into_memory_the_title_moved_are_named() {
        let t = 0x7000_0000u64;
        let w = |frame, offset| Record::Write { frame, title_at: t + 0x1000, len: 0x100, pool: 3, offset, source: WriteSource::CopyBack };
        let recs = vec![
            Record::Map { frame: 1, title_at: t, len: 0x10_0000, pool: Some(3), offset: 0, gpu: true },
            Record::View { frame: 1, entry: 9, title_at: t + 0x2000, pool: 3, offset: 0x2000, len: 0x100, writable: true, again: false, buffer: None },
            Record::View { frame: 1, entry: 10, title_at: t + 0x8_0000, pool: 3, offset: 0x8_0000, len: 0x100, writable: true, again: false, buffer: None },
            w(2, 0x1000),
            Record::Ask { frame: 2, pool: 3, at: 0x1000, size: 0x10, root: false, title_at: Some(t + 0x1000) },
            Record::Unmap { frame: 3, title_at: t, len: 0x1_0000 },
            w(4, 0x1000),
            Record::Map { frame: 5, title_at: t, len: 0x1_0000, pool: Some(3), offset: 0x40_0000, gpu: true },
            w(6, 0x1000),
            Record::Ask { frame: 6, pool: 3, at: 0x1000, size: 0x10, root: false, title_at: Some(t + 0x1000) },
            w(7, 0x40_1000),
            Record::View { frame: 7, entry: 9, title_at: t + 0x2000, pool: 3, offset: 0x40_2000, len: 0x100, writable: true, again: true, buffer: None },
        ];
        let text = stale(&recs);
        println!("{text}");
        assert!(text.contains("writes into memory the title had moved: 2 [(\"texture copy back\", 2)]"), "{text}");
        assert!(text.contains("command ranges over memory the title had moved: 1"), "{text}");
        assert!(text.contains("writable views whose title range moved while held: 1"), "{text}");
        assert!(text.contains("first stale write: frame 4: a texture copy back of title 0x70001000+0x100 through pool 3 0x1000: 0x70001000 is not mapped"), "{text}");
        assert!(text.contains("first stale view: frame 3: entry 9's writable view of title 0x70002000+0x100 (pool 3 0x2000): 0x70002000 is not mapped"), "{text}");
        // Mapped elsewhere: the frame 6 write names where the title range lies now.
        let late = stale(&recs[7..]);
        assert!(late.contains("frame 6: a texture copy back of title 0x70001000+0x100 through pool 3 0x1000: 0x70001000 lies over pool 3 0x401000, not pool 3 0x1000"), "{late}");
    }

    /// Version 6: a buffer Metal frees while an entry's latest view is over it is named; one whose
    /// entries moved to another buffer first is not.
    #[test]
    fn a_buffer_freed_while_an_entry_names_it_is_named() {
        let v = |frame, entry, buffer| Record::View { frame, entry, title_at: 0x7000_0000, pool: 3, offset: 0, len: 0x100, writable: false, again: true, buffer };
        let free = |frame, id| Record::Buffer { frame, event: BufferEvent::Freed, kind: BufferKind::Run, id, bytes: 0x1_0000 };
        let recs = vec![v(1, 0x100, Some(7)), v(1, 0x120, Some(7)), v(1, 0x140, Some(8)), v(2, 0x140, Some(9)), free(3, 8), v(3, 0x120, Some(9)), free(4, 7)];
        let text = stale(&recs);
        assert!(text.contains("entries whose view was over a buffer when Metal freed it (version 6): 1"), "{text}");
        assert!(text.contains("first stale freed buffer still named: frame 4: buffer 0x7 freed while 1 entries' views were over it (first 0x100)"), "{text}");
    }

    /// `views`: three runs of 1 MiB at pages 0, 16 and 32 of pool 3. Entries name the first two; the
    /// host lets the first go and makes a run of 2 MiB over pages 0-31, which no view is over yet. The
    /// gone run is kept by its view alone, all of it under the new run; mirrored again it would go
    /// and no run would be made. Once Metal frees it, its entry's view has ended.
    #[test]
    fn views_name_buffers_the_host_let_go_of() {
        const M: u64 = 1 << 20;
        let id = |page: u64, n: u64| (3 << 56) | (page << 32) | n;
        let buf = |frame, event, id, bytes| Record::Buffer { frame, event, kind: BufferKind::Run, id, bytes };
        let view = |frame, entry, offset, buffer| Record::View { frame, entry, title_at: 0x7000_0000 + offset, pool: 3, offset, len: 0x100, writable: false, again: false, buffer: Some(buffer) };
        let at = |frame| Record::Frame { frame, sample: Sample::wired(1000) };
        let recs = vec![
            buf(1, BufferEvent::Made, id(0, 1), M),
            buf(1, BufferEvent::Made, id(16, 2), M),
            buf(1, BufferEvent::Made, id(32, 3), M),
            view(2, 0x100, 0x80, id(0, 1)),
            view(2, 0x120, 16 * PAGE + 0x80, id(16, 2)),
            at(3),
            buf(4, BufferEvent::Released, id(0, 1), M),
            buf(4, BufferEvent::Released, id(32, 3), M),
            buf(4, BufferEvent::Made, id(0, 4), 2 * M),
            at(5),
            buf(6, BufferEvent::Freed, id(0, 1), M),
            buf(6, BufferEvent::Freed, id(32, 3), M),
            at(7),
        ];
        let rows = views(&recs);
        assert_eq!(rows.len(), 3);
        let r = &rows[0];
        assert_eq!((r.entries, r.named, r.named_bytes, r.named_gone, r.held, r.held_bytes, r.host_bytes), (2, 2, 2 * M, 0, 3, 3 * M, 3 * M));
        assert_eq!((r.view_pages, r.view_pages_unheld, r.rewrite_saves(), r.keep_saves()), (2 * PAGE, 0, 0, 0));
        let r = &rows[1];
        assert_eq!((r.named, r.named_bytes, r.named_gone, r.named_gone_bytes, r.named_gone_alone), (2, 2 * M, 1, M, 0));
        assert_eq!((r.held, r.held_bytes, r.host_bytes, r.gone_unnamed_bytes), (4, 5 * M, 3 * M, M));
        assert_eq!((r.view_pages_unheld, r.rewrite_saves(), r.rewrite_saves_in_blocks(), r.keep_saves()), (0, M, M, M));
        let r = &rows[2];
        assert_eq!((r.entries, r.named, r.named_gone, r.held, r.held_bytes), (1, 1, 0, 2, 3 * M));
        assert!(views_table(&recs, 1).contains("most kept by views alone:\n  frame      5:"), "{}", views_table(&recs, 1));
    }

    /// Pages outside another set, plain and with each piece widened to whole blocks.
    #[test]
    fn pages_outside_are_what_the_other_set_leaves() {
        let mut a = Pages::default();
        a.add(1, 10 * PAGE, 30 * PAGE);
        a.add(1, 100 * PAGE, PAGE);
        a.add(2, 0, 5 * PAGE);
        let mut b = Pages::default();
        b.add(1, 0, 15 * PAGE);
        b.add(1, 20 * PAGE, 5 * PAGE);
        let (a, b) = (a.merged(), b.merged());
        assert_eq!(a.bytes(), 36 * PAGE);
        // Pool 1: 15-19 and 25-39 and 100; pool 2: 0-4.
        assert_eq!(a.bytes_outside(&b, 1), (5 + 15 + 1 + 5) * PAGE);
        // Blocks of 64 pages: pool 1 0-63 less b's 20, 64-127; pool 2 0-63.
        assert_eq!(a.bytes_outside(&b, 64), (44 + 64 + 64) * PAGE);
    }

    /// The title's map keeps the parts of a mapping another one cuts.
    #[test]
    fn a_mapping_cut_in_the_middle_keeps_its_ends() {
        let mut m = TitleMap::default();
        m.map(0x1000, 0x3000, Some(1), 0x10_0000);
        m.map(0x2000, 0x1000, None, 0);
        assert_eq!(m.resolve(0x1800), Some((Some(1), 0x10_0800)));
        assert_eq!(m.resolve(0x2800), Some((None, 0x800)));
        assert_eq!(m.resolve(0x3800), Some((Some(1), 0x10_2800)));
        m.cut(0x1000, 0x4000);
        assert_eq!(m.resolve(0x1800), None);
    }

    /// `BAREMETAL_POOL_REPLAY=<trace>`: replays a trace from the phone (see the module's notes).
    #[test]
    #[ignore]
    fn replay_a_trace() {
        let Ok(path) = std::env::var("BAREMETAL_POOL_REPLAY") else {
            eprintln!("BAREMETAL_POOL_REPLAY is not set");
            return;
        };
        let (h, recs) = read_trace(&path);
        let policies = match std::env::var("BAREMETAL_POOL_REPLAY_POLICIES") {
            Ok(s) => s.split(';').filter(|s| !s.trim().is_empty()).map(|s| Policy::parse(s).unwrap()).collect(),
            Err(_) => usual(),
        };
        let rows = std::env::var("BAREMETAL_POOL_REPLAY_ROWS").is_ok_and(|v| v == "1");
        let t0 = std::time::Instant::now();
        println!("{} records, {:?}", recs.len(), h);
        print!("{}", table(&h, &recs, &policies, rows));
        println!("{:.1} s", t0.elapsed().as_secs_f64());
    }

    /// `BAREMETAL_POOL_REPLAY=<trace>`: the signatures' `range-verify` over the trace (see
    /// [`signatures`]); `BAREMETAL_POOL_REPLAY_TURN=<n>` views asked in turn a frame (2,000 if unset).
    /// Fails on a miss.
    #[test]
    #[ignore]
    fn signatures_of_a_trace() {
        let Ok(path) = std::env::var("BAREMETAL_POOL_REPLAY") else {
            eprintln!("BAREMETAL_POOL_REPLAY is not set");
            return;
        };
        let per_frame = std::env::var("BAREMETAL_POOL_REPLAY_TURN").ok().and_then(|v| v.parse().ok()).unwrap_or(2000);
        let (_, recs) = read_trace(&path);
        let t0 = std::time::Instant::now();
        let (line, missed) = signatures(&recs, per_frame);
        println!("{line}");
        println!("{:.1} s", t0.elapsed().as_secs_f64());
        assert_eq!(missed, 0, "the change log kept a signature whose pages changed");
    }

    /// The replay finds no miss where the log is complete, and asks views over a frame's changes.
    #[test]
    fn signatures_replay_a_small_trace_without_misses() {
        let recs = vec![
            Record::Map { frame: 1, title_at: 0x7000_0000, len: 0x10_0000, pool: Some(2), offset: 0, gpu: true },
            Record::View { frame: 1, entry: 5, title_at: 0x7004_0000, pool: 2, offset: 0x4_0000, len: 0x1000, writable: false, again: false, buffer: None },
            Record::Unmap { frame: 2, title_at: 0x7000_0000, len: 0x1_0000 },
            Record::Map { frame: 3, title_at: 0x9000_0000, len: 0x1_0000, pool: Some(2), offset: 0x20_0000, gpu: true },
            Record::Map { frame: 4, title_at: 0x7004_0000, len: 0x1_0000, pool: Some(2), offset: 0x50_0000, gpu: true },
            Record::Unmap { frame: 5, title_at: 0x9000_0000, len: 0x1_0000 },
        ];
        let (line, missed) = signatures(&recs, 10);
        assert_eq!(missed, 0, "{line}");
        assert!(line.contains("4 frames"), "{line}");
    }

    /// `BAREMETAL_POOL_REPLAY=<trace>`: the page tables of runs (`NativeHost::memory_table_by_page`)
    /// over the trace's mappings for the GPU and the runs a phone's policy (`idle=512,loading,
    /// longest=4m`) has at its last third of follows, built page by page and passing over pages
    /// in no run: the same words, and the time each takes; with the time of the follows and of
    /// the pages the GPU can reach (`regions::reachable`), the other parts of a rebuild.
    #[test]
    #[ignore]
    fn page_tables_of_a_trace() {
        use super::super::addr::{self, Mapping};
        use std::time::Instant;
        let Ok(path) = std::env::var("BAREMETAL_POOL_REPLAY") else {
            eprintln!("BAREMETAL_POOL_REPLAY is not set");
            return;
        };
        let (h, recs) = read_trace(&path);
        let follows = recs.iter().filter(|r| matches!(r, Record::Follow { .. })).count();
        let mut r = Replay::new(h, Policy::parse("phone:idle=512,loading,longest=4m").unwrap());
        // What the title maps for the GPU and for the CPU only, by title address.
        let (mut gpu, mut cpu) = (TitleMap::default(), TitleMap::default());
        let (mut seen, mut lens) = (0usize, HashMap::new());
        let median = |v: &mut Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v.get(v.len() / 2).copied().unwrap_or(0.0)
        };
        let (mut walk, mut skip, mut reach, mut follow, mut pages, mut runs) = (vec![], vec![], vec![], vec![], vec![], vec![]);
        let (mut idle, mut extra, mut words) = (vec![], vec![], vec![]);
        for rec in &recs {
            match *rec {
                Record::Map { title_at, len, pool, offset, gpu: for_gpu, .. } => {
                    let (to, from) = if for_gpu { (&mut gpu, &mut cpu) } else { (&mut cpu, &mut gpu) };
                    from.cut(title_at, title_at + len);
                    to.map(title_at, len, pool, offset);
                }
                Record::Unmap { title_at, len, .. } => {
                    gpu.cut(title_at, title_at + len);
                    cpu.cut(title_at, title_at + len);
                }
                _ => {}
            }
            let Record::Follow { frame, pools, .. } = rec else {
                r.record(rec);
                continue;
            };
            for p in pools {
                lens.insert(p.id as usize, p.len);
            }
            let t = Instant::now();
            r.record(rec);
            let followed = t.elapsed().as_secs_f64() * 1e3;
            seen += 1;
            if seen * 3 < follows * 2 || seen % 8 != 0 {
                continue;
            }
            let maps_of = |m: &TitleMap| -> Vec<Mapping> {
                m.0.iter()
                    .filter_map(|(&at, &(end, pool, offset))| {
                        let pool = pool? as usize;
                        let pool_len = *lens.get(&pool)?;
                        Some(Mapping { at, len: end - at, pool, base: 0x7000_0000 + pool * (1 << 30), pool_len, offset })
                    })
                    .collect()
            };
            let (maps, cpu_maps) = (maps_of(&gpu), maps_of(&cpu));
            let pieces: Vec<_> = maps
                .iter()
                .map(|m| (m, false))
                .chain(cpu_maps.iter().map(|m| (m, true)))
                .map(|(m, cpu_only)| super::super::regions::Piece { pool: m.pool, offset: m.offset, len: m.len, cpu_only })
                .collect();
            let t = Instant::now();
            let reached = super::super::regions::reachable(&pieces);
            reach.push(t.elapsed().as_secs_f64() * 1e3);
            std::hint::black_box(reached);
            let (mut walked, mut skipped) = (addr::Pairs::chunked(h_chunk(&r)), addr::Pairs::chunked(h_chunk(&r)));
            let t = Instant::now();
            let want = addr::build_regions_keeping(&maps, &mut walked, 1000, true, &|pool, at| r.runs.find(pool, at));
            walk.push(t.elapsed().as_secs_f64() * 1e3);
            // As `NativeHost::memory_table_by_page` makes it: the index by page, then the table.
            let t = Instant::now();
            let by_page = r.runs.by_page();
            let got = addr::build_regions_skipping(&maps, &mut skipped, 1000, true, &|pool, at| by_page.find(pool, at), &|pool, at| by_page.next_start(pool, at));
            skip.push(t.elapsed().as_secs_f64() * 1e3);
            drop(by_page);
            assert!(got == want && skipped.keys == walked.keys, "frame {frame}: the tables differ");
            // `NativeHost::free_idle_pairs`' look for pairs whose runs went, over this table's pairs.
            let t = Instant::now();
            let gone = skipped.keys.iter().flatten().filter(|k| addr::Pairs::region(k).is_some_and(|(from, size)| !r.runs.has(k.pool, from, size))).count();
            idle.push(t.elapsed().as_secs_f64() * 1e3);
            std::hint::black_box(gone);
            extra.push(r.runs.census().extra_runs as f64);
            follow.push(followed);
            words.push(got.len() as f64);
            // The last table's mappings and runs, for `page_tables_of_a_snapshot`.
            let mut snap = String::new();
            for m in &maps {
                snap += &format!("m {} {} {} {} {}
", m.at, m.len, m.pool, m.pool_len, m.offset);
            }
            for &pool in lens.keys() {
                let mut at = 0;
                loop {
                    if let Some((from, size)) = r.runs.find(pool, at) {
                        snap += &format!("r {pool} {from} {size}
");
                    }
                    match r.runs.next_start(pool, at) {
                        Some(s) => at = s,
                        None => break,
                    }
                }
            }
            std::fs::write(snapshot_path(), snap).expect("write the snapshot");
            pages.push(maps.iter().map(|m| (m.len / PAGE) as f64).sum());
            runs.push(r.runs.census().runs as f64);
        }
        println!(
            "{} tables of {} follows: pages mapped for the GPU {:.0}, runs {:.0} (+{:.0} over them), table words {:.0}; median ms: page by page {:.2}, a run at a time with the index {:.2}, reachable {:.2}, follow {:.2}, gone pairs {:.2}",
            walk.len(),
            follows,
            median(&mut pages),
            median(&mut runs),
            median(&mut extra),
            median(&mut words),
            median(&mut walk),
            median(&mut skip),
            median(&mut reach),
            median(&mut follow),
            median(&mut idle),
        );
    }

    /// `BAREMETAL_POOL_REPLAY=<trace>`: `BAREMETAL_MEMORY_TABLE_FAST=runs`'s rule for skipping a page table's build
    /// (`runs_table::TableInputs`) over a phone's trace, at every follow under the phone's policy. When the
    /// mappings for the GPU and the runs' generation are what the last build had, the build would be skipped: built
    /// here anyway, its words must be the last build's. Also counts how many builds the rule saves. (Fresh pairs for
    /// each build, as `page_tables_of_a_trace` makes them: the pairs' part of the rule is their own state.)
    #[test]
    #[ignore]
    fn the_skip_rule_over_a_trace() {
        use super::super::addr::{self, Mapping};
        let Ok(path) = std::env::var("BAREMETAL_POOL_REPLAY") else {
            eprintln!("BAREMETAL_POOL_REPLAY is not set");
            return;
        };
        let (h, recs) = read_trace(&path);
        let mut r = Replay::new(h, Policy::parse("phone:idle=512,loading,longest=4m").unwrap());
        let (mut gpu, mut cpu, mut lens) = (TitleMap::default(), TitleMap::default(), HashMap::new());
        type Key = (u64, u64, usize, usize, u64, u64);
        let key = |m: &Mapping| -> Key { (m.at, m.len, m.pool, m.base, m.pool_len, m.offset) };
        // The last build's mappings, runs' generation and words.
        let mut last: Option<(Vec<Key>, u64, Vec<u32>)> = None;
        let (mut follows, mut skipped, mut moved_only, mut last_frame) = (0u64, 0u64, 0u64, 0u64);
        for rec in &recs {
            match *rec {
                Record::Map { title_at, len, pool, offset, gpu: for_gpu, .. } => {
                    let (to, from) = if for_gpu { (&mut gpu, &mut cpu) } else { (&mut cpu, &mut gpu) };
                    from.cut(title_at, title_at + len);
                    to.map(title_at, len, pool, offset);
                }
                Record::Unmap { title_at, len, .. } => {
                    gpu.cut(title_at, title_at + len);
                    cpu.cut(title_at, title_at + len);
                }
                _ => {}
            }
            let Record::Follow { frame, pools, .. } = rec else {
                r.record(rec);
                continue;
            };
            for p in pools {
                lens.insert(p.id as usize, p.len);
            }
            r.record(rec);
            follows += 1;
            last_frame = *frame;
            let maps: Vec<Mapping> = gpu
                .0
                .iter()
                .filter_map(|(&at, &(end, pool, offset))| {
                    let pool = pool? as usize;
                    Some(Mapping { at, len: end - at, pool, base: 0x7000_0000 + pool * (1 << 30), pool_len: *lens.get(&pool)?, offset })
                })
                .collect();
            let inputs: Vec<_> = maps.iter().map(key).collect();
            let generation = r.runs.generation();
            let mut pairs = addr::Pairs::chunked(h_chunk(&r));
            let by_page = r.runs.by_page();
            let words = addr::build_regions_skipping(&maps, &mut pairs, 1000, true, &|pool, at| by_page.find(pool, at), &|pool, at| by_page.next_start(pool, at));
            drop(by_page);
            if let Some((was, was_generation, was_words)) = &last {
                if *was == inputs && *was_generation == generation {
                    skipped += 1;
                    assert!(*was_words == words, "frame {frame}: unchanged inputs built other words");
                    continue;
                }
                if *was_words == words {
                    moved_only += 1;
                }
            }
            last = Some((inputs, generation, words));
        }
        println!(
            "{follows} follows to frame {last_frame}: the rule skips {skipped} builds ({:.0}%), all with the same words; of the builds it keeps, {moved_only} gave the same words anyway",
            100.0 * skipped as f64 / follows.max(1) as f64
        );
        assert!(follows > 0, "the trace has follows");
    }

    /// A phone's trace, read up to its last whole record: one cut at its size cap ends inside one.
    fn read_trace(path: &str) -> (Header, Vec<Record>) {
        let file = std::fs::File::open(path).expect("open the trace");
        let (h, recs, _) = pool_trace::read_cut(std::io::BufReader::new(file), true).expect("read the trace");
        (h, recs)
    }

    fn h_chunk(r: &Replay) -> u64 {
        r.header.chunk.max(2 * PAGE)
    }

    /// M1's PR2 over a phone's trace (`BAREMETAL_POOL_REPLAY=<trace>`, cut ones up to their last
    /// whole record; `BAREMETAL_POOL_REPLAY_POLICY`, the phone's by default): at every follow, the
    /// table of the GPU's mappings and the runs the policy has, built whole and patched from the
    /// last one (`table_patch`), each with pairs of its own that live on as the host's do (the
    /// pairs of runs that went are freed before each build, `free_idle_pairs`): the same words and
    /// the same pairs every time. Prints how many were patched, the regions they walked, and the
    /// time of both.
    #[test]
    #[ignore]
    fn a_patched_page_table_is_the_whole_ones() {
        use super::super::addr::{self, Mapping, Pairs};
        use super::super::table_patch::Patcher;
        use std::time::Instant;
        let Ok(path) = std::env::var("BAREMETAL_POOL_REPLAY") else {
            eprintln!("BAREMETAL_POOL_REPLAY is not set");
            return;
        };
        let policy = std::env::var("BAREMETAL_POOL_REPLAY_POLICY").unwrap_or_else(|_| "phone:idle=512,loading,longest=4m".into());
        let file = std::fs::File::open(&path).expect("open the trace");
        let (h, recs, cut) = pool_trace::read_cut(std::io::BufReader::new(file), true).expect("read the trace");
        let mut r = Replay::new(h, Policy::parse(&policy).unwrap());
        let (mut gpu, mut cpu, mut lens) = (TitleMap::default(), TitleMap::default(), HashMap::new());
        // As many pairs as the host asks for when views go by page (a test process has the default).
        addr::reserve(addr::PAIRS_BY_PAGE);
        let (mut whole_pairs, mut patch_pairs) = (Pairs::chunked(h_chunk(&r)), Pairs::chunked(h_chunk(&r)));
        let mut patcher = Patcher::default();
        // The host keeps the previous view in memory_table_inputs until it
        // publishes the next table. As before, retiring a mapping list is
        // outside the timer for the patch itself.
        let mut prior_inputs = None;
        // The buffers the tables go to in turn, as the host's retired ones do, each brought up from its own last table.
        let mut buffers = std::collections::VecDeque::from([(Vec::new(), None), (Vec::new(), None), (Vec::new(), None)]);
        let (mut words, mut copied, mut whole_copy_ns, mut copy_ns) = (0u64, 0u64, 0u128, 0u128);
        let (mut follows, mut last_frame, mut whole_ns, mut patch_ns) = (0u64, 0u64, 0u128, 0u128);
        for rec in &recs {
            match *rec {
                Record::Map { title_at, len, pool, offset, gpu: for_gpu, .. } => {
                    let (to, from) = if for_gpu { (&mut gpu, &mut cpu) } else { (&mut cpu, &mut gpu) };
                    from.cut(title_at, title_at + len);
                    to.map(title_at, len, pool, offset);
                }
                Record::Unmap { title_at, len, .. } => {
                    gpu.cut(title_at, title_at + len);
                    cpu.cut(title_at, title_at + len);
                }
                _ => {}
            }
            let Record::Follow { frame, pools, .. } = rec else {
                r.record(rec);
                continue;
            };
            for p in pools {
                lens.insert(p.id as usize, p.len);
            }
            r.record(rec);
            follows += 1;
            last_frame = *frame;
            let maps: Vec<Mapping> = gpu
                .0
                .iter()
                .filter_map(|(&at, &(end, pool, offset))| {
                    let pool = pool? as usize;
                    Some(Mapping { at, len: end - at, pool, base: 0x7000_0000 + pool * (1 << 30), pool_len: *lens.get(&pool)?, offset })
                })
                .collect();
            let has = |k: &addr::PairKey| Pairs::region(k).is_none_or(|(from, size)| r.runs.has(k.pool, from, size));
            whole_pairs.release_where(|k, _, _| has(k));
            patch_pairs.release_where(|k, _, _| has(k));
            let maps = std::rc::Rc::new(maps);
            let by_page = r.runs.by_page();
            let t = Instant::now();
            let want = addr::build_regions_skipping(&maps, &mut whole_pairs, 1000, true, &|pool, at| by_page.find(pool, at), &|pool, at| by_page.next_start(pool, at));
            whole_ns += t.elapsed().as_nanos();
            let t = Instant::now();
            let (got, history) = patcher.build_tracked(&maps, &by_page, &mut patch_pairs, 1000, true, false);
            patch_ns += t.elapsed().as_nanos();
            let (mut buffer, token): (Vec<u32>, Option<super::super::table_patch::Token>) = buffers.pop_front().unwrap();
            buffer.resize(got.len(), 0);
            let mut whole = vec![1u32; got.len()];
            let t = Instant::now();
            whole.copy_from_slice(got);
            whole_copy_ns += t.elapsed().as_nanos();
            std::hint::black_box(&whole);
            let t = Instant::now();
            history.ranges(token.as_ref(), got.len(), |at| {
                copied += at.len() as u64;
                buffer[at.clone()].copy_from_slice(&got[at]);
            });
            copy_ns += t.elapsed().as_nanos();
            words += got.len() as u64;
            assert!(buffer == *got, "follow {follows} (frame {frame}): a buffer brought up from its own table differs");
            buffers.push_back((buffer, Some(history.token())));
            if want[..] != *got {
                let at = want.iter().zip(got.iter()).position(|(a, b)| a != b).unwrap_or(want.len().min(got.len()));
                panic!("follow {follows} (frame {frame}): the patched table differs at word {at} ({} words whole, {} patched)", want.len(), got.len());
            }
            assert!(whole_pairs.keys == patch_pairs.keys, "follow {follows} (frame {frame}): the pairs differ");
            assert_eq!(whole_pairs.epoch, patch_pairs.epoch, "follow {follows} (frame {frame}): the pair epochs differ");
            drop(prior_inputs.replace(maps));
        }
        let c = patcher.counts;
        println!(
            "{follows} follows to frame {last_frame}{}: {} tables patched (walked {} regions, {} for the guard alone, of {} with a block, {:.1}%), {} built whole; whole {:.2} ms, patched {:.2} ms a table on average",
            if cut { " (trace cut)" } else { "" },
            c.patched,
            c.walked,
            c.guarded,
            c.regions,
            100.0 * c.walked as f64 / c.regions.max(1) as f64,
            c.whole,
            whole_ns as f64 / 1e6 / follows.max(1) as f64,
            patch_ns as f64 / 1e6 / follows.max(1) as f64,
        );
        println!(
            "  copied {copied} of {words} words ({:.2}%): {:.3} ms a table, {:.3} ms when whole",
            100.0 * copied as f64 / words.max(1) as f64,
            copy_ns as f64 / 1e6 / follows.max(1) as f64,
            whole_copy_ns as f64 / 1e6 / follows.max(1) as f64,
        );
        for (n, why) in c.why.iter().zip(super::super::table_patch::WHY) {
            println!("  built whole {n}: {why}");
        }
        assert!(follows > 0, "the trace has follows");
    }

    /// Where `page_tables_of_a_trace` leaves its last table's mappings and runs (game data: it
    /// stays on the machine, outside the tree).
    fn snapshot_path() -> std::path::PathBuf {
        std::env::temp_dir().join("baremetal-page-tables.snap")
    }

    /// The page table of the snapshot `page_tables_of_a_trace` left, built page by page and a run
    /// at a time, 20 times each: the time of each, of the empty blocks alone, and the table's size.
    #[test]
    #[ignore]
    fn page_tables_of_a_snapshot() {
        use super::super::addr::{self, Mapping};
        use std::time::Instant;
        let Ok(text) = std::fs::read_to_string(snapshot_path()) else {
            eprintln!("no snapshot: run page_tables_of_a_trace first");
            return;
        };
        let (mut maps, mut runs) = (Vec::new(), HashMap::<usize, Vec<(u64, u64)>>::new());
        for line in text.lines() {
            let f: Vec<u64> = line[2..].split(' ').map(|v| v.parse().unwrap()).collect();
            match &line[..1] {
                "m" => maps.push(Mapping { at: f[0], len: f[1], pool: f[2] as usize, base: 0x7000_0000 + f[2] as usize * (1 << 30), pool_len: f[3], offset: f[4] }),
                _ => runs.entry(f[0] as usize).or_default().push((f[1], f[2])),
            }
        }
        runs.values_mut().for_each(|r| r.sort_unstable());
        let search = |pool: usize, at: u64| {
            let r = runs.get(&pool)?;
            r[..r.partition_point(|r| r.0 <= at)].last().copied().filter(|&(from, n)| at < from + n)
        };
        let lens: HashMap<usize, u64> = maps.iter().map(|m| (m.pool, m.pool_len)).collect();
        let t = Instant::now();
        let by_page = super::super::regions::ByPage::new(runs.iter().map(|(&pool, r)| (pool, lens.get(&pool).copied().unwrap_or(0), &r[..])));
        println!("the index by page: {:.2} ms", t.elapsed().as_secs_f64() * 1e3);
        let find = |pool: usize, at: u64| by_page.find(pool, at);
        let next = |pool: usize, at: u64| by_page.next_start(pool, at);
        for m in &maps {
            assert_eq!(find(m.pool, m.offset), search(m.pool, m.offset));
        }
        let time = |f: &mut dyn FnMut() -> Vec<u32>| {
            let mut ms: Vec<f64> = (0..20)
                .map(|_| {
                    let t = Instant::now();
                    std::hint::black_box(f());
                    t.elapsed().as_secs_f64() * 1e3
                })
                .collect();
            ms.sort_by(f64::total_cmp);
            ms[10]
        };
        // How many lookups a table makes, and what they cost alone.
        let (finds, nexts) = (std::cell::Cell::new(0u64), std::cell::Cell::new(0u64));
        let counted = addr::build_regions_skipping(
            &maps,
            &mut addr::Pairs::chunked(64 << 20),
            1000,
            true,
            &|p, a| {
                finds.set(finds.get() + 1);
                find(p, a)
            },
            &|p, a| {
                nexts.set(nexts.get() + 1);
                next(p, a)
            },
        );
        std::hint::black_box(counted);
        let probes: Vec<(usize, u64)> = maps.iter().map(|m| (m.pool, m.offset)).collect();
        let lookups = time(&mut || {
            probes.iter().map(|&(p, a)| find(p, a).map_or(0, |r| r.0) + next(p, a).unwrap_or(0)).map(|v| v as u32).collect()
        });
        let keys: Vec<addr::PairKey> = maps.iter().filter_map(|m| find(m.pool, m.offset).map(|(f, n)| addr::Pairs::region_key(m.pool, m.base, m.pool_len, f, n))).collect();
        let mut warm = addr::Pairs::chunked(64 << 20);
        let paired = time(&mut || keys.iter().map(|&k| warm.pair(k).unwrap_or(0)).collect());
        println!("lookups a table: {} finds, {} nexts; the finds and nexts of one per mapping alone {lookups:.2} ms; a pair for each of {} mappings' runs {paired:.2} ms", finds.get(), nexts.get(), keys.len());
        for keep in [false, true] {
            let words = addr::build_regions_skipping(&maps, &mut addr::Pairs::chunked(64 << 20), 1000, keep, &find, &next);
            let blocks = (words.len() - 4096) / 8192;
            let walk = time(&mut || addr::build_regions_keeping(&maps, &mut addr::Pairs::chunked(64 << 20), 1000, keep, &find));
            let skip = time(&mut || addr::build_regions_skipping(&maps, &mut addr::Pairs::chunked(64 << 20), 1000, keep, &find, &next));
            let empty = time(&mut || [1000u32, 0].repeat(blocks * 4096));
            println!(
                "keep {keep}: {} mappings, {} runs, {blocks} blocks ({} MiB); median ms: page by page {walk:.2}, a run at a time {skip:.2}, the empty blocks alone {empty:.2}",
                maps.len(),
                runs.values().map(Vec::len).sum::<usize>(),
                (words.len() * 4) >> 20,
            );
        }
    }
}
