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

use std::sync::atomic::{AtomicBool, Ordering};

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

/// The host's `memcpy` has copied `CONFIG_LEN` bytes to `dst`: if that is the graphics init's copy of the
/// device configuration, the UI plane's size asked for takes the place of the title's (module docs).
/// Cheap for any other copy of that length, and once it is settled.
pub(crate) fn config_copied(dst: *mut u8) {
    static SETTLED: AtomicBool = AtomicBool::new(false);
    if SETTLED.load(Ordering::Relaxed) {
        return;
    }
    let Some(asked) = asked() else {
        SETTLED.store(true, Ordering::Relaxed);
        return;
    };
    let Some(base) = crate::runtime::main_image() else {
        return;
    };
    if dst as usize != base + CONFIG {
        return;
    }
    SETTLED.store(true, Ordering::Relaxed);
    let image = baremetal_loader::native::seh::unwind::image_base_of;
    let known = image(base + GRAPHICS_INIT) == Some(base) && image(base + CONFIG + CONFIG_LEN - 1) == Some(base) && {
        // SAFETY: inside the mapped image (asked of the loader's tables), whose code bytes are only read.
        let there = unsafe { std::slice::from_raw_parts((base + GRAPHICS_INIT) as *const u8, GRAPHICS_INIT_BYTES.len()) };
        there == GRAPHICS_INIT_BYTES
    };
    if !known {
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
}
