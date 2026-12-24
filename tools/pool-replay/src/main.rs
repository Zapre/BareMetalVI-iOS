//! `pool_replay <trace> [<policy> ...]`: the pool runs' policy replayed on a pool trace from the phone
//! (`BAREMETAL_POOL_TRACE`), one line per policy (`Policy::parse`: `name:idle=64,stream_only,...`;
//! the usual set without any). `--rows` prints each policy's rows too; `--calibrate` fits the trace's
//! own wired samples on what it held (`pool_replay::calibrate`); `--stream <id>` names the stream pool
//! where the trace's header has none; `--stale` names writes into memory the title had moved
//! (`pool_replay::stale`, version-5 traces); `--views [<every>]` says per sample what live heap views
//! name (`pool_replay::views`), every `<every>`th sample (default 1); `--partial` reads a trace that
//! ends inside a record (an upload in progress) up to its last whole one.
//!
//! The policy is baremetal-gpu's own code: `regions.rs`, `runs_idle.rs`, `follow.rs`, `pool_trace.rs`
//! and `pool_replay.rs` are compiled here from the crate's sources, as siblings, as they are in its
//! `native` module. Only `use_marks::SWEEP_FRAMES` is restated (that module needs the GPU backend);
//! a test checks it against the crate's.
#![allow(dead_code)]

#[path = "../../../crates/baremetal-gpu/src/native/regions.rs"]
mod regions;
#[path = "../../../crates/baremetal-gpu/src/native/runs_idle.rs"]
mod runs_idle;
#[path = "../../../crates/baremetal-gpu/src/native/follow.rs"]
mod follow;
#[path = "../../../crates/baremetal-gpu/src/native/view_pages.rs"]
mod view_pages;
#[path = "../../../crates/baremetal-gpu/src/native/pool_trace.rs"]
mod pool_trace;
#[path = "../../../crates/baremetal-gpu/src/native/pool_replay.rs"]
mod pool_replay;

mod use_marks {
    /// `baremetal-gpu`'s `native::use_marks::SWEEP_FRAMES`.
    pub(crate) const SWEEP_FRAMES: u64 = 8;

    /// `native::use_marks::look`, for `RunsIdle::from_switch`, which a replay does not use: its policies
    /// are the arguments', and the sweeps are the trace's.
    pub(crate) fn look() -> (u64, std::time::Duration) {
        (SWEEP_FRAMES, std::time::Duration::from_secs(1))
    }
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let rows = args.iter().any(|a| a == "--rows");
    let calibrate = args.iter().any(|a| a == "--calibrate");
    let stale = args.iter().any(|a| a == "--stale");
    let partial = args.iter().any(|a| a == "--partial");
    args.retain(|a| a != "--rows" && a != "--calibrate" && a != "--stale" && a != "--partial");
    // `--stream <id>`: the stream pool, where the trace's header has none (the recorder opened before
    // the system layer named it; the log line of the open says which it became).
    let stream = args.iter().position(|a| a == "--stream").map(|i| {
        let v = args.get(i + 1).and_then(|v| v.parse::<u64>().ok()).unwrap_or_else(|| panic!("--stream takes a pool id"));
        args.drain(i..i + 2);
        v
    });
    // `--views [<every>]`: what live views name, every `<every>`th sample; then no policy is replayed
    // unless one is given.
    let views = args.iter().position(|a| a == "--views").map(|i| {
        let every = args.get(i + 1).and_then(|v| v.parse::<usize>().ok());
        args.drain(i..i + 1 + usize::from(every.is_some()));
        every.unwrap_or(1)
    });
    let Some(path) = args.first().cloned() else {
        eprintln!("usage: pool_replay <trace> [--rows] [--calibrate] [--stale] [--views [<every>]] [--partial] [--stream <pool id>] [<name:key=value,...> ...]");
        std::process::exit(2);
    };
    let policies = if args.len() > 1 {
        args[1..].iter().map(|s| pool_replay::Policy::parse(s).unwrap_or_else(|e| panic!("{s}: {e}"))).collect()
    } else if views.is_some() {
        Vec::new()
    } else {
        pool_replay::usual()
    };
    let file = std::fs::File::open(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let (mut header, records, cut) = pool_trace::read_cut(std::io::BufReader::new(file), partial).unwrap_or_else(|e| panic!("{path}: {e}"));
    if cut {
        println!("the trace ends inside a record: read up to the last whole one");
    }
    if stream.is_some() {
        header.stream_pool = stream;
    }
    let t0 = std::time::Instant::now();
    println!("{} records; {:?}", records.len(), header);
    if calibrate {
        print!("{}", pool_replay::calibrate(&records));
    }
    if stale {
        print!("{}", pool_replay::stale(&records));
    }
    if let Some(every) = views {
        print!("{}", pool_replay::views_table(&records, every));
    }
    if !policies.is_empty() {
        print!("{}", pool_replay::table(&header, &records, &policies, rows));
    }
    println!("{:.1} s for {} policies", t0.elapsed().as_secs_f64(), policies.len());
}

#[cfg(test)]
mod tests {
    #[test]
    fn sweep_frames_is_the_crates() {
        let src = include_str!("../../../crates/baremetal-gpu/src/native/use_marks.rs");
        let want = format!("pub(crate) const SWEEP_FRAMES: u64 = {};", super::use_marks::SWEEP_FRAMES);
        assert!(src.contains(&want), "use_marks.rs no longer says `{want}`");
    }
}
