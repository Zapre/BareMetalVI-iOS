//! Turns a PC run's record of the title's pipeline creations into the files the phone's render
//! warm-up reads (`BAREMETAL_RENDER_WARM`), for places the player has not been to yet.
//!
//! usage: render_list <record folder> <out folder> [--drawn <drawn-pipelines.txt>] [--known <render-pipelines.bin>] [--all] [--threads <n>] [--libraries <library-cache>] [--current <render-pipelines.bin>]
//!
//! Reads `created-pipelines.bin` and `created-shaders.bin` in the record folder (`compile_once_list`
//! says what they are) and writes `render-pipelines.bin` and `render-dxil/` to the out folder: the
//! vertex and mesh pipelines the run's draws used (`--drawn`; every created one with `--all`),
//! described as the phone's host describes them (`native::render_list`). With `--known`, a phone's
//! own record: its records stay first, only what it lacks is added, and the count of its records
//! found among the described ones says whether the switches this tool ran with are the phone's.
//! With `--libraries`, a copy of the phone's shader libraries: those the pipelines need that are
//! not in it are noted under `<out folder>/missing`; `prebake --misses <out folder>` makes them.
//! With `--current`, the file of an earlier `--all` run with the same switches: known records that
//! are not in it are left out. Those are descriptions of older translators or other switches, which
//! the phone makes at every launch and never asks for; one left out wrongly is recorded again when
//! it is asked for.
//! Run it with the phone's `BAREMETAL_*` shader switches in the environment. The files are game
//! data: they stay on the PC or go to the phone through the sync, never into a repository.

use baremetal_gpu::native::compile_list::{self as list, Kind, Listed};
use baremetal_gpu::native::render_list::{Described, Describer, Libraries};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

#[allow(dead_code)]
#[path = "compile_once_list.rs"]
mod once_list;

type Outcome = (Vec<(usize, Described)>, BTreeMap<String, usize>, HashMap<String, bool>);

/// Describes the listed pipelines `work` gives out by their place and writes their programs.
fn describe(work: &std::sync::Mutex<std::vec::IntoIter<usize>>, listed: &[Listed], containers: &HashMap<String, &[u8]>, store: &Path, libraries: Option<Libraries>) -> Outcome {
    let (mut describer, mut made, mut refused) = (Describer::new(libraries), Vec::new(), BTreeMap::<String, usize>::new());
    loop {
        let Some(at) = work.lock().expect("no thread panicked").next() else { return (made, refused, describer.libraries()) };
        match describer.describe(&listed[at], containers) {
            Ok(described) => made.push((at, described)),
            Err(why) => *refused.entry(why.chars().take(70).collect()).or_default() += 1,
        }
        for (name, dxil) in describer.programs() {
            let path = store.join(name);
            if !path.exists() {
                std::fs::write(&path, dxil).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            }
        }
    }
}

