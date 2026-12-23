//! Optional, immutable decoded views for whole zlib requests in sparse rows.
//! The little-endian .views.done directory binds a sparse .views GPK2 to one
//! primary index. CRCs detect mistakes and corruption. The local supplier must
//! establish provenance and the correct decoded checksums independently.
//! No raw range, partial result or network request is exposed by this path.
use super::*;
use std::fs::File;

const ROW: usize = 20;
const HEADER: usize = 36;
const MAX_DIRECTORY: u64 = 1 << 20;
const MAX_UNIT: u32 = 16 << 20;

pub(super) struct Directory {
    data: Vec<u8>,
    pack: OnceLock<Option<Box<Pack<File>>>>,
}

/// A view's pack, the stream's row in it, and the checksum of what it decodes to.
type Place<'a> = (&'a Pack<File>, Entry, u32);

impl Directory {
    fn open<S: Source>(primary: &Pack<S>, more: &More) -> Result<Option<Self>, Error> {
        let file = match File::open(more.path.with_extension("views.done")) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        let len = file.size()?;
        if !(60..=MAX_DIRECTORY).contains(&len) {
            return bad("invalid views directory size");
        }
        let mut data = vec![0; len as usize];
        file.read_at(0, &mut data)?;
        let tail = data.len() - 4;
        if &data[..8] != b"GPKVIEW1"
            || u64_at(&data, 8) != primary.original_size
            || u32_at(&data, 24) != crc32(more.archive.as_bytes())
            || u64::from(u32_at(&data, 32)) * ROW as u64 + HEADER as u64 + 4 != len
            || u32_at(&data, tail) != crc32(&data[..tail])
        {
            return bad("invalid or unrelated views directory");
        }
        data.truncate(tail);
        let mut end = 0;
        for r in data[HEADER..].chunks_exact(ROW) {
            let (offset, source, decoded) = (u64_at(r, 0), u32_at(r, 8), u32_at(r, 12));
            if offset < end || source == 0 || !(1..=MAX_UNIT).contains(&decoded) {
                return bad("invalid or overlapping views");
            }
            end = offset
                .checked_add(u64::from(source))
                .filter(|&n| n <= primary.original_size)
                .ok_or_else(|| Error::Format("view past end".into()))?;
        }
        Ok(Some(Self {
            data,
            pack: OnceLock::new(),
        }))
    }

    /// The checksum of the decoded stream; of any size if no `capacity` is asked for.
    fn checksum(&self, offset: u64, source: u32, capacity: Option<usize>) -> Option<u32> {
        let (rows, _) = self.data[HEADER..].as_chunks::<ROW>();
        let i = rows.binary_search_by_key(&offset, |r| u64_at(r, 0)).ok()?;
        let r = &rows[i];
        (u32_at(r, 8) == source && capacity.is_none_or(|n| u32_at(r, 12) as usize == n)).then(|| u32_at(r, 16))
    }

    fn open_pack<S: Source>(&self, primary: &Pack<S>, more: &More) -> Result<Pack<File>, Error> {
        // Hash only the header and entry table, bounded scratch even for a large primary.
        let mut hash = crc32fast::Hasher::new();
        hash.update(&primary.read(0, 48)?);
        let mut at = primary.table_at;
        let mut left = primary.count * 32;
        let mut buf = vec![0; left.min(65536)];
        while left != 0 {
            let n = buf.len().min(left);
            primary.src.read_at(at, &mut buf[..n])?;
            hash.update(&buf[..n]);
            at += n as u64;
            left -= n;
        }
        if hash.finalize() != u32_at(&self.data, 28) {
            return bad("views for a different primary index");
        }
        let file = File::open(more.path.with_extension("views"))?;
        uncache(&file);
        let mut h = [0; 48];
        file.read_at(0, &mut h)?;
        if u32_at(&h, 4) != 2 {
            return bad("a views pack is version 2");
        }
        let (n, nb) = (u64::from(u32_at(&h, 16)), u64::from(u32_at(&h, 20)));
        let (et, bt) = (u64_at(&h, 24), u64_at(&h, 32));
        let len = u64_at(&self.data, 16);
        // Sparse companions have no textures or unrelated tables. Cap index memory
        // before Pack::open reserves the block directory. No overlays on this pack.
        if file.size()? != len
            || u64_at(&h, 8) != u64_at(&self.data, 8)
            || !(1..=1 << 20).contains(&n)
            || nb > 65536
            || et < 48
            || et.checked_add(n * 32) != Some(bt)
            || bt.checked_add(nb * 16) != Some(len)
            || u64_at(&h, 40) != 0
        {
            return bad("invalid views pack geometry");
        }
        let p = Pack::open(file)?;
        let Some(last) = p.row(p.count - 1)? else {
            return bad("empty views pack");
        };
        if last.orig.checked_add(u64::from(last.osz)) != Some(p.original_size) {
            return bad("views pack does not tile its declared length");
        }
        Ok(p)
    }

