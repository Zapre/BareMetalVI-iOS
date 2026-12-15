//! Converts shaders ahead of time for a phone, which cannot load the shader converter:
//! translates console shader containers as the native host does, converts each translation
//! with Apple's converter library for an iOS target, and writes the results into a library
//! cache folder (`baremetal_metal::disk`) that the phone reads (`msc::Msc::prebuilt`).
//!
//! ```text
//! cargo run --release -p baremetal-metal --example prebake -- <containers> --converter <library> --out <cache folder>
//!     [--family 1010] [--ios 26] [--id TEXT] [-j N] [--limit N] [--dual] [--rect]
//! cargo run --release -p baremetal-metal --example prebake -- <containers> --pairs <log> [--mesh] --converter <library> --out <cache folder>
//! cargo run --release -p baremetal-metal --example prebake -- --misses <cache folder> --converter <library> [--only <key>]
//! cargo run --release -p baremetal-metal --example prebake -- --dxil <folder> --converter <library> --out <cache folder>
//! ```
//!
//! `<containers>`: a folder of `.bin` files, one console container each (a shader corpus dump),
//! or one file of containers, each behind its 32-bit length, after an 8-byte tag. `--misses`:
//! the conversions a phone asked for and did not find (`<cache folder>/missing`, written by
//! `prebuilt::note_miss`); each is converted into the same folder as the phone described it.
//! `--only <key>`: just the record of that name, for a phone that waits for the answer
//! (`baremetal_metal::live_source`): exit code 0 when `<cache folder>/<key>` is there, 3 when the
//! converter refuses it, 2 when there is no such record; the last line printed says why.
//! `--dxil`: a folder of DXIL containers that need no translation (the GPU tests' fixtures,
//! `tests/fixtures`): each is converted with no root layout, and those named `*_ms*` and `*_as`
//! also as the mesh and amplification programs the mesh tests ask for; where the folder is the
//! tests' own, also the conversions tests make with root layouts of their own
//! (`support/test_layouts.rs`).
//! `--converter`: Apple's library (`metalirconverter.dll` of Metal Shader Converter for Windows,
//! `libmetalirconverter.dylib` on a Mac). `--dual`: pixel shaders are also converted for
//! dual-source blending. `--rect`: vertex shaders are also converted as translated for rectangle
//! lists. `--pairs`: a run log (or a list of `vertex <hash> pixel <hash>` lines); for each pipeline
//! it names whose two containers are among `<containers>`, converts what the pipeline can ask for
//! (`support/pairs.rs`), and with `--match <file>` says which of them has that file's DXIL.
//! With `--mesh` it takes the log's mesh pipelines instead: each mesh program linked to its pixel
//! program and fitted, as the native host translates them (a phone never asks for a mesh program
//! translated alone).
//! Prints counts and refusal messages only.
//!
//! The containers, the translations and the cache are game data: keep them outside the repo.

#[cfg(not(any(target_vendor = "apple", windows)))]
fn main() {
    eprintln!("prebake needs Apple's shader converter library: a Mac or Windows host");
    std::process::exit(2);
}

#[cfg(any(target_vendor = "apple", windows))]
fn main() {
    run::main()
}

#[cfg(any(target_vendor = "apple", windows))]
#[path = "support/test_layouts.rs"]
mod test_layouts;

#[cfg(any(target_vendor = "apple", windows))]
#[path = "support/pairs.rs"]
mod pairs;

#[cfg(any(target_vendor = "apple", windows))]
mod run {
    use std::collections::BTreeMap;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    use std::time::Instant;

    use baremetal_metal::msc::Msc;
    use baremetal_metal::prebuilt::{self, Manifest};
    use baremetal_shader::HwStage;
    use baremetal_shader::emit::{Options, translate_with};

    const USAGE: &str = "usage: prebake <containers> --converter <library> --out <cache folder> [--family N] [--ios N] [--id TEXT] \
                         [-j N] [--limit N] [--dual] [--rect]\n       prebake <containers> --pairs <log> --converter <library> --out <cache folder>\n       prebake --misses <cache folder> --converter <library> [-j N]";

