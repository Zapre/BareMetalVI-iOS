//! The storage report and the plan of 'Clean' for a folder on the PC laid out as the app's
//! container: `<dir>/Documents`, `<dir>/Caches`, `<dir>/tmp`.
//!
//!     cargo run -p baremetal-ios --example storage_cli -- <dir> <build16>
//!
//! Nothing is removed: it prints what the app would log at launch and at the first tap of 'Clean'.

use baremetal_ios::storage::{Context, Entry, plan, plan_lines, report};
use std::path::Path;

fn walk(root: &Path, dir: &Path, name: &str, out: &mut Vec<Entry>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(root, &path, name, out);
        } else if let (Ok(relative), Ok(meta)) = (path.strip_prefix(root), entry.metadata()) {
            out.push(Entry {
                path: format!("{name}/{}", relative.to_string_lossy().replace('\\', "/")),
                bytes: meta.len(),
                modified: meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs()),
            });
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("usage: storage_cli <dir with Documents, Caches, tmp> <build16>");
        std::process::exit(2);
    }
    let dir = Path::new(&args[0]);
    let mut entries = Vec::new();
    for name in ["Documents", "Caches", "tmp"] {
        walk(&dir.join(name), &dir.join(name), name, &mut entries);
    }
    for line in report(&entries, None) {
        println!("{line}");
    }
    let docs = dir.join("Documents");
    let listed = baremetal_ios::sync::kept_paths(&docs);
    let (verified, pushed) = (
        baremetal_ios::sync::verified_uploads(&docs),
        baremetal_ios::sync::pushed_once(&docs),
    );
    let (removals, notes) = plan(
        &entries,
        &Context {
            build: &args[1],
            listed: listed.as_ref(),
            verified: &verified,
            pushed: &pushed,
            now: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
            keep_reports: 6,
            pid: std::process::id(),
        },
    );
    for line in plan_lines(&removals).into_iter().chain(notes) {
        println!("{line}");
    }
}
