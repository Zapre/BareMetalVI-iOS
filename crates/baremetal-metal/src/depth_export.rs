//! Pixel programs that export a depth value, and the passes such a pipeline cannot be drawn in.
//!
//! D3D12 lets a pixel shader write `SV_Depth` with no depth target bound: the value goes nowhere
//! and the rest of the draw (discards, unordered access writes, colour) happens as it would.
//! Metal refuses to make the pipeline ("depthAttachmentPixelFormat is not valid and shader writes
//! to depth"), so its draws are lost.
//!
//! `BAREMETAL_DEPTH_EXPORT_TARGET=1` makes such a pipeline for a depth format nothing else uses
//! it with, and gives the pass its draws run in a depth attachment that lives in tile memory only:
//! never loaded, never stored, tested against or written by nobody but Metal's rules.

use baremetal_shader::{Container, FourCC};

use baremetal_backend::resources::Format;

/// Whether a pipeline for depth target `depth` with pixel program `ps` needs that attachment.
pub(crate) fn needs_scratch(on: bool, depth: Option<Format>, ps: Option<&[u8]>) -> bool {
    on && depth.is_none() && ps.is_some_and(exports_depth)
}

/// `D3D_NAME_DEPTH`, `D3D_NAME_DEPTH_GREATER_EQUAL` and `D3D_NAME_DEPTH_LESS_EQUAL`.
const DEPTH_NAMES: [u32; 3] = [65, 67, 68];

/// Whether pixel program `dxil` has a depth output in its signature.
pub(crate) fn exports_depth(dxil: &[u8]) -> bool {
    let Ok(container) = Container::parse(dxil) else { return false };
    container.part(FourCC::OSG1).is_some_and(|p| signature_has_depth(&p.data))
}

/// Whether an `OSG1` part names a depth output: a count and an offset, then 32 bytes an element,
/// the system value in its fourth dword.
fn signature_has_depth(part: &[u8]) -> bool {
    let word = |at: usize| part.get(at..at + 4).map(|w| u32::from_le_bytes(w.try_into().expect("four bytes")));
    let count = word(0).unwrap_or(0) as usize;
    (0..count).map_while(|i| word(8 + 32 * i + 12)).any(|value| DEPTH_NAMES.contains(&value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signature(values: &[u32]) -> Vec<u8> {
        let mut part = Vec::new();
        part.extend((values.len() as u32).to_le_bytes());
        part.extend(8u32.to_le_bytes());
        for value in values {
            let mut element = [0u8; 32];
            element[12..16].copy_from_slice(&value.to_le_bytes());
            part.extend(element);
        }
        part
    }

    #[test]
    fn a_depth_output_is_found_among_colour_outputs() {
        assert!(!signature_has_depth(&signature(&[])));
        assert!(!signature_has_depth(&signature(&[64, 64])));
        // Coverage (66) is not depth.
        assert!(!signature_has_depth(&signature(&[64, 66])));
        for depth in DEPTH_NAMES {
            assert!(signature_has_depth(&signature(&[depth])));
            assert!(signature_has_depth(&signature(&[64, 64, depth])));
        }
    }

    /// A container of one `OSG1` part.
    fn program(values: &[u32]) -> Vec<u8> {
        let part = signature(values);
        let mut out = b"DXBC".to_vec();
        out.extend([0u8; 16]);
        out.extend(1u32.to_le_bytes());
        out.extend(((32 + 4 + 8 + part.len()) as u32).to_le_bytes());
        out.extend(1u32.to_le_bytes());
        out.extend(36u32.to_le_bytes());
        out.extend(b"OSG1");
        out.extend((part.len() as u32).to_le_bytes());
        out.extend(part);
        out
    }

    #[test]
    fn only_a_depth_output_without_a_depth_target_needs_an_attachment_and_only_when_asked() {
        let (depth, colour) = (program(&[64, 65]), program(&[64]));
        assert!(exports_depth(&depth) && !exports_depth(&colour), "the containers read");
        assert!(needs_scratch(true, None, Some(&depth)));
        assert!(!needs_scratch(false, None, Some(&depth)), "off: Metal refuses it, as before");
        assert!(!needs_scratch(true, Some(Format::D16Unorm), Some(&depth)), "it has a depth target");
        assert!(!needs_scratch(true, None, Some(&colour)));
        assert!(!needs_scratch(true, None, None));
    }

    #[test]
    fn a_part_cut_short_and_bytes_that_are_no_program_name_no_depth() {
        let mut cut = signature(&[64, 65]);
        cut.truncate(8 + 32 + 4);
        assert!(!signature_has_depth(&cut));
        assert!(!exports_depth(b"not a container"));
    }
}
