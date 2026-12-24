//! Reads the folder of a plan for `BAREMETAL_OWN_LIGHT` as the host does, and says what it would do:
//! `cargo run -p baremetal-backend --example own_light_check -- <folder>`. The Metal source is not
//! compiled; that its functions are in it is looked up by name.

use baremetal_backend::own_light::{Files, Origin, Run, Side};

fn main() -> std::process::ExitCode {
    let Some(folder) = std::env::args().nth(1) else {
        eprintln!("own_light_check <folder with plan.txt>");
        return 2.into();
    };
    let plan = match Files::new(folder.into()).look() {
        None => Err("there is no plan.txt".into()),
        Some(None) => Err("the plan went away".into()),
        Some(Some(plan)) => plan,
    };
    let plan = match plan {
        Ok(plan) => plan,
        Err(e) => {
            eprintln!("refused: {e}");
            return 1.into();
        }
    };
    let left = plan.programs.iter().filter(|p| !p.leave.is_empty()).count();
    println!("{}, {left} programs left out, {} marked, {} passes", if plan.on { "on" } else { "off" }, plan.programs.len() - left, plan.passes.len());
    let mut good = true;
    for pass in &plan.passes {
        let names: Vec<&str> = match &pass.run {
            Run::Kernel { name, .. } => vec![name],
            Run::Draw { vertex, fragment, .. } => vertex.iter().chain([fragment]).map(String::as_str).collect(),
        };
        let side = if pass.anchor.side == Side::Before { "before" } else { "after" };
        let (nth, programs) = (if pass.anchor.nth == 0 { "each".into() } else { pass.anchor.nth.to_string() }, pass.anchor.programs.len());
        println!("pass {}: {} {side} command {nth} of {programs} program(s), {} bytes of constants", pass.name, names.join(" + "), pass.words.len() * 4);
        for name in names {
            let there = plan.text.split(|c: char| !c.is_alphanumeric() && c != '_').any(|w| w == name);
            if !there {
                println!("  the source has no {name}");
            }
            good &= there;
        }
        let from = |from: Origin| match from {
            Origin::Image(i) => format!("image {}", plan.images[i].name),
            Origin::Title(i) => {
                let input = &pass.inputs[i];
                let first = input.programs.first().copied().unwrap_or_default();
                format!("{:?} of {first:016x}{}", input.place, if input.programs.len() > 1 { " and others" } else { "" })
            }
        };
        for t in &pass.textures {
            let when = t.when.map(|w| format!(", while word {} is {}", w.word, if w.set { "not 0" } else { "0" }));
            println!("  texture {} {}: {}{}", t.index, if t.write { "write" } else { "read" }, from(t.from), when.unwrap_or_default());
        }
        for t in &pass.targets {
            println!("  target {}: {}", t.index, from(t.from));
        }
    }
    if good { 0.into() } else { 1.into() }
}
