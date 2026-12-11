//! `BAREMETAL_TRACE_DISPATCH_INPUT=<hash>:<table slot>.<entry>:<constants slot>.<dword>:<bytes>`:
//! for each direct dispatch of the compute shader with that hash, the block of title memory it
//! reads its inputs from is snapshotted when the dispatch is recorded, and a line says whether
//! it had changed by the time the dispatch's command buffer ended
//! (`baremetal_metal::flight_watch`; needs `BAREMETAL_TRACE_GPU_FAILS=1`).
//!
//! The block is `bytes` bytes of the buffer the table at root `table slot` shows at `entry`,
//! from the byte offset the root constants at `constants slot` hold in `dword` (`-` in place of
//! `<constants slot>.<dword>`: from the buffer's start). For the culling shader whose command
//! buffer a phone's GPU never finished: `a1f6cdf8874960a9:0.40:2.1:1024`.

/// What the switch names.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Spec {
    pub hash: String,
    /// Root slot of the table and the entry in it.
    pub table: (usize, usize),
    /// Root slot of the constants and the dword that is the byte offset.
    pub offset: Option<(usize, usize)>,
    pub bytes: usize,
}

/// The switch's value; `None` for one that is not of the form above.
pub(crate) fn parse(value: &str) -> Option<Spec> {
    let mut parts = value.trim().split(':');
    let (hash, table, offset, bytes) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let pair = |s: &str| {
        let (a, b) = s.split_once('.')?;
        Some((a.parse().ok()?, b.parse().ok()?))
    };
    let offset = match offset {
        "-" => None,
        named => Some(pair(named)?),
    };
    let bytes = bytes.parse().ok().filter(|&n| n > 0)?;
    (hash.len() == 16 && parts.next().is_none()).then_some(Spec { hash: hash.to_owned(), table: pair(table)?, offset, bytes })
}

/// The block to watch in a buffer view of `size` bytes at title address `address`, read from
/// byte `offset`: its address and length, cut to the view's end. `None` past the end.
pub(crate) fn block(address: u64, size: u32, offset: u32, bytes: usize) -> Option<(u64, usize)> {
    let left = size.checked_sub(offset)? as usize;
    (left > 0).then(|| (address + u64::from(offset), bytes.min(left)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_names_a_shader_a_table_entry_an_offset_and_a_length() {
        let spec = parse("a1f6cdf8874960a9:0.40:2.1:1024").unwrap();
        assert_eq!(spec, Spec { hash: "a1f6cdf8874960a9".into(), table: (0, 40), offset: Some((2, 1)), bytes: 1024 });
        assert_eq!(parse(" a1f6cdf8874960a9:1.7:-:64 ").unwrap().offset, None);
        // Not of the form: a short hash, a missing part, no length, something after it.
        for bad in ["a1f6:0.40:2.1:1024", "a1f6cdf8874960a9:0.40:2.1", "a1f6cdf8874960a9:40:2.1:8", "a1f6cdf8874960a9:0.40:2.1:0", "a1f6cdf8874960a9:0.40:2.1:8:9", ""] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_block_is_cut_to_the_views_end() {
        assert_eq!(block(0x1000, 0x800_0000, 0x05bf_f800, 1024), Some((0x1000 + 0x05bf_f800, 1024)));
        assert_eq!(block(0x1000, 0x500, 0x400, 1024), Some((0x1400, 0x100)));
        assert_eq!(block(0x1000, 0x400, 0x400, 1024), None);
        assert_eq!(block(0x1000, 0x400, 0x401, 1024), None);
    }
}
