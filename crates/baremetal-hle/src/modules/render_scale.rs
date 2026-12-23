//! A render size under half the output's (`BAREMETAL_RENDER_SCALE_LOW`).
//!
//! What the title does (its executable, version 1.0.2.1, image offsets). At its start, and at each reset of
//! its frame resources, it works out the size it draws at (+0x1de4030, by way of +0x7e92f0): its own
//! upscaler's method +0x48 (+0x28f1e70) writes the scale into the upscaler at +0x90 and the largest one at
//! +0x94, and method +0x50 (+0x7e9440) multiplies the output size with the scale, 0.2 at least and 1 at
//! most. The targets are made for that size right after. The scale is a constant in the code, which a lift
//! has taken over (`BAREMETAL_RENDER_SCALE`, 0.5 at least), so another one needs another lift.
//!
//! Here method +0x48 is one of ours, put into the upscaler's table before the title runs. It calls the
//! title's and then writes the scale asked for, the first time; after that it keeps what stands there, so
//! that a tool may change the scale while the title runs: the number at image +0x7b990d0, then 1 in the byte
//! +0x75de420, which asks the title for a reset. The largest scale stays the title's.
//!
//! Tried on the PC with the title's own code (Larp): sizes from 853x480 to 320x180, changed in play in both
//! directions some twenty times.

use baremetal_loader::resolution::{Patched, Site};

/// The upscaler's method +0x48, whole, but for the scale in it, which a lift's input has its own number for.
const SETS: usize = 0x28F_1E70;
const SETS_HEAD: Site = Site { at: SETS, bytes: &[0x56, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xce, 0xc7, 0x81, 0x90, 0x00, 0x00, 0x00], what: "the upscaler's scale" };
const SETS_TAIL: Site = Site {
    at: SETS + 0x17,
    bytes: &[0xc5, 0xfa, 0x5f, 0x86, 0x90, 0x00, 0x00, 0x00, 0xc5, 0xfa, 0x11, 0x86, 0x94, 0x00, 0x00, 0x00],
    what: "the upscaler's largest scale",
};
/// The method that multiplies with the scale: where it reads it from.
const READS: Site = Site { at: 0x7E_9440, bytes: &[0xc5, 0xfa, 0x10, 0x81, 0x90, 0x00, 0x00, 0x00], what: "the upscaler's render size" };
/// Where the upscaler's table names its method +0x48.
const SLOT: usize = 0x630_0C38;
/// The scale, in the upscaler.
const SCALE: usize = 0x90;
/// What the title's own method takes a scale for, and no more: 0.2 is its least.
const LEAST: f32 = 0.2;

/// The scale `BAREMETAL_RENDER_SCALE_LOW` asks for.
pub fn parse(raw: Option<&str>) -> Result<Option<f32>, String> {
    let Some(raw) = raw.map(str::trim).filter(|r| !matches!(*r, "" | "0" | "off")) else {
        return Ok(None);
    };
    match raw.parse::<f32>() {
        Ok(scale) if (LEAST..=1.0).contains(&scale) => Ok(Some(scale)),
        _ => Err(format!("BAREMETAL_RENDER_SCALE_LOW={raw}: expected {LEAST} to 1.0; the title keeps its scale")),
    }
}

/// The scale to leave in the upscaler after the title's method: what stood there before it, if that can be a
/// scale; the one asked for the first time.
fn next(first: bool, before: f32, asked: f32) -> f32 {
    if !first && (LEAST..=1.0).contains(&before) { before } else { asked }
}

/// Puts `ours` in the place of the title's method. The image is left alone if it is not the build these
/// offsets are of.
///
/// # Safety
/// The image of `size` bytes at `base` is mapped, relocated and still writable, and no thread runs its code.
unsafe fn place(base: usize, size: usize, ours: u64) -> Result<(), &'static str> {
    for site in [&SETS_HEAD, &SETS_TAIL, &READS] {
        // SAFETY: the caller's.
        if unsafe { baremetal_loader::resolution::matches(base, size, site) } != Patched::Done {
            return Err(site.what);
        }
    }
    if SLOT + 8 > size {
        return Err("its table");
    }
    let slot = (base + SLOT) as *mut u64;
    // SAFETY: inside the image (checked), aligned, and written before the title runs.
    unsafe {
        if slot.read() != (base + SETS) as u64 {
            return Err("its table");
        }
        slot.write(ours);
    }
    Ok(())
}

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
mod live {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    static ASKED: AtomicU32 = AtomicU32::new(0);
    static BEFORE: AtomicBool = AtomicBool::new(false);

    /// The upscaler's method +0x48: the upscaler comes in `rcx`, nothing goes back.
    unsafe extern "C" fn sets_scale(cpu: *mut baremetal_rt::Cpu) {
        // SAFETY: the Cpu of the call, handed to us by the runtime.
        let upscaler = unsafe { (*cpu).r[baremetal_rt::reg::RCX] };
        let scale = (upscaler as usize + super::SCALE) as *mut f32;
        // SAFETY: the title's upscaler, whose method this is; only the thread that works out the size is here.
        let before = unsafe { scale.read() };
        baremetal_rt::call_guest((crate::runtime::main_image().unwrap_or_default() + super::SETS) as u64, &[upscaler], 0);
        let scale_now = super::next(!BEFORE.swap(true, Ordering::Relaxed), before, f32::from_bits(ASKED.load(Ordering::Relaxed)));
        // SAFETY: as above.
        unsafe { scale.write(scale_now) };
        tracing::info!(scale = scale_now, "render scale: the title works out its render size");
    }

