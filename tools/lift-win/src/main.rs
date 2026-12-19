//! `lift_input` for a host that is not a Mac: the same patched copy of the title's executable that
//! `apps/baremetal/examples/lift_input.rs` writes (the hang watchdog and the output size, back buffer
//! pool check, render scale and upscaler picker that the `BAREMETAL_*` switches ask for), so that a lift
//! made on Windows bakes in what a lift made on the Mac does.
//!
//! Why a second file: `baremetal_loader::resolution::{write, apply_asked}` are compiled for Apple
//! targets only, although they are plain byte edits. This file applies the same groups with the parts of
//! `resolution` that every target has (`matches`, the `*_code` builders, the sites, the `asked_*` readers).
//! If those two functions lose their `cfg`, this becomes `include!` of the example and nothing else.
//! Keep the two in step: the group rules below are `Requested::groups` and `apply_requested`.
//!
//! `lift_input <title.exe> <out.exe> [--title-fixes]`; writes `<out.exe>.known` for `lift-split --known`.
//! `--title-fixes`: also the fixes of the title's own bugs that `baremetal_game` lists for the build
//! (`KnownBuild::title_fixes`). Off by default, so a lift made before them is still made again byte for
//! byte (`variant.py --title-fixes` makes a variant with them). The output is
//! game data: it stays outside the repository, and the tool refuses a path inside it.
use anyhow::{Context, Result, bail};
use baremetal_loader::resolution::{self, Patched, Site};

