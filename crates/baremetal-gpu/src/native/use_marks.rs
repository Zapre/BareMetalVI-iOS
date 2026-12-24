//! Which runs of title pages shaders reached lately (`BAREMETAL_POOL_RUNS_IDLE`, phase 2 of the
//! pool views; `measure` only counts).
//!
//! In pages mode every page-table shader names every run, so all runs stay resident, and the
//! GPU's working set counts each run's buffer whole: a phone at a 2,048 MiB stream pool had runs
//! of 4.8 GB and 8.3-8.6 GB wired. Translated with `Options::memory_uses`, each page-table lookup
//! also stores 1 into the lookup's entry of `u0` (two dwords per page-table entry, `block × 4096 +
//! page`), which the host binds ([`super::list::Binding::memory_uses`]). Every [`SWEEP_FRAMES`]
//! frames the host reads that buffer, clears it, and notes each marked page's run with the frame
//! ([`Seen`]); every [`LINE_FRAMES`] frames it says how much of the runs was reached in the last 8
//! and the last 64 frames, and of the stream pool's separately. What a sweep reads while the GPU
//! still writes is noted at the next one. Each entry has two dwords: a load's mark, then a store's
//! or an atomic's, so the drop can keep the pages the GPU writes (`runs_idle`).

use std::collections::HashMap;

/// Frames between two reads of the marks, unless `BAREMETAL_POOL_RUNS_LOOK` says otherwise ([`look`]).
pub(crate) const SWEEP_FRAMES: u64 = 8;
/// Frames between two lines.
pub(crate) const LINE_FRAMES: u64 = 64;
/// While the title's frame count stands (its world's first frame held launch 1797398109 at frame
/// 1807), a sweep comes this long after the last all the same, at the host's next use of a page
/// table, so a page asked back is made again while it stands (`runs_idle`); and a line this long.
pub(crate) const SWEEP_STOOD: std::time::Duration = std::time::Duration::from_secs(1);
pub(crate) const LINE_STOOD: std::time::Duration = std::time::Duration::from_secs(10);

/// `BAREMETAL_POOL_RUNS_LOOK=<frames>`: the frames between two reads of the marks, and the time while
/// frames stand. A page a lookup found without its run reads zeros until the read after, so at five
/// pictures a second eight frames, or the second, were a long black moment. Read once.
pub(crate) fn look() -> (u64, std::time::Duration) {
    static LOOK: std::sync::OnceLock<(u64, std::time::Duration)> = std::sync::OnceLock::new();
    *LOOK.get_or_init(|| look_of(baremetal_core::pool_runs::look_frames()))
}

/// [`look`] for a number of frames; `None` or more than [`SWEEP_FRAMES`]: as many as those.
fn look_of(frames: Option<u64>) -> (u64, std::time::Duration) {
    let every = frames.unwrap_or(SWEEP_FRAMES).clamp(1, SWEEP_FRAMES);
    (every, SWEEP_STOOD * every as u32 / SWEEP_FRAMES as u32)
}

/// Whether a sweep (or a line) is due in frame `frame` at `now`, the last one having been in frame
/// `last` at `at` (`None`: none yet): `every` frames on, or `stood` later where frames stand.
pub(crate) fn due(frame: u64, last: u64, every: u64, now: std::time::Instant, at: Option<std::time::Instant>, stood: std::time::Duration) -> bool {
    frame >= last + every || at.is_some_and(|at| now.saturating_duration_since(at) >= stood)
}

/// The level-1 index (256 MiB region) of each page-table block, from a table's first 4,096 words
/// (block 0 is the null block: `None`).
pub(crate) fn regions_of_blocks(words: &[u32]) -> Vec<Option<u16>> {
    let level1 = &words[..words.len().min(4096)];
    let blocks = level1.iter().copied().max().unwrap_or(0) as usize;
    let mut of = vec![None; blocks + 1];
    for (l1, &block) in level1.iter().enumerate() {
        if block != 0 {
            of[block as usize] = Some(l1 as u16);
        }
    }
    of
}

