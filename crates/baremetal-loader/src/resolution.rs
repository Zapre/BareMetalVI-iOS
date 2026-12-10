//! The title's output size and render scale (`BAREMETAL_OUTPUT`,
//! `BAREMETAL_RENDER_SCALE`, `BAREMETAL_UPSCALER`; each off without it): places
//! in the title's code changed at load, each compared byte for byte first
//! and left alone, said so, if it differs (another build of the title).
//!
//! What the title does (its executable, version 1.0.2.1, image offsets):
//!
//! - **Output size.** Its settings (`settings.xml` in its storage,
//!   `video/resolutionFullscreen`, 3840x2160 as a Series X wrote it; read
//!   into the live settings at +0x204/+0x208, the defaults' 1920x1080 at
//!   +0x5b37a20 overwritten) are applied by +0x22434a0: from +0x224352b it
//!   hands them to +0x2478130, the one writer of the screen size
//!   (+0xa9438cc/+0xa9438d0), and when the height changes calls +0xd8c3a0.
//!   The back buffers (+0x247ad10, by +0x501f4a0 and +0xcc2780) take that
//!   size through the copy +0x5eb24f0 makes (+0x75e6fe0). The display mode
//!   list it matches against is its own (+0x5a38910: 1280x720, 1664x936,
//!   1920x1080, 2560x1440, 3840x2160 at 60 Hz, table +0x615c0c0), not the
//!   DXGI output's, which is why `BAREMETAL_DISPLAY_MODE` changes nothing.
//!   Here that block becomes: write the size asked for into the settings
//!   (+0x204/+0x208), then the title's own else-path (screen size set,
//!   +0xd8c3a0 if the height changed). Everything that reads the settings
//!   after it (the device parameters +0x1e0fb30, the render size +0x7b4e10)
//!   sees the same size. The back buffers' pool (64 MB on Series X) is
//!   checked to be used up but for 2 MB (+0x247af25, an `int3`); for another
//!   size that check is jumped over.
//! - **Render scale.** The upscaler the title picks (+0x7e93f0: 6, its own,
//!   except on Series S with a flag, 7, AMD FidelityFX) gives the render
//!   size from the output size (+0x7e92f0 → the upscaler's +0x50 method):
//!   its own (+0x7e9440) multiplies by a scale at +0x90 of it, set to 2/3 at
//!   +0x28f1e78 (so 2560x1440 for 4K, 1280x720 for 1080p);
//!   `BAREMETAL_RENDER_SCALE` replaces that constant (Series X; run res-4 at
//!   1.0). FidelityFX's (+0x28ef680, Series S) multiplies by 1.0 on Series X,
//!   2/3 on Series S. The fork also changes that one (`BAREMETAL_FFX_SCALE`),
//!   but it is left out here: at 0.5 on Series S FidelityFX's jitter phase
//!   count came back 0 and the title divided by it (+0x28f03e8).
//! - **Upscaler.** `BAREMETAL_UPSCALER=<kind>` makes the picker return
//!   `kind` (pull request #53): 6 the title's own, 7 FidelityFX. `9-check`
//!   is 7 with MetalFX run beside it and compared (#745, the native host).
// Ported from avatarmanz/baremetal-7900XTX (crates/baremetal-loader/src/resolution.rs,
// commit e151e71 and its follow-up for the back buffer pool check), GPL-3.0-or-later.

/// What became of a site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Patched {
    Done,
    /// Its bytes are not the ones expected: left alone.
    Differs,
    Failed(&'static str),
}

/// Sizes the title has a display mode for (its own list, +0x615c0c0).
pub const MODES: [(u32, u32); 5] = [
    (1280, 720),
    (1664, 936),
    (1920, 1080),
    (2560, 1440),
    (3840, 2160),
];

/// `BAREMETAL_OUTPUT=<w>x<h>`: one of [`MODES`]. `None` if unset or not one
/// (said why).
pub fn asked_output() -> Option<(u32, u32)> {
    let spec = baremetal_core::switches::OUTPUT.var().ok()?;
    let size = parse_output(&spec);
    if size.is_none() {
        eprintln!(
            "baremetal: BAREMETAL_OUTPUT={spec}: expected one of the title's modes: 1920x1080, 2560x1440, 1280x720, 1664x936, 3840x2160"
        );
    }
    size
}

