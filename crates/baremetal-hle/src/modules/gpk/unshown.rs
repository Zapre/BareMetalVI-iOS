//! Streams of texture levels the host never shows, answered without reading them (`BAREMETAL_PACK_UNSHOWN`).
//!
//! With `BAREMETAL_TEXTURE_DROP_TOP_MIP=2,retained` the host textures lack the finest one or two levels of large
//! textures, yet the title goes on asking for their streams: about a seventh of the bytes it unpacks
//! while the world loads. A
//! pack built for that setting answers them with next to nothing ([`super::levels_left_out`]). For the archives still in
//! their old form this list does the same: `gpk-unshown.bin` in the pack folder, made on the PC by
//! `tools/gpk-pack/unshown.py` from the packs that leave them out. A request for a stream of the list, with exactly its
//! offset and size, gets [`ANSWER`]: the title does not look at the bytes, it only waits for the request to be over.
//!
//! The file, numbers little-endian: `GPKU`, u32 1, u32 archives; for each archive u16 name length, its name (`/`
//! between folders, large and small letters alike), u64 size of the original, u32 streams, and for each of those,
//! in order, u32 offset / 256 and u32 stored size; at the end the CRC-32 of everything before.
use super::u32_at;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

const FILE: &str = "gpk-unshown.bin";
const ANSWER: [u8; 16] = [0; 16];

/// One archive's streams: offset / 256 above, stored size below, in order.
#[derive(Clone, Default)]
pub(super) struct Streams {
    original_size: u64,
    streams: Arc<Vec<u64>>,
}

impl Streams {
    /// The streams of an archive of this size; none if the list was made for another one.
    pub(super) fn of_size(self, original_size: u64) -> Streams {
        if self.original_size == original_size { self } else { Streams::default() }
    }

    pub(super) fn answer(&self, offset: u64, stored: u32) -> Option<Vec<u8>> {
        if self.streams.is_empty() || !offset.is_multiple_of(256) || offset >> 40 != 0 {
            return None;
        }
        self.streams.binary_search(&((offset >> 8) << 32 | u64::from(stored))).ok()?;
        say(stored);
        Some(ANSWER.to_vec())
    }
}

type List = HashMap<String, Streams>;

fn parse(file: &[u8]) -> Option<List> {
    let (body, crc) = file.split_at_checked(file.len().checked_sub(4)?)?;
    if !body.starts_with(b"GPKU\x01\0\0\0") || crc32fast::hash(body) != u32_at(crc, 0) {
        return None;
    }
    let mut at = 8usize;
    let mut take = |n: usize| {
        let part = body.get(at..at.checked_add(n)?)?;
        at += n;
        Some(part)
    };
    let mut list = List::new();
    for _ in 0..u32_at(take(4)?, 0) {
        let n = take(2)?;
        let name = std::str::from_utf8(take(usize::from(u16::from_le_bytes([n[0], n[1]])))?).ok()?.to_ascii_lowercase();
        let head = take(12)?;
        let (original_size, count) = (super::u64_at(head, 0), u32_at(head, 8) as usize);
        let rows = take(count.checked_mul(8)?)?;
        let streams: Vec<u64> = rows.chunks_exact(8).map(|r| u64::from(u32_at(r, 0)) << 32 | u64::from(u32_at(r, 4))).collect();
        if !streams.is_sorted() {
            return None;
        }
        list.insert(name, Streams { original_size, streams: Arc::new(streams) });
    }
    (at == body.len()).then_some(list)
}

fn load(dir: &std::path::Path, on: bool) -> List {
    if !on {
        return List::new();
    }
    let path = dir.join(FILE);
    let list = std::fs::read(&path).map_err(|e| e.to_string()).and_then(|f| parse(&f).ok_or_else(|| "not a list, or damaged".to_owned()));
    match list {
        Ok(list) => {
            tracing::info!(archives = list.len(), streams = count(&list), "gpk: streams of levels that are never shown are not read (BAREMETAL_PACK_UNSHOWN)");
            list
        }
        Err(error) => {
            tracing::warn!(path = %path.display(), error, "gpk: BAREMETAL_PACK_UNSHOWN: no list, every stream is read");
            List::new()
        }
    }
}

