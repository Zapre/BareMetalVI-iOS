//! dump <pack.gpk>: offsets on stdin, one a line; what the app's reader gives for each stream, on stdout: u32 length, bytes.
//! `stage2/repack.py --ready` asks it. Built with tools/gpk-check, see build_tools.py.
#![allow(dead_code)]
use std::io::{BufRead, Write};
#[rustfmt::skip] // (a file of the app, in the style it has there)
#[path = "../../crates/baremetal-hle/src/modules"]
mod modules {
    pub mod gpk;
}
use modules::gpk::{self, Pack};
fn main() {
    gpk::use_local_overlays_only();
    let pack = Pack::open(std::fs::File::open(std::env::args().nth(1).unwrap()).unwrap()).unwrap();
    let mut out = std::io::BufWriter::with_capacity(4 << 20, std::io::stdout().lock());
    for l in std::io::stdin().lock().lines() {
        let at: u64 = l.unwrap().trim().parse().unwrap();
        let d = pack.decoded(at).unwrap().expect("no stream there");
        out.write_all(&(d.len() as u32).to_le_bytes()).unwrap();
        out.write_all(&d).unwrap();
    }
}