    /// The translation settings of the native host on the phone (`baremetal_gpu`'s
    /// `native::shaders::options`, which this mirrors switch for switch). What a phone cannot
    /// say for itself here is fixed: its GPU has 64-bit image atomics, so no lock words unless
    /// `BAREMETAL_ATOMIC_LOCKS=1`.
    fn options() -> Options {
        use baremetal_core::switches as s;
        Options {
            wave32_host: true,
            volume_uav_range: baremetal_core::switch_on!(s::VOLUME_UAV_RANGE),
            zero_copy_memory: true,
            bvh_no_hit: !s::BVH_BUILDER.on(),
            shadow_occlusion: s::SHADER_SHADOW_OCCLUSION.on(),
            particle_local_waves: s::SHADER_PARTICLE_LOCAL_WAVES.on(),
            mesh_index_bounds: s::SHADER_MESH_INDEX_BOUNDS.on(),
            no_if_convert: baremetal_core::env_on("BAREMETAL_NO_IF_CONVERT"),
            no_sync_loops: baremetal_core::env_on("BAREMETAL_NO_SYNC_LOOPS"),
            no_comm_waves: baremetal_core::env_on("BAREMETAL_NO_COMM_WAVES"),
            paired_waves: std::env::var("BAREMETAL_PAIRED_WAVES").ok().is_none_or(|v| v.trim() != "0"),
            atomic_locks: std::env::var("BAREMETAL_ATOMIC_LOCKS").is_ok_and(|v| v.trim() == "1"),
            barrier_fence: baremetal_shader::emit::BarrierFence::from_switch(std::env::var("BAREMETAL_BARRIER_FENCE").ok().as_deref())
                .unwrap_or_default(),
            lds_bounds: s::LDS_BOUNDS.on(),
            lds_first_init: s::LDS_FIRST_INIT.on(),
            wide_loop_exits: s::SHADER_WIDE_LOOP_EXITS.on(),
            water_tile_lighting: s::SHADER_WATER_TILE_LIGHTING.on(),
            quad_sample_mask: s::SAMPLE_MASK.on(),
            native_f16: s::NATIVE_F16.on(),
            heap_kind_guard: s::SHADER_HEAP_KIND_GUARD.on(),
            ..Options::default()
        }
    }

    /// The containers of `path`: a folder's `.bin` files, or one file of length-prefixed
    /// containers behind an 8-byte tag.
    fn containers(path: &Path) -> Vec<Vec<u8>> {
        if path.is_dir() {
            let mut names: Vec<PathBuf> = std::fs::read_dir(path)
                .expect("the folder of containers")
                .filter_map(|e| Some(e.ok()?.path()))
                .filter(|p| p.extension().is_some_and(|x| x == "bin"))
                .collect();
            names.sort();
            return names.iter().filter_map(|p| std::fs::read(p).ok()).collect();
        }
        let bytes = std::fs::read(path).expect("the file of containers");
        let mut out = Vec::new();
        let mut at = 8;
        while let Some(len) = bytes.get(at..at + 4) {
            let len = u32::from_le_bytes(len.try_into().unwrap()) as usize;
            let Some(body) = bytes.get(at + 4..at + 4 + len) else { break };
            out.push(body.to_vec());
            at += 4 + len;
        }
        out
    }

    #[derive(Default)]
    struct Tally {
        containers: usize,
        translated: BTreeMap<String, usize>,
        refused: BTreeMap<String, usize>,
        converted: BTreeMap<String, usize>,
        failed: BTreeMap<String, BTreeMap<String, usize>>,
        dxil_bytes: usize,
        library_bytes: usize,
    }

    fn stage_name(stage: HwStage) -> String {
        format!("{stage:?}")
    }

    /// One conversion as the native host asks for it: a mesh program with its reflection, any
    /// other as a plain library.
    fn convert(msc: &Msc, dxil: &[u8], layout: Option<&baremetal_backend::backend::RootLayout>, mesh: bool, dual: bool) -> Result<usize, String> {
        // The phone works the layout's places out by rule (`msc::laid_out`), having no converter
        // to ask: the rule must be the converter's for every layout converted here.
        if let Some(l) = layout {
            let (rule, theirs) = (baremetal_metal::msc::laid_out(l), msc.locations(l).map_err(|e| e.to_string())?);
            if rule != theirs {
                return Err(format!("the layout rule differs from the converter: {rule:?} by rule, {theirs:?} by the converter"));
            }
        }
        if mesh {
            msc.convert_mesh_with(dxil, layout, false).map(|(lib, _)| lib.len()).map_err(|e| e.to_string())
        } else {
            msc.convert_with(dxil, None, layout, dual).map(|(_, lib)| lib.len()).map_err(|e| e.to_string())
        }
    }

