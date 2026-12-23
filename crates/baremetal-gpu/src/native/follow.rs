//! The pool runs' policy each time the host follows its pools (`NativeHost::follow_runs`): which
//! pages are shown, which idle ones go ([`super::runs_idle`]), and which runs go and are made
//! ([`super::regions`]). Plain data in and out, so the same code runs where Metal does not: on a
//! PC, from a capture of a phone run (`BAREMETAL_POOL_TRACE`, `pool_replay`).

use super::regions::{self, Regions};
use super::runs_idle::RunsIdle;

/// One pool as the host sees it when it follows.
pub(crate) struct PoolIn<'a> {
    pub id: usize,
    /// The pool's own mapping and its bytes.
    pub base: usize,
    pub len: u64,
    /// A bit per page the GPU can reach.
    pub reach: &'a [u64],
    /// A bit per chunk that holds data; `None`: all of them (views by mapping).
    pub alive: Option<&'a [u64]>,
    /// The pool's pages are handed out one at a time: its runs are short
    /// ([`regions::LONGEST_PAGED`]).
    pub paged: bool,
}

/// What `follow_pools` is given.
pub(crate) struct FollowInputs<'a> {
    pub frame: u64,
    /// Generation of the texture page map. The host advances this whenever the bits
    /// change, including when the same number of pages is now in different places.
    pub counted: u64,
    /// Pipelines bound for the first time so far (`pipeline::first_bound`).
    pub first_bound: u64,
    /// The pool table's generation.
    pub generation: u64,
    /// Bytes a bit of [`PoolIn::alive`] stands for.
    pub chunk: u64,
    /// The pools, by id.
    pub pools: Vec<PoolIn<'a>>,
    /// Whether a pool's page is one only sampled textures lie on (`BAREMETAL_POOL_TEXTURE_PAGES`).
    pub texture: &'a dyn Fn(usize, u64) -> bool,
    /// The title ranges whose mapping changed since a generation (`PoolTable::changed_since`;
    /// `None` where its log does not reach back), and the pool ranges under a title range
    /// (`PoolTable::pool_ranges`).
    pub changed: &'a dyn Fn(u64) -> Option<Vec<(usize, usize)>>,
    pub pool_ranges: &'a dyn Fn(u64, u64) -> Vec<(usize, u64, u64)>,
    /// The mappings over a title range `[start, end)`, whole, in address order, as `(address,
    /// length, pool, offset)` (`PoolTable::mappings_over`), for [`RunsIdle`]'s `,same`.
    pub over: &'a dyn Fn(u64, u64) -> Vec<(usize, usize, usize, usize)>,
    /// The phone's wired memory is past its ceiling (`BAREMETAL_TEXTURE_WIRED_CEILING_MB`;
    /// [`RunsIdle::wired`]).
    pub wired_over: bool,
}

/// How `follow_pools` decides, besides [`RunsIdle`]'s own settings.
pub(crate) struct FollowOpts {
    /// `BAREMETAL_POOL_RUNS_IDLE_STREAM_ONLY`: only the stream pool's idle pages go.
    pub stream_only: bool,
    /// The stream pool's id, once the system layer has said.
    pub stream: Option<usize>,
    /// `BAREMETAL_POOL_PAGES_KEEP=1`: no run goes.
    pub keep_runs: bool,
    /// Runs over texture pages are cut again (`BAREMETAL_POOL_TEXTURE_PAGES_RECUT`, the count
    /// changed).
    pub recut: bool,
    /// The longest a run made may be, below the pool's own ([`regions::LONGEST`],
    /// [`regions::LONGEST_PAGED`]): smaller runs, since Metal wires a buffer whole once work uses
    /// it. It shortens root views' runs too ([`Regions::reach`]). On the phone
    /// `BAREMETAL_POOL_RUNS_LONGEST_MB` ([`longest_cap`]).
    pub longest_cap: Option<u64>,
}

/// `BAREMETAL_POOL_RUNS_LONGEST_MB=<MiB>`: the cap on a run's length the phone runs with
/// ([`FollowOpts::longest_cap`]); unset, 0 or not a number: none.
pub(crate) fn longest_cap() -> Option<u64> {
    static CAP: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| {
        let mib = baremetal_core::switches::POOL_RUNS_LONGEST_MB.value().trim().parse::<u64>().ok();
        mib.filter(|&m| m > 0).map(|m| m << 20)
    })
}