    pub(super) fn index_bytes(&self) -> usize {
        self.data.capacity()
            + self
                .pack
                .get()
                .and_then(Option::as_ref)
                .map_or(0, |p| p.index_bytes())
    }
}

impl<S: Source> Pack<S> {
    pub(super) fn local_view(
        &self,
        row: Entry,
        offset: u64,
        source: u32,
        capacity: usize,
    ) -> Result<Option<Decoded>, Error> {
        let Some((pack, e, check)) = self.view_place(row, offset, source, Some(capacity))? else {
            return Ok(None);
        };
        let Some(bytes) = pack.decode_entry(e)? else {
            return Ok(None);
        };
        if bytes.len() != capacity || crc32(&bytes) != check {
            return bad("local view decoded checksum mismatch");
        }
        Ok(Some(bytes))
    }

    /// Whether a view answers a zlib request for just this stream of the absent `row`.
    pub(super) fn has_view(&self, row: Entry, offset: u64, source: u32) -> bool {
        matches!(self.view_place(row, offset, source, None), Ok(Some(_)))
    }

    /// The view of a stream, not decoded yet, with the checksum of what it decodes to.
    fn view_place(
        &self,
        row: Entry,
        offset: u64,
        source: u32,
        capacity: Option<usize>,
    ) -> Result<Option<Place<'_>>, Error> {
        let Some(m) = self.more.as_ref().filter(|m| m.local_only) else {
            return Ok(None);
        };
        let Some(end) = offset.checked_add(u64::from(source)) else {
            return Ok(None);
        };
        if source == 0 || offset < row.orig || end > row.orig + u64::from(row.osz) {
            return Ok(None);
        }
        let Some(dir) = m.views.get_or_init(|| match Directory::open(self, m) {
            Ok(d) => d.map(Box::new),
            Err(error) => {
                tracing::warn!(archive = %m.archive, %error, "gpk: ignoring invalid local views directory");
                None
            }
        }) else { return Ok(None) };
        let Some(check) = dir.checksum(offset, source, capacity) else {
            return Ok(None);
        };
        {
            let mut st = m.state.lock().unwrap_or_else(|e| e.into_inner());
            m.load(&mut st, self.original_size);
            let k = st
                .pieces
                .partition_point(|p| p.offset + u64::from(p.len) <= offset);
            if st.uncertain || st.pieces.get(k).is_some_and(|p| p.offset < end) {
                return Ok(None);
            }
        }
        let Some(pack) = dir.pack.get_or_init(|| match dir.open_pack(self, m) {
            Ok(p) => Some(Box::new(p)),
            Err(error) => {
                tracing::warn!(archive = %m.archive, %error, "gpk: ignoring invalid local views pack");
                None
            }
        }) else { return Ok(None) };
        let Some((_, e)) = pack.find(offset)? else {
            return Ok(None);
        };
        if e.flags != 0 || e.osz != source || capacity.is_some_and(|n| e.dsz as usize != n) {
            return Ok(None);
        }
        let (at, len) = match e.codec {
            XZ => (e.at, e.len),
            BLOCK if e.at < pack.blocks.len() as u64 => {
                let (at, len, dsz) = pack.blocks[e.at as usize];
                if dsz > MAX_UNIT || e.len.checked_add(e.dsz).is_none_or(|n| n > dsz) {
                    return bad("invalid local view block");
                }
                (at, len)
            }
            _ => return Ok(None),
        };
        if at < 48
            || !(1..=MAX_UNIT).contains(&len)
            || at
                .checked_add(u64::from(len))
                .is_none_or(|end| end > pack.table_at)
        {
            return bad("invalid local view extent");
        }
        Ok(Some((pack, e, check)))
    }
}
