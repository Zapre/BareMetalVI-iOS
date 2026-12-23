//! A sampled copy with a shorter mip chain never detiles its missing levels.
//! The original allocation is still used for aliasing, remapping and copies.
use super::*;

fn parse(value: Option<&str>) -> (usize, bool) {
    match value {
        Some("1") => (1, false),
        Some("2") => (2, false),
        Some("1,retained") => (1, true),
        Some("2,retained") => (2, true),
        _ => (0, false),
    }
}

static LEFT_OUT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Call before the title starts, if its archives do not hold the levels that `2,retained` never shows: from then on
/// `BAREMETAL_TEXTURE_DROP_TOP_MIP` cannot ask for them (they would show whatever memory holds).
pub fn levels_are_left_out() {
    LEFT_OUT.store(true, std::sync::atomic::Ordering::Release);
}

/// What `asked` comes to when the archives lack those levels: at least two dropped, and never read.
fn possible(asked: (usize, bool), left_out: bool) -> (usize, bool) {
    if left_out { (2, true) } else { asked }
}

pub(super) fn setting() -> (usize, bool) {
    static VALUE: std::sync::OnceLock<(usize, bool)> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| {
        let asked = parse(
            baremetal_core::switches::TEXTURE_DROP_TOP_MIP
                .var()
                .ok()
                .as_deref(),
        );
        let left_out = LEFT_OUT.load(std::sync::atomic::Ordering::Acquire);
        let is = possible(asked, left_out);
        if is != asked {
            tracing::warn!(?asked, "textures: the archives lack the levels that were asked for: BAREMETAL_TEXTURE_DROP_TOP_MIP is 2,retained");
        }
        is
    })
}

#[cfg(test)]
thread_local! {
    static TEST_RETAINED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Reads limited to the kept levels, or not, for this thread until the guard goes.
#[cfg(test)]
pub(super) fn force(enabled: bool) -> impl Drop {
    struct Guard(Option<bool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            TEST_RETAINED.set(self.0);
        }
    }
    Guard(TEST_RETAINED.replace(Some(enabled)))
}

fn enabled() -> bool {
    #[cfg(test)]
    if let Some(enabled) = TEST_RETAINED.get() {
        return enabled;
    }
    setting().1
}

impl<B: ResourceBackend> Tracked<B> {
    /// One hash domain for staging, probes, placement checks and the scanner.
    /// Changing the number of dropped levels replaces the texture, advances
    /// its serial, clears its hashes and unregisters its old scanner entry.
    pub(super) fn sync_size(&self) -> usize {
        self.sync_size_at(self.dropped)
    }

    /// [`Self::sync_size`] of a copy made without its top `dropped` levels.
    pub(super) fn sync_size_at(&self, dropped: usize) -> usize {
        if dropped == 0
            || !enabled()
            || self.gpu_written
            || self.barrier_owned
            || self.uploaded_mips == u32::MAX
            || subresource::on()
        {
            return self.info.size;
        }
        #[cfg(target_vendor = "apple")]
        if write_watch::mode() != write_watch::Mode::Off {
            return self.info.size;
        }
        prefix(&self.info, dropped).unwrap_or(self.info.size)
    }
}

/// A tiled single-slice BC image stores the small levels at the beginning.
/// Verify the whole chain's block extents. Never split a packed tail, even
/// if some of its levels were left off the Metal texture.
fn prefix(info: &TextureInfo, skip: usize) -> Option<usize> {
    let l = &info.layout;
    let d = &l.desc;
    let tail = l.first_tail_mip as usize;
    if skip == 0
        || skip >= l.mips.len()
        || tail == 0
        || tail > l.mips.len()
        || d.mips as usize != l.mips.len()
        || d.samples != 1
        || d.block != 4
        || info.flags & (RENDER_TARGET | UNORDERED_ACCESS | DEPTH_STENCIL) != 0
        || info.dimension != Dimension::Tex2d
        || d.dimension != Dimension::Tex2d
        || info.depth_or_layers != 1
        || d.depth != 1
        || l.slices != 1
        || l.thick
        || info.width != d.width
        || info.height != d.height
        || !l.addressable()
        || d.swizzle == baremetal_formats::texture::Swizzle::LINEAR
        || l.size != info.size as u64
        || l.slice_size != l.size
        || l.block[2] != 1
        || !l.alignment.is_power_of_two()
        || info.desc()?.format.block() != (4, d.element_bytes as usize)
    {
        return None;
    }
    let mut end = l.size;
    for mip in &l.mips[..tail] {
        let bytes = u64::from(mip.pitch)
            .checked_mul(u64::from(mip.rows))?
            .checked_mul(u64::from(d.element_bytes))?;
        if mip.tail.is_some()
            || mip.depth != 1
            || bytes == 0
            || mip.offset.checked_add(bytes)? != end
            || !bytes.is_multiple_of(l.alignment)
        {
            return None;
        }
        end = mip.offset;
    }
    if tail < l.mips.len() {
        if end != l.alignment
            || l.mips[tail..]
                .iter()
                .any(|m| m.offset != 0 || m.tail.is_none())
        {
            return None;
        }
    } else if end != 0 {
        return None;
    }
    let bytes = usize::try_from(l.mips[skip.min(tail) - 1].offset).ok()?;
    (0 < bytes && bytes < info.size).then_some(bytes)
}

/// A range without pool mappings normally falls back to a system read.
/// Inside a mapped allocation the same range is a hole. Preserve that
/// distinction even when a scan chunk or the retained prefix has no maps.
pub(super) fn read_part(
    memory: Option<&PoolTable>,
    base: usize,
    full: usize,
    off: usize,
    dst: &mut [u8],
    partial: bool,
) -> bool {
    let at = base + off;
    if dst.len() < full
        && let Some(pools) = memory
        && !pools.any_mapped(at as u64, dst.len() as u64)
        && pools.any_mapped(base as u64, full as u64)
    {
        dst.fill(0);
        return true;
    }
    read_into(memory, at, dst, partial)
}

pub(super) fn probe_extent(size: usize, layout: Option<&Layout>) -> Option<usize> {
    let full = usize::try_from(layout?.size).ok()?;
    (size < full && enabled()).then_some(full)
}

#[cfg(test)]
#[path = "retained_tests.rs"]
mod tests;
