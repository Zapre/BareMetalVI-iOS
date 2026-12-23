//! Which recorded render and mesh pipelines the last runs asked for (`BAREMETAL_RENDER_WARM_USED`).
//!
//! The record file (`render_record`) only grows: every description any run ever asked for, in the
//! order of the first time. A run asks for about a third of them, and what the warm-up
//! (`render_warm`) makes and nobody asks for holds memory until a memory warning. The runs of one
//! owner resemble each other: of the shader pairs a run bound, the four runs before it had bound
//! 96 of 100 or more in most of them. So each run notes the keys it asks for, and the warm-up
//! makes only those of the last runs, the ones most runs used first.
//!
//! Format (`render-used.bin` beside the records): `BMRU` and a version byte, then 32-byte keys
//! (`render_key`) in the order asked for, each once a run; 32 zero bytes begin a run. Nothing
//! else is in it, so a file cut short loses one key, and a missing or foreign file means that
//! nothing is known: the warm-up then makes every record, as without the switch. So does a run
//! whose keys are no longer in the record file ([`of_this_file`]).

use crate::render_record::Hash;
use std::collections::{HashMap, HashSet};

const MAGIC: &[u8; 5] = b"BMRU\x01";
const RUN: Hash = [0; 32];
/// A run that asked for fewer never reached the world: it says nothing about the next one.
const FULL_RUN: usize = 256;
/// Of a run's keys, the quarters the record file must hold for the run to count ([`of_this_file`]).
const KNOWN_QUARTERS: usize = 3;
/// Runs the file keeps, and the most the switch can ask for.
pub(crate) const MOST_RUNS: usize = 8;

/// `BAREMETAL_RENDER_WARM_USED`: how many of the last runs count, 0 (off) to [`MOST_RUNS`].
pub(crate) fn runs_from(value: Option<&str>) -> usize {
    value.and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0).min(MOST_RUNS)
}

/// The runs of a file's bytes that reached the world, oldest first, at most [`MOST_RUNS`].
pub(crate) fn parse(file: &[u8]) -> Vec<Vec<Hash>> {
    let Some(body) = file.strip_prefix(MAGIC.as_slice()) else { return Vec::new() };
    let mut runs: Vec<Vec<Hash>> = Vec::new();
    for key in body.as_chunks::<32>().0 {
        if *key == RUN {
            runs.push(Vec::new());
        } else if let Some(run) = runs.last_mut() {
            run.push(*key);
        }
    }
    runs.retain(|run| run.len() >= FULL_RUN);
    runs.drain(..runs.len().saturating_sub(MOST_RUNS));
    runs
}

/// A file of these runs with a new one begun at its end.
pub(crate) fn file_of(runs: &[Vec<Hash>]) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    for run in runs {
        out.extend(RUN);
        run.iter().for_each(|key| out.extend(key));
    }
    out.extend(RUN);
    out
}

/// The keys the last `last` of `runs` asked for: those more of them asked for first, then in the
/// order the newest of them did. Empty: nothing known.
pub(crate) fn wanted(runs: &[Vec<Hash>], last: usize) -> Vec<Hash> {
    let runs = &runs[runs.len().saturating_sub(last)..];
    // Key: how many runs asked for it, and its place counted from the newest run's first key.
    let mut seen: HashMap<Hash, (usize, usize)> = HashMap::new();
    let mut place = 0;
    for run in runs.iter().rev() {
        let mut here = HashSet::new();
        for key in run {
            if here.insert(*key) {
                seen.entry(*key).or_insert((0, place)).0 += 1;
                place += 1;
            }
        }
    }
    let mut keys: Vec<_> = seen.into_iter().collect();
    keys.sort_by_key(|&(_, (runs, place))| (std::cmp::Reverse(runs), place));
    keys.into_iter().map(|(key, _)| key).collect()
}