/// The title address of the page of page-table entry `entry` (`block × 4096 + page`).
pub(crate) fn address_of(entry: usize, regions: &[Option<u16>]) -> Option<u64> {
    let (block, page) = (entry >> 12, entry & 0xfff);
    let l1 = (*regions.get(block)?)?;
    Some(u64::from(l1) << 28 | (page as u64) << 16)
}

/// The entries marked in `words` (two dwords an entry: a load's, then a store's or an atomic's),
/// each with whether a store or an atomic marked it; the marks are cleared.
pub(crate) fn take_marked(words: &mut [u32]) -> Vec<(usize, bool)> {
    let mut marked = Vec::new();
    for (entry, pair) in words.as_chunks_mut::<2>().0.iter_mut().enumerate() {
        if *pair != [0, 0] {
            marked.push((entry, pair[1] != 0));
            *pair = [0, 0];
        }
    }
    marked
}

/// The host's side: the marks buffer shaders are given (made at first use, made again larger when
/// the page table has more blocks), the table's blocks, what the sweeps saw and when.
pub(crate) struct State<B: baremetal_backend::backend::ComputeBackend> {
    pub buf: Option<std::rc::Rc<super::addr::Pages<B>>>,
    pub regions: Vec<Option<u16>>,
    pub seen: Seen,
    pub last_sweep: u64,
    pub last_line: u64,
    /// When the last sweep and the last line were ([`due`]).
    pub swept_at: Option<std::time::Instant>,
    pub lined_at: Option<std::time::Instant>,
    /// Bytes of the distinct buffers each submission named since the last line: sum and most.
    pub named: (u64, u64, u64),
}

impl<B: baremetal_backend::backend::ComputeBackend> Default for State<B> {
    fn default() -> Self {
        State { buf: None, regions: Vec::new(), seen: Seen::default(), last_sweep: 0, last_line: 0, swept_at: None, lined_at: None, named: (0, 0, 0) }
    }
}

/// Bytes of the distinct buffers in `named` (a buffer counts once, however many commands name it)
/// by `len`.
pub(crate) fn distinct_bytes<T>(named: &[&T], len: impl Fn(&T) -> u64) -> u64 {
    let mut seen = std::collections::HashSet::new();
    named.iter().filter(|b| seen.insert(**b as *const T)).map(|b| len(b)).sum()
}

/// Bytes of a marks buffer for a page table of `blocks` blocks (64 at least, so a table that grows
/// a little needs no new buffer): two dwords an entry.
pub(crate) fn buffer_bytes(blocks: usize) -> usize {
    blocks.max(64) * 4096 * 8
}

/// The blocks a page table of `bytes` bytes has room for, the null block with them.
pub(crate) fn blocks_in(bytes: usize) -> usize {
    (bytes / 4).saturating_sub(4096) / 8192
}

/// A run by its pool and start: `(pool, start in the pool)`.
pub(crate) type RunKey = (usize, u64);

/// What the sweeps saw: each run's length, the last frame one of its pages was marked and whether
/// it is the stream pool's; each page's last frame.
#[derive(Default)]
pub(crate) struct Seen {
    runs: HashMap<RunKey, (u64, u64, bool)>,
    pages: HashMap<u64, (u64, bool)>,
}

impl Seen {
    /// The page at `address` was marked at `frame`: in run `run` (`None`: no run holds it now),
    /// of the stream pool or not.
    pub(crate) fn note(&mut self, address: u64, run: Option<(RunKey, u64)>, stream: bool, frame: u64) {
        self.pages.insert(address & !0xffff, (frame, stream));
        if let Some((key, len)) = run {
            self.runs.insert(key, (len, frame, stream));
        }
    }

