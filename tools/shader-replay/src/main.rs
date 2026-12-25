//! `shader-replay`: runs one translated compute program on the PC's D3D12, WARP first and the
//! GPU only after WARP finished it, each dispatch in a child process killed at a deadline. See
//! README.md for the safety model and the run spec. Windows only.
//!
//! Everything it writes (containers, DXIL, outputs) is game data and goes under
//! `<BAREMETAL_IOS_WORK>/replay/`, never into the repository.

// `rustfmt::skip`: `cargo fmt` here must not reformat that file (another crate's).
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../../crates/baremetal-gpu/src/native/options.rs"]
mod options;

#[cfg(windows)]
#[allow(non_upper_case_globals)]
mod agility;
mod corpus;
mod settings;
mod translate;

#[cfg(windows)]
mod child;
#[cfg(windows)]
mod d3d;
#[cfg(windows)]
mod mesh;
#[cfg(windows)]
mod parent;
mod spec;

use std::path::{Path, PathBuf};

use settings::Settings;

pub fn replay_root() -> PathBuf {
    work_dir().join("replay")
}

/// The folder for this PC's own files (tools/ios/ios_env.py has the same rule).
pub fn work_dir() -> PathBuf {
    std::env::var_os("BAREMETAL_IOS_WORK").map_or_else(
        || {
            let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
            PathBuf::from(home.unwrap_or_default()).join("BareMetalVI-iOS-work")
        },
        PathBuf::from,
    )
}

fn usage(why: &str) -> ! {
    eprintln!(
        "{why}\n\
usage:\n  \
shader-replay find <hash prefix> [--corpus <file>]\n  \
shader-replay translate <hash|container file> [--out <dir>] [--no-phone-env] [--env <file>]... [--set NAME=VALUE]... [--corpus <file>]\n  \
shader-replay run <spec.toml> [--out <dir>] [--hardware] [--timeout <s>] [--set NAME=VALUE]... [--env <file>]...\n  \
shader-replay mesh [<vertices>,<primitives>]... [--out <dir>] [--timeout <s>] [--set NAME=VALUE]... [--env <file>]...\n  \
shader-replay mesh-pipelines <folder> <list file> [--out <dir>] [--set NAME=VALUE]... [--env <file>]...\n  \
shader-replay diff <run dir A> <run dir B>"
    );
    std::process::exit(2);
}

/// Common options: settings, corpus, output folder.
pub struct Common {
    pub settings: Settings,
    pub phone_env: bool,
    pub corpus: PathBuf,
    pub out: Option<PathBuf>,
    pub rest: Vec<String>,
    pub flags: Vec<String>,
    pub timeout: Option<f64>,
}

fn parse_common(args: impl Iterator<Item = String>) -> Common {
    let mut args = args.peekable();
    let mut c = Common {
        settings: Settings::default(),
        phone_env: true,
        corpus: corpus::default_corpus(),
        out: None,
        rest: Vec::new(),
        flags: Vec::new(),
        timeout: None,
    };
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .unwrap_or_else(|| usage(&format!("{arg} needs a value")))
        };
        match arg.as_str() {
            "--env" => c.settings.files.push(PathBuf::from(value())),
            "--set" => {
                let v = value();
                let pair = settings::parse_line(&v)
                    .unwrap_or_else(|| usage(&format!("--set {v}: not NAME=VALUE")));
                c.settings.sets.push(pair);
            }
            "--corpus" => c.corpus = PathBuf::from(value()),
            "--out" => c.out = Some(PathBuf::from(value())),
            "--timeout" => {
                c.timeout = Some(
                    value()
                        .parse()
                        .unwrap_or_else(|_| usage("--timeout needs seconds")),
                )
            }
            "--no-phone-env" => c.phone_env = false,
            f if f.starts_with("--") => c.flags.push(f.to_string()),
            _ => c.rest.push(arg),
        }
    }
    c
}

/// Refuses an output folder inside the repository: outputs are game data.
pub fn check_out(dir: &Path) -> PathBuf {
    let abs = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    let s = abs
        .display()
        .to_string()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let repo = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let repo = std::path::absolute(repo).and_then(std::fs::canonicalize);
    let repo = repo.map(|r| r.display().to_string().replace('\\', "/").to_ascii_lowercase());
    if repo.is_ok_and(|r| s.starts_with(r.trim_start_matches("//?/"))) {
        usage(&format!(
            "{}: outputs are game data and may not go into the repository",
            abs.display()
        ));
    }
    std::fs::create_dir_all(&abs).unwrap_or_else(|e| usage(&format!("{}: {e}", abs.display())));
    abs
}