fn main() -> Result<(), String> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut option = |name: &str| {
        let at = args.iter().position(|a| a == name)?;
        let value = args.get(at + 1).cloned();
        args.drain(at..(at + 2).min(args.len()));
        value
    };
    let (drawn, known, libraries) = (option("--drawn"), option("--known"), option("--libraries"));
    let current = option("--current");
    let threads = option("--threads").and_then(|n| n.parse::<usize>().ok()).unwrap_or(2).clamp(1, 16);
    let all = args.iter().position(|a| a == "--all").map(|at| args.remove(at)).is_some();
    let [from, out] = args.as_slice() else {
        return Err("usage: render_list <record folder> <out folder> [--drawn <file>] [--known <render-pipelines.bin>] [--all] [--threads <n>] [--libraries <library-cache>] [--current <render-pipelines.bin>]".into());
    };
    let (from, out) = (PathBuf::from(from), PathBuf::from(out));
    let read = |path: &Path| std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()));
    let (pipelines, shaders) = (read(&from.join(list::PIPELINES))?, read(&from.join(list::SHADERS))?);
    let (listed, containers) = (list::records(&pipelines), list::containers(&shaders));
    let known_file = known.map(|k| read(Path::new(&k))).transpose()?.unwrap_or_default();
    let known: HashSet<[u8; 32]> = baremetal_metal::render_record::keys(&known_file).into_iter().collect();

    let drawn: HashSet<String> = match drawn {
        Some(file) => String::from_utf8_lossy(&read(Path::new(&file))?).lines().map(|l| l.trim().to_owned()).collect(),
        None => HashSet::new(),
    };
    let mut seen = HashSet::new();
    let graphics = listed.iter().enumerate().filter(|(_, l)| l.kind() != Some(Kind::Compute) && l.state.is_some());
    let wanted: Vec<usize> = graphics
        .filter(|(_, l)| {
            let keys = [false, true].map(|stand_ins| once_list::key::of(&l.shaders, l.state.as_deref(), stand_ins));
            (all || keys.iter().any(|k| drawn.contains(k))) && seen.insert(keys[0].clone())
        })
        .map(|(at, _)| at)
        .collect();
    println!("{} creations, {} drawn keys given, {} different graphics pipelines to describe", listed.len(), drawn.len(), wanted.len());

    let store = out.join("render-dxil");
    std::fs::create_dir_all(&store).map_err(|e| format!("{}: {e}", store.display()))?;
    let started = std::time::Instant::now();
    let work = std::sync::Mutex::new(wanted.into_iter());
    let (work, listed, containers, store) = (&work, &listed, &containers, &store);
    let folder = || libraries.as_ref().map(|l| Libraries::new(PathBuf::from(l), out.clone())).transpose();
    folder()?;
    let results: Vec<Outcome> = std::thread::scope(|s| {
        let run = || describe(work, listed, containers, store, folder().expect("read a moment ago"));
        let start = || std::thread::Builder::new().stack_size(64 << 20).spawn_scoped(s, run);
        let running: Vec<_> = (0..threads).map(|_| start().expect("a thread")).collect();
        running.into_iter().map(|t| t.join().expect("described")).collect()
    });
    let (mut made, mut refused, mut needed) = (Vec::new(), BTreeMap::<String, usize>::new(), HashMap::new());
    for (some, why, libraries) in results {
        made.extend(some);
        needed.extend(libraries);
        why.into_iter().for_each(|(k, n)| *refused.entry(k).or_default() += n);
    }
    made.sort_by_key(|m| m.0);
    let mut keys = known.clone();
    let described: HashSet<[u8; 32]> = made.iter().map(|m| m.1.0).collect();
    let new: Vec<Described> = made.into_iter().map(|m| m.1).filter(|m| keys.insert(m.0)).collect();
    println!(
        "{} described in {:.0} s, {} of them new; of the phone's {} records {} are among them",
        described.len(),
        started.elapsed().as_secs_f64(),
        new.len(),
        known.len(),
        known.iter().filter(|k| described.contains(*k)).count()
    );
    if libraries.is_some() {
        println!("{} libraries needed, {} not in the folder given", needed.len(), needed.values().filter(|there| !**there).count());
    }
    refused.iter().for_each(|(why, n)| println!("  not described: {n} x {why}"));
    let mut file = baremetal_metal::render_record::file_of(&new);
    if !known.is_empty() {
        // The phone's own records first, then the new ones without their file's head.
        let head = baremetal_metal::render_record::file_of(&[]).len();
        let kept = match &current {
            Some(path) => {
                let current: HashSet<[u8; 32]> = baremetal_metal::render_record::keys(&read(Path::new(path))?).into_iter().collect();
                let kept = baremetal_metal::render_record::only(&known_file, &|key| current.contains(key));
                println!("{} of the phone's records are of the current form and kept", baremetal_metal::render_record::keys(&kept).len());
                kept
            }
            None => known_file,
        };
        file = [kept.as_slice(), &file[head..]].concat();
    }
    let path = out.join("render-pipelines.bin");
    std::fs::write(&path, &file).map_err(|e| format!("{}: {e}", path.display()))?;
    println!("wrote {} ({} KiB)", path.display(), file.len() >> 10);
    Ok(())
}