/// `resolution::write_together`: all sites of a group are checked, then all are written.
///
/// # Safety
/// `base..base + size` is the caller's own buffer.
unsafe fn write_together(base: usize, size: usize, parts: &[(&Site, &[u8])]) -> Patched {
    for (site, code) in parts {
        if code.len() > site.bytes.len() {
            return Patched::Failed("replacement longer than the bytes compared");
        }
        // SAFETY: the caller's buffer; `matches` checks the bounds.
        let found = unsafe { resolution::matches(base, size, site) };
        if found != Patched::Done {
            return found;
        }
    }
    for (site, code) in parts {
        // SAFETY: validated above.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), (base + site.at) as *mut u8, code.len()) };
    }
    Patched::Done
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let (input, output, title_fixes) = match args.as_slice() {
        [_, input, output] => (input, output, false),
        [_, input, output, flag] if flag == "--title-fixes" => (input, output, true),
        _ => bail!("usage: lift_input <title.exe> <out.exe> [--title-fixes]"),
    };
    // Game bytes never go in the repository: refuse an output path inside it.
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize()?;
    let out_dir = std::path::Path::new(output).parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
    if out_dir.canonicalize().with_context(|| format!("no folder for {output}"))?.starts_with(&repo) {
        bail!("{output} is inside the repository ({}): game data stays outside it", repo.display());
    }
    let bytes = std::fs::read(input).with_context(|| format!("reading {input}"))?;
    let hash = blake3::hash(&bytes).to_hex().to_string();
    let known = baremetal_game::identify(&hash);
    println!("build          {}", known.map_or("unknown", |b| b.label));
    let info = baremetal_pe::ImageInfo::parse(&bytes)?;
    // The image as the loader lays it out (sections at their RVAs), so the patches find their sites.
    let mut image = vec![0u8; info.size_of_image as usize];
    let raw = |s: &baremetal_pe::SectionInfo| {
        let n = if s.virtual_size == 0 { s.file_size } else { s.file_size.min(s.virtual_size) };
        (s.file_offset as usize, s.rva as usize, n as usize)
    };
    for s in &info.sections {
        let (off, rva, n) = raw(s);
        let src = bytes.get(off..off + n).context("a section past the end of the file")?;
        image[rva..rva + n].copy_from_slice(src);
    }
    let original = image.clone();
    let (base, size) = (image.as_mut_ptr() as usize, image.len());
    if baremetal_core::switches::NO_HANG_WATCHDOG.on() {
        for p in known.map(|b| b.hang_watchdog).unwrap_or_default() {
            let site = Site { at: p.rva as usize, what: "hang watchdog", bytes: p.original };
            // SAFETY: `image` is this function's own buffer of the image's size.
            let r = unsafe { write_together(base, size, &[(&site, p.replacement)]) };
            println!("hang watchdog  {} at +{:#x}", if matches!(r, Patched::Done) { "off" } else { "left on" }, p.rva);
        }
    }
    if title_fixes {
        for f in known.map(|b| b.title_fixes).unwrap_or_default() {
            let site = Site { at: f.patch.rva as usize, what: f.what, bytes: f.patch.original };
            // SAFETY: as above.
            let r = unsafe { write_together(base, size, &[(&site, f.patch.replacement)]) };
            println!("title fix      {} at +{:#x}: {r:?}", f.what, f.patch.rva);
        }
    }
    // `Requested::groups`: the pool check and the resized output go together.
    let mut groups: Vec<(Vec<(&'static Site, Vec<u8>)>, String)> = Vec::new();
    if let Some((w, h)) = resolution::asked_output() {
        let mut group = vec![(&resolution::OUTPUT, resolution::output_code(w, h))];
        if (w, h) != (3840, 2160) {
            group.push((&resolution::POOL_CHECK, resolution::pool_check_code()));
        }
        groups.push((group, format!("{w}x{h}")));
    }
    if let Some(s) = resolution::asked_render_scale() {
        groups.push((vec![(&resolution::OWN_SCALE, resolution::own_scale_code(s))], format!("{s}")));
    }
    if let Some(kind) = resolution::asked_upscaler() {
        groups.push((vec![(&resolution::PICKER, resolution::picker_code(kind))], format!("returns {kind}")));
    }
    // `resolution::apply_asked`: the streaming pool and its budgets (`BAREMETAL_STREAM_POOL_MIB`).
    if let Some(pool) = resolution::asked_stream_pool()
        && let Some(code) = resolution::stream_budgets_code(pool)
    {
        groups.push((vec![(&resolution::STREAM_BUDGETS, code)], format!("{} MiB", pool >> 20)));
    }
    for (group, value) in &groups {
        let parts: Vec<(&Site, &[u8])> = group.iter().map(|(s, c)| (*s, c.as_slice())).collect();
        // SAFETY: as above.
        let done = unsafe { write_together(base, size, &parts) };
        for (site, _) in &parts {
            println!("resolution: {} ({value}) at title+{:#x}: {done:?}", site.what, site.at);
        }
    }
    // The picker's replacement (`mov eax, n; ret`) is shorter than its site: the old bytes past the new
    // `ret` would decode as stray instructions. NOPs there; nothing reaches them.
    let p = resolution::PICKER;
    let site = p.at..p.at + p.bytes.len();
    let mut known_rvas = String::new();
    if image[site.clone()] != original[site.clone()] {
        let end = site.clone().rev().find(|&i| image[i] != original[i]).map_or(p.at, |i| i + 1);
        image[end..site.end].fill(0x90);
        known_rvas.push_str(&format!("{:#x}\n", p.at));
        println!("upscaler picker: {} bytes after the patch set to NOPs; {:#x} listed in {output}.known", site.end - end, p.at);
    }
    std::fs::write(format!("{output}.known"), known_rvas).with_context(|| format!("writing {output}.known"))?;
    let mut out = bytes.clone();
    let mut changed = 0usize;
    for s in &info.sections {
        let (off, rva, n) = raw(s);
        changed += out[off..off + n].iter().zip(&image[rva..rva + n]).filter(|(a, b)| a != b).count();
        out[off..off + n].copy_from_slice(&image[rva..rva + n]);
    }
    std::fs::write(output, &out).with_context(|| format!("writing {output}"))?;
    println!("{changed} bytes changed; wrote {output}");
    Ok(())
}
