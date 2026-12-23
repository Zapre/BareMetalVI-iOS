//! Codec 7, only in packs whose header says version 3: a zlib stream kept as a zstd frame of its decoded bytes.
//! Smaller than the stream and quicker to unpack. Two things make it smaller than zstd alone does:
//!
//! - **Filters.** Tables of numbers pack better when equal bytes of neighbouring records stand together, or only
//!   their differences do. Every [`SEGMENT`] of a stream names the [`Filter`] it went through; undoing one gives
//!   the same bytes back.
//! - **Dictionaries.** Neighbours in an archive are alike, but one solid block of them would have to be unpacked
//!   whole for every small read. Instead a group of neighbours shares a dictionary of 64 KB, itself a zstd frame in
//!   the pack's block table; it is unpacked when the first of them is read and kept ([`Dictionaries`]).
//!
//! What is stored for a row: one byte (1: filters follow, 2: a dictionary's number follows), the dictionary's number
//! (u32) if there is one, one byte for each segment if there are filters, then the frame. Frames carry a checksum.
use super::{Error, bad};
use std::sync::{Arc, Mutex};

pub(super) const SEGMENT: usize = 64 << 10;
/// Memory for dictionaries that are ready to use, all packs together.
const DICTIONARIES: usize = 8 << 20;

const FILTERED: u8 = 1;
const WITH_DICTIONARY: u8 = 2;

/// What a segment went through. No filter changes how many bytes there are; what does not fill a record stays as it
/// is, at the end.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Filter {
    None,
    /// Byte 0 of every record of this size, then byte 1 of every record, ...
    Planes(u8),
    /// The same of the differences between each byte and its counterpart in the record before (0 for the first).
    Delta(u8),
    /// Field 0 of every record, then field 1, ...: the widths of the fields.
    Fields(&'static [u8]),
}
use Filter::*;

/// A filter's number in the file is its place here: only ever add to the end.
pub(super) const FILTERS: [Filter; 28] = [
    None, Planes(2), Planes(4), Planes(6), Planes(8), Planes(12), Planes(16), Planes(24), Planes(32), Planes(64),
    Delta(2), Delta(4), Delta(6), Delta(8), Delta(12), Delta(16), Delta(20), Delta(24), Delta(28), Delta(32), Delta(36), Delta(48), Delta(64),
    Fields(&[4, 4]), Fields(&[2, 6]), Fields(&[8, 8]), Fields(&[2, 6, 4, 4]), Fields(&[8, 4, 4]),
];

fn planes<const W: usize, const DELTA: bool>(src: &[u8], out: &mut [u8]) {
    let n = src.len() / W;
    let (body, rest) = src.split_at(n * W);
    let (rows, last) = out.split_at_mut(n * W);
    last.copy_from_slice(rest);
    if n == 0 {
        return;
    }
    let columns: [&[u8]; W] = std::array::from_fn(|k| &body[k * n..][..n]);
    let mut record = [0u8; W];
    for (i, row) in rows.as_chunks_mut::<W>().0.iter_mut().enumerate() {
        for k in 0..W {
            // SAFETY: `rows` is n records and every column n bytes, so i < n.
            let byte = unsafe { *columns[k].get_unchecked(i) };
            record[k] = if DELTA { record[k].wrapping_add(byte) } else { byte };
        }
        *row = record;
    }
}

fn fields(widths: &[u8], src: &[u8], out: &mut [u8]) {
    fn column<const W: usize>(src: &[u8], rows: &mut [u8], at: usize, record: usize) {
        for (row, field) in rows.chunks_exact_mut(record).zip(src.as_chunks::<W>().0) {
            row[at..at + W].copy_from_slice(field);
        }
    }
    let record = widths.iter().map(|&w| usize::from(w)).sum::<usize>();
    let n = src.len() / record;
    let (mut from, mut at) = (0, 0);
    for w in widths.iter().map(|&w| usize::from(w)) {
        let (src, rows) = (&src[from..from + n * w], &mut out[..n * record]);
        match w {
            2 => column::<2>(src, rows, at, record),
            4 => column::<4>(src, rows, at, record),
            6 => column::<6>(src, rows, at, record),
            _ => column::<8>(src, rows, at, record),
        }
        from += n * w;
        at += w;
    }
    out[from..].copy_from_slice(&src[from..]);
}

