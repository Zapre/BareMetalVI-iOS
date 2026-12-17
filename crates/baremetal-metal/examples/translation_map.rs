//! Makes the native host's translation map on the PC (`baremetal-gpu`'s `shader_cache`, "The
//! translation map"): every container translated as a phone's run translates it, keyed and encoded
//! by the run's own files (`native_entry.rs` and `native/options.rs` of `baremetal-gpu`, built in
//! here), into `<out>/<translator>/xx/yyyy...`, the folder and names the phone reads.
//!
//! ```text
//! cargo run --release -p baremetal-metal --example translation_map -- <containers> --out <map folder>
//!     [--env <file>]... [--set NAME=VALUE]... [-j N]
//! ```
//!
//! `<containers>`: a folder of containers, one a file (a phone's kept containers), or one file of
//! containers, each behind its 32-bit length, after an 8-byte tag (a shader corpus dump). `--env`:
//! a settings file as the phone reads one (`NAME=VALUE` lines, `#` comments): the switches the
//! phone runs with, which choose the translator's folder and every entry's key. `--set` after
//! them, for one more (`BAREMETAL_SHADER_HEAP_KIND_GUARD=1` for the guarded entries, which share
//! the folder). An entry already there is left alone. Prints the folder and counts only.
//!
//! The phone's own GPU answers one setting: it has 64-bit image atomics (Apple8 and later), so no
//! lock words unless `BAREMETAL_ATOMIC_LOCKS=1`. Two settings the phone adds per container are not
//! made here, and the tool refuses to run with their switches on: the structure builder's fences
//! (`BAREMETAL_BVH_BUILDER`) and the real-time exposure step (`BAREMETAL_EXPOSURE_REALTIME`).
//!
//! The containers and the map are game data: keep them outside the repo.

#[allow(dead_code)]
#[path = "../../baremetal-gpu/src/native_entry.rs"]
mod native_entry;
#[allow(dead_code)]
#[path = "../../baremetal-gpu/src/native/options.rs"]
mod options;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

fn main() {
    let mut args = std::env::args().skip(1);
    let (mut input, mut out, mut jobs) = (None, None, 4usize);
    let mut settings: Vec<(String, String)> = Vec::new();
    while let Some(arg) = args.next() {
        let mut value = || args.next().unwrap_or_else(|| usage(&format!("{arg} needs a value")));
        match arg.as_str() {
            "--out" => out = Some(PathBuf::from(value())),
            "-j" => jobs = value().parse().unwrap_or_else(|_| usage("-j needs a number")),
            "--env" => settings.extend(read_env(Path::new(&value()))),
            "--set" => settings.extend(parse_line(&value())),
            _ if input.is_none() && !arg.starts_with('-') => input = Some(PathBuf::from(arg)),
            _ => usage(&format!("not understood: {arg}")),
        }
    }
    let (Some(input), Some(out)) = (input, out) else { usage("a containers path and --out are needed") };
    for (name, value) in &settings {
        // SAFETY: before any thread starts and before anything reads the environment.
        unsafe { std::env::set_var(name, value) };
    }
    for unmodelled in ["BAREMETAL_BVH_BUILDER", "BAREMETAL_EXPOSURE_REALTIME"] {
        if std::env::var_os(unmodelled).is_some_and(|v| !v.is_empty() && v != "0") {
            usage(&format!("{unmodelled} is on: the phone's options for some containers would differ from these"));
        }
    }
    let locks = options::locks_wanted(std::env::var("BAREMETAL_ATOMIC_LOCKS").ok().as_deref(), true);
    let o = options::native_options(locks);
    let (base, text) = (o, format!("{o:?}"));
    let containers = read_containers(&input);
    let dir = out.join(native_entry::build_folder());
    let started = Instant::now();
    let next = AtomicUsize::new(0);
    // Written, already there, refusals among those written (the phone keeps refusals too), bytes.
    let (written, there, refused, bytes) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0), AtomicU64::new(0));
    std::thread::scope(|s| {
        for _ in 0..jobs.max(1) {
            s.spawn(|| {
                while let Some(container) = containers.get(next.fetch_add(1, Relaxed)) {
                    // Keyed and translated as the run keys it: the mesh counts option for mesh
                    // programs alone (`options::for_container`).
                    let o = options::for_container(container, o);
                    let text = if o == base { text.clone() } else { format!("{o:?}") };
                    // An entry already there is not made again.
                    let file = dir.join(native_entry::map_name(container, &text));
                    if file.is_file() {
                        there.fetch_add(1, Relaxed);
                        continue;
                    }
                    let translate = |c: &[u8]| baremetal_shader::emit::translate_with(c, o).map_err(|e| e.to_string());
                    let (_, entry) = native_entry::map_entry(container, &text, translate);
                    if entry.get(32..36) == Some(b"VSHE") {
                        refused.fetch_add(1, Relaxed);
                    }
                    write(&file, &entry);
                    written.fetch_add(1, Relaxed);
                    bytes.fetch_add(entry.len() as u64, Relaxed);
                }
            });
        }
    });
    println!("translator   {}", native_entry::build_folder());
    println!("map          {}", dir.display());
    println!("options      blake3 {}", &blake3::hash(text.as_bytes()).to_hex()[..16]);
    println!(
        "containers   {} in {:.0} s: {} written ({} refusals among them, {} MB), {} already there",
        containers.len(),
        started.elapsed().as_secs_f64(),
        written.load(Relaxed),
        refused.load(Relaxed),
        bytes.load(Relaxed) >> 20,
        there.load(Relaxed)
    );
}

fn usage(why: &str) -> ! {
    eprintln!("{why}\nusage: translation_map <containers> --out <map folder> [--env <file>]... [--set NAME=VALUE]... [-j N]");
    std::process::exit(2);
}

/// The `NAME=VALUE` lines of a settings file.
fn read_env(path: &Path) -> Vec<(String, String)> {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| usage(&format!("{}: {e}", path.display())));
    text.lines().filter_map(parse_line).collect()
}

fn parse_line(line: &str) -> Option<(String, String)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (name, value) = line.split_once('=')?;
    Some((name.trim().to_string(), value.trim().to_string()))
}

/// The containers in `path`: a folder of them, or a dump of them behind their lengths.
fn read_containers(path: &Path) -> Vec<Vec<u8>> {
    if path.is_dir() {
        let mut files: Vec<PathBuf> =
            std::fs::read_dir(path).expect("the containers folder").flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
        files.sort();
        return files.iter().filter_map(|p| std::fs::read(p).ok()).collect();
    }
    let bytes = std::fs::read(path).unwrap_or_else(|e| usage(&format!("{}: {e}", path.display())));
    let mut containers = Vec::new();
    let mut at = 8;
    while let Some(len) = bytes.get(at..at + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize) {
        at += 4;
        let Some(container) = bytes.get(at..at + len) else { break };
        containers.push(container.to_vec());
        at += len;
    }
    containers
}

/// Writes `bytes` to `file` through a temporary name beside it.
fn write(file: &Path, bytes: &[u8]) {
    let dir = file.parent().expect("an entry's folder");
    std::fs::create_dir_all(dir).expect("the map's folder");
    let tmp = dir.join(format!(".tmp-{}-{:?}", std::process::id(), std::thread::current().id()));
    std::fs::write(&tmp, bytes).expect("an entry written");
    std::fs::rename(&tmp, file).expect("an entry put in place");
}
