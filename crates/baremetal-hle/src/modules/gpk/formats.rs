//! What the index of a texture archive (`.ttpf`) says a stream holds: the DXGI format of its texture. Read only while
//! `BAREMETAL_TEXTURE_DROP_TOP_MIP` is `3,retained`: the host then leaves levels off by the format the title gives, a
//! pack leaves them out by the archive's, and the log counts where the two differ (`textures/archive.rs` in
//! `baremetal-gpu`).
//!
//! The archive starts with `RDS5`, u32 streams, two words, and a u64 for each stream and one more: offset / 256 (26
//! bits), codec (4), decoded 4 KiB page (22), padding. Stream 0 is stored plain: `ETPF`, u32 version, u32 textures, u32
//! size, then 16 bytes per texture: u32 size and levels, u32 with the format in bits 3 to 9, the first page of its
//! decoded run (21 bits). A stream belongs to the last texture that starts at or before its page.
use super::{Pack, Source, u32_at, u64_at};
use std::sync::OnceLock;

/// Streams an index may have at most (the largest archive has 49,311), and textures.
const MOST: usize = 1 << 20;

/// Offset / 256 above, format in the low 8 bits, in order; empty for a file that is no such archive.
#[derive(Default)]
pub(super) struct Formats(OnceLock<Vec<u64>>);

/// What the pack has for a stream of a texture archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureStream {
    /// The DXGI format of its texture, as the archive's index has it.
    pub format: u32,
    /// The pack lacks the level: the stream is rebuilt from the level below.
    pub rebuilt: bool,
}

/// `read(offset, out)` gives the archive's bytes.
fn parse(size: u64, read: impl Fn(u64, &mut [u8]) -> bool) -> Option<Vec<u64>> {
    let get = |at: u64, len: usize| {
        let mut b = vec![0; len];
        (at.checked_add(len as u64)? <= size && read(at, &mut b)).then_some(b)
    };
    let head = get(0, 16)?;
    let count = u32_at(&head, 4) as usize;
    if !head.starts_with(b"RDS5") || !(1..=MOST).contains(&count) {
        return None;
    }
    let records: Vec<u64> = get(16, 8 * count)?.chunks_exact(8).map(|r| u64_at(r, 0)).collect();
    let place = |r: u64| r & 0x3FF_FFFF;
    let table = place(records[0]) * 256;
    let head = get(table, 16)?;
    let textures = u32_at(&head, 8) as usize;
    if !head.starts_with(b"ETPF") || !(1..=MOST).contains(&textures) {
        return None;
    }
    let mut starts: Vec<(u32, u8)> = get(table + 16, 16 * textures)?
        .chunks_exact(16)
        .map(|t| (u32_at(t, 8) & 0x1F_FFFF, (u32_at(t, 4) >> 3 & 0x7F) as u8))
        .collect();
    starts.sort_by_key(|s| s.0);
    let mut out: Vec<u64> = records[1..]
        .iter()
        .filter_map(|&r| {
            let page = (r >> 30 & 0x3F_FFFF) as u32;
            let texture = starts[..starts.partition_point(|s| s.0 <= page)].last()?;
            Some(place(r) << 8 | u64::from(texture.1))
        })
        .collect();
    out.sort_unstable();
    Some(out)
}

fn at(list: &[u64], offset: u64) -> Option<u32> {
    let place = offset.is_multiple_of(256).then_some(offset)?;
    let found = list.get(list.partition_point(|&s| s >> 8 < place >> 8))?;
    (found >> 8 == place >> 8).then_some((found & 0xFF) as u32)
}

impl<S: Source> Pack<S> {
    /// The texture stream at `offset` of the archive; `None` if no stream of a texture starts there. The archive's
    /// index is read at the first call.
    pub fn texture_stream(&self, offset: u64) -> Option<TextureStream> {
        let list = self.formats.0.get_or_init(|| {
            parse(self.original_size, |at, out| self.read_plain(at, out).is_ok_and(|exact| exact)).unwrap_or_default()
        });
        let format = at(list, offset)?;
        let rebuilt = matches!(self.find(offset), Ok(Some((_, e))) if e.codec == super::DROPPED);
        Some(TextureStream { format, rebuilt })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// An archive's first bytes: streams as (offset, decoded page), the table's at `table`; textures as (format, page).
    pub(crate) fn index(table: u64, streams: &[(u64, u64)], textures: &[(u32, u32)]) -> Vec<u8> {
        let mut f = b"RDS5".to_vec();
        f.extend((streams.len() as u32 + 1).to_le_bytes());
        f.extend([0; 8]);
        f.extend((table / 256).to_le_bytes());
        for (offset, page) in streams {
            f.extend((offset / 256 | 8 << 26 | page << 30 | 7 << 52).to_le_bytes());
        }
        f.resize(table as usize, 0);
        f.extend(b"ETPF");
        for v in [634, textures.len() as u32, 0] {
            f.extend(v.to_le_bytes());
        }
        for (format, page) in textures {
            // The bits around the format and the page belong to something else.
            for v in [0x603F_C3FF, format << 3 | 0x0220_0402 | 4, page | 0xFFE0_0000, 0xB001] {
                f.extend((v as u32).to_le_bytes());
            }
        }
        f
    }

    #[test]
    fn a_stream_has_the_format_of_the_texture_its_page_lies_in() {
        let f = index(1024, &[(4096, 90), (2048, 85), (8192, 96), (16384, 256), (256 * 77, 3)], &[(98, 256), (71, 85), (127, 0x1F_0000)]);
        let list = parse(f.len() as u64, |at, out| {
            out.copy_from_slice(&f[at as usize..][..out.len()]);
            true
        })
        .unwrap();
        for (offset, format) in [(2048, Some(71)), (4096, Some(71)), (8192, Some(71)), (16384, Some(98)), (256 * 77, None), (4097, None), (0, None), (1 << 40, None)] {
            assert_eq!(at(&list, offset), format, "{offset}");
        }
        assert!(parse(f.len() as u64 - 1, |at, out| { out.copy_from_slice(&f[at as usize..][..out.len()]); true }).is_none(), "cut short");
        assert!(parse(1 << 20, |_, out| { out.fill(b'R'); true }).is_none(), "another file");
        assert!(parse(1 << 20, |_, _| false).is_none(), "not readable");
    }
}