pub fn parse_output(spec: &str) -> Option<(u32, u32)> {
    let (w, h) = spec.trim().split_once(['x', 'X'])?;
    let size = (w.trim().parse().ok()?, h.trim().parse().ok()?);
    MODES.contains(&size).then_some(size)
}

/// `BAREMETAL_RENDER_SCALE=<s>`, 0.5 to 1.0 (0.5: half the output's width and
/// height): the title's own upscaler's scale (Series X; 2/3 without it).
/// Tested at 1.0 (run res-4); below 2/3 the title's largest render size
/// (+0x94, max(2/3, scale)) stays at 2/3. `None` if unset or out of range
/// (said why).
pub fn asked_render_scale() -> Option<f32> {
    let spec = baremetal_core::switches::RENDER_SCALE.var().ok()?;
    let scale = parse_render_scale(&spec);
    if scale.is_none() {
        eprintln!("baremetal: BAREMETAL_RENDER_SCALE={spec}: expected 0.5 to 1.0");
    }
    scale
}

pub fn parse_render_scale(spec: &str) -> Option<f32> {
    spec.trim()
        .parse::<f32>()
        .ok()
        .filter(|s| (0.5..=1.0).contains(s))
}

/// `BAREMETAL_UPSCALER=<kind>`: 6 (the title's own) or 7 (FidelityFX); `9` and `9-check` are 7.
pub fn asked_upscaler() -> Option<u32> {
    let spec = baremetal_core::switches::UPSCALER.var().ok()?;
    let kind = upscaler_kind(&spec);
    if kind.is_none() {
        eprintln!(
            "baremetal: BAREMETAL_UPSCALER={spec}: expected 6 (the title's own), 7 (FidelityFX), 9 or 9-check"
        );
    }
    kind
}

/// The kind the title's picker returns for `BAREMETAL_UPSCALER=spec`: FidelityFX for MetalFX's
/// upscale and check, which run after it (#745).
fn upscaler_kind(spec: &str) -> Option<u32> {
    let spec = spec.trim();
    let kind = if matches!(spec, "9" | "9-check") { Some(7) } else { spec.parse().ok() };
    kind.filter(|k| matches!(k, 6 | 7))
}

/// A place to change: its offset in the image and the bytes there
/// (compared first; the replacement is at most as long).
pub struct Site {
    pub at: usize,
    pub what: &'static str,
    pub bytes: &'static [u8],
}

/// The screen size setter, its screen height, and what +0x22434a0 calls when
/// the height changed.
pub const SET_SCREEN_SIZE: usize = 0x2478130;
pub const SCREEN_HEIGHT: usize = 0xa9438d0;
pub const HEIGHT_CHANGED: usize = 0xd8c3a0;

/// +0x22434a0 from +0x224352b to +0x2243568: the settings' size handed to
/// the screen size.
pub const OUTPUT: Site = Site {
    at: 0x224352b,
    what: "settings' output size applied",
    bytes: &[
        0x8b, 0x0d, 0x9b, 0x03, 0x70, 0x08, // mov ecx, [+0xa9438cc]
        0x8b, 0x86, 0x04, 0x02, 0x00, 0x00, // mov eax, [rsi+204h]
        0x39, 0xc1, 0x75, 0x0d, // cmp ecx, eax ; jne
        0x8b, 0x96, 0x08, 0x02, 0x00, 0x00, // mov edx, [rsi+208h]
        0xe8, 0xea, 0x4b, 0x23, 0x00, 0xeb, 0x20, // call +0x2478130 ; jmp +0x2243568
        0x8b, 0xbe, 0x08, 0x02, 0x00, 0x00, // mov edi, [rsi+208h]
        0x8b, 0x2d, 0x7c, 0x03, 0x70, 0x08, // mov ebp, [+0xa9438d0]
        0x89, 0xc1, 0x89, 0xfa, // mov ecx, eax ; mov edx, edi
        0xe8, 0xd3, 0x4b, 0x23, 0x00, // call +0x2478130
        0x39, 0xfd, 0x74, 0x07, 0xb1, 0x01, // cmp ebp, edi ; je ; mov cl, 1
        0xe8, 0x38, 0x8e, 0xb4, 0xfe, // call +0xd8c3a0
    ],
};

