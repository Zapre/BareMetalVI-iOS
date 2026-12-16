//! The size of the title's UI plane (`BAREMETAL_UI_SIZE`).
//!
//! What the title does (its executable, version 1.0.2.1, image offsets). Its video settings carry a
//! second size beside the output size, and a flag that turns it on (settings +0x1e8 the flag, +0x1ec
//! and +0x1f0 the size; `video.uiOverlay` and `video.uiResolution` in its saved settings). As a Series S
//! the flag is on and the size is 3840x2160 whatever the output size: the values come from the title's
//! own packed settings, through its settings parser. A saved file that says otherwise is not followed
//! and no host answer is asked. The device configuration takes them (+0x1e0fb30: +0x134, +0x138 and
//! +0x13c of it, through +0x7b4e10), and the graphics init (+0x19f4df0) copies the configuration whole,
//! 0x1e8 bytes, to +0xa9437b8 with `memcpy`. Nothing else ever writes the copy, where the size is at
//! +0xa9438ec and +0xa9438f0 and the flag at +0xa9438f4. From there the title makes its UI plane: two
//! RGBA8 surfaces of that size in its back buffer pool (+0x5eb2590), and its render target set-up
//! (+0x2473850) makes two depth targets, an R10G10B10A2, an R11G11B10, five BGRA8 and a strip from it.
//! Seventeen places choose between the screen size and this one by the flag.
//!
//! The UI is drawn for a 3840x2160 surface. On a smaller one the prompts and the panels come out larger
//! in proportion while lists keep their place: at 2560x1440 one and a half times (the landing screen,
//! the pause menu and the world were coherent), at 1920x1080 twice, at the output size of a phone,
//! 1280x720, three times, which is too large. With the flag off and the settings left on, the picture
//! filled a third of the window. So the size is the lever, not the flag, and it is not the output size.
//!
//! Here the size asked for takes the place of the title's when the host's `memcpy` makes that copy: every
//! reader of the copy comes after it. Only smaller, only 16:9, and only where the title's own is on.
//!
//! The graphics init calls `memcpy` through the executable's import of it from `vcruntime140.dll`. Where
//! the title's own `vcruntime140.dll` is loaded (the phone: the lift has a unit for it), that DLL serves
//! the import and the host's `memcpy` never sees the copy. Then [`watch_config_copy`] puts a host copy that
//! watches for it in that one import slot of the executable, and gives the slot back to the title's own
//! once the copy has been seen.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The graphics init and its first bytes up to the length of the copy (compared before anything is
/// written: another build of the title is left alone).
const GRAPHICS_INIT: usize = 0x19f_4df0;
const GRAPHICS_INIT_BYTES: [u8; 32] = [
    0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x70, 0xc5, 0xf8, 0x29, 0x74, 0x24, 0x60, 0x48, 0x89,
    0xca, 0x48, 0x8d, 0x0d, 0xae, 0xe9, 0xf4, 0x08, 0x41, 0xb8, 0xe8, 0x01, 0x00, 0x00,
];
/// Where the graphics init copies the device configuration, and the configuration's length.
const CONFIG: usize = 0xa94_37b8;
pub const CONFIG_LEN: usize = 0x1e8;
/// In the configuration: the UI plane's width and height, and the flag that turns it on.
const UI_WIDTH: usize = 0x134;
const UI_HEIGHT: usize = 0x138;
const UI_FLAG: usize = 0x13c;

/// The size `BAREMETAL_UI_SIZE` asks for: `<width>x<height>`, 16:9, from 1280x720 to 3840x2160; unset,
/// empty or `title` for the title's own.
pub fn parse(raw: Option<&str>) -> Result<Option<(u32, u32)>, String> {
    let Some(raw) = raw.map(str::trim).filter(|r| !r.is_empty() && *r != "title") else {
        return Ok(None);
    };
    let size = raw
        .split_once(['x', 'X'])
        .and_then(|(w, h)| Some((w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?)))
        .filter(|&(w, h)| (1280..=3840).contains(&w) && w % 16 == 0 && w / 16 * 9 == h);
    size.map(Some).ok_or_else(|| {
        format!("BAREMETAL_UI_SIZE={raw}: expected a 16:9 size from 1280x720 to 3840x2160, as 2560x1440, or title; the title's UI size stays")
    })
}

fn asked() -> Option<(u32, u32)> {
    static ASKED: std::sync::OnceLock<Option<(u32, u32)>> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| {
        let raw = baremetal_core::switches::UI_SIZE.var().ok();
        parse(raw.as_deref()).unwrap_or_else(|why| {
            tracing::warn!("{why}");
            None
        })
    })
}