    /// The frame a sweep last found the page at `address` marked in, if it was within the frames kept.
    pub(crate) fn marked_in(&self, address: u64) -> Option<u64> {
        self.pages.get(&(address & !0xffff)).map(|&(frame, _)| frame)
    }

    /// Runs and their bytes, and of the stream pool's, marked since frame `since`.
    pub(crate) fn since(&self, since: u64) -> Window {
        let mut w = Window::default();
        for &(len, frame, stream) in self.runs.values() {
            if frame >= since {
                w.runs += 1;
                w.bytes += len;
                if stream {
                    w.stream_bytes += len;
                }
            }
        }
        for &(frame, stream) in self.pages.values() {
            if frame >= since {
                w.pages += 1;
                if stream {
                    w.stream_pages += 1;
                }
            }
        }
        w
    }

    /// Forgets runs and pages not marked since `since` (they would count in no window).
    pub(crate) fn forget_before(&mut self, since: u64) {
        self.runs.retain(|_, r| r.1 >= since);
        self.pages.retain(|_, p| p.0 >= since);
    }
}

/// What a window of frames marked.
#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct Window {
    pub runs: usize,
    pub bytes: u64,
    pub stream_bytes: u64,
    pub pages: usize,
    pub stream_pages: usize,
}

/// The measure line: runs marked in the last 8 and 64 frames against `all` (runs, bytes), the
/// stream pool's against `stream_all` bytes (`None`: not known yet), and buffers named per command
/// buffer (`named`: mean and most MiB, `None`: not counted).
pub(crate) fn line(w8: &Window, w64: &Window, all: (usize, u64), stream_all: Option<u64>, named: Option<(u64, u64)>) -> String {
    let mib = |b: u64| b >> 20;
    let page_mib = |p: usize| (p as u64 * 0x10000) >> 20;
    let mut s = format!(
        "pool runs: marked in the last 8 frames {} of {} runs ({} of {} MiB; pages {} MiB), in the last 64 {} ({} MiB; pages {} MiB)",
        w8.runs,
        all.0,
        mib(w8.bytes),
        mib(all.1),
        page_mib(w8.pages),
        w64.runs,
        mib(w64.bytes),
        page_mib(w64.pages)
    );
    match stream_all {
        Some(total) => s.push_str(&format!(
            "; stream pool: runs marked {1} of {0} MiB (8), {2} (64); pages {3} (8), {4} MiB (64)",
            mib(total),
            mib(w8.stream_bytes),
            mib(w64.stream_bytes),
            page_mib(w8.stream_pages),
            page_mib(w64.stream_pages)
        )),
        None => s.push_str("; stream pool: not known yet"),
    }
    if let Some((mean, most)) = named {
        s.push_str(&format!("; buffers named per command buffer {mean} MiB mean, {most} most"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A look every picture: a page asked back in one is there in the next that can know of it; the
    /// longest is what it was before.
    #[test]
    fn a_look_every_picture_is_due_at_the_next() {
        let t = std::time::Instant::now();
        let (every, stood) = look();
        assert!(due(101, 100, every, t, Some(t), stood));
        assert!(!due(100, 100, every, t, Some(t), stood));
        assert!(due(100, 100, every, t + std::time::Duration::from_millis(125), Some(t), stood));
        assert_eq!(look_of(Some(8)), (SWEEP_FRAMES, SWEEP_STOOD));
        assert_eq!(look_of(None), (SWEEP_FRAMES, SWEEP_STOOD));
        assert_eq!(look_of(Some(0)).0, 1);
    }

    /// A sweep comes every 8 frames, or a second after the last where frames stand; none by time
    /// before the first.
    #[test]
    fn a_sweep_is_due_by_frames_or_while_frames_stand_by_time() {
        let t = std::time::Instant::now();
        let s = |ms| t + std::time::Duration::from_millis(ms);
        assert!(!due(5, 0, SWEEP_FRAMES, s(5_000), None, SWEEP_STOOD));
        assert!(due(8, 0, SWEEP_FRAMES, s(0), None, SWEEP_STOOD));
        assert!(!due(1807, 1807, SWEEP_FRAMES, s(999), Some(t), SWEEP_STOOD));
        assert!(due(1807, 1807, SWEEP_FRAMES, s(1_000), Some(t), SWEEP_STOOD));
        assert!(due(1815, 1807, SWEEP_FRAMES, s(10), Some(t), SWEEP_STOOD));
    }

    #[test]
    fn an_entry_names_its_page_through_the_tables_blocks() {
        let mut words = vec![0u32; 4096 + 3 * 4096 * 2];
        // Region 0x7 (addresses 0x7000_0000..) is block 1, region 0x45 block 2.
        words[0x7] = 1;
        words[0x45] = 2;
        let regions = regions_of_blocks(&words);
        assert_eq!(regions, [None, Some(0x7), Some(0x45)]);
        assert_eq!(address_of(4096 + 3, &regions), Some(0x7000_0000 + 3 * 0x1_0000));
        assert_eq!(address_of(2 * 4096 + 0xfff, &regions), Some(0x45 << 28 | 0xfff << 16));
        // Block 0's entries and blocks past the table name nothing.
        assert_eq!(address_of(5, &regions), None);
        assert_eq!(address_of(9 * 4096, &regions), None);
    }

    #[test]
    fn a_buffer_named_by_several_commands_counts_once() {
        let (a, b) = (10u64, 32u64);
        assert_eq!(distinct_bytes(&[&a, &b, &a, &a], |x| *x), 42);
        assert_eq!(distinct_bytes::<u64>(&[], |x| *x), 0);
    }

    #[test]
    fn a_marks_buffer_holds_two_dwords_for_every_entry_of_the_table() {
        assert_eq!(buffer_bytes(3), 64 * 4096 * 8);
        assert_eq!(buffer_bytes(100), 100 * 4096 * 8);
    }

    #[test]
    fn a_sweep_takes_the_marks_and_clears_them() {
        // Entries 0..5: 1 loaded, 2 stored, 3 both, 4 loaded; a lone last dword is no entry.
        let mut words = vec![0, 0, 1, 0, 0, 1, 1, 1, 1, 0, 1];
        assert_eq!(take_marked(&mut words), [(1, false), (2, true), (3, true), (4, false)]);
        assert!(words[..10].iter().all(|&w| w == 0));
        assert!(take_marked(&mut words).is_empty());
    }

    #[test]
    fn windows_count_runs_and_pages_marked_since_a_frame() {
        let mut seen = Seen::default();
        // Two pages of one 1 MiB stream run at frame 10, one page of a 2 MiB run at frame 70.
        seen.note(0x7000_0000, Some(((1, 0), 1 << 20)), true, 10);
        seen.note(0x7001_0000, Some(((1, 0), 1 << 20)), true, 10);
        seen.note(0x9000_0000, Some(((2, 0), 2 << 20)), false, 70);
        // A page no run holds counts as a page only.
        seen.note(0xA000_0000, None, false, 70);
        let w64 = seen.since(70 - 63);
        assert_eq!(w64, Window { runs: 2, bytes: 3 << 20, stream_bytes: 1 << 20, pages: 4, stream_pages: 2 });
        let w8 = seen.since(70 - 7);
        assert_eq!(w8, Window { runs: 1, bytes: 2 << 20, stream_bytes: 0, pages: 2, stream_pages: 0 });
        seen.forget_before(63);
        assert_eq!(seen.since(0).runs, 1);
        let text = line(&w8, &w64, (5, 10 << 20), Some(4 << 20), Some((300, 900)));
        assert!(text.contains("last 8 frames 1 of 5 runs (2 of 10 MiB"), "{text}");
        assert!(text.contains("stream pool: runs marked 0 of 4 MiB (8), 1 (64)"), "{text}");
        assert!(text.contains("300 MiB mean, 900 most"), "{text}");
    }
}
