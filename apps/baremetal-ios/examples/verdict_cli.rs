//! The verdict the app would give on a run, from a log on the PC:
//!
//!     cargo run -p baremetal-ios --example verdict_cli -- <baremetal.log> [<heartbeat record>] [<GPU stop line>]
//!
//! It reads the end of the log as the app does at its next launch (the last 256 KiB, the last
//! run in them) and prints the LAST RUN lines for a run that ended during 'boot'. The log of a
//! launch on the PC ends with that launch's run; to judge the run before a later launch, give a
//! copy cut before that launch's start line.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first() else {
        eprintln!("usage: verdict_cli <baremetal.log> [<heartbeat record>] [<GPU stop line>]");
        std::process::exit(2);
    };
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) => {
            eprintln!("{path}: {e}");
            std::process::exit(1);
        }
    };
    let tail =
        String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(256 << 10)..]).into_owned();
    let previous =
        baremetal_ios::verdict::Previous::read(&tail, args.get(1).cloned(), args.get(2).cloned());
    for line in previous.lines(Some("boot")) {
        println!("{line}");
    }
}