/// +0x247ad10, after the back buffers are made in their pool (64 MB on
/// Series X, 82 MB on Series S, from +0x247ad45): `int3` unless less than
/// 2 MB of the pool is left over. Sized for 3840x2160; at 1920x1080 49 MB
/// are left (run res-1 stopped here). With another output size the check
/// becomes a jump over the `int3`; the pool stays as large.
pub const POOL_CHECK: Site = Site {
    at: 0x247af25,
    what: "back buffer pool's left-over check",
    bytes: &[0x48, 0x3d, 0xff, 0xff, 0x1f, 0x00, 0x76, 0x01, 0xcc], // cmp rax, 1FFFFFh ; jbe +1 ; int3
};

/// What goes at [`POOL_CHECK`]: `jmp +1` in place of `jbe +1`.
pub fn pool_check_code() -> Vec<u8> {
    let mut c = POOL_CHECK.bytes[..8].to_vec();
    c[6] = 0xeb;
    c
}

/// The title's own upscaler, its method +0x28f1e70: `mov dword [rcx+90h],
/// 2/3` (the scale +0x7e9440 renders at).
pub const OWN_SCALE: Site = Site {
    at: 0x28f1e78,
    what: "the title's own upscaler's render scale",
    bytes: &[0xc7, 0x81, 0x90, 0x00, 0x00, 0x00, 0xab, 0xaa, 0x2a, 0x3f],
};

/// The upscaler picker, +0x7e93f0, to its first `ret`.
pub const PICKER: Site = Site {
    at: 0x7e93f0,
    what: "upscaler picker",
    bytes: &[
        0x48, 0x83, 0xec, 0x28, 0x80, 0x3d, 0x6d, 0xf0, 0x3a, 0x07, 0x00, 0x75, 0x09, 0x83, 0x3d,
        0x68, 0xf0, 0x3a, 0x07, 0x00, 0x74, 0x28, 0xe8, 0x35, 0xbd, 0x88, 0xff, 0x8a, 0x0d, 0x5b,
        0xf0, 0x3a, 0x07, 0x80, 0xe1, 0x40, 0x80, 0xf9, 0x01, 0xb9, 0x07, 0x00, 0x00, 0x00, 0x83,
        0xd9, 0x00, 0x84, 0xc0, 0xb8, 0x06, 0x00, 0x00, 0x00, 0x0f, 0x45, 0xc1, 0x48, 0x83, 0xc4,
        0x28, 0xc3,
    ],
};

/// +0x2479690, whole: the function the graphics init calls to set the budget of the pool of streamed
/// textures and geometry and its ten category budgets, by the console the title sees (the device type
/// is 6, a Series S: +0x75140). Right after it the title makes its pager with a pool of exactly the
/// budget's size (+0x5c4ceb0 to +0x1e6c110, every size in it derived from that one), so a lift made
/// from an image with smaller constants here has a smaller pool, not only a lower budget.
pub const STREAM_BUDGETS: Site = Site {
    at: 0x2479690,
    what: "streaming pool and budgets",
    bytes: &[
        0x48, 0x83, 0xec, 0x28, 0xe8, 0xa7, 0xba, 0xbf, 0xfd, 0x84, 0xc0, 0xb8, 0x00, 0x00, 0x50, 0x40, 0xb9, 0x00,
        0x00, 0xf0, 0x73, 0xba, 0x00, 0x00, 0x60, 0x0f, 0x41, 0xb9, 0x00, 0x00, 0x00, 0x01, 0x41, 0xba, 0x00, 0x00,
        0x00, 0x04, 0x41, 0xb8, 0x00, 0x00, 0x80, 0x0c, 0x49, 0xbb, 0x00, 0x00, 0xc0, 0x85, 0x01, 0x00, 0x00, 0x00,
        0x48, 0x0f, 0x45, 0xc8, 0xb8, 0x00, 0x00, 0x00, 0x06, 0x4d, 0x0f, 0x45, 0xd1, 0x41, 0xb9, 0x00, 0x00, 0x90,
        0xf8, 0x48, 0x0f, 0x45, 0xd0, 0xb8, 0x00, 0x00, 0x40, 0x06, 0x4d, 0x0f, 0x45, 0xd9, 0x4c, 0x0f, 0x45, 0xc0,
        0x45, 0x31, 0xc9, 0x48, 0x89, 0x15, 0xf4, 0x8f, 0x45, 0x07, 0x4c, 0x89, 0x15, 0x0d, 0x90, 0x45, 0x07, 0x48,
        0xc7, 0x05, 0x0a, 0x90, 0x45, 0x07, 0x00, 0x00, 0x80, 0x00, 0x48, 0x89, 0x0d, 0xd3, 0x8f, 0x45, 0x07, 0x48,
        0xc7, 0x05, 0xe0, 0x8f, 0x45, 0x07, 0x00, 0x00, 0x00, 0x05, 0x48, 0x89, 0x05, 0xe1, 0x8f, 0x45, 0x07, 0x4c,
        0x89, 0x15, 0xf2, 0x8f, 0x45, 0x07, 0x48, 0xc7, 0x05, 0xef, 0x8f, 0x45, 0x07, 0x00, 0x00, 0x10, 0x00, 0x4c,
        0x89, 0x1d, 0x28, 0x49, 0x7c, 0x07, 0x4c, 0x89, 0x0d, 0xe9, 0x8f, 0x45, 0x07, 0x4c, 0x89, 0x0d, 0x52, 0x44,
        0x16, 0x05, 0x4c, 0x89, 0x05, 0xa3, 0x8f, 0x45, 0x07, 0x48, 0x83, 0xc4, 0x28, 0xc3,
    ],
};