/// Puts `asked` in place of the UI plane's size in the configuration at `config`, if the plane is on and
/// larger: the size it had. `None` when nothing was changed.
///
/// # Safety
/// `config` is `CONFIG_LEN` writable bytes that nothing reads meanwhile.
unsafe fn resize(config: *mut u8, asked: (u32, u32)) -> Option<(u32, u32)> {
    // SAFETY: the caller's configuration; the three fields lie inside it.
    unsafe {
        let own = (
            config.add(UI_WIDTH).cast::<u32>().read_unaligned(),
            config.add(UI_HEIGHT).cast::<u32>().read_unaligned(),
        );
        if config.add(UI_FLAG).read() == 0 || asked.0 >= own.0 || asked.1 >= own.1 {
            return None;
        }
        config.add(UI_WIDTH).cast::<u32>().write_unaligned(asked.0);
        config.add(UI_HEIGHT).cast::<u32>().write_unaligned(asked.1);
        Some(own)
    }
}

/// Whether the image at `base` is the build this module knows: its graphics init where expected, and the
/// configuration's copy inside it.
fn known_build(base: usize) -> bool {
    let image = baremetal_loader::native::seh::unwind::image_base_of;
    image(base + GRAPHICS_INIT) == Some(base) && image(base + CONFIG + CONFIG_LEN - 1) == Some(base) && {
        // SAFETY: inside the mapped image (asked of the loader's tables), whose code bytes are only read.
        let there = unsafe { std::slice::from_raw_parts((base + GRAPHICS_INIT) as *const u8, GRAPHICS_INIT_BYTES.len()) };
        there == GRAPHICS_INIT_BYTES
    }
}

/// `true` the first time only: for lines said once.
fn first(once: &AtomicBool) -> bool {
    !once.swap(true, Ordering::Relaxed)
}

/// The host's `memcpy` has copied `CONFIG_LEN` bytes to `dst`: if that is the graphics init's copy of the
/// device configuration, the UI plane's size asked for takes the place of the title's (module docs).
/// Cheap for any other copy of that length, and once it is settled.
pub(crate) fn config_copied(dst: *mut u8) {
    static SETTLED: AtomicBool = AtomicBool::new(false);
    static NO_IMAGE: AtomicBool = AtomicBool::new(false);
    static ELSEWHERE: AtomicBool = AtomicBool::new(false);
    if SETTLED.load(Ordering::Relaxed) {
        return;
    }
    let Some(asked) = asked() else {
        SETTLED.store(true, Ordering::Relaxed);
        give_back();
        return;
    };
    let Some(base) = crate::runtime::main_image() else {
        if first(&NO_IMAGE) {
            tracing::warn!(
                "ui size: a copy of {CONFIG_LEN:#x} bytes to {dst:p} came before the title's image was known; waiting for the graphics init's copy of its configuration"
            );
        }
        return;
    };
    if dst as usize != base + CONFIG {
        if first(&ELSEWHERE) {
            tracing::info!(
                "ui size: a copy of {CONFIG_LEN:#x} bytes to {dst:p} is not the graphics init's (its configuration is at {:#x}, the image at {base:#x}); waiting for that one (said once)",
                base + CONFIG
            );
        }
        return;
    }
    SETTLED.store(true, Ordering::Relaxed);
    give_back();
    if !known_build(base) {
        tracing::warn!(
            "ui size: the title's UI plane keeps its size, its code at +{GRAPHICS_INIT:#x} is not the one expected (another build?)"
        );
        return;
    }
    // SAFETY: the copy the title's graphics init has just made, on its thread; every reader comes later.
    match unsafe { resize(dst, asked) } {
        Some(own) => tracing::info!(
            "ui size: the title's UI plane and the targets made from it are {}x{} in place of its {}x{} (BAREMETAL_UI_SIZE; title = its own); its prompts and panels are drawn {:.2} times as large",
            asked.0,
            asked.1,
            own.0,
            own.1,
            f64::from(own.1) / f64::from(asked.1)
        ),
        None => tracing::info!(
            "ui size: the title's UI plane is off or no larger than the {}x{} asked for, and stays",
            asked.0,
            asked.1
        ),
    }
}