    /// A refusal's first line without what differs from shader to shader, for the tally.
    fn reason(text: &str) -> String {
        let line = text.lines().next().unwrap_or("").trim();
        let mut out = String::new();
        let mut digits = 0;
        for c in line.chars().take(140) {
            if c.is_ascii_hexdigit() && !c.is_ascii_alphabetic() || (digits > 0 && c.is_ascii_hexdigit()) {
                digits += 1;
                if digits == 1 {
                    out.push('#');
                }
            } else {
                digits = 0;
                out.push(c);
            }
        }
        out
    }

    pub fn main() {
        let usage = || -> ! {
            eprintln!("{USAGE}");
            std::process::exit(2)
        };
        let mut args = std::env::args().skip(1);
        let (mut input, mut converter, mut out, mut misses, mut dxil) = (None, None, None, None, None);
        let (mut pairs, mut wanted): (Option<PathBuf>, Option<PathBuf>) = (None, None);
        let mut only: Option<String> = None;
        let mut rect = false;
        let mut mesh_pipelines = false;
        let (mut family, mut ios, mut jobs, mut limit, mut dual) = (1010u32, 26u32, 4usize, usize::MAX, false);
        let mut id = "Metal Shader Converter 4.0.3 for Windows, prebaked".to_owned();
        while let Some(a) = args.next() {
            let mut value = || args.next().unwrap_or_else(|| usage());
            match a.as_str() {
                "--converter" => converter = Some(value()),
                "--out" => out = Some(PathBuf::from(value())),
                "--misses" => misses = Some(PathBuf::from(value())),
                "--only" => only = Some(value()),
                "--dxil" => dxil = Some(PathBuf::from(value())),
                "--pairs" => pairs = Some(PathBuf::from(value())),
                "--match" => wanted = Some(PathBuf::from(value())),
                "--family" => family = value().parse().unwrap_or_else(|_| usage()),
                "--ios" => ios = value().parse().unwrap_or_else(|_| usage()),
                "--id" => id = value(),
                "-j" => jobs = value().parse().unwrap_or_else(|_| usage()),
                "--limit" => limit = value().parse().unwrap_or_else(|_| usage()),
                "--dual" => dual = true,
                "--rect" => rect = true,
                "--mesh" => mesh_pipelines = true,
                _ if !a.starts_with('-') && input.is_none() => input = Some(PathBuf::from(a)),
                _ => usage(),
            }
        }
        let converter = converter.unwrap_or_else(|| usage());
        let started = Instant::now();

        // The conversions a phone noted as missing: made as it described them, with its manifest.
        if let Some(dir) = misses {
            let manifest = Manifest::read(&dir).unwrap_or_else(|| panic!("no {} in {}", prebuilt::MANIFEST, dir.display()));
            let msc = Msc::open_for_ios(&converter, &manifest.id, manifest.family, manifest.ios).unwrap_or_else(|e| panic!("{e}"));
            baremetal_metal::disk::use_dir(dir.clone());
            let mut files = prebuilt::misses(&dir);
            // One record, for a phone that waits for it (`baremetal_metal::live_source`): the
            // exit code says what became of it, the last line why.
            if let Some(key) = &only {
                if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
                    println!("refused: {key:?} is not a library's name");
                    std::process::exit(2);
                }
                files.retain(|f| f.file_stem().is_some_and(|s| s.to_string_lossy() == *key));
                let made = dir.join(key).is_file();
                let outcome = match files.first().map(|f| (f, prebuilt::read_miss(f))) {
                    // Converted before (the record is deleted when it is): nothing to do.
                    None if made => Ok(()),
                    None => Err((2, "no record of that name under missing".to_owned())),
                    Some((_, None)) => Err((3, "an unreadable record".to_owned())),
                    Some((file, Some(miss))) => match catch_unwind(AssertUnwindSafe(|| convert(&msc, &miss.dxil, miss.layout.as_ref(), miss.mesh, miss.dual_source))) {
                        Ok(Ok(_)) if dir.join(key).is_file() => {
                            let _ = std::fs::remove_file(file);
                            let _ = std::fs::remove_file(file.with_extension("dxil"));
                            Ok(())
                        }
                        // The phone made the name from another converter id, family or version.
                        Ok(Ok(_)) => Err((3, "converted, but under another name than the one asked for (the manifest here is not the phone's)".to_owned())),
                        Ok(Err(e)) => Err((3, reason(&e))),
                        Err(_) => Err((3, "the converter panicked".to_owned())),
                    },
                };
                match outcome {
                    Ok(()) => {
                        println!("converted: {key}");
                        return;
                    }
                    Err((code, why)) => {
                        println!("refused: {why}");
                        std::process::exit(code);
                    }
                }
            }
            let (next, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
            let failed: Mutex<BTreeMap<String, usize>> = Mutex::default();
            std::thread::scope(|s| {
                for _ in 0..jobs.max(1) {
                    s.spawn(|| {
                        while let Some(file) = files.get(next.fetch_add(1, Relaxed)) {
                            let Some(miss) = prebuilt::read_miss(file) else {
                                *failed.lock().unwrap().entry("an unreadable record".into()).or_default() += 1;
                                continue;
                            };
                            match convert(&msc, &miss.dxil, miss.layout.as_ref(), miss.mesh, miss.dual_source) {
                                Ok(_) => {
                                    done.fetch_add(1, Relaxed);
                                    // Converted: the record has served.
                                    let _ = std::fs::remove_file(file);
                                    let _ = std::fs::remove_file(file.with_extension("dxil"));
                                }
                                Err(e) => *failed.lock().unwrap().entry(reason(&e)).or_default() += 1,
                            }
                        }
                    });
                }
            });
            println!("misses: {} records, {} converted in {:.0} s", files.len(), done.load(Relaxed), started.elapsed().as_secs_f64());
            for (why, n) in failed.into_inner().unwrap() {
                println!("  failed {n}: {why}");
            }
            return;
        }

        // DXIL that needs no translation: plain, and the mesh tests' programs with their reflection.
        if let Some(folder) = dxil {
            let out = out.unwrap_or_else(|| usage());
            std::fs::create_dir_all(&out).expect("the cache folder");
            let msc = Msc::open_for_ios(&converter, &id, family, ios).unwrap_or_else(|e| panic!("{e}"));
            baremetal_metal::disk::use_dir(out.clone());
            Manifest { id: id.clone(), family, ios, options: String::new() }.write(&out).expect("the manifest");
            let mut files: Vec<PathBuf> = std::fs::read_dir(&folder)
                .expect("the folder of DXIL")
                .filter_map(|e| Some(e.ok()?.path()))
                .filter(|p| p.extension().is_some_and(|x| x == "dxil"))
                .collect();
            files.sort();
            let (mut made, mut failed) = (0, 0);
            for file in &files {
                let stem = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                let bytes = std::fs::read(file).expect("a DXIL file");
                let mut results = vec![("plain", msc.convert_with(&bytes, None, None, false).map(drop).map_err(|e| e.to_string()))];
                let amplification = stem.ends_with("_as");
                if amplification || stem.ends_with("_ms") || stem.contains("_ms_") {
                    results.push(("mesh", msc.convert_mesh_with(&bytes, None, amplification).map(drop).map_err(|e| e.to_string())));
                }
                for (form, result) in results {
                    match result {
                        Ok(()) => made += 1,
                        Err(e) => {
                            failed += 1;
                            println!("  {stem} ({form}): {}", reason(&e));
                        }
                    }
                }
            }
            // The conversions the GPU tests ask for with root layouts of their own.
            let mut own = 0;
            if folder.join("heap_ps.dxil").exists() {
                for (what, bytes, layout) in crate::test_layouts::conversions(&folder) {
                    own += 1;
                    match convert(&msc, &bytes, Some(&layout), false, false) {
                        Ok(_) => made += 1,
                        Err(e) => {
                            failed += 1;
                            println!("  {what}: {}", reason(&e));
                        }
                    }
                }
            }
            println!("{} DXIL files and {own} of the tests' own layouts: {made} conversions made, {failed} failed", files.len());
            return;
        }

        let (input, out) = (input.unwrap_or_else(|| usage()), out.unwrap_or_else(|| usage()));
        std::fs::create_dir_all(&out).expect("the cache folder");
        let msc = Msc::open_for_ios(&converter, &id, family, ios).unwrap_or_else(|e| panic!("{e}"));
        baremetal_metal::disk::use_dir(out.clone());
        let options = options();
        Manifest { id: id.clone(), family, ios, options: format!("{options:?}") }.write(&out).expect("the manifest");
        let mut all = containers(&input);
        all.truncate(limit);

        // The pipelines a run log names: what each can ask for beyond its shaders' plain forms.
        if let Some(log) = pairs {
            let text = std::fs::read_to_string(&log).expect("the log or list of pairs");
            let wanted = wanted.map(|p| (p.display().to_string(), std::fs::read(&p).expect("the DXIL to match")));
            let by_hash: std::collections::HashMap<String, &Vec<u8>> =
                all.iter().map(|c| (blake3::hash(c).to_hex()[..16].to_owned(), c)).collect();
            let before = std::fs::read_dir(&out).map_or(0, Iterator::count);
            let named = if mesh_pipelines { crate::pairs::mesh_pairs(&text) } else { crate::pairs::pairs(&text) };
            let (mut absent, mut made, mut refused, mut failed) = (0, 0, BTreeMap::<String, usize>::new(), BTreeMap::<String, usize>::new());
            for (vertex, pixel) in &named {
                let (Some(vs), Some(ps)) = (by_hash.get(vertex), by_hash.get(pixel)) else {
                    absent += 1;
                    println!("  vertex {vertex} pixel {pixel}: not among the containers");
                    continue;
                };
                let asked = if mesh_pipelines {
                    crate::pairs::mesh_translations(vs, ps, &options)
                } else {
                    crate::pairs::translations(vs, ps, &options)
                };
                for (what, shader) in asked {
                    let shader = match shader {
                        Ok(shader) => shader,
                        Err(e) => {
                            *refused.entry(format!("{what}: {}", reason(&e))).or_default() += 1;
                            continue;
                        }
                    };
                    if let Some((name, bytes)) = &wanted
                        && *bytes == shader.dxil
                    {
                        println!("  {name} is the {what} of vertex {vertex} pixel {pixel}");
                    }
                    let layout = prebuilt::layout_of(&shader);
                    match convert(&msc, &shader.dxil, layout.as_ref(), shader.stage == HwStage::Ms, false) {
                        Ok(_) => made += 1,
                        Err(e) => *failed.entry(format!("{what}: {}", reason(&e))).or_default() += 1,
                    }
                }
            }
            let after = std::fs::read_dir(&out).map_or(0, Iterator::count);
            println!(
                "{} pipelines named, {absent} not among the containers; {made} conversions, {} of them new to the cache, in {:.0} s",
                named.len(),
                after.saturating_sub(before),
                started.elapsed().as_secs_f64()
            );
            for (why, n) in refused {
                println!("  translator refused {n}: {why}");
            }
            for (why, n) in failed {
                println!("  converter failed {n}: {why}");
            }
            return;
        }
        println!("{} containers; converter id {id:?}, GPU family {family}, iOS {ios}; {jobs} at a time", all.len());
        let next = AtomicUsize::new(0);
        let total: Mutex<Tally> = Mutex::default();
        std::thread::scope(|s| {
            for _ in 0..jobs.max(1) {
                s.spawn(|| {
                    let mut t = Tally::default();
                    while let Some(container) = all.get(next.fetch_add(1, Relaxed)) {
                        t.containers += 1;
                        let shader = match catch_unwind(AssertUnwindSafe(|| translate_with(container, options.clone()))) {
                            Ok(Ok(shader)) => shader,
                            Ok(Err(e)) => {
                                *t.refused.entry(reason(&e.to_string())).or_default() += 1;
                                continue;
                            }
                            Err(_) => {
                                *t.refused.entry("the translator panicked".into()).or_default() += 1;
                                continue;
                            }
                        };
                        let stage = stage_name(shader.stage);
                        *t.translated.entry(stage.clone()).or_default() += 1;
                        t.dxil_bytes += shader.dxil.len();
                        let layout = prebuilt::layout_of(&shader);
                        let mesh = shader.stage == HwStage::Ms;
                        let mut forms = vec![false];
                        if dual && shader.stage == HwStage::Ps {
                            forms.push(true);
                        }
                        for dual_source in forms {
                            match convert(&msc, &shader.dxil, layout.as_ref(), mesh, dual_source) {
                                Ok(bytes) => {
                                    *t.converted.entry(stage.clone()).or_default() += 1;
                                    t.library_bytes += bytes;
                                }
                                Err(e) => *t.failed.entry(stage.clone()).or_default().entry(reason(&e)).or_default() += 1,
                            }
                        }
                        // A vertex shader drawn as a rectangle list is translated again for it, at
                        // the first such draw: made ahead here. One the translator refuses in that
                        // form is never drawn so.
                        if rect && shader.stage == HwStage::Vs {
                            let stage = "Vs for rectangle lists".to_owned();
                            let o = Options { rect_list: true, ..options.clone() };
                            let Ok(Ok(shader)) = catch_unwind(AssertUnwindSafe(|| translate_with(container, o))) else {
                                *t.refused.entry("a vertex shader for rectangle lists".into()).or_default() += 1;
                                continue;
                            };
                            *t.translated.entry(stage.clone()).or_default() += 1;
                            match convert(&msc, &shader.dxil, prebuilt::layout_of(&shader).as_ref(), false, false) {
                                Ok(bytes) => {
                                    *t.converted.entry(stage).or_default() += 1;
                                    t.library_bytes += bytes;
                                }
                                Err(e) => *t.failed.entry(stage).or_default().entry(reason(&e)).or_default() += 1,
                            }
                        }
                    }
                    let mut all = total.lock().unwrap();
                    all.containers += t.containers;
                    all.dxil_bytes += t.dxil_bytes;
                    all.library_bytes += t.library_bytes;
                    for (k, n) in t.translated {
                        *all.translated.entry(k).or_default() += n;
                    }
                    for (k, n) in t.refused {
                        *all.refused.entry(k).or_default() += n;
                    }
                    for (k, n) in t.converted {
                        *all.converted.entry(k).or_default() += n;
                    }
                    for (k, m) in t.failed {
                        for (why, n) in m {
                            *all.failed.entry(k.clone()).or_default().entry(why).or_default() += n;
                        }
                    }
                });
            }
        });
        let t = total.into_inner().unwrap();
        let translated: usize = t.translated.values().sum();
        let refused: usize = t.refused.values().sum();
        let converted: usize = t.converted.values().sum();
        let failed: usize = t.failed.values().flat_map(|m| m.values()).sum();
        println!(
            "{} containers in {:.0} s: {translated} translated, {refused} refused by the translator; {converted} conversions made, {failed} failed",
            t.containers,
            started.elapsed().as_secs_f64()
        );
        println!("translated DXIL {:.1} MB, libraries {:.1} MB", t.dxil_bytes as f64 / 1e6, t.library_bytes as f64 / 1e6);
        for (stage, n) in &t.translated {
            let ok = t.converted.get(stage).copied().unwrap_or(0);
            let bad: usize = t.failed.get(stage).map_or(0, |m| m.values().sum());
            println!("  {stage}: {n} translated, {ok} converted, {bad} failed");
        }
        let mut refusals: Vec<_> = t.refused.iter().collect();
        refusals.sort_by(|a, b| b.1.cmp(a.1));
        for (why, n) in refusals.iter().take(25) {
            println!("  translator refused {n}: {why}");
        }
        for (stage, m) in &t.failed {
            let mut rows: Vec<_> = m.iter().collect();
            rows.sort_by(|a, b| b.1.cmp(a.1));
            for (why, n) in rows.iter().take(15) {
                println!("  converter failed {stage} {n}: {why}");
            }
        }
    }
}
