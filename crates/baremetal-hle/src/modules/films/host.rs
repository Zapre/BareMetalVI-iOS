//! The title's calls of its film library, on the phone.

use super::video_toolbox;
use super::{Films, Library, install, installed, pack::FilmPack};
use crate::title::{call_win64, is_title_code};
use baremetal_rt::reg::{R8, R9, RAX, RCX, RDX};
use baremetal_rt::{Binding, Cpu, import_thunk};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const LIBRARY: &str = "bink2scarlett.dll";

/// Runs `with` for a call of lifted code, with its first four arguments.
unsafe fn answer(cpu: *mut Cpu, with: impl FnOnce(&Films, &[u64]) -> u64) {
    // SAFETY: the Cpu of the call, handed to us by the runtime.
    let cpu = unsafe { &mut *cpu };
    let args = [cpu.r[RCX], cpu.r[RDX], cpu.r[R8], cpu.r[R9]];
    if let Some(films) = installed() {
        cpu.r[RAX] = with(films, &args);
    }
}

unsafe extern "C" fn open(cpu: *mut Cpu) {
    // SAFETY: the title's call of the library, passed on.
    unsafe { answer(cpu, |f, a| f.open(&a[..3])) }
}

unsafe extern "C" fn close(cpu: *mut Cpu) {
    // SAFETY: as above.
    unsafe { answer(cpu, |f, a| f.close(&a[..1])) }
}

unsafe extern "C" fn do_frame(cpu: *mut Cpu) {
    // SAFETY: as above.
    unsafe { answer(cpu, |f, a| f.do_frame(&a[..1])) }
}

unsafe extern "C" fn do_async(cpu: *mut Cpu) {
    // SAFETY: as above.
    unsafe { answer(cpu, |f, a| f.do_async(&a[..3])) }
}

unsafe extern "C" fn wait_async(cpu: *mut Cpu) {
    // SAFETY: as above.
    unsafe { answer(cpu, |f, a| f.wait_async(&a[..2])) }
}

type Raw = unsafe extern "C" fn(*mut Cpu);

/// The library's functions that are answered here.
const CALLS: [(&str, Raw); 5] = [
    ("BinkOpenWithOptions", open),
    ("BinkClose", close),
    ("BinkDoFrame", do_frame),
    ("BinkDoFrameAsyncMulti", do_async),
    ("BinkDoFrameAsyncWait", wait_async),
];

/// Takes the place of the five imports if `BAREMETAL_FILMS` asks for it and the film file is there. Call once, when
/// the executable's imports are bound and before the title starts. Everything is found before anything is changed.
pub(crate) fn watch(image: &baremetal_loader::native::NativeImage) {
    let path = std::env::var_os("BAREMETAL_GPK_DIR").map(|d| std::path::Path::new(&d).join("films").join("films.bin"));
    let alone = path.as_ref().is_some_and(|p| p.with_extension("alone").exists());
    let Some(any) = super::wanted(baremetal_core::switches::FILMS.var().ok().as_deref(), alone) else {
        if alone {
            tracing::error!("films: switched off, and the packs hold zeros in place of these clips (films.alone)");
        }
        return;
    };
    match path.ok_or("there is no pack folder".to_owned()).and_then(|path| take(image, any, alone, &path)) {
        Ok(()) => {}
        Err(e) if alone => tracing::error!("films: off, and the packs hold zeros in place of these clips (films.alone): {e}"),
        Err(e) => tracing::warn!("films: off, the title's library plays every clip: {e}"),
    }
}

fn take(image: &baremetal_loader::native::NativeImage, any: bool, alone: bool, path: &std::path::Path) -> Result<(), String> {
    let pack = FilmPack::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let make = video_toolbox::maker()?;
    let mut slots = Vec::new();
    for (name, ours) in CALLS {
        let rva = image
            .info()
            .imports
            .iter()
            .filter(|m| m.dll.eq_ignore_ascii_case(LIBRARY))
            .flat_map(|m| &m.entries)
            .find(|e| {
                matches!(&e.symbol, baremetal_pe::ImportSymbol::Name { name: n, .. } if n == name)
            })
            .map(|e| e.iat_slot_rva)
            .ok_or_else(|| format!("the executable has no import of {name}"))?;
        // SAFETY: an IAT slot of the mapped image, 8-byte aligned, filled by the bind just done.
        let slot = unsafe { AtomicU64::from_ptr((image.base() + rva as usize) as *mut u64) };
        let theirs = slot.load(Ordering::Acquire);
        if !is_title_code(theirs as usize) {
            return Err(format!("{name} is not the title's own here"));
        }
        let thunk = import_thunk(&format!("{LIBRARY}!{name} (films)"), Binding::Raw(ours))
            .map_err(|e| format!("no thunk for {name}: {e:#}"))?;
        slots.push((slot, theirs as usize, thunk));
    }
    let library = Library {
        call: call_win64,
        open: slots[0].1,
        close: slots[1].1,
        do_frame: slots[2].1,
        do_async: slots[3].1,
        wait_async: slots[4].1,
    };
    let clips = pack.clips.len();
    let mut films = Films::new(pack, library, Arc::from(make), |at, len| {
        crate::modules::xmem_physical::report_bytes(at, len)
    });
    films.any_samples = any;
    films.alone = alone;
    install(films);
    for (slot, _, thunk) in slots {
        // Lifted code reads the slot whole, and the title has not started.
        slot.store(thunk, Ordering::Release);
    }
    tracing::info!(clips, alone, file = %path.display(), "films: the video hardware is to play the clips in the film file");
    Ok(())
}
