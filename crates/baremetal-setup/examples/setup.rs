//! The setup by hand, on a computer: what the app does with the game's files, on two folders.
//!
//! ```text
//! cargo run --release -p baremetal-setup --example setup -- look  <Documents>
//! cargo run --release -p baremetal-setup --example setup -- check <Documents>
//! cargo run --release -p baremetal-setup --example setup -- bring <Documents> <folder with a set>
//! cargo run --release -p baremetal-setup --example setup -- take  <Documents>
//! cargo run --release -p baremetal-setup --example setup -- hash  <MiB>
//! ```

use std::path::Path;
use std::time::Instant;

use baremetal_setup::{Places, Progress, Sha256, bring, check, dropped, find, look, size, take};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let begun = Instant::now();
    let mut tell = |p: &Progress| {
        let speed = p
            .per_second
            .map_or(String::new(), |v| format!(", {:.0} MB/s", v / 1e6));
        println!(
            "{} {} of {}{speed}, {}, {} bad",
            p.step,
            size(p.done),
            size(p.of),
            p.file,
            p.bad
        );
        true
    };
    let places = |folder: &str| Places::new(Path::new(folder));
    let end = match args[..] {
        ["look", documents] => {
            let look = look(&places(documents));
            println!("{}\n{}", look.game().pretty(), look.parts().pretty());
            Ok(None)
        }
        ["check", documents] => check(&places(documents), &mut tell).map(Some),
        ["bring", documents, from] => find(Path::new(from))
            .and_then(|f| bring(&places(documents), &f, &mut tell))
            .map(Some),
        ["take", documents] => match dropped(&places(documents)) {
            Some(found) => take(&places(documents), &found, &mut tell).map(Some),
            None => Ok(None),
        },
        ["hash", mib] => {
            let (data, mut hash) = (vec![0x5Au8; 1 << 20], Sha256::default());
            let mib: u32 = mib.parse().expect("a number of MiB");
            (0..mib).for_each(|_| hash.update(&data));
            println!("{}", baremetal_setup::hex(&hash.finish()));
            println!(
                "{:.2} GB/s on one thread",
                f64::from(mib) * 1.048_576e-3 / begun.elapsed().as_secs_f64()
            );
            Ok(None)
        }
        _ => {
            eprintln!("look, check, take <Documents>; bring <Documents> <folder>; hash <MiB>");
            std::process::exit(2);
        }
    };
    match end {
        Ok(Some(end)) => println!("{end:?} after {:.2} s", begun.elapsed().as_secs_f64()),
        Ok(None) => println!("{:.3} s", begun.elapsed().as_secs_f64()),
        Err(why) => {
            println!("{why}");
            std::process::exit(1);
        }
    }
}