/// The title's own pool budgets in bytes: as a Series S, as a Series X.
pub const STREAM_POOL_SERIES_S: u64 = 3977 << 20;
pub const STREAM_POOL_SERIES_X: u64 = 6236 << 20;

/// Whose constant a place in [`STREAM_BUDGETS`] is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Of {
    SeriesS,
    SeriesX,
    /// One constant for both consoles: lowered in the Series S ratio.
    Both,
}

/// The constants of [`STREAM_BUDGETS`]: offset in the function, bytes (4 or 8), whose it is.
const STREAM_CONSTANTS: [(usize, usize, Of); 13] = [
    (0x0c, 4, Of::SeriesS), // category 0: 1,029 MiB
    (0x11, 4, Of::SeriesX), // category 0: 1,855 MiB
    (0x16, 4, Of::SeriesX), // category 1: 246 MiB
    (0x1c, 4, Of::SeriesS), // categories 5 and 7: 16 MiB
    (0x22, 4, Of::SeriesX), // categories 5 and 7: 64 MiB
    (0x28, 4, Of::SeriesX), // category 2: 200 MiB
    (0x2e, 8, Of::SeriesX), // the pool: 6,236 MiB
    (0x3b, 4, Of::SeriesS), // category 1: 96 MiB
    (0x45, 4, Of::SeriesS), // the pool: 3,977 MiB
    (0x4e, 4, Of::Both),    // category 4, and category 2 as a Series S: 100 MiB
    (0x72, 4, Of::Both),    // category 6: 8 MiB
    (0x84, 4, Of::Both),    // category 3: 80 MiB
    (0x9d, 4, Of::Both),    // category 8: 1 MiB
];

/// `value` with `asked` in place of `own`, a multiple of 64 KiB as the title counts its use.
pub fn stream_scaled(value: u64, asked: u64, own: u64) -> u64 {
    ((u128::from(value) * u128::from(asked) / u128::from(own)) as u64) & !0xFFFF
}

/// What goes at [`STREAM_BUDGETS`] for a pool of `asked` bytes (the same length): each console's pool
/// that is larger becomes `asked`, its category budgets lowered in the same ratio. `None` when no
/// console's pool is larger, or `asked` is under 64 KiB.
pub fn stream_budgets_code(asked: u64) -> Option<Vec<u8>> {
    let asked = asked & !0xFFFF;
    if asked == 0 || asked >= STREAM_POOL_SERIES_X {
        return None;
    }
    let mut code = STREAM_BUDGETS.bytes.to_vec();
    for (at, width, of) in STREAM_CONSTANTS {
        let own = match of {
            Of::SeriesX => STREAM_POOL_SERIES_X,
            Of::SeriesS | Of::Both => STREAM_POOL_SERIES_S,
        };
        if asked >= own {
            continue;
        }
        let mut value = [0u8; 8];
        value[..width].copy_from_slice(&code[at..at + width]);
        let lowered = stream_scaled(u64::from_le_bytes(value), asked, own);
        code[at..at + width].copy_from_slice(&lowered.to_le_bytes()[..width]);
    }
    Some(code)
}

/// A pool size from a switch's text: a number of MiB from 256 to 16384.
pub fn parse_stream_mib(raw: &str) -> Option<u64> {
    raw.trim().parse::<u64>().ok().filter(|mib| (256..=16_384).contains(mib)).map(|mib| mib << 20)
}