/// The RVA of the IAT slot of an image's `memcpy` import from `vcruntime140.dll` (any case), if it has one.
#[cfg(any(test, all(target_vendor = "apple", target_arch = "aarch64")))]
fn memcpy_slot<'a>(modules: impl IntoIterator<Item = &'a baremetal_pe::ImportModule>) -> Option<u32> {
    modules
        .into_iter()
        .filter(|m| m.dll.eq_ignore_ascii_case("vcruntime140.dll"))
        .flat_map(|m| &m.entries)
        .find(|e| matches!(&e.symbol, baremetal_pe::ImportSymbol::Name { name, .. } if name == "memcpy"))
        .map(|e| e.iat_slot_rva)
}

/// What [`watch_config_copy`] does with the executable's `memcpy` slot.
#[cfg(any(test, all(target_vendor = "apple", target_arch = "aarch64")))]
#[derive(Debug, PartialEq, Eq)]
enum Watch {
    /// No UI size is asked for.
    NotAsked,
    /// Another build of the title: its configuration is not where this module looks.
    OtherBuild,
    /// The executable imports no `memcpy` from `vcruntime140.dll`.
    NoImport,
    /// The host serves the import: its `memcpy` sees the copy already.
    HostServes,
    /// The title's own `vcruntime140.dll` serves the slot at this RVA: the host watches it.
    Route(u32),
}

#[cfg(any(test, all(target_vendor = "apple", target_arch = "aarch64")))]
fn watch_plan(asked: bool, known: bool, slot: Option<u32>, served_by_title: impl FnOnce(u32) -> bool) -> Watch {
    match (asked, known, slot) {
        (false, ..) => Watch::NotAsked,
        (true, false, _) => Watch::OtherBuild,
        (true, true, None) => Watch::NoImport,
        (true, true, Some(rva)) if served_by_title(rva) => Watch::Route(rva),
        (true, true, Some(_)) => Watch::HostServes,
    }
}

/// The executable's `memcpy` slot while the host watches it: its address and the title's own entry.
static ROUTED: Mutex<Option<(usize, u64)>> = Mutex::new(None);

/// Puts `watcher` in the import slot at `slot` and keeps what was there, to give back.
///
/// # Safety
/// `slot` is an 8-byte aligned import slot, writable, that callers read with single loads, and nothing
/// else writes meanwhile.
#[cfg(any(test, all(target_vendor = "apple", target_arch = "aarch64")))]
unsafe fn route(slot: *mut u64, watcher: u64) {
    // SAFETY: the caller's slot, aligned; lifted code reads it whole, so either entry is seen.
    let slot_atomic = unsafe { AtomicU64::from_ptr(slot) };
    let own = slot_atomic.load(Ordering::Acquire);
    *ROUTED.lock().unwrap_or_else(|e| e.into_inner()) = Some((slot as usize, own));
    slot_atomic.store(watcher, Ordering::Release);
}

/// Gives the routed slot, if any, back the title's own entry (once).
fn give_back() {
    let Some((slot, own)) = ROUTED.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    // SAFETY: the slot `route` was given, which stays mapped and writable with the image.
    unsafe { AtomicU64::from_ptr(slot as *mut u64) }.store(own, Ordering::Release);
}

/// The title's `memcpy` (Microsoft's moves overlapping buffers as `memmove` does, so this one does too),
/// then `seen` for a copy of the configuration's length.
///
/// # Safety
/// As `memmove`: `src` readable and `dst` writable for `n` bytes.
#[cfg(any(test, all(target_vendor = "apple", target_arch = "aarch64")))]
unsafe fn copy_watching(dst: *mut u8, src: *const u8, n: usize, seen: impl FnOnce(*mut u8)) -> *mut u8 {
    if n != 0 {
        // SAFETY: the caller's buffers.
        unsafe { std::ptr::copy(src, dst, n) };
    }
    if n == CONFIG_LEN {
        seen(dst);
    }
    dst
}

/// The executable's `memcpy` while the host watches it: `rcx`, `rdx`, `r8` as the Windows call passes them.
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
unsafe extern "C" fn watched_memcpy(cpu: *mut baremetal_rt::Cpu) {
    use baremetal_rt::reg::{R8, RAX, RCX, RDX};
    // SAFETY: the Cpu of the call, handed to us by the runtime.
    let cpu = unsafe { &mut *cpu };
    let (dst, src, n) = (cpu.r[RCX] as *mut u8, cpu.r[RDX] as *const u8, cpu.r[R8] as usize);
    // SAFETY: the title's buffers, as its `memcpy` takes them.
    cpu.r[RAX] = unsafe { copy_watching(dst, src, n, config_copied) } as u64;
}

