//! The film file (`Documents/bootpack/films/films.bin`), as far as the proof of a set needs it: which bytes of which
//! archive it stands for, and that every sound clip and every picture in it is whole. Its form is that of
//! `tools/films/pack_films.py` and `modules/films/pack.rs` of the film player.
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// What `repack.py --films` keeps of a clip it cuts out of an archive.
const HEAD: u64 = 64 << 10;
const RECORD: usize = 128;
const NAME: usize = 64;

/// `[from, to)` of an archive, and the CRC-32 of its first page there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clip {
    pub from: u64,
    pub to: u64,
    pub first_page: u32,
}

/// By archive (lower case), in order.
#[derive(Debug, Default)]
pub struct Films(BTreeMap<String, Vec<Clip>>);

fn need(ok: bool, why: &str) -> Result<(), String> {
    if ok {
        Ok(())
    } else {
        Err(format!("the film file: {why}"))
    }
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("4 bytes"))
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().expect("8 bytes"))
}

fn part(f: &mut File, at: u64, n: u64, len: u64) -> Result<Vec<u8>, String> {
    need(
        at.checked_add(n).is_some_and(|end| end <= len),
        "a place outside it",
    )?;
    let mut out = vec![0; n as usize];
    f.seek(SeekFrom::Start(at))
        .and_then(|_| f.read_exact(&mut out))
        .map_err(|e| format!("the film file: {e}"))?;
    Ok(out)
}

impl Films {
    /// Reads the whole file and compares every checksum in it.
    pub fn open(path: &Path) -> Result<Films, String> {
        let mut f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let len = f.metadata().map_err(|e| e.to_string())?.len();
        let head = part(&mut f, 0, 64, len)?;
        need(
            &head[..8] == b"BMFILMS1" && u32_at(&head, 8) == 2,
            "of another form",
        )?;
        need(u64_at(&head, 40) == len, "not whole")?;
        let (clips, at, size) = (
            u32_at(&head, 12) as usize,
            u64_at(&head, 16),
            u64_at(&head, 24),
        );
        let names = u32_at(&head, 36) as usize * NAME;
        need(
            size == (names + clips * RECORD) as u64,
            "its header is damaged",
        )?;
        let index = part(&mut f, at, size, len)?;
        need(
            crc32fast::hash(&index) == u32_at(&head, 32),
            "its index is damaged",
        )?;
        let archives: Vec<String> = index[..names]
            .chunks_exact(NAME)
            .map(|n| {
                String::from_utf8_lossy(n)
                    .trim_end_matches('\0')
                    .to_ascii_lowercase()
            })
            .collect();
        let mut out = Films::default();
        for r in index[names..].chunks_exact(RECORD) {
            let sound = part(&mut f, u64_at(r, 32), u32_at(r, 40).into(), len)?;
            need(
                crc32fast::hash(&sound) == u32_at(r, 44),
                "a sound clip is damaged",
            )?;
            let matte = u32_at(r, 4) & 1 != 0;
            for (at, size, crc) in [(80, 96, 100), (88, 104, 108)]
                .into_iter()
                .take(1 + usize::from(matte))
            {
                let (at, size) = (u64_at(r, at), u32_at(r, size));
                let table = part(&mut f, at, size.into(), len)?;
                need(
                    crc32fast::hash(&table) == u32_at(r, crc) && table.len() > 4,
                    "a table of pictures is damaged",
                )?;
                let units = 4 + (u32_at(&table, 0) as usize).next_multiple_of(4);
                need(
                    table.len() == units + 8 * u32_at(r, 56) as usize,
                    "a table of pictures makes no sense",
                )?;
                let mut at = at + u64::from(size);
                for u in table[units..].chunks_exact(8) {
                    let n = u64::from(u32_at(u, 0) & !(1 << 31));
                    let picture = part(&mut f, at, n, len)?;
                    need(
                        crc32fast::hash(&picture) == u32_at(u, 4),
                        "a picture is damaged",
                    )?;
                    at += n;
                }
            }
            let clip = Clip {
                from: u64_at(r, 8),
                to: u64_at(r, 16),
                first_page: u32_at(r, 112),
            };
            let archive = archives
                .get(u32_at(r, 0) as usize)
                .ok_or("the film file: a clip of no archive")?;
            let own = out.0.entry(archive.clone()).or_default();
            need(
                clip.from < clip.to && own.last().is_none_or(|l| l.to <= clip.from),
                "its clips are out of order",
            )?;
            own.push(clip);
        }
        Ok(out)
    }

    /// The clips of an archive, compared with it: they are clips of this very game.
    pub fn of(&self, archive: &str, original: &mut File) -> Result<Vec<Clip>, String> {
        let clips = self
            .0
            .get(&archive.to_ascii_lowercase())
            .cloned()
            .unwrap_or_default();
        let len = original.metadata().map_err(|e| e.to_string())?.len();
        for c in &clips {
            let page = part(original, c.from, 4096.min(c.to - c.from), len)?;
            need(
                c.to <= len && crc32fast::hash(&page) == c.first_page,
                "it is of another original",
            )?;
        }
        Ok(clips)
    }
}

/// Whether `have` is what a cut leaves of `want`, `at` bytes into the clip: the clip's head, then zeros.
pub fn is_cut(at: u64, want: &[u8], have: &[u8]) -> bool {
    let head = HEAD.saturating_sub(at).min(want.len() as u64) as usize;
    want.len() == have.len() && want[..head] == have[..head] && have[head..].iter().all(|&b| b == 0)
}