/// `BAREMETAL_STREAM_POOL_MIB=<n>`, read where a lift's input is made: the pool and budgets baked into
/// that lift. `None` if unset or not a size (said why).
pub fn asked_stream_pool() -> Option<u64> {
    let spec = baremetal_core::switches::STREAM_POOL_MIB.var().ok()?;
    let pool = parse_stream_mib(&spec);
    if pool.is_none() {
        eprintln!("baremetal: BAREMETAL_STREAM_POOL_MIB={spec}: expected a number of MiB from 256 to 16384");
    }
    // Measured with the title as a Series S on a PC (2026-12-11): a new story loaded at 1,792 MiB and never
    // did at 1,536 MiB.
    if pool.is_some_and(|p| p < 1792 << 20) {
        eprintln!("baremetal: BAREMETAL_STREAM_POOL_MIB={spec}: under 1792 a new story's load did not end on a PC; used as asked");
    }
    pool
}

/// `rel32` from the end of an instruction at image offset `next` to `to`.
fn rel(to: usize, next: usize) -> [u8; 4] {
    ((to as i64 - next as i64) as i32).to_le_bytes()
}

/// What goes at [`OUTPUT`] for `width` x `height` (the same length).
pub fn output_code(width: u32, height: u32) -> Vec<u8> {
    let at = OUTPUT.at;
    let mut c = Vec::with_capacity(OUTPUT.bytes.len());
    c.push(0xb8); // mov eax, width
    c.extend(width.to_le_bytes());
    c.extend([0x89, 0x86, 0x04, 0x02, 0x00, 0x00]); // mov [rsi+204h], eax
    c.push(0xbf); // mov edi, height
    c.extend(height.to_le_bytes());
    c.extend([0x89, 0xbe, 0x08, 0x02, 0x00, 0x00]); // mov [rsi+208h], edi
    c.extend([0x8b, 0x2d]); // mov ebp, [screen height]
    c.extend(rel(SCREEN_HEIGHT, at + c.len() + 4));
    c.extend([0x89, 0xc1, 0x89, 0xfa]); // mov ecx, eax ; mov edx, edi
    c.push(0xe8); // call the setter
    c.extend(rel(SET_SCREEN_SIZE, at + c.len() + 4));
    let end = OUTPUT.bytes.len();
    c.extend([0x39, 0xfd, 0x74, (end - (c.len() + 4)) as u8]); // cmp ebp, edi ; je end
    c.extend([0xb1, 0x01, 0xe8]); // mov cl, 1 ; call
    c.extend(rel(HEIGHT_CHANGED, at + c.len() + 4));
    c.extend([0xeb, (end - (c.len() + 2)) as u8]); // jmp end
    c.resize(end, 0xcc);
    c
}

/// What goes at [`OWN_SCALE`] for `scale`.
pub fn own_scale_code(scale: f32) -> Vec<u8> {
    let mut c = OWN_SCALE.bytes[..6].to_vec();
    c.extend(scale.to_le_bytes());
    c
}

/// `mov eax, kind ; ret`.
pub fn picker_code(kind: u32) -> Vec<u8> {
    let mut c = vec![0xb8];
    c.extend(kind.to_le_bytes());
    c.push(0xc3);
    c
}

/// Compares `site`'s bytes in the image of `size` bytes at `base`.
///
/// # Safety
/// The image is mapped.
pub unsafe fn matches(base: usize, size: usize, site: &Site) -> Patched {
    if site
        .at
        .checked_add(site.bytes.len())
        .is_none_or(|end| end > size)
    {
        return Patched::Failed("outside the image");
    }
    // SAFETY: inside the mapped image (checked above).
    let there =
        unsafe { std::slice::from_raw_parts((base + site.at) as *const u8, site.bytes.len()) };
    if there == site.bytes {
        Patched::Done
    } else {
        Patched::Differs
    }
}

/// Writes `code` over `site` if its bytes are the expected ones.
///
/// # Safety
/// The image stays mapped and no thread runs its code yet. On macOS it
/// must still be writable, before `NativeImage::finalize`.
#[cfg(target_vendor = "apple")]
pub unsafe fn write(base: usize, size: usize, site: &Site, code: &[u8]) -> Patched {
    // SAFETY: the caller's promise.
    unsafe { write_together(base, size, &[(site, code)]) }
}

