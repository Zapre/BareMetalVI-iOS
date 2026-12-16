//! The files `BAREMETAL_DUMP_PRESENTS` writes for one present (`present_dump`): each plane's picture,
//! an overlay plane's alpha, and the count of texels that hold anything. Plain data, so a test on
//! any host reads them.
//!
//! A present shows the title's planes over the layer, the first under the others (`Title::present`):
//! the world picture, then the UI plane drawn over it by its alpha. The first plane keeps the file
//! name it always had; the planes over it are numbered, and their alpha is written beside them,
//! since what an overlay hides of the world is its alpha.

use baremetal_backend::resources::Format;

/// 8-bit RGBA/BGRA and R10G10B10A2: four bytes a texel, read back straight into RGB.
pub(crate) fn supported_format(format: Format) -> bool {
    matches!(
        format,
        Format::Rgb10a2Unorm | Format::Rgba8Unorm | Format::Rgba8UnormSrgb | Format::Bgra8Unorm | Format::Bgra8UnormSrgb
    )
}

/// The picture file of plane `plane` of present `frame`.
pub(crate) fn picture_name(frame: u64, plane: usize) -> String {
    match plane {
        0 => format!("present_{frame}.ppm"),
        n => format!("present_{frame}_plane{n}.ppm"),
    }
}

/// The alpha file of an overlay plane; none for the first, which is drawn opaque.
pub(crate) fn alpha_name(frame: u64, plane: usize) -> Option<String> {
    (plane > 0).then(|| format!("present_{frame}_plane{plane}_alpha.pgm"))
}

/// One texel's colour as 8-bit RGB and its alpha as 8 bits. The 10-bit channels keep their top 8
/// bits (the picture as it is encoded, not tone-mapped); the 2-bit alpha spreads over 0 to 255.
fn texel(format: Format, p: &[u8; 4]) -> ([u8; 3], u8) {
    match format {
        Format::Rgb10a2Unorm => {
            let v = u32::from_le_bytes(*p);
            ([(v >> 2) as u8, (v >> 12) as u8, (v >> 22) as u8], ((v >> 30) as u8) * 85)
        }
        Format::Bgra8Unorm | Format::Bgra8UnormSrgb => ([p[2], p[1], p[0]], p[3]),
        _ => ([p[0], p[1], p[2]], p[3]),
    }
}

/// `raw` (`w` by `h` texels of four bytes in `format`) as a P6 PPM, alpha dropped.
pub(crate) fn ppm(w: usize, h: usize, format: Format, raw: &[u8]) -> Vec<u8> {
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    out.reserve(w * h * 3);
    for p in raw.as_chunks::<4>().0.iter().take(w * h) {
        out.extend(texel(format, p).0);
    }
    out
}

/// The alpha of `raw` as a P5 PGM.
pub(crate) fn alpha_pgm(w: usize, h: usize, format: Format, raw: &[u8]) -> Vec<u8> {
    let mut out = format!("P5\n{w} {h}\n255\n").into_bytes();
    out.reserve(w * h);
    for p in raw.as_chunks::<4>().0.iter().take(w * h) {
        out.push(texel(format, p).1);
    }
    out
}

/// How many texels have a colour other than black, and how many an alpha other than 0: the log
/// line says at once whether a plane is empty, drawn, or covers the world.
pub(crate) fn coverage(format: Format, raw: &[u8], texels: usize) -> (usize, usize) {
    raw.as_chunks::<4>().0.iter().take(texels).fold((0, 0), |(colour, alpha), p| {
        let (rgb, a) = texel(format, p);
        (colour + usize::from(rgb != [0, 0, 0]), alpha + usize::from(a != 0))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_plane_keeps_its_name_and_the_planes_over_it_are_numbered_with_their_alpha() {
        assert_eq!(picture_name(600, 0), "present_600.ppm");
        assert_eq!(alpha_name(600, 0), None);
        assert_eq!(picture_name(600, 1), "present_600_plane1.ppm");
        assert_eq!(alpha_name(600, 1).as_deref(), Some("present_600_plane1_alpha.pgm"));
    }

    #[test]
    fn texels_become_rgb_in_each_read_back_format() {
        let head = b"P6\n1 1\n255\n".len();
        assert_eq!(&ppm(1, 1, Format::Rgba8Unorm, &[1, 2, 3, 4])[head..], [1, 2, 3]);
        assert_eq!(&ppm(1, 1, Format::Bgra8Unorm, &[1, 2, 3, 4])[head..], [3, 2, 1]);
        // R10G10B10A2: r = 0x3ff, g = 0x200, b = 0x004.
        let v: u32 = 0x3ff | (0x200 << 10) | (0x004 << 20);
        assert_eq!(&ppm(1, 1, Format::Rgb10a2Unorm, &v.to_le_bytes())[head..], [0xff, 0x80, 0x01]);
        assert!(supported_format(Format::Rgba8UnormSrgb) && !supported_format(Format::Rgba16Float));
    }

    #[test]
    fn an_overlay_alpha_is_its_own_picture_in_each_format() {
        let head = b"P5\n2 1\n255\n".len();
        assert_eq!(&alpha_pgm(2, 1, Format::Rgba8Unorm, &[0, 0, 0, 0, 9, 9, 9, 200])[head..], [0, 200]);
        assert_eq!(&alpha_pgm(2, 1, Format::Bgra8Unorm, &[1, 2, 3, 4, 5, 6, 7, 255])[head..], [4, 255]);
        let opaque: u32 = 3 << 30;
        assert_eq!(&alpha_pgm(2, 1, Format::Rgb10a2Unorm, &[[0; 4], opaque.to_le_bytes()].concat())[head..], [0, 255]);
    }

    #[test]
    fn coverage_counts_coloured_and_covering_texels_apart() {
        // Black and clear; black but opaque (a plane that hides the world); coloured and clear.
        let raw = [0, 0, 0, 0, 0, 0, 0, 255, 7, 0, 0, 0];
        assert_eq!(coverage(Format::Rgba8Unorm, &raw, 3), (1, 1));
        assert_eq!(coverage(Format::Rgba8Unorm, &raw, 2), (0, 1), "only the texels asked for");
        assert_eq!(coverage(Format::Rgba8Unorm, &[0; 8], 2), (0, 0));
    }
}
