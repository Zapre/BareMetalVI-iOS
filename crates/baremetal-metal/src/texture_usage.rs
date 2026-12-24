//! What a host texture is declared for (`MTLTextureUsage`), and which of it keeps Metal from
//! compressing the texture's memory without loss (`BAREMETAL_TEXTURE_COMPRESS`).
//!
//! From Apple's GPU family 5 on (the phone is family 10) Metal keeps a render target's memory
//! compressed without loss, which saves bandwidth at every load, store and sample of it, but not
//! with `ShaderWrite` or `PixelFormatView` among its usages, nor over an `MTLBuffer` (Apple,
//! "Optimizing texture data"; `MTLTextureUsage.pixelFormatView`). The host asks for
//! `PixelFormatView` on every texture, so none of its targets is compressed today.
//!
//! `1`: depth textures without a stencil plane lose both usages. No view of theirs has another
//! format (`Metal::create_texture_view` keeps a depth texture's own, whatever is asked, and only a
//! packed depth-stencil texture has a stencil view), and Metal has no shader writes to a depth
//! format: what compute writes goes to a colour twin (`baremetal-gpu`'s `twin`). A packed
//! depth-stencil texture loses `ShaderWrite` alone, which is as useless to it; its stencil view
//! has another format, so it keeps `PixelFormatView`.
//!
//! `2`: a colour target no shader writes, made in a typed format, loses `PixelFormatView` too.
//! D3D12 lets such a texture be viewed only in its own format; its sRGB twin, which the title
//! asks for against that rule, needs no usage in Metal. Another format is refused with a warning
//! instead of asked of Metal, and what would have shown it misses it: that is why this is apart.
//!
//! Plain data, so a test on any host replays it.

use crate::resources::{Format, TextureDesc};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// The usages of a texture besides `ShaderRead`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Usage {
    pub write: bool,
    pub atomic: bool,
    pub target: bool,
    /// Views in another format than its own (or its sRGB twin).
    pub recast: bool,
}

/// `BAREMETAL_TEXTURE_COMPRESS`: 0 (also for a value it does not know), 1, 2 or 3.
///
/// What the A19's driver compresses (read in its texture code on iOS 27.0.1): shared storage as
/// well as private, and targets that shaders write too, unless shaders do atomics on them or a
/// texel takes 128 bits. A declared view in another format rules a texture out.
pub(crate) fn level(value: Option<&str>) -> u8 {
    match value.map(str::trim) {
        Some("1") => 1,
        Some("2") => 2,
        Some("3") => 3,
        _ => 0,
    }
}

/// What to declare for a texture of `d` at `level`.
pub(crate) fn usage(d: &TextureDesc, level: u8) -> Usage {
    let depth = d.format.is_depth();
    let write = d.unordered_access && !(depth && level >= 1);
    let recast = match d.format {
        Format::D16Unorm | Format::D32Float => level == 0,
        _ if depth => true,
        // Nothing to win for one with atomics or 128 bits a texel, so it keeps its views.
        _ => level < 2 || !d.render_target || d.recast || (write && (level < 3 || !compressed_when_written(d.format))),
    };
    Usage {
        write,
        // Atomics on a texture need Metal's `ShaderAtomic` usage. Without it, an atomic on a
        // 3D R32_UINT texture took effect at depth slice 0 whatever slice it named, while a
        // store reached the slice (#54, `heap_tests::a_targetless_draw_ors_into_a_3d_unordered_view`).
        // R32_UINT is the format the title's 32-bit image atomics use here.
        atomic: write && d.format == Format::R32Uint,
        target: d.render_target,
        recast,
    }
}

/// Whether the driver compresses a texture of `format` that shaders write (see [`level`]).
fn compressed_when_written(format: Format) -> bool {
    !matches!(format, Format::R32Uint | Format::Rgba32Uint | Format::Rgba32Sint | Format::Rgba32Float)
}

/// Format, width and height: what a target made again has in common with the one before it.
type Class = (Format, usize, usize);

