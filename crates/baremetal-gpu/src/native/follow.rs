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
    /// The title's count of the pages only sampled textures lie on (`texture_pages`).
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
    let pools: Vec<(usize, usize, u64)> = inp.pools.iter().map(|p| (p.id, p.base, p.len)).collect();
    idle.begin(inp.frame, inp.counted, &pools);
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
        let kept = |page: u64| shown(page) && (!drops || keeper.keeps(page));
        if opts.recut {
            gone.extend(runs.recut(pool, &texture, inp.frame).into_iter().map(|(from, n)| (pool, from as usize, n as usize)));
        }
        let own = runs.runs_in(pool);
        let went = if opts.keep_runs { Vec::new() } else { runs.collect(pool, &kept, inp.frame) };
        let own = own - runs.runs_in(pool);
        let longest = if p.paged { regions::LONGEST_PAGED } else { regions::LONGEST };
        let longest = opts.longest_cap.map_or(longest, |cap| longest.min(cap));
        runs.cover(pool, len, longest, &kept);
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