/// Undoes filter `number` on one segment; `out` is as long as `src`.
fn undo(number: u8, src: &[u8], out: &mut [u8]) -> Result<(), Error> {
    macro_rules! by {
        ($w:expr, $delta:literal, $($n:literal)*) => { match $w { $($n => planes::<$n, $delta>(src, out),)* _ => return bad("filter width") } };
    }
    match FILTERS.get(usize::from(number)) {
        Some(None) => out.copy_from_slice(src),
        Some(&Planes(w)) => by!(w, false, 2 4 6 8 12 16 24 32 64),
        Some(&Delta(w)) => by!(w, true, 2 4 6 8 12 16 20 24 28 32 36 48 64),
        Some(Fields(widths)) => fields(widths, src, out),
        Option::None => return bad(format!("unknown filter {number}")),
    }
    Ok(())
}

/// A frame on its own that gives `size` bytes: a dictionary as it is stored.
pub(super) fn frame(stored: &[u8], size: usize) -> Result<Vec<u8>, Error> {
    let mut out = vec![0; size];
    baremetal_zstd::decode(stored, &mut out, Option::None).map_err(|e| Error::Format(e.to_string()))?;
    Ok(out)
}

/// The decoded bytes of a row: `stored` as it is in the pack, `size` what it decodes to; `dictionary` gives the
/// dictionary of a number.
pub(super) fn decode(
    stored: &[u8], size: usize, dictionary: impl FnOnce(u32) -> Result<Arc<baremetal_zstd::Dictionary>, Error>,
) -> Result<Vec<u8>, Error> {
    let short = || Error::Format("a packed stream is cut short".into());
    let (&head, mut rest) = stored.split_first().ok_or_else(short)?;
    if head & !(FILTERED | WITH_DICTIONARY) != 0 {
        return bad(format!("a packed stream of an unknown kind ({head})"));
    }
    let mut with = Option::None;
    if head & WITH_DICTIONARY != 0 {
        let (number, tail) = rest.split_first_chunk::<4>().ok_or_else(short)?;
        with = Some(dictionary(u32::from_le_bytes(*number))?);
        rest = tail;
    }
    let mut filters: &[u8] = &[];
    if head & FILTERED != 0 {
        (filters, rest) = rest.split_at_checked(size.div_ceil(SEGMENT)).ok_or_else(short)?;
    }
    let mut out = Vec::new();
    out.try_reserve_exact(size).map_err(|_| Error::Format("no memory for a packed stream".into()))?;
    out.resize(size, 0);
    baremetal_zstd::decode(rest, &mut out, with.as_deref()).map_err(|e| Error::Format(e.to_string()))?;
    // In place, a segment at a time: no second buffer of the stream's size.
    let mut copy = Vec::new();
    for (segment, &number) in out.chunks_mut(SEGMENT).zip(filters) {
        if number != 0 {
            copy.clear();
            copy.extend_from_slice(segment);
            undo(number, &copy, segment)?;
        }
    }
    Ok(out)
}

/// Which pack and which row of its block table, and how long ago it was used: the last is the latest.
type Ready = Vec<((u64, u32), Arc<baremetal_zstd::Dictionary>)>;

/// Dictionaries ready for use, the one used longest ago dropped first.
pub(super) struct Dictionaries(Mutex<Ready>);

pub(super) static DICTIONARIES_KEPT: Dictionaries = Dictionaries(Mutex::new(Vec::new()));

impl Dictionaries {
    /// Dictionary `number` of pack `pack`, made by `read` if it is not kept. Two threads may both make it: that costs
    /// less than one waiting for the other's file.
    pub(super) fn get(
        &self, pack: u64, number: u32, read: impl FnOnce() -> Result<Vec<u8>, Error>,
    ) -> Result<Arc<baremetal_zstd::Dictionary>, Error> {
        let key = (pack, number);
        let find = |kept: &mut Ready| {
            let k = kept.iter().rposition(|(k, _)| *k == key)?;
            let hit = kept.remove(k);
            let ready = hit.1.clone();
            kept.push(hit);
            Some(ready)
        };
        let lock = || self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ready) = find(&mut lock()) {
            return Ok(ready);
        }
        let ready = Arc::new(baremetal_zstd::Dictionary::new(&read()?).map_err(|e| Error::Format(e.to_string()))?);
        let mut kept = lock();
        if find(&mut kept).is_none() {
            kept.push((key, ready.clone()));
        }
        let mut bytes: usize = kept.iter().map(|(_, d)| d.size()).sum();
        while bytes > DICTIONARIES && kept.len() > 1 {
            bytes -= kept.remove(0).1.size();
        }
        Ok(ready)
    }

    pub(super) fn forget(&self, pack: u64) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).retain(|((p, _), _)| *p != pack);
    }
}

#[cfg(test)]
#[path = "packed_tests.rs"]
mod tests;
