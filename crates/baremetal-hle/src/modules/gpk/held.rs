//! Whether a pack can answer a read, asked without reading: for the title's object loader
//! ([`crate::modules::offline_objects`]), which leaves out an object whose bytes are not on the device.
use super::*;

impl<S: Source> Pack<S> {
    /// Whether every byte of `[offset, offset + len)` can be had without a source: from the pack, from the local
    /// overlays, or from a decoded view of just this stream. `None`: the table cannot be read, or ends before.
    ///
    /// The checks of a record are made when it is read, so a damaged one counts as there until then.
    pub(crate) fn held(&self, offset: u64, len: u32) -> Option<bool> {
        let (mut i, _) = self.row_before(offset).ok()??;
        let (mut pos, end) = (offset, offset.checked_add(u64::from(len))?);
        while pos < end {
            let e = self.row(i).ok()??;
            let next = (e.orig + u64::from(e.osz)).min(end);
            if next <= pos {
                return None;
            }
            if e.codec == ABSENT && !self.beside(pos, next) {
                return Some(next == end && pos == offset && self.has_view(e, offset, len));
            }
            pos = next;
            i += 1;
        }
        Some(true)
    }

    /// Whether the overlays cover `[a, b)`.
    pub(super) fn beside(&self, a: u64, b: u64) -> bool {
        let Some(m) = &self.more else { return false };
        let mut st = m.state.lock().unwrap_or_else(|e| e.into_inner());
        m.load(&mut st, self.original_size);
        uncovered(&st.pieces, a, b).is_empty()
    }

    /// An object the title does not load for want of these ranges: each goes on the list of missing ranges like a
    /// read of it (the next filling takes them from there), and one line says what they are of:
    /// `O <archive> <offset> <bytes> <ms> <kind> <id>`, from the first range's start, with all their bytes.
    pub(crate) fn note_object(&self, ranges: &[(u64, u32)], kind: u8, id: u32) {
        let Some(m) = &self.more else { return };
        for &(offset, len) in ranges {
            m.note(offset, len as usize, "absent", 0, 0);
        }
        if let Some(&(first, _)) = ranges.first() {
            let bytes: u64 = ranges.iter().map(|r| u64::from(r.1)).sum();
            add_line(&format!("O {} {first} {bytes} {} {kind} {id:#x}\n", m.archive, since_first_use()));
        }
    }

    /// The name this pack's missing ranges are listed under.
    pub(crate) fn archive(&self) -> Option<&str> {
        self.more.as_ref().map(|m| m.archive.as_str())
    }
}

/// Whether this run serves from local data alone ([`use_local_overlays_only`]).
pub(crate) fn offline() -> bool {
    LOCAL_OVERLAYS.get().is_some()
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;

    /// One record of an overlay file.
    fn record(offset: u64, data: &[u8]) -> Vec<u8> {
        let mut r = b"MORE".to_vec();
        r.extend_from_slice(&(data.len() as u32).to_le_bytes());
        r.extend_from_slice(&offset.to_le_bytes());
        r.extend_from_slice(&crc32(data).to_le_bytes());
        let head = crc32(&r);
        r.extend_from_slice(&head.to_le_bytes());
        r.extend_from_slice(data);
        r
    }

    /// `held` says what a read of the same range finds, for ranges inside, across and between the pack's own data,
    /// the overlay's records and what neither has.
    #[test]
    fn held_is_what_a_read_finds() {
        let _one = MISSES.lock().unwrap_or_else(|e| e.into_inner());
        clear_miss_source();
        let dir = scratch("held");
        set_miss_list(dir.join("misses.txt"));
        let plain = Pack::open(sparse()).unwrap();
        let mut add = MORE_MAGIC.to_vec();
        add.extend_from_slice(&plain.original_size.to_le_bytes());
        for (at, n) in [(20_000u64, 4_000u64), (24_000, 1_000), (109_000, 1_000), (115_000, 500)] {
            add.extend_from_slice(&record(at, &(at..at + n).map(byte_at).collect::<Vec<_>>()));
        }
        std::fs::write(dir.join("a.rpf.gpk.add"), add).unwrap();
        let mut pack = Pack::open(sparse()).unwrap().keep_misses("pack/held/a.rpf", dir.join("a.rpf.gpk.more"));
        pack.more.as_mut().unwrap().local_only = true;
        for (at, len, held) in [
            (0, 10_000, true),
            (9_999, 2, false),
            (20_000, 5_000, true),
            (20_000, 5_001, false),
            (19_999, 2, false),
            (23_990, 20, true),
            (109_000, 6_500, true),
            (109_000, 6_501, false),
            (114_000, 1_000, true),
            (40_000, 1, false),
        ] {
            assert_eq!(pack.held(at, len), Some(held), "{at} +{len}");
            assert_eq!(pack.read_plain(at, &mut vec![0; len as usize]).is_ok(), held, "read {at} +{len}");
        }
        assert_eq!(plain.held(20_000, 10), Some(false), "no overlay");
        assert_eq!(pack.held(166_990, 20), None, "past the end");
        // what a dropped or packed entry holds is there, in the form the title's request takes
        assert_eq!(pack.held(165_000, 2_000), Some(true));
        // an object's ranges are listed as reads of them are, once, and its own line names it
        pack.note_object(&[(60_000, 100), (70_000, 50)], 7, 0x1234);
        pack.note_object(&[(60_000, 100)], 7, 0x1234);
        flush_miss_list();
        let list = std::fs::read_to_string(dir.join("misses.txt")).unwrap();
        let of = |start: &str| list.lines().filter(|l| l.starts_with(start)).count();
        assert_eq!((of("M pack/held/a.rpf 60000 100 "), of("M pack/held/a.rpf 70000 50 ")), (1, 1));
        let line = list.lines().find(|l| l.starts_with("O ")).unwrap();
        assert!(line.starts_with("O pack/held/a.rpf 60000 150 ") && line.ends_with(" 7 0x1234"), "{line}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