/// Native images are already writable before finalization. Validate the entire
/// group first; `NativeImage::finalize` supplies protections and flushes the cache.
///
/// # Safety
/// The whole image is mapped and writable, and no thread runs its code yet.
#[cfg(target_vendor = "apple")]
pub unsafe fn write_together(base: usize, size: usize, parts: &[(&Site, &[u8])]) -> Patched {
    for (site, code) in parts {
        if code.len() > site.bytes.len() {
            return Patched::Failed("replacement longer than the bytes compared");
        }
        // SAFETY: the caller's mapped image; matches checks the bounds.
        let found = unsafe { matches(base, size, site) };
        if found != Patched::Done {
            return found;
        }
    }
    for (site, code) in parts {
        // SAFETY: validated above, still writable, with no title threads running.
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), (base + site.at) as *mut u8, code.len());
        }
    }
    Patched::Done
}

/// Resolution switches read once, before the native launch opens the image.
pub struct Requested {
    output: Option<(u32, u32)>,
    render_scale: Option<f32>,
    upscaler: Option<u32>,
}

impl Requested {
    pub fn from_switches() -> Self {
        Self {
            output: asked_output(),
            render_scale: asked_render_scale(),
            upscaler: asked_upscaler(),
        }
    }

    #[cfg(target_vendor = "apple")]
    fn groups(self) -> Vec<(Group, String)> {
        let mut asked = Vec::new();
        // The pool check and resized output must agree.
        if let Some((w, h)) = self.output {
            let mut group = vec![(&OUTPUT, output_code(w, h))];
            if (w, h) != (3840, 2160) {
                group.push((&POOL_CHECK, pool_check_code()));
            }
            asked.push((group, format!("{w}x{h}")));
        }
        if let Some(s) = self.render_scale {
            asked.push((vec![(&OWN_SCALE, own_scale_code(s))], format!("{s}")));
        }
        if let Some(kind) = self.upscaler {
            asked.push((
                vec![(&PICKER, picker_code(kind))],
                format!("returns {kind}"),
            ));
        }
        asked
    }
}

