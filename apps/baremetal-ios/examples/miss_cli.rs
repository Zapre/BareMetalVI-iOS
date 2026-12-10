//! The app's miss source, run from a PC against `tools/ios/transfer_server.py --originals`: the
//! same client code the phone uses, to test the range request and to time it.
//!
//!     cargo run -p baremetal-ios --example miss_cli -- <key file> <host[:port]> <archive> <offset> <length> [<times> [<at once>]]
//!
//! Fetches `<length>` bytes at `<offset>` (decimal or 0x...) of `<archive>` (a path in the title's
//! folder, forward slashes) `<times>` times over, `<at once>` side by side, and prints one line per
//! fetch and a SHA-256 of the bytes: never the bytes themselves. With `<original file>` in
//! `MISS_CHECK`, the bytes are compared with that file's.
//!
//!     cargo run -p baremetal-ios --example miss_cli -- <key file> <host[:port]> convert <key> <record file> <dxil file>
//!
//! Asks for the shader library of a miss (`--convert-cache` on the server) and prints its size and
//! hash; `MISS_CHECK=<library file>` compares the whole answer with that file.

use std::io::{Read, Seek, SeekFrom};

use baremetal_ios::miss::{CONNECTIONS, Fetcher, counts};
use baremetal_ios::sync::{Link, key_from_hex};
use sha2::{Digest, Sha256};

fn number(text: &str) -> Option<u64> {
    match text.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16).ok(),
        None => text.parse().ok(),
    }
}

/// `miss_cli <key file> <host[:port]> convert <key> <record file> <dxil file>`: asks the PC for
/// the shader library of a miss, as the Metal backend's live source does on the phone.
fn convert(args: &[String]) -> ! {
    let parsed = (|| {
        let key = key_from_hex(&std::fs::read_to_string(args.first()?).ok()?)?;
        let record = std::fs::read_to_string(args.get(4)?).ok()?;
        let dxil = std::fs::read(args.get(5)?).ok()?;
        Some((key, args.get(1)?, args.get(3)?, record, dxil))
    })();
    let Some((key, host, shader, record, dxil)) = parsed else {
        eprintln!(
            "usage: miss_cli <key file> <host[:port]> convert <key> <record file> <dxil file>"
        );
        std::process::exit(2);
    };
    let fetcher = Fetcher::new(
        Link::new(&key, host, &[]),
        CONNECTIONS,
        Box::new(|line| println!("{line}")),
    );
    match fetcher.convert(shader, &record, &dxil) {
        Ok(bytes) => {
            let hash: String = Sha256::digest(&bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            println!("sha256 of the {} bytes: {hash}", bytes.len());
            if let Ok(path) = std::env::var("MISS_CHECK") {
                let same = std::fs::read(&path).is_ok_and(|want| want == bytes);
                println!(
                    "{}",
                    if same {
                        "equal to the file named in MISS_CHECK"
                    } else {
                        "THE BYTES DIFFER from the file named in MISS_CHECK"
                    }
                );
                std::process::exit(i32::from(!same));
            }
            std::process::exit(0)
        }
        Err(e) => {
            println!("{e:?}");
            std::process::exit(1)
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.get(2).map(String::as_str) == Some("convert") {
        convert(&args);
    }
    let parsed = (|| {
        let key = key_from_hex(&std::fs::read_to_string(args.first()?).ok()?)?;
        let (offset, len) = (
            number(args.get(3)?)?,
            u32::try_from(number(args.get(4)?)?).ok()?,
        );
        let times = args.get(5).map_or(Some(1), |t| number(t))?;
        let at_once = args.get(6).map_or(Some(1), |t| number(t))?.max(1);
        Some((
            key,
            args.get(1)?.clone(),
            args.get(2)?.clone(),
            offset,
            len,
            times,
            at_once,
        ))
    })();
    let Some((key, host, archive, offset, len, times, at_once)) = parsed else {
        eprintln!(
            "usage: miss_cli <key file> <host[:port]> <archive> <offset> <length> [<times> [<at once>]]"
        );
        std::process::exit(2);
    };
    let mut link = Link::new(&key, &host, &[]);
    if let Err(e) = link.keep_warm() {
        eprintln!("the PC is not reachable: {e}");
        std::process::exit(1);
    }
    let fetcher = Fetcher::new(link, CONNECTIONS, Box::new(|line| println!("{line}")));
    println!(
        "{} connections open before the first fetch",
        fetcher.warm(fetcher.warm_count())
    );
    let want = std::env::var("MISS_CHECK").ok().map(|path| {
        let mut bytes = vec![0u8; len as usize];
        let mut file = std::fs::File::open(&path).expect("MISS_CHECK names a file");
        file.seek(SeekFrom::Start(offset)).expect("seek");
        file.read_exact(&mut bytes)
            .expect("the file holds the range");
        bytes
    });
    let failed = std::sync::atomic::AtomicU64::new(0);
    let started = std::time::Instant::now();
    std::thread::scope(|scope| {
        for t in 0..at_once {
            let (fetcher, archive, want, failed) = (&fetcher, &archive, &want, &failed);
            scope.spawn(move || {
                for _ in (t..times).step_by(at_once as usize) {
                    match fetcher.fetch(archive, offset, len) {
                        Ok(bytes) => {
                            if want.as_ref().is_some_and(|w| *w != bytes) {
                                println!("THE BYTES DIFFER from the original file's");
                                failed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            } else if times == 1 {
                                let hash: String = Sha256::digest(&bytes)
                                    .iter()
                                    .map(|b| format!("{b:02x}"))
                                    .collect();
                                println!("sha256 of the {} bytes: {hash}", bytes.len());
                            }
                        }
                        Err(_) => {
                            failed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }
                    }
                }
            });
        }
    });
    let (fetched, bytes, not_fetched) = counts();
    println!(
        "{fetched} fetched ({bytes} bytes), {not_fetched} not fetched, in {:.2} s{}",
        started.elapsed().as_secs_f64(),
        if want.is_some() {
            "; compared with the original file"
        } else {
            ""
        }
    );
    if failed.load(std::sync::atomic::Ordering::SeqCst) > 0 {
        std::process::exit(1);
    }
}
