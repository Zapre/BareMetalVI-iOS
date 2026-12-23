//! Summarizes a render and mesh pipeline records file (`render_record`), such as a phone's pulled
//! to a PC: `render_records <render-pipelines.bin> [render-dxil folder]` (the folder defaults to
//! the one beside the file). Prints counts; with `--list` first, one line a record.

use std::path::{Path, PathBuf};

fn main() {
    let mut args = std::env::args().skip(1).peekable();
    let listed = args.next_if(|a| a == "--list").is_some();
    let Some(file) = args.next() else {
        eprintln!("usage: render_records [--list] <render-pipelines.bin> [render-dxil folder]");
        std::process::exit(2);
    };
    let dir = args.next().map_or_else(|| Path::new(&file).with_file_name("render-dxil"), PathBuf::from);
    let bytes = match std::fs::read(&file) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{file}: {e}");
            std::process::exit(1);
        }
    };
    if listed {
        let short = |h: &[u8; 32]| h[..8].iter().map(|b| format!("{b:02x}")).collect::<String>();
        for (at, r) in baremetal_metal::render_record::list(&bytes, &dir) {
            println!(
                "{at} {} {} {} pixel={} color={:?} depth={:?} test={:?} exports_depth={}",
                short(&r.key),
                if r.mesh { "mesh" } else { "vertex" },
                short(&r.first),
                r.pixel.as_ref().map_or_else(|| "-".into(), short),
                r.color,
                r.depth,
                r.depth_test,
                r.exports_depth
            );
        }
        return;
    }
    println!("{:#?}", baremetal_metal::render_record::summarize(&bytes, &dir));
}