/// Sites written together, each with its replacement.
#[cfg(target_vendor = "apple")]
type Group = Vec<(&'static Site, Vec<u8>)>;

/// Applies the switches for the offline patcher.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and writable. No thread runs its code yet.
#[cfg(target_vendor = "apple")]
pub unsafe fn apply_asked(base: usize, size: usize) {
    // SAFETY: the caller's promise.
    unsafe { apply_requested(base, size, Requested::from_switches()) };
    // Only here, where a lift's input is made: in a running host the lifted code has its constants
    // already, and `BAREMETAL_STREAM_BUDGET_MIB` lowers the budget the title set.
    if let Some(pool) = asked_stream_pool()
        && let Some(code) = stream_budgets_code(pool)
    {
        // SAFETY: the caller's promise.
        let done = unsafe { write(base, size, &STREAM_BUDGETS, &code) };
        println!(
            "resolution: {} ({} MiB) at title+{:#x}: {done:?}",
            STREAM_BUDGETS.what,
            pool >> 20,
            STREAM_BUDGETS.at
        );
    }
}

/// Applies the native launch's validated request and logs each patch result.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its
/// code yet. On macOS it must still be writable, before `NativeImage::finalize`.
#[cfg(target_vendor = "apple")]
pub unsafe fn apply_requested(base: usize, size: usize, asked: Requested) {
    for (group, value) in asked.groups() {
        let parts: Vec<(&Site, &[u8])> = group.iter().map(|(s, c)| (*s, c.as_slice())).collect();
        // SAFETY: the caller's promise.
        let done = unsafe { write_together(base, size, &parts) };
        for (site, _) in &parts {
            let offset = format!("{:#x}", site.at);
            match done {
                Patched::Done => {
                    tracing::info!(site = %offset, what = site.what, value, "resolution: patched")
                }
                Patched::Differs => {
                    tracing::warn!(site = %offset, what = site.what, "resolution: not patched, the title's bytes at one of the sites written together are not the ones expected (another build?)")
                }
                Patched::Failed(why) => {
                    tracing::warn!(site = %offset, what = site.what, why, "resolution: not patched")
                }
            }
            println!(
                "resolution: {} ({value}) at title+{offset}: {done:?}",
                site.what
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream_constant(code: &[u8], at: usize, width: usize) -> u64 {
        let mut value = [0u8; 8];
        value[..width].copy_from_slice(&code[at..at + width]);
        u64::from_le_bytes(value)
    }

    #[test]
    fn the_streaming_constants_are_where_the_table_says() {
        const MIB: u64 = 1 << 20;
        let own = [1029, 1855, 246, 16, 64, 200, 6236, 96, 3977, 100, 8, 80, 1];
        for ((at, width, _), mib) in STREAM_CONSTANTS.iter().zip(own) {
            assert_eq!(stream_constant(STREAM_BUDGETS.bytes, *at, *width), mib * MIB, "{at:#x}");
        }
        assert_eq!(STREAM_BUDGETS.bytes.len(), 0xc2);
    }

    #[test]
    fn a_smaller_streaming_pool_changes_the_constants_alone() {
        const MIB: u64 = 1 << 20;
        let code = stream_budgets_code(2048 * MIB + 7).unwrap();
        assert_eq!(code.len(), STREAM_BUDGETS.bytes.len());
        let mut constant = vec![false; code.len()];
        for (at, width, _) in STREAM_CONSTANTS {
            constant[at..at + width].fill(true);
        }
        for (i, (now, was)) in code.iter().zip(STREAM_BUDGETS.bytes).enumerate() {
            assert!(constant[i] || now == was, "byte {i:#x} is no constant and changed");
        }
        // Both pools are the size asked for; the categories follow, each console's in its own ratio.
        assert_eq!(stream_constant(&code, 0x45, 4), 2048 * MIB);
        assert_eq!(stream_constant(&code, 0x2e, 8), 2048 * MIB);
        assert_eq!(stream_constant(&code, 0x0c, 4) / MIB, 529);
        assert_eq!(stream_constant(&code, 0x11, 4) / MIB, 609);
        assert_eq!(stream_constant(&code, 0x4e, 4), stream_scaled(100 * MIB, 2048 * MIB, STREAM_POOL_SERIES_S));
        for (at, width, _) in STREAM_CONSTANTS {
            let (now, was) = (stream_constant(&code, at, width), stream_constant(STREAM_BUDGETS.bytes, at, width));
            assert!(now < was && now % 0x1_0000 == 0, "{at:#x}");
            // The three stored from a sign-extended 32 bits stay the same number.
            assert!(!matches!(at, 0x72 | 0x84 | 0x9d) || now < 1 << 31, "{at:#x}");
        }
        // Between the two consoles' own: a Series S keeps everything, a Series X is lowered.
        let code = stream_budgets_code(5000 * MIB).unwrap();
        assert_eq!(stream_constant(&code, 0x45, 4), 3977 * MIB);
        assert_eq!(stream_constant(&code, 0x4e, 4), 100 * MIB);
        assert_eq!(stream_constant(&code, 0x2e, 8), 5000 * MIB);
        assert!(stream_budgets_code(6236 * MIB).is_none());
        assert!(stream_budgets_code(0xFFFF).is_none());
        assert_eq!(parse_stream_mib(" 2048 "), Some(2048 * MIB));
        assert_eq!(parse_stream_mib("255"), None);
        assert_eq!(parse_stream_mib("2g"), None);
    }

    /// The MetalFX check (#745) runs the title's FidelityFX; other values are refused.
    #[test]
    fn the_metalfx_check_picks_fidelityfx() {
        assert_eq!(upscaler_kind("6"), Some(6));
        assert_eq!(upscaler_kind(" 7 "), Some(7));
        assert_eq!(upscaler_kind("9-check"), Some(7));
        assert_eq!(upscaler_kind("9"), Some(7));
        for other in ["8", "99", "9check", "check", ""] {
            assert_eq!(upscaler_kind(other), None, "{other}");
        }
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn native_patch_groups_validate_every_site_before_writing() {
        let first = Site {
            at: 4,
            what: "first",
            bytes: &[1, 2],
        };
        let second = Site {
            at: 10,
            what: "second",
            bytes: &[3, 4],
        };
        let mut image = [0u8; 16];
        image[4..6].copy_from_slice(first.bytes);
        let base = image.as_mut_ptr() as usize;
        let parts: &[(&Site, &[u8])] = &[(&first, &[9, 8]), (&second, &[7])];
        // SAFETY: a writable byte array, with no executing code.
        unsafe {
            assert_eq!(write_together(base, image.len(), parts), Patched::Differs);
            assert_eq!(&image[4..6], first.bytes);
            image[10..12].copy_from_slice(second.bytes);
            let far = Site { at: 15, ..second };
            assert_eq!(
                write_together(base, image.len(), &[(&first, &[9]), (&far, &[7])]),
                Patched::Failed("outside the image")
            );
            assert_eq!(&image[4..6], first.bytes);
            assert_eq!(
                write(base, image.len(), &first, &[9, 8, 7]),
                Patched::Failed("replacement longer than the bytes compared")
            );
            assert_eq!(write_together(base, image.len(), parts), Patched::Done);
            assert_eq!(&image[4..6], &[9, 8]);
            assert_eq!(&image[10..12], &[7, 4]);
            assert_eq!(write_together(base, image.len(), parts), Patched::Differs);
        }
    }

    #[test]
    fn switches_parse() {
        assert_eq!(parse_output("1920x1080"), Some((1920, 1080)));
        assert_eq!(parse_output(" 2560X1440 "), Some((2560, 1440)));
        assert_eq!(parse_output("1600x900"), None);
        assert_eq!(parse_output("1080p"), None);
        assert_eq!(parse_render_scale("0.67"), Some(0.67));
        assert_eq!(parse_render_scale("0.5"), Some(0.5));
        assert_eq!(parse_render_scale("1"), Some(1.0));
        assert_eq!(parse_render_scale("0.4"), None);
        assert_eq!(parse_render_scale("1.5"), None);
    }

    /// The calls and loads in the bytes compared are the ones the
    /// replacement keeps.
    #[test]
    fn the_output_block_is_the_titles() {
        let b = OUTPUT.bytes;
        assert_eq!(b.len(), 61);
        let target = |op_end: usize| {
            (OUTPUT.at + op_end) as i64
                + i64::from(i32::from_le_bytes(
                    b[op_end - 4..op_end].try_into().unwrap(),
                ))
        };
        assert_eq!(target(27), SET_SCREEN_SIZE as i64);
        assert_eq!(target(50), SET_SCREEN_SIZE as i64);
        assert_eq!(target(61), HEIGHT_CHANGED as i64);
        assert_eq!(target(41), SCREEN_HEIGHT as i64);
        assert_eq!(target(6), (SCREEN_HEIGHT - 4) as i64, "the width before it");
        // jne to the else path at 29; jmp +0x20 and je +7 both land at the end.
        assert_eq!((b[14], 16 + b[15] as usize), (0x75, 29));
        assert_eq!((b[27], 29 + b[28] as usize), (0xeb, 61));
        assert_eq!((b[52], 54 + b[53] as usize), (0x74, 61));
    }

    #[test]
    fn the_output_code_keeps_the_titles_else_path() {
        let c = output_code(1920, 1080);
        assert_eq!(c.len(), OUTPUT.bytes.len());
        assert_eq!(c[0], 0xb8);
        assert_eq!(c[1..5], 1920u32.to_le_bytes());
        assert_eq!(c[5..11], [0x89, 0x86, 0x04, 0x02, 0x00, 0x00]);
        assert_eq!(c[12..16], 1080u32.to_le_bytes());
        assert_eq!(c[16..22], [0x89, 0xbe, 0x08, 0x02, 0x00, 0x00]);
        let target = |op_end: usize| {
            (OUTPUT.at + op_end) as i64
                + i64::from(i32::from_le_bytes(
                    c[op_end - 4..op_end].try_into().unwrap(),
                ))
        };
        assert_eq!(c[22..24], [0x8b, 0x2d]);
        assert_eq!(target(28), SCREEN_HEIGHT as i64);
        assert_eq!(c[32], 0xe8);
        assert_eq!(target(37), SET_SCREEN_SIZE as i64);
        assert_eq!(c[37..40], [0x39, 0xfd, 0x74]);
        assert_eq!(41 + c[40] as usize, 61, "je lands at the end");
        assert_eq!(c[43], 0xe8);
        assert_eq!(target(48), HEIGHT_CHANGED as i64);
        assert_eq!(c[48], 0xeb);
        assert_eq!(50 + c[49] as usize, 61, "jmp lands at the end");
        assert!(c[50..].iter().all(|&x| x == 0xcc));
    }

    #[test]
    fn the_scale_codes() {
        let own = own_scale_code(0.5);
        assert_eq!(own[..6], OWN_SCALE.bytes[..6]);
        assert_eq!(own[6..], 0.5f32.to_le_bytes());
        assert_eq!(OWN_SCALE.bytes[6..], (2.0f32 / 3.0).to_le_bytes());
        assert_eq!(picker_code(7), [0xb8, 7, 0, 0, 0, 0xc3]);
        assert_eq!(
            pool_check_code(),
            [0x48, 0x3d, 0xff, 0xff, 0x1f, 0x00, 0xeb, 0x01]
        );
    }

}