/// Colour targets the title gave a fixed format, and those it showed in another one all the same.
/// The next target of such a class keeps its format views, so what level 2 or 3 took from the
/// first one comes back when the title makes its targets again. It learns at every level: a run
/// with the switch off says which targets it would have harmed.
pub(crate) struct Shown {
    /// Per class, whether one was shown in another format.
    typed: Mutex<Vec<(Class, bool)>>,
}

impl Shown {
    pub(crate) const fn new() -> Shown {
        Shown { typed: Mutex::new(Vec::new()) }
    }

    /// Notes a target being made, and gives it its format views back if one like it needed them.
    pub(crate) fn made(&self, d: &TextureDesc, u: Usage) -> Usage {
        if !d.render_target || d.recast || d.format.is_depth() {
            return u;
        }
        let class = (d.format, d.width, d.height);
        let mut typed = self.typed.lock().unwrap_or_else(|e| e.into_inner());
        match typed.iter().find(|(c, _)| *c == class) {
            Some(&(_, shown)) => Usage { recast: u.recast || shown, ..u },
            None => {
                typed.push((class, false));
                u
            }
        }
    }

    /// Notes a view in `to` of a target of `class`. The classes shown so far, the first time.
    pub(crate) fn shown(&self, class: Class, to: Format) -> Option<usize> {
        if plain_view(class.0, to) {
            return None;
        }
        let mut typed = self.typed.lock().unwrap_or_else(|e| e.into_inner());
        let entry = typed.iter_mut().find(|(c, shown)| *c == class && !shown)?;
        entry.1 = true;
        Some(typed.iter().filter(|(_, shown)| *shown).count())
    }
}

/// The format a view asked for in `asked` of a texture made in `made` really has. A depth texture
/// cannot be viewed as a colour format (D3D's R32_FLOAT over a depth buffer): it keeps its own, and
/// shaders read it as the float it holds. Only the stencil plane of a packed one (DXGI 22, 47, the
/// console's 120) has a format of its own.
pub(crate) fn shown(made: Format, asked: Format) -> Format {
    let stencil = made == Format::D32FloatS8 && asked == Format::X32Stencil8;
    if made.is_depth() && !stencil { made } else { asked }
}

/// Whether a texture of `from` may be viewed as `to`: uncompressed formats of one texel size, or
/// a block format and its sRGB or signed twin. Never wider than what Metal casts (it asserts on
/// the rest); a depth view of a colour texture is not one of them.
pub(crate) fn castable(from: Format, to: Format) -> bool {
    use Format::*;
    let twin = |f| match f {
        Bc1Srgb => Bc1,
        Bc3Srgb => Bc3,
        Bc7Srgb => Bc7,
        Bc6hSigned => Bc6h,
        f => f,
    };
    if matches!(to, D32Float | D32FloatS8 | D16Unorm) {
        return false;
    }
    // Only a packed depth texture has a stencil plane to show, and its view is not made by a cast.
    if (from == X32Stencil8) != (to == X32Stencil8) {
        return false;
    }
    if from.block().0 == 1 { from.block() == to.block() } else { twin(from) == twin(to) }
}

/// Whether a view in `to` of a texture of `from` needs no `PixelFormatView`: the same format, or
/// one that differs in the sRGB encoding alone.
pub(crate) fn plain_view(from: Format, to: Format) -> bool {
    use Format::*;
    let linear = |f| match f {
        Rgba8UnormSrgb => Rgba8Unorm,
        Bgra8UnormSrgb => Bgra8Unorm,
        Bc1Srgb => Bc1,
        Bc3Srgb => Bc3,
        Bc7Srgb => Bc7,
        f => f,
    };
    linear(from) == linear(to)
}

/// Whether a copy from a texture of `from` to one of `to` goes by rows through a buffer: where no
/// view joins the formats (not `direct`), and where one would but the source has no format views
/// (`views`), so that `2` and `3` lose no copy.
pub(crate) fn copy_by_rows(direct: bool, from: Format, to: Format, views: impl FnOnce() -> bool) -> bool {
    !direct || (!plain_view(from, to) && !views())
}

