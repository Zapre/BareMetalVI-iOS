//! `run`: translates the spec's program and runs it, one dispatch per child process.
//!
//! * Default (`--warp`): WARP only: one group, then the spec's group counts, then by doubling if
//!   those did not finish. WARP needs a `d3d10warp.dll` with shader model 6.6 beside the tool
//!   (Windows 10's own stops at 6.2).
//! * `--hardware`: the GPU, by the hardware ladder (README.md, "Safety"): a loop census first
//!   (every loop of the translation must have its loop-limit counter, else nothing runs), then one
//!   group at `BAREMETAL_SHADER_LOOP_LIMIT` = 64, the limit doubled up to the phone's default only
//!   while the last dispatch finished under the budget and the predicted next one stays under it,
//!   then the group count doubled at the largest limit reached under the same rule. Any timeout,
//!   device removal or error ends the program's ladder at once.
//!
//! Writes `report.txt` beside the attempts.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::child::{Outcome, run_child};
use crate::settings::Settings;
use crate::{Common, REPLAY_ROOT, check_out, layered};

/// Seconds a child may take to set up (translate, build the heap) before it is killed.
const SETUP_S: f64 = 120.0;
/// The first loop limit of the hardware ladder.
const LADDER_FIRST: u32 = 64;
/// A loop limit no translation constant is likely to equal: the census counts its compares.
const CENSUS_LIMIT: u32 = 12345;
/// The hardware ladder predicts the next dispatch as the last one times at least this (a loop
/// nest two deep grows 4x when its limit doubles).
const LADDER_GROWTH: f64 = 4.0;

fn total(g: [u32; 3]) -> u64 {
    u64::from(g[0]) * u64::from(g[1]) * u64::from(g[2])
}

/// Group shapes from one group up to `full`, each twice the last (x first, then y, then z), the
/// last one `full`.
pub fn ramp(full: [u32; 3]) -> Vec<[u32; 3]> {
    let mut out = vec![[1, 1, 1]];
    let mut g = [1u32, 1, 1];
    for d in 0..3 {
        while g[d] < full[d] {
            g[d] = (g[d] * 2).min(full[d]);
            out.push(g);
        }
    }
    out
}

struct Attempt {
    name: String,
    adapter: &'static str,
    groups: [u32; 3],
    limit: Option<u32>,
    outcome: Outcome,
}

fn ms(o: &Outcome) -> Option<f64> {
    o.gpu_ms()
        .filter(|m| *m >= 0.0)
        .or_else(|| o.get("wall_ms").and_then(|v| v.parse().ok()))
}

/// Loop headers (back-edge targets) and loop-limit compares (`icmp ... i32 %x, <limit>`) in a
/// `dxc -dumpbin` listing.
pub fn loop_census(text: &str, limit: u32) -> (usize, usize) {
    let lines: Vec<&str> = text.lines().collect();
    let mut pos = std::collections::HashMap::new();
    let mut block_of = Vec::with_capacity(lines.len());
    let (mut cur, mut order) = (String::from("entry"), 0usize);
    pos.insert(cur.clone(), 0usize);
    for l in &lines {
        if let Some(rest) = l.strip_prefix("; <label>:") {
            order += 1;
            cur = rest.split_whitespace().next().unwrap_or("").to_string();
            pos.insert(cur.clone(), order);
        }
        block_of.push(cur.clone());
    }
    let mut headers = std::collections::HashSet::new();
    for (i, l) in lines.iter().enumerate() {
        if !l.trim_start().starts_with("br ") {
            continue;
        }
        let here = pos[&block_of[i]];
        for part in l.split("label %").skip(1) {
            let target: String = part.chars().take_while(|c| c.is_ascii_digit()).collect();
            if pos.get(&target).is_some_and(|&p| p <= here) {
                headers.insert(target);
            }
        }
    }
    let needle = format!(", {limit}");
    let counters = lines
        .iter()
        .filter(|l| l.contains("icmp ") && l.contains(" i32 ") && l.trim_end().ends_with(&needle))
        .count();
    (headers.len(), counters)
}

