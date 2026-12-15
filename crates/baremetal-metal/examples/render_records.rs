//! Summarizes a render and mesh pipeline records file (`render_record`), such as a phone's pulled
//! to a PC: `render_records <render-pipelines.bin> [render-dxil folder]` (the folder defaults to
//! the one beside the file). Prints counts only.

use std::path::{Path, PathBuf};

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(file) = args.next() else {
        eprintln!("usage: render_records <render-pipelines.bin> [render-dxil folder]");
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
    println!("{:#?}", baremetal_metal::render_record::summarize(&bytes, &dir));
}