/// The records to make, by their place in the file: those of `wanted`, in its order; every record
/// in the file's order where nothing is known.
pub(crate) fn plan(records: &[Hash], wanted: &[Hash]) -> Vec<usize> {
    if wanted.is_empty() {
        return (0..records.len()).collect();
    }
    let at: HashMap<&Hash, usize> = records.iter().enumerate().map(|(i, key)| (key, i)).collect();
    wanted.iter().filter_map(|key| at.get(key).copied()).collect()
}

/// The runs whose keys are for the most part in this record file. The host records what it is
/// asked for, so a run's keys are missing only when the file was replaced or the shaders were
/// translated anew: such a run says nothing about these records.
pub(crate) fn of_this_file(records: &[Hash], mut runs: Vec<Vec<Hash>>) -> Vec<Vec<Hash>> {
    let records: HashSet<&Hash> = records.iter().collect();
    runs.retain(|run| 4 * run.iter().filter(|key| records.contains(key)).count() >= KNOWN_QUARTERS * run.len());
    runs
}

/// What the warm-up of one launch makes, by place in the record file.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Launch {
    pub order: Vec<usize>,
    /// From here on `order` is made for the archive alone (`BAREMETAL_RENDER_WARM_ONCE`).
    pub planned: usize,
}

/// The launch after `runs`, of which the last `last` count; `done`: the keys of `render-once.bin`,
/// `None` without `BAREMETAL_RENDER_WARM_ONCE`.
pub(crate) fn launch(records: &[Hash], runs: Vec<Vec<Hash>>, last: usize, done: Option<&[Hash]>) -> Launch {
    let mut order = plan(records, &wanted(&of_this_file(records, runs), last));
    let planned = order.len();
    if let Some(done) = done {
        order.extend(once(records, &order, done));
    }
    Launch { order, planned }
}

/// `BAREMETAL_RENDER_WARM_ONCE`: the records not in `order` and not in `done`, by their place in the
/// file. They are made once, for the pipeline archive, and let go of: places no run has been to
/// yet, from a list made on the PC (`baremetal-gpu/examples/render_list.rs`).
pub(crate) fn once(records: &[Hash], order: &[usize], done: &[Hash]) -> Vec<usize> {
    let planned: HashSet<usize> = order.iter().copied().collect();
    let done: HashSet<&Hash> = done.iter().collect();
    (0..records.len()).filter(|at| !planned.contains(at) && !done.contains(&records[*at])).collect()
}

const ONCE_MAGIC: &[u8; 5] = b"BMRO\x01";

/// The keys of the file of those made once; none for a missing or foreign file.
pub(crate) fn parse_once(file: &[u8]) -> Vec<Hash> {
    file.strip_prefix(ONCE_MAGIC.as_slice()).map(|body| body.as_chunks::<32>().0.to_vec()).unwrap_or_default()
}

fn once_path() -> Option<std::path::PathBuf> {
    Some(crate::disk::dir()?.join("render-once.bin"))
}

/// The keys made once by earlier runs; `None` without the switch.
pub(crate) fn made_once() -> Option<Vec<Hash>> {
    if runs() == 0 || !baremetal_core::switches::RENDER_WARM_ONCE.on() {
        return None;
    }
    Some(parse_once(&std::fs::read(once_path()?).unwrap_or_default()))
}

impl Launch {
    /// The file of those made once after the first `turns` of `order`: the keys `before` and then
    /// what this launch made, planned or not (it is in the archive either way), each once. `None`
    /// if that adds nothing.
    fn once_file(&self, records: &[Hash], turns: usize, before: &[Hash]) -> Option<Vec<u8>> {
        let mut known: HashSet<Hash> = before.iter().copied().collect();
        let made = self.order.iter().take(turns).filter_map(|&at| records.get(at));
        let new: Vec<Hash> = made.filter(|key| known.insert(**key)).copied().collect();
        (!new.is_empty()).then(|| [ONCE_MAGIC.as_slice(), before.as_flattened(), new.as_flattened()].concat())
    }
}

