//! With the `selftest` feature: makes the GPU tests of `tests/*.rs` callable from the library
//! (`src/selftest.rs`), for a host where cargo's test executables cannot run (an iOS app).
//!
//! Each test file is copied into `OUT_DIR` with its `#[test]` functions made public and its
//! `mod common;` pointed at the one shared copy, and a table of every test and of every fixture
//! (`tests/fixtures/*.dxil`, embedded) is written beside them. The tests themselves are not
//! changed: the same files still build as cargo's integration tests. Without the feature this
//! script does nothing.

use std::fmt::Write as _;
use std::path::Path;

const FILES: [&str; 4] = ["autorelease", "mesh", "render", "resources"];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var_os("CARGO_FEATURE_SELFTEST").is_none() {
        return;
    }
    println!("cargo:rerun-if-changed=tests");
    let root = std::env::var("CARGO_MANIFEST_DIR").unwrap().replace('\\', "/");
    let out = std::env::var("OUT_DIR").unwrap().replace('\\', "/");
    let folder = format!("{out}/selftest");
    std::fs::create_dir_all(&folder).unwrap();

    let mut table = String::new();
    let _ = writeln!(table, "#[allow(dead_code, unused_imports)]\n#[path = \"{root}/tests/common/mod.rs\"]\npub mod common;");
    let mut tests = Vec::new();
    for file in FILES {
        let text = std::fs::read_to_string(format!("{root}/tests/{file}.rs")).unwrap();
        let mut made = String::with_capacity(text.len() + 256);
        // The next `fn` line belongs to a `#[test]`: it is made public and listed.
        let mut pending = false;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed == "mod common;" {
                made.push_str("use super::common;\n");
            } else if trimmed == "#[test]" {
                pending = true;
            } else if pending && trimmed.starts_with("fn ") {
                let name = trimmed["fn ".len()..].split('(').next().unwrap().trim().to_owned();
                made.push_str("pub ");
                made.push_str(trimmed);
                made.push('\n');
                tests.push((file, name));
                pending = false;
            } else {
                made.push_str(line);
                made.push('\n');
            }
        }
        assert!(!pending, "tests/{file}.rs: a #[test] with no fn after it");
        std::fs::write(format!("{folder}/{file}.rs"), made).unwrap();
        let _ = writeln!(table, "#[allow(dead_code, unused_imports)]\n#[path = \"{folder}/{file}.rs\"]\npub mod {file};");
    }
    let _ = writeln!(table, "/// Every GPU test, in the files' order: its name and the function.");
    let _ = writeln!(table, "pub const TESTS: &[(&str, fn())] = &[");
    for (file, name) in &tests {
        let _ = writeln!(table, "    (\"{file}::{name}\", {file}::{name}),");
    }
    let _ = writeln!(table, "];");

    let mut fixtures: Vec<String> = std::fs::read_dir(Path::new(&root).join("tests/fixtures"))
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.ends_with(".dxil"))
        .collect();
    fixtures.sort();
    let _ = writeln!(table, "/// The tests' shaders (`tests/fixtures`), by file name.");
    let _ = writeln!(table, "pub const FIXTURES: &[(&str, &[u8])] = &[");
    for name in &fixtures {
        let _ = writeln!(table, "    (\"{name}\", include_bytes!(\"{root}/tests/fixtures/{name}\")),");
    }
    let _ = writeln!(table, "];");
    std::fs::write(format!("{out}/selftest_table.rs"), table).unwrap();
}