/// Once the main image's imports are bound: if a UI size is asked for and the title's own
/// `vcruntime140.dll` serves the image's `memcpy`, the host watches that slot until the graphics init has
/// copied its configuration, then gives it back (module docs). Says what it found.
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub(crate) fn watch_config_copy(image: &baremetal_loader::native::NativeImage) {
    let base = image.base();
    let slot_of = |rva: u32| base + rva as usize;
    let plan = watch_plan(
        asked().is_some(),
        known_build(base),
        memcpy_slot(&image.info().imports),
        // SAFETY: an IAT slot of the mapped image, filled by the bind just done.
        |rva| slot_of(rva) % 8 == 0 && crate::title::is_title_code(unsafe { (slot_of(rva) as *const u64).read() } as usize),
    );
    match plan {
        Watch::NotAsked => {}
        Watch::OtherBuild => tracing::warn!(
            "ui size: the title's UI plane keeps its size, its code at +{GRAPHICS_INIT:#x} is not the one expected (another build?)"
        ),
        Watch::NoImport => tracing::warn!(
            "ui size: the title's UI plane keeps its size: its executable imports no memcpy from vcruntime140.dll, which its graphics init copies the configuration with"
        ),
        Watch::HostServes => tracing::info!("ui size: the host's memcpy serves the executable and sees the configuration's copy"),
        Watch::Route(rva) => {
            let watcher = match baremetal_rt::import_thunk("vcruntime140.dll!memcpy (ui size)", baremetal_rt::Binding::Raw(watched_memcpy)) {
                Ok(t) => t,
                Err(e) => {
                    tracing::warn!("ui size: the title's UI plane keeps its size: no thunk for the watching memcpy: {e:#}");
                    return;
                }
            };
            // SAFETY: the executable's IAT slot, 8-byte aligned (checked), writable (images are not made
            // read-only), read whole by lifted code; the title has not started.
            unsafe { route(slot_of(rva) as *mut u64, watcher) };
            tracing::info!(
                "ui size: the title's own vcruntime140.dll serves its memcpy; the host's watches the executable's import (slot +{rva:#x}) until the graphics init has copied its configuration, then gives it back"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_a_sixteen_by_nine_size_or_the_titles_own() {
        assert_eq!(parse(None), Ok(None));
        assert_eq!(parse(Some(" ")), Ok(None));
        assert_eq!(parse(Some("title")), Ok(None));
        assert_eq!(parse(Some("2560x1440")), Ok(Some((2560, 1440))));
        assert_eq!(parse(Some(" 1920 X 1080 ")), Ok(Some((1920, 1080))));
        assert_eq!(parse(Some("3840x2160")), Ok(Some((3840, 2160))));
        for bad in ["1280x800", "640x360", "4096x2304", "2560", "x1440", "2560x", "1366x768"] {
            assert!(parse(Some(bad)).is_err(), "{bad}");
        }
    }

    fn config(flag: u8, size: (u32, u32)) -> Vec<u8> {
        let mut config = vec![0xa5u8; CONFIG_LEN];
        config[UI_WIDTH..UI_WIDTH + 4].copy_from_slice(&size.0.to_le_bytes());
        config[UI_HEIGHT..UI_HEIGHT + 4].copy_from_slice(&size.1.to_le_bytes());
        config[UI_FLAG] = flag;
        config
    }

    #[test]
    fn only_a_ui_plane_that_is_on_and_larger_is_made_smaller() {
        let mut on = config(1, (3840, 2160));
        let before = on.clone();
        // SAFETY: a buffer of the configuration's length.
        unsafe {
            assert_eq!(resize(on.as_mut_ptr(), (2560, 1440)), Some((3840, 2160)));
        }
        assert_eq!(on[UI_WIDTH..UI_WIDTH + 4], 2560u32.to_le_bytes());
        assert_eq!(on[UI_HEIGHT..UI_HEIGHT + 4], 1440u32.to_le_bytes());
        // Nothing else of the configuration changes.
        for (i, (now, was)) in on.iter().zip(&before).enumerate() {
            assert!(now == was || (UI_WIDTH..UI_HEIGHT + 4).contains(&i), "byte {i:#x}");
        }
        assert_eq!(on[UI_FLAG], 1);
        for mut same in [config(0, (3840, 2160)), config(1, (2560, 1440)), config(1, (1920, 1080))] {
            let before = same.clone();
            // SAFETY: as above.
            assert_eq!(unsafe { resize(same.as_mut_ptr(), (2560, 1440)) }, None);
            assert_eq!(same, before);
        }
    }

    fn module(dll: &str, names: &[(&str, u32)]) -> baremetal_pe::ImportModule {
        baremetal_pe::ImportModule {
            dll: dll.into(),
            entries: names
                .iter()
                .map(|&(name, iat_slot_rva)| baremetal_pe::ImportEntry {
                    symbol: baremetal_pe::ImportSymbol::Name { hint: 0, name: name.into() },
                    iat_slot_rva,
                })
                .collect(),
        }
    }

    #[test]
    fn the_watched_slot_is_the_executables_memcpy_from_vcruntime140() {
        // As the title's executable imports it (the slot is its, the other entries made up).
        let imports = [
            module("api-ms-win-crt-string-l1-1-0.dll", &[("memcpy", 0x100), ("strlen", 0x108)]),
            module("VCRUNTIME140.dll", &[("memchr", 0x6794348), ("memcmp", 0x6794350), ("memcpy", 0x6794358), ("memmove", 0x6794360)]),
        ];
        assert_eq!(memcpy_slot(&imports), Some(0x6794358));
        assert_eq!(memcpy_slot(&imports[..1]), None);
        let mut by_ordinal = module("vcruntime140.dll", &[]);
        by_ordinal.entries.push(baremetal_pe::ImportEntry { symbol: baremetal_pe::ImportSymbol::Ordinal(7), iat_slot_rva: 0x10 });
        assert_eq!(memcpy_slot([&by_ordinal]), None);
    }

    #[test]
    fn the_slot_is_watched_only_where_the_titles_own_runtime_serves_it() {
        // The phone: the title's vcruntime140.dll is loaded and serves the import.
        assert_eq!(watch_plan(true, true, Some(0x6794358), |rva| rva == 0x6794358), Watch::Route(0x6794358));
        // A Mac whose host serves vcruntime140's memory functions: its memcpy sees the copy already.
        assert_eq!(watch_plan(true, true, Some(0x6794358), |_| false), Watch::HostServes);
        assert_eq!(watch_plan(false, true, Some(0x6794358), |_| true), Watch::NotAsked);
        assert_eq!(watch_plan(true, false, Some(0x6794358), |_| true), Watch::OtherBuild);
        assert_eq!(watch_plan(true, true, None, |_| true), Watch::NoImport);
    }

    #[test]
    fn the_watching_copy_copies_as_the_titles_and_sees_only_the_configurations_length() {
        let src: Vec<u8> = (0..CONFIG_LEN).map(|i| i as u8).collect();
        let mut dst = vec![0u8; CONFIG_LEN];
        let mut seen = None;
        // SAFETY: two buffers of that length.
        let out = unsafe { copy_watching(dst.as_mut_ptr(), src.as_ptr(), CONFIG_LEN, |d| seen = Some(d as usize)) };
        assert_eq!(out, dst.as_mut_ptr());
        assert_eq!(seen, Some(dst.as_ptr() as usize));
        assert_eq!(dst, src);
        // Other lengths are copied and not seen; none at all touches nothing.
        let mut seen = false;
        // SAFETY: as above, shorter.
        unsafe { copy_watching(dst.as_mut_ptr(), src.as_ptr(), 16, |_| seen = true) };
        assert!(!seen);
        // SAFETY: nothing is read or written for a length of 0.
        let none = unsafe { copy_watching(std::ptr::dangling_mut(), std::ptr::dangling(), 0, |_| seen = true) };
        assert!(!seen && none == std::ptr::dangling_mut());
        // Overlapping buffers move as Microsoft's memcpy moves them.
        let mut both: Vec<u8> = (0..32).collect();
        // SAFETY: inside one buffer of 32 bytes.
        unsafe { copy_watching(both.as_mut_ptr().add(4), both.as_ptr(), 16, |_| ()) };
        assert_eq!(both[4..20], (0..16).collect::<Vec<u8>>()[..]);
    }

    #[test]
    fn the_slot_goes_back_to_the_titles_own_entry_once() {
        let slot = Box::into_raw(Box::new(0x1_0541_4560u64));
        // SAFETY: a boxed, aligned slot that only this test touches; freed at the end.
        unsafe {
            route(slot, 0xdead_0000);
            assert_eq!(*slot, 0xdead_0000);
            give_back();
            assert_eq!(*slot, 0x1_0541_4560);
            // Once: a later settle with nothing routed leaves the slot alone.
            *slot = 7;
            give_back();
            assert_eq!(*slot, 7);
            drop(Box::from_raw(slot));
        }
    }
}