/// Notes the first `turns` of `launch` as made once, after those of `before`. One that could not
/// be made is noted too: it is tried again only if a run asks for it. A run ended before this
/// makes them again, from the archive for the most part.
pub(crate) fn note_once(launch: &Launch, records: &[Hash], turns: usize, before: &[Hash]) {
    let (Some(path), Some(bytes)) = (once_path(), launch.once_file(records, turns, before)) else { return };
    let tmp = path.with_extension("tmp");
    let _ = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, &path));
}

/// What the app's room (`os_proc_available_memory`) lets the warm-up do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Room {
    /// Make more.
    Ample,
    /// Make no more; what waits stays for the first world frame to take.
    Tight,
    /// Let go of what waits as well.
    Short,
}

/// The compute warm-up's own line (`ready_compute`).
const TIGHT: usize = 2 << 30;
const SHORT: usize = 1 << 30;

/// [`Room`] of `available` bytes; a system that gives no number (macOS) has room.
pub(crate) fn room(available: Option<usize>) -> Room {
    match available {
        Some(bytes) if bytes < SHORT => Room::Short,
        Some(bytes) if bytes < TIGHT => Room::Tight,
        _ => Room::Ample,
    }
}

/// [`Room`] for a warm-up of `threads` threads, whether it makes every record or only those of the
/// last runs: 200 to 350 MiB of pipelines nobody had asked for stayed for a whole run while only the
/// second kind looked. None runs without threads, and none has anything to let go of.
pub(crate) fn room_for(threads: usize, available: Option<usize>) -> Room {
    if threads == 0 { Room::Ample } else { room(available) }
}

/// The file in the library cache.
fn path() -> Option<std::path::PathBuf> {
    Some(crate::disk::dir()?.join("render-used.bin"))
}

/// How many of the last runs count this run (`BAREMETAL_RENDER_WARM_USED`).
pub(crate) fn runs() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| runs_from(baremetal_core::switches::RENDER_WARM_USED.var().ok().as_deref()))
}

/// What this run noted, and the thread that writes it.
struct Notes {
    asked: HashSet<Hash>,
    tx: std::sync::mpsc::Sender<Hash>,
    before: Vec<Vec<Hash>>,
}

fn with_notes<R>(f: impl FnOnce(&mut Notes) -> R) -> Option<R> {
    static NOTES: std::sync::Mutex<Option<Notes>> = std::sync::Mutex::new(None);
    if runs() == 0 {
        return None;
    }
    let mut notes = NOTES.lock().unwrap_or_else(|e| e.into_inner());
    if notes.is_none() {
        let path = path()?;
        let before = parse(&std::fs::read(&path).unwrap_or_default());
        let begun = file_of(&before);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new().name("render-used".into()).spawn(move || write(&path, &begun, rx)).ok()?;
        *notes = Some(Notes { asked: HashSet::new(), tx, before });
    }
    notes.as_mut().map(f)
}

/// Notes that the host asked for the pipeline of `key` (once a run). Nothing without the switch.
pub(crate) fn note(key: &Hash) {
    with_notes(|n| {
        if n.asked.insert(*key) {
            let _ = n.tx.send(*key);
        }
    });
}

/// The runs before this one that the file holds; none without the switch.
pub(crate) fn runs_before() -> Vec<Vec<Hash>> {
    with_notes(|n| n.before.clone()).unwrap_or_default()
}

