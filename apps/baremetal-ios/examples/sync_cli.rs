//! The app's network link, run from a PC against `tools/ios/transfer_server.py`: the same client
//! code the phone uses, for testing the server and the protocol without a phone.
//!
//!     cargo run -p baremetal-ios --example sync_cli -- <key file> <host[:port]> <folder> [push <build> <run>]
//!
//! Pulls the server's files into `<folder>` (as the app does into Documents); with `push`, then
//! sends `<folder>/logs`, the seeds file and `<folder>/library-cache/missing` back.
//! `SYNC_TRANSLATIONS=<build16>` fetches that build's folder of translations, as the app does.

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
    // SYNC_TRANSLATIONS=<build16>: the build folder of translations to fetch, as the app's own
    // build (`baremetal_gpu::shader_cache::build_folder`); unset, none are fetched.
    link.set_translations(std::env::var("SYNC_TRANSLATIONS").ok().as_deref());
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
    // SYNC_NAMED=<name>: only that settings file, as a Boot fetches it, timed; then stop.
    if let Ok(name) = std::env::var("SYNC_NAMED") {
        let t = std::time::Instant::now();
        match link.named(&name) {
            Ok(Some(bytes)) => println!(
                "named {name}: {} bytes in {:.2} s",
                bytes.len(),
                t.elapsed().as_secs_f64()
            ),
            Ok(None) => println!(
                "named {name}: the PC does not offer it ({:.2} s)",
                t.elapsed().as_secs_f64()
            ),
            Err(e) => println!("named {name}: {e}"),
        }
        return;
    }
    let mut pulled = baremetal_ios::sync::Pulled::default();
    let started = std::time::Instant::now();
    let connections = std::env::var("SYNC_CONNECTIONS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(16);
    // SYNC_TWO_PASSES=1 (with SYNC_TRANSLATIONS): as the app's Sync, everything but the
    // translations first, then only the translations.
    let two_passes = std::env::var("SYNC_TWO_PASSES").is_ok_and(|v| v == "1");
    let build = std::env::var("SYNC_TRANSLATIONS").ok();
    if two_passes {
        link.set_translations(None);
    }
    // Each line with the seconds since the pull began.
    let mut report = |line: &str| println!("[{:6.1} s] {line}", started.elapsed().as_secs_f64());
    let mut outcome = link.pull(root, connections, &mut pulled, &mut report);
    if two_passes && outcome.is_ok() {
        report("(second pass: the translations)");
        link.set_translations(build.as_deref());
        link.set_translations_only(true);
        let files = pulled.files;
        outcome = link.pull(root, connections, &mut pulled, &mut report);
        pulled.files += files;
    }
    match outcome {
        Ok(()) => println!(
            "pulled: {} files listed, {} fetched ({} bytes) in {:.1} s",
            pulled.files,
            pulled.fetched,
            pulled.fetched_bytes,
            started.elapsed().as_secs_f64()
        ),
        Err(e) => {
            eprintln!("pull failed after {} files: {e}", pulled.fetched);
            std::process::exit(1);
        }
    }
    if args.get(3).map(String::as_str) == Some("push") && args.len() >= 6 {
        // SYNC_PUSH_ROUNDS rounds, as the app's uploader does every few seconds; SYNC_ROUND_MS is
        // the time one round gives a file's backlog (0: one piece a round, to watch the tail).
        let number = |name: &str, default: u64| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(default)
        };
        let lane_on = number("SYNC_BIG_LANE", 0) != 0;
        let mut sent = baremetal_ios::sync::Pushed::default().with_round(
            std::time::Duration::from_millis(number("SYNC_ROUND_MS", 4000)),
        );
        if lane_on {
            sent = sent.with_lane();
        }
        for round in 1..=number("SYNC_PUSH_ROUNDS", 1) {
            match link.push_reports(root, &args[4], &args[5], &mut sent) {
                Ok((files, bytes)) => {
                    println!("pushed (round {round}): {files} files, {bytes} bytes")
                }
                Err(e) => {
                    eprintln!("push failed: {e}");
                    std::process::exit(1);
                }
            }
        }
        // SYNC_BIG_LANE=1: then the large files as the app's lane sends them, SYNC_LANE_CALLS
        // calls at most (until one sends nothing), each SYNC_LANE_SECONDS long on
        // SYNC_LANE_CONNECTIONS connections.
        if lane_on {
            let mut lane = baremetal_ios::sync::Lane::default().with(
                number("SYNC_LANE_CONNECTIONS", 6) as usize,
                256 << 10,
                std::time::Duration::from_secs(number("SYNC_LANE_SECONDS", 20)),
            );
            // SYNC_LANE_REMOVE=1: as the app, a trace or dump the PC has verified is removed here
            // (those last written before this moment).
            if number("SYNC_LANE_REMOVE", 0) != 0 {
                lane = lane.remove_verified(std::time::SystemTime::now());
            }
            let started = std::time::Instant::now();
            let mut total = 0u64;
            // A length goes only once it has stood 2 s: a call that sends nothing waits that long
            // once before the lane counts as done.
            let mut idle = 0;
            for call in 1..=number("SYNC_LANE_CALLS", 1000) {
                let pushed = link.push_big(root, &args[4], &args[5], &mut lane);
                for note in lane.notes() {
                    println!("{note}");
                }
                match pushed {
                    Ok((_, 0)) => {
                        idle += 1;
                        if idle >= 2 {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(2100));
                    }
                    Ok((files, bytes)) => {
                        idle = 0;
                        total += bytes;
                        let secs = started.elapsed().as_secs_f64();
                        println!(
                            "lane (call {call}): {files} files, {bytes} bytes; {total} in {secs:.1} s ({:.1} MB/s)",
                            total as f64 / 1048576.0 / secs.max(0.001)
                        );
                    }
                    Err(e) => {
                        eprintln!("lane failed: {e}");
                        std::process::exit(1);
                    }
                }
            }
        }
    }
}