/// The settings a command applies: the phone's two files first (unless `--no-phone-env`), then
/// the spec's and the command line's.
pub fn layered(
    phone: bool,
    extra_files: &[PathBuf],
    c: &Settings,
    spec_sets: &[(String, String)],
) -> Settings {
    let mut s = Settings::default();
    if phone {
        s.files
            .extend(settings::phone_files());
    }
    s.files.extend(extra_files.iter().cloned());
    s.files.extend(c.files.iter().cloned());
    s.sets.extend(spec_sets.iter().cloned());
    s.sets.extend(c.sets.iter().cloned());
    s
}

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(cmd) = args.next() else {
        usage("no command")
    };
    match cmd.as_str() {
        "find" => {
            let c = parse_common(args);
            let Some(prefix) = c.rest.first() else {
                usage("find needs a hash prefix")
            };
            let (found, count) = corpus::find(&c.corpus, prefix).unwrap_or_else(|e| usage(&e));
            println!("{} containers read; {} match {prefix}", count, found.len());
            for (h, b) in &found {
                println!("{h}  {} bytes", b.len());
            }
        }
        "translate" => {
            let c = parse_common(args);
            let Some(what) = c.rest.first() else {
                usage("translate needs a hash or a container file")
            };
            let s = layered(c.phone_env, &[], &c.settings, &[]);
            let pairs = s.apply().unwrap_or_else(|e| usage(&e));
            let (hash, container) = corpus::load(&c.corpus, what).unwrap_or_else(|e| usage(&e));
            let out = check_out(
                &c.out
                    .clone()
                    .unwrap_or_else(|| replay_root().join(&hash).join("translate")),
            );
            let _ = write_translation(&out, &hash, &container, &pairs);
        }
        #[cfg(windows)]
        "run" => parent::run(parse_common(args)),
        #[cfg(windows)]
        "child" => child::main(args.collect()),
        // The translator's own counted mesh program drawn with the mesh counts option off and on.
        #[cfg(windows)]
        "mesh" => mesh::run(parse_common(args)),
        #[cfg(windows)]
        "mesh-child" => mesh::child(args.collect()),
        // Mesh containers translated and made pipelines of by the GPU's driver; nothing is drawn.
        #[cfg(windows)]
        "mesh-pipelines" => mesh::pipelines(parse_common(args)),
        // Creates each device (no work is submitted) and says whether it runs SM 6.6.
        #[cfg(windows)]
        "probe" => {
            println!(
                "Agility D3D12Core.dll beside the executable: {}",
                agility::present()
            );
            agility::warp_detail();
            for (name, warp) in [("warp", true), ("hardware", false)] {
                match baremetal_shader::emit::host::Host::new(warp) {
                    Ok(_) => println!("{name}: SM 6.6 device ok"),
                    Err(e) => println!("{name}: {e}"),
                }
            }
            for m in ["d3d10warp.dll", "D3D12Core.dll", "d3d12.dll"] {
                println!(
                    "loaded {m}: {}",
                    agility::module_path(m).unwrap_or_else(|| "(not loaded)".into())
                );
            }
        }
        "diff" => {
            let c = parse_common(args);
            let [a, b] = &c.rest[..] else {
                usage("diff needs two run folders")
            };
            diff(Path::new(a), Path::new(b));
        }
        _ => usage(&format!("unknown command {cmd}")),
    }
}

/// Writes the container, its DXIL, the summary and the disassemblies into `out`; returns the
/// translation's DXIL hash (16 hex) or the refusal.
pub fn write_translation(
    out: &Path,
    hash: &str,
    container: &[u8],
    pairs: &[(String, String)],
) -> Result<String, String> {
    let _ = std::fs::write(out.join("container.bin"), container);
    let _ = std::fs::write(out.join("gfx10.txt"), translate::gfx10_text(container));
    match translate::translate(container) {
        Ok(s) => {
            let dxil = out.join("shader.dxil");
            let _ = std::fs::write(&dxil, &s.dxil);
            let summary = translate::summary(hash, container, &s, pairs);
            let _ = std::fs::write(out.join("summary.txt"), &summary);
            if let Some(text) = translate::dxil_text(&dxil) {
                let _ = std::fs::write(out.join("dxil.txt"), text);
            }
            println!("{summary}");
            println!("written to {}", out.display());
            Ok(blake3::hash(&s.dxil).to_hex()[..16].to_string())
        }
        Err(e) => {
            let _ = std::fs::write(out.join("summary.txt"), format!("refused: {e}\n"));
            println!("{hash}: refused: {e}");
            Err(e)
        }
    }
}

/// Compares the saved outputs of two runs (or two attempt folders): per output file, the count of
/// differing dwords and the first offsets.
fn diff(a: &Path, b: &Path) {
    let outs = |d: &Path| -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(d.join("out"))
            .or_else(|_| std::fs::read_dir(d))
            .map(|r| {
                r.flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|x| x == "bin"))
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    };
    let (la, lb) = (outs(a), outs(b));
    if la.is_empty() {
        usage(&format!("{}: no outputs (*.bin under out/)", a.display()));
    }
    let words = |p: &Path| -> Vec<u32> {
        std::fs::read(p)
            .map(|b| {
                b.chunks(4)
                    .map(|c| {
                        let mut w = [0u8; 4];
                        w[..c.len()].copy_from_slice(c);
                        u32::from_le_bytes(w)
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut total = 0usize;
    for pa in &la {
        let name = pa.file_name().unwrap();
        let Some(pb) = lb.iter().find(|p| p.file_name() == Some(name)) else {
            println!("{:<28} only in A", name.to_string_lossy());
            continue;
        };
        let (wa, wb) = (words(pa), words(pb));
        let n = wa.len().max(wb.len());
        let differ: Vec<usize> = (0..n).filter(|&i| wa.get(i) != wb.get(i)).collect();
        total += differ.len();
        let first: Vec<String> = differ
            .iter()
            .take(8)
            .map(|&i| {
                format!(
                    "{:#x}: {:08x} vs {:08x}",
                    i * 4,
                    wa.get(i).copied().unwrap_or(0),
                    wb.get(i).copied().unwrap_or(0)
                )
            })
            .collect();
        println!(
            "{:<28} {} dwords (A) / {} (B): {} differ{}{}",
            name.to_string_lossy(),
            wa.len(),
            wb.len(),
            differ.len(),
            if first.is_empty() { "" } else { "; first at " },
            first.join(", ")
        );
    }
    for pb in &lb {
        if !la.iter().any(|p| p.file_name() == pb.file_name()) {
            println!(
                "{:<28} only in B",
                pb.file_name().unwrap().to_string_lossy()
            );
        }
    }
    println!("total differing dwords: {total}");
}