/// One follow of every pool: the idle policy is told the frame, first binds and mapping changes,
/// then for each pool the runs of pages no longer shown go and runs are made over the pages shown
/// that none holds. Returns the runs that went, `(pool, from, length)` in bytes of the pool.
pub(crate) fn follow_pools(idle: &mut RunsIdle, runs: &mut Regions, inp: &FollowInputs, opts: &FollowOpts) -> Vec<(usize, usize, usize)> {
    follow_with::<true>(idle, runs, inp, opts)
}

// Tests compare the same follow to one that asks the original predicate on every page.
fn follow_with<const USE_SHOWN: bool>(idle: &mut RunsIdle, runs: &mut Regions, inp: &FollowInputs, opts: &FollowOpts) -> Vec<(usize, usize, usize)> {
    let pools: Vec<(usize, usize, u64)> = inp.pools.iter().map(|p| (p.id, p.base, p.len)).collect();
    idle.begin(inp.frame, inp.counted, inp.chunk, &pools);
    idle.first_binds(inp.first_bound, inp.frame);
    idle.wired(inp.wired_over);
    idle.mapped_since(inp.generation, inp.frame, inp.changed, inp.pool_ranges, inp.over);
    let mut gone = Vec::new();
    for p in &inp.pools {
        let (pool, base, len, reach, alive) = (p.id, p.base, p.len, p.reach, p.alive);
        let texture = |page: u64| (inp.texture)(pool, page);
        // By mapping: what the title mapped for the GPU has its view at once. By data: only in a
        // chunk the scan found written, which it looks for every 200 ms; a shader that reads such
        // a page meanwhile reads zeros.
        let shown = |page: u64| {
            let c = page * regions::PAGE / inp.chunk;
            regions::bit(reach, page)
                && alive.is_none_or(|b| b.get((c / 64) as usize).is_some_and(|w| w >> (c % 64) & 1 != 0))
                && !texture(page)
        };
        // `BAREMETAL_POOL_RUNS_IDLE=<frames>`: pages no lookup marked lately are not shown.
        let keeper = idle.pool((pool, base, len), reach, alive, &shown, inp.frame);
        // `BAREMETAL_POOL_RUNS_IDLE_STREAM_ONLY=1`: only the stream pool's pages go.
        let drops = !opts.stream_only || opts.stream == Some(pool);
        let kept = |page: u64| {
            // RunsIdle already checked reach, live chunks and texture pages when it
            // updated grace. Reuse only visibility. Idle and stream policy still apply.
            let visible = if USE_SHOWN { keeper.shown(page) } else { None };
            visible.unwrap_or_else(|| shown(page)) && (!drops || keeper.keeps(page))
        };
        if opts.recut {
            gone.extend(runs.recut(pool, &texture, inp.frame).into_iter().map(|(from, n)| (pool, from as usize, n as usize)));
        }
        let own = runs.runs_in(pool);
        let went = if opts.keep_runs { Vec::new() } else { runs.collect(pool, &kept, inp.frame) };
        let own = own - runs.runs_in(pool);
        let longest = if p.paged { regions::LONGEST_PAGED } else { regions::LONGEST };
        let longest = opts.longest_cap.map_or(longest, |cap| longest.min(cap));
        if USE_SHOWN && let Some(words) = keeper.shown_words(len) {
            runs.cover_visible(pool, len, longest, words, |page| !drops || keeper.keeps(page));
        } else {
            runs.cover(pool, len, longest, &kept);
        }
        idle.followed(pool, &went[..own], &shown, &|at| runs.find(pool, at));
        gone.extend(went.into_iter().map(|(from, n)| (pool, from as usize, n as usize)));
    }
    gone
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::regions::PAGE;

    /// One pool of 16 pages, pages 0-7 reached, followed at `frame` (no mapping changes).
    fn follow(idle: &mut RunsIdle, runs: &mut Regions, frame: u64, opts: &FollowOpts) -> Vec<(usize, usize, usize)> {
        let reach = [0xffu64];
        let inp = FollowInputs {
            frame,
            counted: 0,
            first_bound: 0,
            generation: 1,
            chunk: 16 * PAGE,
            pools: vec![PoolIn { id: 7, base: 0x1000_0000, len: 16 * PAGE, reach: &reach, alive: None, paged: false }],
            texture: &|_, _| false,
            changed: &|_| Some(Vec::new()),
            pool_ranges: &|_, _| Vec::new(),
            over: &|_, _| Vec::new(),
            wired_over: false,
        };
        follow_pools(idle, runs, &inp, opts)
    }

    const OPTS: FollowOpts = FollowOpts { stream_only: false, stream: None, keep_runs: false, recut: false, longest_cap: None };

    #[test]
    fn visibility_is_reused_until_the_live_layout_or_texture_map_changes() {
        let mut runs = Regions::new(0, 600);
        let mut idle = RunsIdle::new(Some(32));
        let calls = std::cell::Cell::new(0);
        let mut step = |frame, chunk, counted, excluded, recut| {
            calls.set(0);
            let inp = FollowInputs {
                frame, counted, chunk, first_bound: 0, generation: 1,
                pools: vec![PoolIn {
                    id: 7, base: 0x1000_0000, len: 8 * PAGE, reach: &[0xff], alive: Some(&[1]), paged: false,
                }],
                texture: &|_, page| {
                    calls.set(calls.get() + 1);
                    page == excluded
                },
                changed: &|_| Some(Vec::new()),
                pool_ranges: &|_, _| Vec::new(),
                over: &|_, _| Vec::new(),
                wired_over: false,
            };
            follow_pools(&mut idle, &mut runs, &inp, &FollowOpts { recut, ..OPTS });
            (0..8).filter(|p| runs.find(7, p * PAGE).is_some()).collect::<Vec<_>>()
        };
        assert_eq!(step(1, 2 * PAGE, 1, 1, false), [0]);
        assert_eq!(calls.get(), 2, "cover must not repeat the look");
        assert_eq!(step(2, 2 * PAGE, 1, 1, false), [0]);
        assert_eq!(calls.get(), 0, "no lookups on a stable follow");
        // The live bitmap is still [1] but now includes two more pages.
        assert_eq!(step(3, 4 * PAGE, 1, 1, false), [0, 2, 3]);
        // Both maps exclude exactly one page. Recut must split the existing run at the new exclusion.
        assert_eq!(step(4, 4 * PAGE, 2, 2, true), [0, 1, 3]);
    }

    #[test]
    fn cached_and_recomputed_visibility_make_identical_runs() {
        for frames in [None, Some(32)] {
            let idle = || RunsIdle::new(frames).graceless_when_wired(true);
            let (mut current, mut reference) = (idle(), idle());
            let (mut runs, mut other) = (Regions::new(PAGE, 12), Regions::new(PAGE, 12));
            for n in 0u64..192 {
                let frame = n * 9 + 1;
                let counted = n / 7;
                let reach = [0x55ff_ccaa_3355_aaffu64.rotate_left((n / 4) as u32), u64::MAX, 0x3];
                let alive = [0x7788_efffu64.rotate_right((n / 12) as u32), 1];
                let len = if n % 29 < 10 { 130 * PAGE } else { 65 * PAGE + 1 };
                let inp = FollowInputs {
                    frame, counted, first_bound: 0, generation: n + 1,
                    chunk: PAGE << ((n / 5) % 5),
                    pools: vec![
                        PoolIn { id: 7, base: 0x1000_0000, len, reach: &reach, alive: (n % 17 != 0).then_some(&alive), paged: false },
                        PoolIn { id: 9, base: 0x2000_0000, len: 66 * PAGE, reach: &reach[..2], alive: None, paged: true },
                    ],
                    texture: &|pool, page| (page + pool as u64 + counted).is_multiple_of(11),
                    changed: &|_| Some(Vec::new()),
                    pool_ranges: &|_, _| Vec::new(),
                    over: &|_, _| Vec::new(),
                    wired_over: n % 13 == 0,
                };
                let opts = FollowOpts {
                    stream: Some(7), stream_only: n % 3 == 0, keep_runs: n % 23 == 0,
                    recut: n % 7 == 0, longest_cap: Some(4 * PAGE),
                };
                let gone = follow_pools(&mut current, &mut runs, &inp, &opts);
                let expected = follow_with::<false>(&mut reference, &mut other, &inp, &opts);
                assert_eq!(gone, expected, "frame {frame}, idle {frames:?}");
                assert_eq!(runs.census(), other.census());
                assert_eq!(runs.generation(), other.generation());
                for id in [7, 9] {
                    for page in 0..130 {
                        assert_eq!(runs.find(id, page * PAGE), other.find(id, page * PAGE));
                    }
                    let at = (n * 13 % 65) * PAGE;
                    current.asked(id, at, frame);
                    reference.asked(id, at, frame);
                    assert_eq!(current.wrote(id, at), reference.wrote(id, at));
                }
            }
        }
    }

    /// The reached pages get a run and keep it while nothing goes idle; with drops, the run goes
    /// once its pages are idle; kept to the stream pool, another pool's run stays.
    #[test]
    fn a_follow_makes_runs_over_reached_pages_and_lets_idle_ones_go() {
        let mut runs = Regions::new(0, 600);
        let mut idle = RunsIdle::new(None);
        assert!(follow(&mut idle, &mut runs, 10, &OPTS).is_empty());
        assert_eq!(runs.find(7, 3 * PAGE), Some((0, 8 * PAGE)));
        assert!(follow(&mut idle, &mut runs, 100_000, &OPTS).is_empty(), "nothing goes without the switch");
        let mut runs = Regions::new(0, 600);
        let mut idle = RunsIdle::new(Some(100));
        follow(&mut idle, &mut runs, 10, &OPTS);
        let stream_only = FollowOpts { stream_only: true, stream: Some(3), ..OPTS };
        assert!(follow(&mut idle, &mut runs, 500, &stream_only).is_empty(), "not the stream pool's: kept");
        assert_eq!(follow(&mut idle, &mut runs, 500, &OPTS), [(7, 0, 8 * PAGE as usize)]);
        assert_eq!(runs.find(7, 3 * PAGE), None);
    }

    /// A page counted as a texture's has no run; once a lookup reaches it or a command names it, it
    /// gets one, and keeps it through the next counts.
    #[test]
    fn a_texture_page_in_use_as_a_buffer_gets_a_run() {
        use super::super::texture_pages::{Count, TexturePages};
        let mut count = Count::default();
        let all = || TexturePages::build([(7, 0, 8 * PAGE)]);
        count.set(all());
        let (mut runs, mut idle) = (Regions::new(0, 600), RunsIdle::new(Some(32)));
        let mut counted = 1;
        let mut step = |frame, count: &Count, counted| {
            let hidden = count.hidden().clone();
            let inp = FollowInputs {
                frame, counted, first_bound: 0, generation: 1, chunk: 16 * PAGE,
                pools: vec![PoolIn { id: 7, base: 0x1000_0000, len: 16 * PAGE, reach: &[0xff], alive: None, paged: false }],
                texture: &|pool, page| hidden.has(pool, page),
                changed: &|_| Some(Vec::new()), pool_ranges: &|_, _| Vec::new(), over: &|_, _| Vec::new(), wired_over: false,
            };
            follow_pools(&mut idle, &mut runs, &inp, &OPTS);
            (0..8).filter(|p| runs.find(7, p * PAGE).is_some()).collect::<Vec<_>>()
        };
        assert!(step(10, &count, counted).is_empty());
        for frame in 11..14 {
            // A sweep finds page 3 marked; the title counts again.
            counted += u64::from(count.in_use(7, 3 * PAGE + 5, 1));
            counted += u64::from(count.set(all()));
            assert_eq!(step(frame, &count, counted), [3]);
        }
        assert_eq!(counted, 2, "one change, not one a frame");
    }

    /// A cap on the runs' length makes more, shorter runs over the same pages.
    #[test]
    fn a_cap_makes_shorter_runs() {
        let mut runs = Regions::new(0, 600);
        let capped = FollowOpts { longest_cap: Some(2 * PAGE), ..OPTS };
        follow(&mut RunsIdle::new(None), &mut runs, 10, &capped);
        assert_eq!(runs.find(7, 3 * PAGE), Some((2 * PAGE, 2 * PAGE)));
        assert_eq!(runs.runs_in(7), 4);
    }
}