    /// Has the title draw at the scale `BAREMETAL_RENDER_SCALE_LOW` asks for.
    ///
    /// # Safety
    /// The title's image of `size` bytes at `base` is mapped, relocated and still writable, the runtime knows
    /// it, and no thread runs its code yet.
    pub(crate) unsafe fn start(base: usize, size: usize) {
        let raw = baremetal_core::switches::RENDER_SCALE_LOW.var().ok();
        let asked = match super::parse(raw.as_deref()) {
            Ok(None) => return,
            Ok(Some(scale)) => scale,
            Err(why) => return tracing::warn!("{why}"),
        };
        ASKED.store(asked.to_bits(), Ordering::Relaxed);
        let thunk = match baremetal_rt::import_thunk("the title's upscaler +0x48 (render scale)", baremetal_rt::Binding::Raw(sets_scale)) {
            Ok(thunk) => thunk,
            Err(e) => return tracing::warn!("render scale: the title keeps its own, no thunk for it to call: {e:#}"),
        };
        // SAFETY: the caller's.
        match unsafe { super::place(base, size, thunk) } {
            Ok(()) => tracing::info!(scale = asked, "render scale: below what the lift has in it (BAREMETAL_RENDER_SCALE_LOW)"),
            Err(what) => tracing::warn!("render scale: the title keeps its own, {what} is not as expected (another build?)"),
        }
    }
}
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub(crate) use live::start;

#[cfg(test)]
mod tests {
    use super::*;

    /// An image with the places this module looks at.
    struct Image(Vec<u64>);

    impl Image {
        fn new() -> Image {
            let mut image = Image(vec![0; SLOT / 8 + 2]);
            for site in [&SETS_HEAD, &SETS_TAIL, &READS] {
                image.put(site.at, site.bytes);
            }
            let own = (image.base() + SETS) as u64;
            image.put(SLOT, &own.to_ne_bytes());
            image
        }

        fn base(&self) -> usize {
            self.0.as_ptr() as usize
        }

        fn size(&self) -> usize {
            self.0.len() * 8
        }

        fn put(&mut self, at: usize, bytes: &[u8]) {
            assert!(at + bytes.len() <= self.size());
            // SAFETY: inside the vector.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.0.as_mut_ptr().cast::<u8>().add(at), bytes.len()) }
        }
    }

    #[test]
    fn a_scale_the_title_takes_or_none() {
        for none in [None, Some(""), Some("0"), Some("off"), Some(" off ")] {
            assert_eq!(parse(none), Ok(None));
        }
        assert_eq!(parse(Some(" 0.4 ")), Ok(Some(0.4)));
        assert_eq!(parse(Some("0.2")), Ok(Some(0.2)));
        assert_eq!(parse(Some("1")), Ok(Some(1.0)));
        for bad in ["0.19", "1.01", "-0.4", "nan", "inf", "0,4", "on"] {
            assert!(parse(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_first_size_is_the_one_asked_for_and_later_ones_what_a_tool_left() {
        // What the title's constructor leaves is not a wish of anybody's.
        assert_eq!(next(true, 1.0, 0.4), 0.4);
        assert_eq!(next(false, 0.4, 0.4), 0.4);
        assert_eq!(next(false, 0.3, 0.4), 0.3);
        for nonsense in [0.0, -1.0, 7.0, f32::NAN, f32::INFINITY] {
            assert_eq!(next(false, nonsense, 0.4), 0.4);
        }
    }

    #[test]
    fn only_the_known_build_gets_ours_and_nothing_else_of_it_changes() {
        let image = Image::new();
        let before = image.0.clone();
        // SAFETY: the vector is the image.
        assert_eq!(unsafe { place(image.base(), image.size(), 0x1234) }, Ok(()));
        let changed: Vec<usize> = (0..before.len()).filter(|&i| before[i] != image.0[i]).collect();
        assert_eq!((changed, image.0[SLOT / 8]), (vec![SLOT / 8], 0x1234));
        // SAFETY: as above. A second time the table is not the title's any more.
        assert!(unsafe { place(image.base(), image.size(), 0x99) }.is_err());
        assert_eq!(image.0[SLOT / 8], 0x1234);

        for at in [SETS, SETS + 0x17, READS.at, SLOT] {
            let mut other = Image::new();
            other.put(at, &[0xEE]);
            let before = other.0.clone();
            // SAFETY: as above.
            assert!(unsafe { place(other.base(), other.size(), 0x1234) }.is_err());
            assert!(before == other.0, "{at:#x}");
        }
        // SAFETY: as above, with a size that ends before the table.
        assert!(unsafe { place(image.base(), SLOT, 0x1234) }.is_err());
    }

    /// With the title's executable at hand (`TITLE_EXE`): its bytes are the ones named here.
    #[test]
    #[ignore = "needs the title's executable: TITLE_EXE"]
    fn the_title_has_these_bytes() {
        let file = std::fs::read(std::env::var_os("TITLE_EXE").expect("TITLE_EXE names the executable")).unwrap();
        let info = baremetal_pe::ImageInfo::parse(&file).unwrap();
        for site in [&SETS_HEAD, &SETS_TAIL, &READS] {
            let at = info.sections.iter().find(|s| (s.rva as usize..(s.rva + s.file_size) as usize).contains(&site.at)).unwrap();
            let from = site.at - at.rva as usize + at.file_offset as usize;
            assert_eq!(&file[from..from + site.bytes.len()], site.bytes, "{}", site.what);
        }
    }
}
