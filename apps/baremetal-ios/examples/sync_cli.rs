//! The app's network link, run from a PC against `tools/ios/transfer_server.py`: the same client
//! code the phone uses, for testing the server and the protocol without a phone.
//!
//!     cargo run -p baremetal-ios --example sync_cli -- <key file> <host[:port]> <folder> [push <build> <run>]
//!
//! Pulls the server's files into `<folder>` (as the app does into Documents); with `push`, then
//! sends `<folder>/logs`, the seeds file and `<folder>/library-cache/missing` back.

use std::collections::HashMap;
use std::path::Path;

use baremetal_ios::sync::{Link, key_from_hex};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 3 {
        eprintln!("usage: sync_cli <key file> <host[:port]> <folder> [push <build> <run>]");
        std::process::exit(2);
    }
    let key = std::fs::read_to_string(&args[0])
        .ok()
        .and_then(|t| key_from_hex(&t));
    let Some(key) = key else {
        eprintln!("{}: not a key file (64 hex digits)", args[0]);
        std::process::exit(2);
    };
    let root = Path::new(&args[2]);
    let mut link = Link::new(&key, &args[1], &[]);
    match link.hello() {
        Ok(id) => println!(
            "hello: manifest {id} from {}",
            link.reached().unwrap_or("?")
        ),
        Err(e) => {
            eprintln!("hello failed: {e}");
            std::process::exit(1);
        }
    }
    match link.pull(root, &mut |line| println!("{line}")) {
        Ok(p) => println!(
            "pulled: {} files listed, {} fetched ({} bytes)",
            p.files, p.fetched, p.fetched_bytes
        ),
        Err(e) => {
            eprintln!("pull failed: {e}");
            std::process::exit(1);
        }
    }
    if args.get(3).map(String::as_str) == Some("push") && args.len() >= 6 {
        let mut sent = HashMap::new();
        match link.push_reports(root, &args[4], &args[5], &mut sent) {
            Ok((files, bytes)) => println!("pushed: {files} files, {bytes} bytes"),
            Err(e) => {
                eprintln!("push failed: {e}");
                std::process::exit(1);
            }
        }
    }
}