/// The writer thread: the file made anew with the runs it keeps, then each key as it comes. The
/// app is ended without notice, so nothing waits for an end of the run.
fn write(path: &std::path::Path, begun: &[u8], rx: std::sync::mpsc::Receiver<Hash>) {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, begun).and_then(|()| std::fs::rename(&tmp, path)).is_err() {
        return;
    }
    let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(path) else { return };
    for key in rx {
        if file.write_all(&key).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(i: usize) -> Hash {
        let mut key = [1; 32];
        key[..8].copy_from_slice(&(i as u64).to_le_bytes());
        key
    }

    /// Records nobody asked for yet are made once: not those the plan makes and not those an
    /// earlier run made, and all again if the file of them is lost.
    #[test]
    fn records_no_run_asked_for_are_made_once() {
        let records: Vec<Hash> = (1..7).map(key).collect();
        let order = plan(&records, &[key(3), key(1)]);
        assert_eq!(once(&records, &order, &[]), [1, 3, 4, 5]);
        let file = [ONCE_MAGIC.as_slice(), [key(2), key(5)].as_flattened(), &[9; 7]].concat();
        assert_eq!(parse_once(&file), [key(2), key(5)], "a cut key is not read");
        assert_eq!(once(&records, &order, &parse_once(&file)), [3, 5]);
        assert!(parse_once(b"other").is_empty());
        // Nothing known of the last runs: the plan has every record, so none is left for this.
        assert!(once(&records, &plan(&records, &[]), &[]).is_empty());
    }

    /// A record file made anew beside the notes of runs with the old one: every record is made,
    /// not none; and one run with the new file is enough to know again, whatever older runs asked for.
    #[test]
    fn notes_of_another_record_file_say_nothing() {
        let records = run(10_000..13_000);
        let old: Vec<_> = (0..4).map(|_| run(0..1000)).collect();
        let all: Vec<usize> = (0..3000).collect();
        assert_eq!(launch(&records, old.clone(), 4, None), Launch { order: all.clone(), planned: 3000 });
        assert_eq!(launch(&records, old.clone(), 4, Some(&run(0..1000))), Launch { order: all.clone(), planned: 3000 });
        // A few pipelines the change left as they were do not make an old run count.
        let few = run((0..900).chain(10_000..10_100));
        assert_eq!(launch(&records, vec![few], 4, None).order, all);
        let since = [old, vec![run(10_500..11_500)]].concat();
        assert_eq!(launch(&records, since, 4, None).order, (500..1500).collect::<Vec<_>>());
        // A file that lost a few records is still the runs' own.
        assert_eq!(launch(&run(100..3000), vec![run(0..1000)], 4, None).order, (0..900).collect::<Vec<_>>());
    }

    /// Launch after launch with `BAREMETAL_RENDER_WARM_ONCE`: what the first one made, knowing
    /// nothing, is not made again by the second.
    #[test]
    fn each_record_is_made_once_beside_those_the_last_runs_asked_for() {
        let mut records = run(0..3000);
        let (mut runs, mut done, mut made) = (Vec::new(), Vec::new(), Vec::new());
        for turn in 0..5 {
            if turn == 3 {
                records.extend(run(3000..3200));
            }
            let l = launch(&records, runs.clone(), 4, Some(&done));
            if let Some(file) = l.once_file(&records, l.order.len(), &done) {
                done = parse_once(&file);
            }
            made.push((l.planned, l.order.len() - l.planned));
            runs.push(run(500..1500));
        }
        assert_eq!(made, [(3000, 0), (1000, 0), (1000, 0), (1000, 200), (1000, 0)]);
        assert_eq!(done, run(0..3200), "each noted once");
        let l = launch(&records, Vec::new(), 4, Some(&[]));
        assert_eq!(l.once_file(&records, 3200, &done), None);
        // A launch stopped early notes only what it came to.
        assert_eq!(parse_once(&l.once_file(&records, 7, &[]).expect("something new")), run(0..7));
    }

    fn run(keys: impl IntoIterator<Item = usize>) -> Vec<Hash> {
        keys.into_iter().map(key).collect()
    }

    #[test]
    fn the_switch_is_off_unless_a_count_of_runs_is_given() {
        assert_eq!(runs_from(None), 0);
        assert_eq!(runs_from(Some("")), 0);
        assert_eq!(runs_from(Some("on")), 0);
        assert_eq!(runs_from(Some(" 4 ")), 4);
        assert_eq!(runs_from(Some("99")), MOST_RUNS);
    }

    #[test]
    fn a_file_reads_back_and_leaves_out_runs_that_never_reached_the_world() {
        let (a, b) = (run(0..300), run(100..400));
        let mut file = file_of(&[a.clone(), run(0..FULL_RUN - 1), b.clone()]);
        // The run begun at the end has asked for nothing yet.
        assert_eq!(parse(&file), [a.clone(), b.clone()]);
        // A key cut short is left out, and so are the runs' ends of a file cut anywhere.
        file.extend(&key(7)[..9]);
        assert_eq!(parse(&file), [a, b]);
    }

    #[test]
    fn a_missing_or_foreign_file_knows_nothing() {
        assert!(parse(b"").is_empty());
        assert!(parse(&[7; 32 * 400]).is_empty());
        assert!(parse(&[MAGIC.as_slice(), &[7; 32 * 400]].concat()).is_empty(), "keys before any run");
        assert!(wanted(&[], 4).is_empty());
    }

    #[test]
    fn the_file_keeps_a_bounded_number_of_runs() {
        let runs: Vec<_> = (0..20).map(|i| run(i * 1000..i * 1000 + 300)).collect();
        let kept = parse(&file_of(&runs));
        assert_eq!(kept, runs[20 - MOST_RUNS..]);
    }

    #[test]
    fn what_more_runs_asked_for_comes_first_then_the_newest_runs_order() {
        let runs = [run([90, 91, 1]), run([5, 1, 2]), run([3, 2, 1])];
        assert_eq!(wanted(&runs, 2), run([2, 1, 3, 5]), "the oldest run does not count");
        assert_eq!(wanted(&runs, 1), run([3, 2, 1]));
        assert_eq!(wanted(&runs, 8), run([1, 2, 3, 5, 90, 91]));
        // Asked for twice in one run is once.
        assert_eq!(wanted(&[run([4, 4, 4]), run([6, 7])], 2), run([6, 7, 4]));
    }

    #[test]
    fn only_wanted_records_are_made_and_all_of_them_where_nothing_is_known() {
        let records = run([10, 11, 12, 13]);
        assert_eq!(plan(&records, &[]), [0, 1, 2, 3]);
        // One another build recorded is no record of this file.
        assert_eq!(plan(&records, &run([13, 99, 10])), [3, 0]);
    }

    #[test]
    fn little_room_stops_the_making_and_less_lets_go() {
        assert_eq!(room(None), Room::Ample);
        assert_eq!(room(Some(3 << 30)), Room::Ample);
        assert_eq!(room(Some(TIGHT)), Room::Ample);
        assert_eq!(room(Some(TIGHT - 1)), Room::Tight);
        assert_eq!(room(Some(SHORT)), Room::Tight);
        assert_eq!(room(Some(SHORT - 1)), Room::Short);
        // A warm-up heeds it without `BAREMETAL_RENDER_WARM_USED` too, as here.
        for (available, left) in [(TIGHT, Room::Ample), (SHORT, Room::Tight), (SHORT - 1, Room::Short)] {
            assert_eq!(room_for(2, Some(available)), left);
            assert_eq!(room_for(0, Some(available)), Room::Ample, "there is no warm-up");
        }
    }

    #[test]
    fn the_writer_keeps_the_runs_before_and_adds_this_ones_keys() {
        let dir = tempfile::tempdir().expect("a folder");
        let path = dir.path().join("render-used.bin");
        let before = run(0..300);
        let (tx, rx) = std::sync::mpsc::channel();
        let now = run(50..350);
        now.iter().for_each(|k| tx.send(*k).expect("sent"));
        drop(tx);
        write(&path, &file_of(std::slice::from_ref(&before)), rx);
        assert_eq!(parse(&std::fs::read(&path).expect("written")), [before, now]);
    }
}