fn count(list: &List) -> u64 {
    list.values().map(|s| s.streams.len() as u64).sum()
}

/// The list of the pack folder, read once.
fn list(dir: &std::path::Path) -> &'static List {
    static LIST: OnceLock<List> = OnceLock::new();
    LIST.get_or_init(|| load(dir, baremetal_core::switches::PACK_UNSHOWN.on()))
}

/// `archive`'s streams, by its path below the pack folder without `.gpk`.
pub(super) fn of(dir: &std::path::Path, archive: &str) -> Streams {
    list(dir).get(&archive.to_ascii_lowercase()).cloned().unwrap_or_default()
}

/// How many streams will be answered so. If any, the host must never show those levels.
pub(super) fn total(dir: &std::path::Path) -> u64 {
    count(list(dir))
}

/// Says how much was not read, at the 1st, 2nd, 4th, ... stream.
fn say(stored: u32) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static STREAMS: AtomicU64 = AtomicU64::new(0);
    static BYTES: AtomicU64 = AtomicU64::new(0);
    let streams = STREAMS.fetch_add(1, Relaxed) + 1;
    let bytes = BYTES.fetch_add(u64::from(stored), Relaxed) + u64::from(stored);
    if streams.is_power_of_two() {
        tracing::info!(streams, stored_bytes = bytes, "gpk: streams of levels that are never shown, not read so far");
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A list file of these archives: name, size of the original, streams as (offset, stored size).
    fn file(archives: &[(&str, u64, &[(u64, u32)])]) -> Vec<u8> {
        let mut f = b"GPKU\x01\0\0\0".to_vec();
        f.extend((archives.len() as u32).to_le_bytes());
        for (name, size, streams) in archives {
            f.extend((name.len() as u16).to_le_bytes());
            f.extend(name.as_bytes());
            f.extend(size.to_le_bytes());
            f.extend((streams.len() as u32).to_le_bytes());
            for (offset, stored) in *streams {
                f.extend(((offset >> 8) as u32).to_le_bytes());
                f.extend(stored.to_le_bytes());
            }
        }
        f.extend(crc32fast::hash(&f).to_le_bytes());
        f
    }

    pub(in super::super) fn streams(original_size: u64, streams: &[(u64, u32)]) -> Streams {
        parse(&file(&[("a", original_size, streams)])).unwrap().remove("a").unwrap().of_size(original_size)
    }

    #[test]
    fn a_stream_is_known_by_its_exact_place_and_size() {
        let last = 0xFF_FFFF_FF00;
        let list = parse(&file(&[("Data/a.ttpf", 9_000, &[(256, 77), (512, 5), (last, 9)]), ("b.ttpf", 1, &[])])).unwrap();
        assert_eq!(count(&list), 3);
        let a = list["data/a.ttpf"].clone().of_size(9_000);
        for (offset, stored) in [(256, 77), (512, 5), (last, 9)] {
            assert_eq!(a.answer(offset, stored), Some(ANSWER.to_vec()), "{offset}");
        }
        for (offset, stored) in [(256, 76), (512, 77), (0, 77), (257, 77), (last + 1, 9), (last + (1 << 40), 9), (last + 256, 9)] {
            assert_eq!(a.answer(offset, stored), None, "{offset} {stored}");
        }
        assert_eq!(list["data/a.ttpf"].clone().of_size(9_001).answer(256, 77), None, "made for another version of the archive");
        assert_eq!(list["b.ttpf"].answer(0, 0), None);
    }

    #[test]
    fn a_damaged_list_is_not_used() {
        let whole = file(&[("a.ttpf", 9_000, &[(256, 77), (512, 5)])]);
        for at in 0..whole.len() {
            let mut f = whole.clone();
            f[at] ^= 4;
            assert!(parse(&f).is_none(), "byte {at}");
            assert!(parse(&whole[..at]).is_none(), "cut at {at}");
        }
        assert!(parse(&file(&[("a.ttpf", 9_000, &[(512, 5), (256, 77)])])).is_none(), "not in order");
        let dir = std::env::temp_dir().join(format!("gpk-unshown-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(count(&load(&dir, true)), 0);
        std::fs::write(dir.join(FILE), &whole).unwrap();
        assert_eq!((count(&load(&dir, true)), count(&load(&dir, false))), (2, 0));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