pub fn run(c: Common) {
    let Some(spec_path) = c.rest.first().map(PathBuf::from) else {
        crate::usage("run needs a spec file")
    };
    let spec = crate::spec::load(&spec_path).unwrap_or_else(|e| crate::usage(&e));
    let hardware = c.flags.iter().any(|f| f == "--hardware");
    let timeout = c.timeout.or(spec.timeout_s).unwrap_or(10.0);
    let spec_sets: Vec<(String, String)> = spec
        .set
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let extra: Vec<PathBuf> = spec.env.iter().map(PathBuf::from).collect();
    let settings = layered(
        spec.phone_env && c.phone_env,
        &extra,
        &c.settings,
        &spec_sets,
    );
    let pairs = settings.apply().unwrap_or_else(|e| crate::usage(&e));
    for unmodelled in ["BAREMETAL_BVH_BUILDER", "BAREMETAL_EXPOSURE_REALTIME"] {
        if std::env::var_os(unmodelled).is_some_and(|v| !v.is_empty() && v != "0") {
            eprintln!(
                "warning: {unmodelled} is on; the phone's options for some containers would differ"
            );
        }
    }
    let corpus = spec
        .corpus
        .clone()
        .map(PathBuf::from)
        .unwrap_or(c.corpus.clone());
    let (hash, container) =
        crate::corpus::load(&corpus, &spec.shader).unwrap_or_else(|e| crate::usage(&e));
    let stem = spec_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "run".into());
    let out = check_out(
        &c.out
            .clone()
            .unwrap_or_else(|| Path::new(REPLAY_ROOT).join(&hash).join(&stem)),
    );
    let tdir = check_out(&out.join("translate"));
    let Ok(dxil) = crate::write_translation(&tdir, &hash, &container, &pairs) else {
        let _ = std::fs::write(out.join("report.txt"), "translation refused; nothing run\n");
        return;
    };
    let _ = std::fs::copy(&spec_path, out.join("spec.toml"));
    let exe = std::env::current_exe().expect("this program's path");
    let child_args = |dir: &Path, adapter: &str, g: [u32; 3], limit: Option<u32>| -> Vec<String> {
        let mut a = vec![
            "child".to_string(),
            "--spec".into(),
            spec_path.display().to_string(),
            "--out".into(),
            dir.display().to_string(),
            "--adapter".into(),
            adapter.into(),
            "--groups".into(),
            format!("{},{},{}", g[0], g[1], g[2]),
        ];
        if limit.is_none() {
            // Same settings as this process: the same translation.
            a.extend(["--dxil".to_string(), dxil.clone()]);
        }
        a.extend(settings.args());
        if let Some(l) = limit {
            a.extend([
                "--set".to_string(),
                format!("BAREMETAL_SHADER_LOOP_LIMIT={l}"),
            ]);
        }
        a
    };
    let mut attempts: Vec<Attempt> = Vec::new();
    let mut attempt = |name: String,
                       adapter: &'static str,
                       g: [u32; 3],
                       limit: Option<u32>|
     -> Outcome {
        let dir = check_out(&out.join(&name));
        let _ = std::fs::remove_file(dir.join("result.txt"));
        eprintln!(
            "[{name}] {adapter} groups {g:?} loop limit {} (deadline {timeout} s after submission)",
            limit.map_or("as set".into(), |l| l.to_string())
        );
        let o = run_child(
            &exe,
            &child_args(&dir, adapter, g, limit),
            adapter == "hardware",
            SETUP_S,
            timeout,
            &dir,
        );
        eprintln!(
            "[{name}] {}  gpu {} ms  wall {} ms  dxil {}{}",
            o.status,
            o.get("gpu_ms").unwrap_or("-"),
            o.get("wall_ms").unwrap_or("-"),
            o.get("dxil").unwrap_or("-"),
            o.get("error")
                .map(|e| format!("  error: {e}"))
                .unwrap_or_default()
        );
        attempts.push(Attempt {
            name,
            adapter,
            groups: g,
            limit,
            outcome: o.clone(),
        });
        o
    };
    let full = spec.groups;
    let mut notes: Vec<String> = Vec::new();
    if total(full) == 0 {
        notes.push(format!("the spec's groups {full:?} hold no group: such a dispatch runs nothing; one group is run instead"));
    }
    let full = if total(full) == 0 { [1, 1, 1] } else { full };
    let mut ladder: Vec<(u32, f64)> = Vec::new();
    let mut best_groups: Option<([u32; 3], f64)> = None;

    if !hardware {
        // WARP: one group, then the spec's groups, then (if those did not finish) doubling.
        let one = attempt("warp-g1".into(), "warp", [1, 1, 1], None);
        if one
            .get("error")
            .is_some_and(|e| e.contains("SM 0x62") || e.contains("not supported on this system"))
        {
            notes.push(
                "no SM 6.6 WARP: the system's d3d10warp.dll stops at SM 6.2, and a newer one beside the tool must pair with the Agility D3D12Core.dll in its D3D12 folder (README.md, WARP)"
                    .into(),
            );
        } else if total(full) > 1 && one.status == "completed" {
            let f = attempt(format!("warp-g{}", total(full)), "warp", full, None);
            if f.status != "completed" {
                for g in ramp(full).into_iter().skip(1) {
                    if total(g) >= total(full) {
                        break;
                    }
                    if attempt(format!("warp-g{}", total(g)), "warp", g, None).status != "completed"
                    {
                        break;
                    }
                }
            }
        }
    } else {
        hardware_ladder(
            &exe,
            &settings,
            &hash,
            &spec,
            full,
            &out,
            &mut notes,
            &mut ladder,
            &mut best_groups,
            &mut attempt,
        );
    }

    // Report.
    let mut r = String::new();
    let _ = writeln!(
        r,
        "program   {hash} ({} bytes), DXIL at the settings' own limit {dxil}",
        container.len()
    );
    let _ = writeln!(r, "spec      {}", spec_path.display());
    let _ = writeln!(
        r,
        "groups    {:?} (total {}), deadline {timeout} s, budget {} ms",
        spec.groups,
        total(spec.groups),
        spec.hw_budget_ms
    );
    let _ = writeln!(
        r,
        "switches  HEAP_KIND_GUARD={} POOL_RUNS_IDLE={} LOOP_LIMIT={}",
        crate::settings::current("BAREMETAL_SHADER_HEAP_KIND_GUARD"),
        crate::settings::current("BAREMETAL_POOL_RUNS_IDLE"),
        crate::settings::current("BAREMETAL_SHADER_LOOP_LIMIT"),
    );
    let _ = writeln!(
        r,
        "\n{:<16} {:<9} {:>7} {:>12} {:<15} {:>11} {:>11} {:>8} {:<17}",
        "attempt", "adapter", "limit", "groups", "status", "gpu ms", "wall ms", "kill/s", "dxil"
    );
    for a in &attempts {
        let _ = writeln!(
            r,
            "{:<16} {:<9} {:>7} {:>12} {:<15} {:>11} {:>11} {:>8} {:<17}",
            a.name,
            a.adapter,
            a.limit.map_or("-".into(), |l| l.to_string()),
            format!("{},{},{}", a.groups[0], a.groups[1], a.groups[2]),
            a.outcome.status,
            a.outcome.get("gpu_ms").unwrap_or("-"),
            a.outcome.get("wall_ms").unwrap_or("-"),
            a.outcome
                .after_submit_s
                .map(|s| format!("{s:.2}"))
                .unwrap_or("-".into()),
            a.outcome.get("dxil").unwrap_or("-"),
        );
        if let Some(e) = a.outcome.get("error") {
            let _ = writeln!(r, "                 error: {e}");
        }
    }
    if !ladder.is_empty() {
        let (l1, t1) = *ladder.last().unwrap();
        let phone = baremetal_shader::emit::DEFAULT_LOOP_LIMIT;
        let linear = t1 * f64::from(phone) / f64::from(l1);
        let _ = writeln!(
            r,
            "\nloop ladder (one group): largest limit run {l1} in {t1:.3} ms"
        );
        let _ = writeln!(
            r,
            "  at {phone} (the phone's default), linear in the limit: {linear:.1} ms per group"
        );
        if ladder.len() >= 2 {
            let (l0, t0) = ladder[ladder.len() - 2];
            let k = (t1 / t0).ln() / (f64::from(l1) / f64::from(l0)).ln();
            let fitted = t1 * (f64::from(phone) / f64::from(l1)).powf(k.max(1.0));
            let _ = writeln!(
                r,
                "  growth over the last doubling: x{:.2} (exponent {k:.2}); at {phone} with exponent max(1, {k:.2}): {fitted:.1} ms per group",
                t1 / t0
            );
        }
    }
    if let Some((g, ms)) = best_groups {
        let full_ms = ms * total(full) as f64 / total(g) as f64;
        let _ = writeln!(
            r,
            "groups ladder: largest safe dispatch {g:?} ({} groups) {ms:.3} ms; linear to {full:?}: {full_ms:.1} ms",
            total(g)
        );
    }
    for n in &notes {
        let _ = writeln!(r, "note: {n}");
    }
    print!("\n{r}");
    let _ = std::fs::write(out.join("report.txt"), &r);
    eprintln!("report: {}", out.join("report.txt").display());
}

