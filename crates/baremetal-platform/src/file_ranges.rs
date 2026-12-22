//! File offsets for the optional stream pool. All inputs are byte counts.
use std::io;

pub(crate) const FILE: usize = 256 << 20;
pub(crate) const POOL: usize = 3977 << 20;
const PAGE: usize = 1 << 14;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Piece {
    pub index: usize,
    pub offset: usize,
    pub len: usize,
    pub into: usize,
}

pub(crate) fn pieces(offset: usize, len: usize) -> io::Result<impl Iterator<Item = Piece>> {
    if len == 0
        || !offset.is_multiple_of(PAGE)
        || !len.is_multiple_of(PAGE)
        || offset.checked_add(len).is_none_or(|end| end > POOL)
    {
        return Err(io::Error::other("invalid stream file range"));
    }
    let end = offset + len;
    let mut pos = offset;
    Ok(std::iter::from_fn(move || {
        if pos == end {
            return None;
        }
        let start = pos;
        let local = start % FILE;
        pos += (FILE - local).min(end - start);
        Some(Piece {
            index: start / FILE,
            offset: local,
            len: pos - start,
            into: start - offset,
        })
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_title_pages_including_short_last_file() {
        for offset in (0..POOL).step_by(65536) {
            let mut parts = pieces(offset, 65536).unwrap();
            let span = parts.next().unwrap();
            assert_eq!(span.index * FILE + span.offset, offset);
            assert_eq!(span.len, 65536);
            assert_eq!(span.into, 0);
            assert!(parts.next().is_none());
        }
        let full: Vec<_> = pieces(0, POOL).unwrap().collect();
        assert_eq!(full.len(), 16);
        assert_eq!(
            full[15],
            Piece {
                index: 15,
                offset: 0,
                len: 137 << 20,
                into: 15 * FILE
            }
        );
    }

    #[test]
    fn subviews_cover_exactly_the_requested_span() {
        for seam in (FILE..POOL).step_by(FILE) {
            for before in [PAGE, 4 * PAGE, FILE] {
                for after in [PAGE, 4 * PAGE, POOL - seam] {
                    let start = seam - before;
                    let mut done = 0;
                    for p in pieces(start, before + after).unwrap() {
                        assert_eq!(p.into, done);
                        assert_eq!(p.index * FILE + p.offset, start + done);
                        assert!(p.len > 0 && p.offset + p.len <= FILE);
                        done += p.len;
                    }
                    assert_eq!(done, before + after);
                }
            }
        }
    }

    #[test]
    fn invalid_before_any_mapping_or_punch() {
        for (start, len) in [
            (0, 0),
            (PAGE - 1, PAGE),
            (0, PAGE - 1),
            (POOL, PAGE),
            (POOL - PAGE, 2 * PAGE),
            (usize::MAX - PAGE + 1, PAGE),
            (PAGE, usize::MAX - PAGE + 1),
        ] {
            assert!(pieces(start, len).is_err());
        }
    }
}
