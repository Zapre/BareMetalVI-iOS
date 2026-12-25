//! The made-up phone as a program of its own, for whoever wants to try something without a real one: the window of
//! the setup program, or Python.
//!
//! ```text
//! cargo run -p baremetal-cable --features made-up --example made_up_phone -- <folder> [order]...
//! ```
//!
//! What would lie in the app's `Documents` lies in `<folder>`. The first line it prints is the address that takes
//! the place of 127.0.0.1:27015. An order is what is to be otherwise, in quotes: `"free 12000000000"`, `lock`. More
//! orders can be given while it runs, one a line; `help` lists them all, `counts` says what went over the cable,
//! `changes` what was changed in the folder. It ends with `quit` or with the end of its input.

use std::io::BufRead;
use std::path::Path;

use baremetal_cable::made_up::{ORDERS, Phone};

fn main() -> std::process::ExitCode {
    let mut words = std::env::args().skip(1);
    let Some(folder) = words.next() else {
        eprintln!("made_up_phone <folder> [order]...\n{ORDERS}");
        return 2.into();
    };
    let phone = match Phone::start(Path::new(&folder)) {
        Ok(phone) => phone,
        Err(e) => {
            eprintln!("{folder}: {e}");
            return 1.into();
        }
    };
    for order in words {
        if let Err(why) = phone.order(&order) {
            eprintln!("{why}\n{ORDERS}");
            return 2.into();
        }
    }
    println!("{}", phone.address());
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        match line.trim() {
            "" => {}
            "quit" => break,
            "help" => println!("{ORDERS}"),
            "counts" => println!("{:?}", phone.counts()),
            "changes" => println!("{}", phone.changes().join("\n")),
            order => match phone.order(order) {
                Ok(()) => println!("ok"),
                Err(why) => println!("{why}"),
            },
        }
    }
    0.into()
}