/// The hardware ladder (README.md, "Safety"). Returns nothing; fills `notes`, the (limit, ms)
/// points of the loop ladder and the largest safe group count.
#[allow(clippy::too_many_arguments)]
fn hardware_ladder(
    exe: &Path,
    settings: &Settings,
    hash: &str,
    spec: &crate::spec::Spec,
    full: [u32; 3],
    out: &Path,
    notes: &mut Vec<String>,
    ladder: &mut Vec<(u32, f64)>,
    best_groups: &mut Option<([u32; 3], f64)>,
    attempt: &mut impl FnMut(String, &'static str, [u32; 3], Option<u32>) -> Outcome,
) {
    let budget = spec.hw_budget_ms;
    // Loop census: a translation at a sentinel limit, in a process of its own (the limit is read
    // once per process), listed by dxc; every loop header must have its counter.
    let cdir = check_out(&out.join("census"));
    let mut args = vec![
        "translate".to_string(),
        hash.to_string(),
        "--out".into(),
        cdir.display().to_string(),
        "--no-phone-env".into(),
    ];
    if let Some(c) = &spec.corpus {
        args.extend(["--corpus".to_string(), c.clone()]);
    }
    args.extend(settings.args());
    args.extend([
        "--set".to_string(),
        format!("BAREMETAL_SHADER_LOOP_LIMIT={CENSUS_LIMIT}"),
    ]);
    let _ = std::process::Command::new(exe).args(&args).output();
    let Ok(text) = std::fs::read_to_string(cdir.join("dxil.txt")) else {
        notes.push("hardware refused: no DXIL listing for the loop census (dxc from the Windows SDK is needed)".into());
        return;
    };
    // The replay makes raw buffer views only (and RGBA32F 2D textures a spec names): a texture or
    // typed view read through a slot holding another kind is undefined on a GPU.
    let mut kinds: Vec<String> = text
        .split("resource: ")
        .skip(1)
        .map(|r| r.split_whitespace().next().unwrap_or("").to_string())
        .filter(|k| {
            !matches!(
                k.as_str(),
                "ByteAddressBuffer" | "RWByteAddressBuffer" | "CBuffer"
            ) && !spec.allow_kinds.contains(k)
        })
        .collect();
    kinds.sort();
    kinds.dedup();
    if !kinds.is_empty() {
        notes.push(format!("hardware refused: the program reads {} through the heap, and the replay models raw buffer views only unless the spec's allow_kinds names the kind (its views then give those slots that kind)", kinds.join(", ")));
        return;
    }
    let (headers, counters) = loop_census(&text, CENSUS_LIMIT);
    notes.push(format!(
        "loop census: {headers} loop headers, {counters} loop-limit counters"
    ));
    if counters < headers {
        notes.push(
            "hardware refused: a loop without a loop-limit counter could run unbounded".into(),
        );
        return;
    }
    let max = spec.max_loop_limit.max(LADDER_FIRST);
    let floor = spec.ladder_growth.max(LADDER_GROWTH);
    let mut limit = LADDER_FIRST;
    let mut prev: Option<f64> = None;
    loop {
        if let Some(&(_, last)) = ladder.last() {
            let growth = prev.map_or(floor, |p| (last / p.max(1e-3)).max(floor));
            let predicted = last * growth;
            if last >= budget || predicted > budget {
                notes.push(format!("loop ladder stopped before limit {limit}: last {last:.3} ms, predicted {predicted:.1} ms (x{growth:.1}) against {budget} ms"));
                break;
            }
            prev = Some(last);
        }
        let o = attempt(
            format!("hw-L{limit}-g1"),
            "hardware",
            [1, 1, 1],
            Some(limit),
        );
        if o.status != "completed" {
            notes.push(format!("hardware ladder aborted at limit {limit}: {}; nothing more runs on the GPU for this program", o.status));
            return;
        }
        if o.get("loop_limit").and_then(|v| v.parse::<u32>().ok()) != Some(limit) {
            notes.push(format!(
                "the child translated with loop limit {:?}, not {limit}: stopped",
                o.get("loop_limit")
            ));
            return;
        }
        ladder.push((limit, ms(&o).unwrap_or(0.0).max(0.001)));
        if limit >= max {
            break;
        }
        limit = (limit * 2).min(max);
    }
    let Some(&(lmax, t1)) = ladder.last() else {
        return;
    };
    *best_groups = Some(([1, 1, 1], t1));
    // Groups, at the largest limit reached.
    let mut last = ([1u32, 1, 1], t1);
    for g in ramp(full).into_iter().skip(1) {
        let predicted = last.1 * total(g) as f64 / total(last.0) as f64;
        if predicted > budget {
            notes.push(format!("groups ladder stopped before {} groups: predicted {predicted:.1} ms against {budget} ms", total(g)));
            break;
        }
        let o = attempt(
            format!("hw-L{lmax}-g{}", total(g)),
            "hardware",
            g,
            Some(lmax),
        );
        if o.status != "completed" {
            notes.push(format!("hardware groups ladder aborted at {} groups: {}; nothing more runs on the GPU for this program", total(g), o.status));
            return;
        }
        last = (g, ms(&o).unwrap_or(0.0).max(0.001));
        *best_groups = Some(last);
    }
}