/// Render targets made so far, by what keeps Metal from compressing them, with their texels.
pub(crate) struct Tally {
    made: AtomicU64,
    /// Free, written by shaders, viewed in other formats: count and texels of the top level.
    kinds: [[AtomicU64; 2]; 3],
}

impl Tally {
    pub(crate) const fn new() -> Tally {
        Tally { made: AtomicU64::new(0), kinds: [const { [const { AtomicU64::new(0) }; 2] }; 3] }
    }

    /// Counts one; a line at the 1st, 2nd, 4th, 8th... target.
    pub(crate) fn add(&self, d: &TextureDesc, u: Usage) -> Option<String> {
        if !u.target {
            return None;
        }
        let kind = if u.write { 1 } else { usize::from(u.recast) * 2 };
        let texels = (d.width * d.height * d.depth_or_layers.max(1)) as u64;
        self.kinds[kind][0].fetch_add(1, Relaxed);
        self.kinds[kind][1].fetch_add(texels, Relaxed);
        let n = self.made.fetch_add(1, Relaxed) + 1;
        n.is_power_of_two().then(|| {
            let [free, written, recast] = &self.kinds;
            let show = |k: &[AtomicU64; 2]| format!("{}/{:.1}", k[0].load(Relaxed), k[1].load(Relaxed) as f64 / 1e6);
            format!(
                "render targets made so far: {n} (count/Mtexels: compressible {}, shaders write them {}, viewed in other formats {})",
                show(free),
                show(written),
                show(recast)
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(format: Format, unordered_access: bool, recast: bool) -> TextureDesc {
        TextureDesc { render_target: true, unordered_access, recast, ..TextureDesc::d2(format, 64, 32) }
    }

    /// Off, every texture is declared as before the switch: the usages the title made it with,
    /// atomics for R32_UINT, and views in any format.
    #[test]
    fn off_declares_what_the_title_asked() {
        assert_eq!([None, Some(""), Some("0"), Some("on"), Some("4")].map(level), [0; 5]);
        for format in [Format::D16Unorm, Format::D32Float, Format::D32FloatS8, Format::Rgba8Unorm, Format::R32Uint] {
            for write in [false, true] {
                for recast in [false, true] {
                    let atomic = write && format == Format::R32Uint;
                    let want = Usage { write, atomic, target: true, recast: true };
                    assert_eq!(usage(&target(format, write, recast), 0), want, "{format:?}");
                }
            }
        }
    }

    /// 1: depth alone, whatever its flags. The stencil view of a packed one keeps its usage.
    #[test]
    fn depth_loses_the_usages_nothing_uses() {
        assert_eq!(level(Some(" 1 ")), 1);
        for write in [false, true] {
            for level in [1, 2] {
                for format in [Format::D16Unorm, Format::D32Float] {
                    let u = usage(&target(format, write, true), level);
                    assert_eq!(u, Usage { write: false, atomic: false, target: true, recast: false }, "{format:?}");
                }
                let u = usage(&target(Format::D32FloatS8, write, false), level);
                assert_eq!(u, Usage { write: false, atomic: false, target: true, recast: true });
            }
            for format in [Format::Rgba16Float, Format::R32Uint] {
                assert_eq!(usage(&target(format, write, false), 1), usage(&target(format, write, false), 0));
            }
        }
    }

    /// 2: a typed colour target no shader writes. Not a typeless one, a written one or a texture
    /// that is no target (Metal compresses those only when asked).
    #[test]
    fn typed_colour_targets_lose_format_views() {
        assert_eq!(level(Some("2")), 2);
        let recast = |d: &TextureDesc| usage(d, 2).recast;
        assert!(!recast(&target(Format::Rgba16Float, false, false)));
        assert!(recast(&target(Format::Rgba16Float, false, true)));
        assert!(recast(&target(Format::Rgba16Float, true, false)));
        assert!(usage(&target(Format::R32Uint, true, false), 2).atomic);
        assert!(recast(&TextureDesc { recast: false, ..TextureDesc::d2(Format::Rgba8Unorm, 8, 8) }));
        // A description that does not say may be viewed in anything.
        assert!(TextureDesc::d2(Format::Rgba8Unorm, 8, 8).recast);
    }

    /// 3: what 2 does, and typed targets shaders write, but for those the driver leaves as they are.
    #[test]
    fn written_targets_lose_format_views_at_the_last_level() {
        assert_eq!(level(Some("3")), 3);
        let recast = |d: &TextureDesc| usage(d, 3).recast;
        assert!(!recast(&target(Format::Rgba16Float, false, false)));
        assert!(!recast(&target(Format::Rgba16Float, true, false)));
        assert!(usage(&target(Format::Rgba16Float, true, false), 3).write);
        assert!(recast(&target(Format::Rgba16Float, true, true)), "a typeless one keeps them");
        for format in [Format::R32Uint, Format::Rgba32Float] {
            assert!(recast(&target(format, true, false)), "{format:?}");
            assert!(!recast(&target(format, false, false)), "{format:?}");
        }
        assert!(recast(&TextureDesc { recast: false, unordered_access: true, ..TextureDesc::d2(Format::Rgba8Unorm, 8, 8) }));
        for format in [Format::D16Unorm, Format::D32Float, Format::D32FloatS8] {
            assert_eq!(usage(&target(format, true, true), 3), usage(&target(format, true, true), 1), "{format:?}");
        }
    }

    /// A target shown in another format is made with format views from then on, and only its like.
    #[test]
    fn a_target_shown_otherwise_gets_its_views_back_when_made_again() {
        let shown = Shown::new();
        let d = target(Format::Rgba8Unorm, true, false);
        let made = |d: &TextureDesc| shown.made(d, usage(d, 3)).recast;
        let class = (d.format, d.width, d.height);
        assert_eq!(shown.shown(class, Format::R32Uint), None, "no such target yet");
        assert!(!made(&d));
        assert_eq!(shown.shown(class, Format::Rgba8UnormSrgb), None, "a plain view");
        assert!(!made(&d));
        assert_eq!(shown.shown(class, Format::R32Uint), Some(1));
        assert_eq!(shown.shown(class, Format::R32Uint), None, "said once");
        assert!(made(&d));
        assert!(!made(&TextureDesc { width: 128, ..d }));
        // Typeless ones have their views anyway and are not learned.
        let typeless = target(Format::R32Float, true, true);
        assert!(made(&typeless));
        assert_eq!(shown.shown((Format::R32Float, 64, 32), Format::R32Uint), None);
    }

    /// A copy into another format of the same size reaches its texture at every level: through a
    /// view where the source has them, else by rows. Off, every such copy uses a view as before.
    #[test]
    fn a_copy_to_another_format_is_not_lost() {
        let rows = |d: &TextureDesc, to, level| copy_by_rows(true, d.format, to, || usage(d, level).recast);
        let written = target(Format::R32Float, true, false);
        assert_eq!([0, 1, 2, 3].map(|l| rows(&written, Format::R32Uint, l)), [false, false, false, true]);
        let drawn = target(Format::R32Float, false, false);
        assert_eq!([0, 1, 2, 3].map(|l| rows(&drawn, Format::R32Uint, l)), [false, false, true, true]);
        // The same bytes, or their sRGB twin, need no such view.
        let plain = target(Format::Rgba8Unorm, true, false);
        assert!(!rows(&plain, Format::Rgba8Unorm, 3) && !rows(&plain, Format::Rgba8UnormSrgb, 3));
        // Formats no view joins went by rows already.
        assert!(copy_by_rows(false, Format::Bc1, Format::Rgba16Uint, || true));
    }

    /// With the switch off nothing is declared otherwise, also after a view in another format.
    #[test]
    fn learning_changes_nothing_with_the_switch_off() {
        let shown = Shown::new();
        let d = target(Format::Rgba8Unorm, false, false);
        let before = shown.made(&d, usage(&d, 0));
        assert!(shown.shown((d.format, d.width, d.height), Format::R32Uint).is_some());
        assert_eq!(shown.made(&d, usage(&d, 0)), before);
        assert_eq!(before, usage(&d, 0));
    }

    /// What makes 1 safe: at every level a texture has the usage each view of it needs, for every
    /// format a view of a depth texture can ask for, and for all of them on one not taken from.
    #[test]
    fn every_view_of_a_depth_texture_has_the_usage_it_needs() {
        use Format::*;
        let asked = [
            Rgba8Unorm, Rgba16Float, R32Float, D32Float, D32FloatS8, R16Unorm, R32Uint, R8Uint, R16Float, R16Uint,
            D16Unorm, R16Snorm, R16Sint, R32Sint, X32Stencil8,
        ];
        for level in 0..=3 {
            for made in [D16Unorm, D32Float, D32FloatS8] {
                for write in [false, true] {
                    let u = usage(&target(made, write, true), level);
                    for ask in asked {
                        let shown = shown(made, ask);
                        assert!(plain_view(made, shown) || u.recast, "{made:?} as {ask:?} at {level}");
                    }
                }
            }
        }
        assert_eq!(shown(D32FloatS8, X32Stencil8), X32Stencil8);
        assert_eq!(shown(D16Unorm, R16Unorm), D16Unorm);
        assert_eq!(shown(R32Float, R32Uint), R32Uint);
        assert_eq!(shown(Rgba8Unorm, Rgba8UnormSrgb), Rgba8UnormSrgb);
    }

    /// A stencil view left in a heap over a texture the title has since made anew as colour (the
    /// render size changed while it ran) has the texel size of a 16-bit float one, and Metal
    /// ended the app on it.
    #[test]
    fn a_colour_texture_has_no_stencil_view() {
        use Format::*;
        for made in [Rgba16Float, Rgba16Uint, Rgba8Unorm, R32Float, R8Uint, Bc1, Bc7] {
            assert!(!castable(made, X32Stencil8), "{made:?}");
            assert!(!castable(X32Stencil8, made), "{made:?}");
        }
        assert!(castable(X32Stencil8, X32Stencil8));
        assert!(castable(Rgba16Float, Rgba16Uint) && castable(Rgba8Unorm, R32Uint) && castable(Bc7Srgb, Bc7));
        assert!(!castable(Rgba16Float, D32FloatS8) && !castable(Rgba16Float, R32Float));
    }

    #[test]
    fn an_srgb_twin_is_a_plain_view() {
        assert!(plain_view(Format::Rgba8Unorm, Format::Rgba8UnormSrgb));
        assert!(plain_view(Format::Bgra8UnormSrgb, Format::Bgra8Unorm));
        assert!(plain_view(Format::R32Float, Format::R32Float));
        assert!(!plain_view(Format::Rgba8Unorm, Format::Bgra8Unorm));
        assert!(!plain_view(Format::Rgba8Unorm, Format::R32Uint));
        assert!(!plain_view(Format::R32Float, Format::R32Uint));
    }

    #[test]
    fn the_tally_says_what_stands_in_the_way() {
        let tally = Tally::new();
        let add = |d: TextureDesc, level| tally.add(&d, usage(&d, level));
        assert!(add(TextureDesc::d2(Format::Bc1, 8, 8), 0).is_none());
        assert!(add(target(Format::Rgba8Unorm, false, true), 0).is_some());
        assert!(add(target(Format::Rgba8Unorm, true, true), 0).is_some());
        assert!(add(target(Format::D16Unorm, false, true), 1).is_none(), "the third says nothing");
        let line = add(target(Format::D16Unorm, true, true), 1).unwrap();
        assert!(line.contains("so far: 4 (") && line.contains("compressible 2/0.0, shaders write them 1/0.0, viewed in other formats 1/0.0"), "{line}");
    }
}
