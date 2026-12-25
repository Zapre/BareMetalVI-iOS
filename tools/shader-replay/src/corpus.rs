//! Finding a container in a shader corpus dump by its short hash (or a prefix of it).
//!
//! The dump: an 8-byte tag, then `[u32 LE length][container bytes]` again and again (the format
//! `crates/baremetal-metal/examples/translation_map.rs` reads). The short hash is the phone's:
//! `blake3(container)` in hex, its first 16 digits (`baremetal-gpu`'s `prewarm::keep` names kept
//! containers so and `prewarm::read_kept` checks it; the log's `first bind ... hash=` is the same).

use std::path::Path;

pub fn default_corpus() -> std::path::PathBuf {
    crate::work_dir().join("created-shaders.bin")
}

pub fn short_hash(container: &[u8]) -> String {
    blake3::hash(container).to_hex()[..16].to_string()
}

/// Every container of the dump whose short hash starts with `prefix`, as (short hash, bytes),
/// once each, plus the number of containers read.
pub fn find(corpus: &Path, prefix: &str) -> Result<(Vec<(String, Vec<u8>)>, usize), String> {
    let prefix = prefix.to_ascii_lowercase();
    let bytes = std::fs::read(corpus).map_err(|e| format!("{}: {e}", corpus.display()))?;
    let mut found: Vec<(String, Vec<u8>)> = Vec::new();
    let (mut at, mut count) = (8usize, 0usize);
    while let Some(len) = bytes
        .get(at..at + 4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize)
    {
        at += 4;
        let Some(c) = bytes.get(at..at + len) else {
            break;
        };
        at += len;
        count += 1;
        let h = short_hash(c);
        if h.starts_with(&prefix) && !found.iter().any(|(f, _)| *f == h) {
            found.push((h, c.to_vec()));
        }
    }
    Ok((found, count))
}

/// The one container named by `hash` (16 hex digits, or a prefix that names one): from a file
/// that is the container itself, else from the corpus.
pub fn load(corpus: &Path, hash_or_file: &str) -> Result<(String, Vec<u8>), String> {
    let p = Path::new(hash_or_file);
    if p.is_file() {
        let c = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
        return Ok((short_hash(&c), c));
    }
    let (mut found, count) = find(corpus, hash_or_file)?;
    match found.len() {
        1 => Ok(found.pop().unwrap()),
        0 => Err(format!(
            "no container of {count} has a short hash starting {hash_or_file}"
        )),
        n => Err(format!(
            "{n} containers start {hash_or_file}: {}",
            found
                .iter()
                .map(|(h, _)| h.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}
