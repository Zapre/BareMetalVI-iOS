//! SHA-256 that can be put aside and taken up again.
//!
//! The list wants the hash of every file as a whole, and the largest file has 54 GB. A copy that was stopped in
//! the middle of it would have to read all of the beginning once more, only for this one number. So what the hash
//! has come to is written down with every finished part ([`crate::notes`]), and the next start goes on from it.

use sha2::digest::generic_array::{GenericArray, typenum::U64};

pub use baremetal_setup::Digest;

const START: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

/// A hash in the making.
#[derive(Clone)]
pub struct Sha {
    state: [u32; 8],
    /// The bytes since the last whole block.
    rest: [u8; 64],
    held: usize,
    bytes: u64,
}

impl Default for Sha {
    fn default() -> Sha {
        Sha {
            state: START,
            rest: [0; 64],
            held: 0,
            bytes: 0,
        }
    }
}

impl Sha {
    /// Takes up what [`Sha::state`] gave after `bytes` bytes.
    pub fn resume(state: &Digest, bytes: u64) -> Sha {
        let mut sha = Sha {
            bytes,
            ..Sha::default()
        };
        for (word, four) in sha.state.iter_mut().zip(state.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*four);
        }
        sha
    }

    /// What it has come to. Only at the end of a block of 64 bytes: there is nothing else to remember then.
    pub fn state(&self) -> Option<Digest> {
        (self.held == 0).then(|| words(&self.state))
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.bytes += data.len() as u64;
        if self.held > 0 {
            let take = data.len().min(64 - self.held);
            self.rest[self.held..self.held + take].copy_from_slice(&data[..take]);
            self.held += take;
            data = &data[take..];
            if self.held < 64 {
                return;
            }
            let rest = self.rest;
            compress(&mut self.state, &rest);
        }
        let (blocks, rest) = data.split_at(data.len() & !63);
        compress(&mut self.state, blocks);
        self.rest[..rest.len()].copy_from_slice(rest);
        self.held = rest.len();
    }

    pub fn finish(mut self) -> Digest {
        let mut tail = [0u8; 128];
        tail[..self.held].copy_from_slice(&self.rest[..self.held]);
        tail[self.held] = 0x80;
        let len = if self.held < 56 { 64 } else { 128 };
        tail[len - 8..len].copy_from_slice(&(self.bytes * 8).to_be_bytes());
        compress(&mut self.state, &tail[..len]);
        words(&self.state)
    }
}

pub fn sha256(data: &[u8]) -> Digest {
    let mut sha = Sha::default();
    sha.update(data);
    sha.finish()
}

/// 64 letters and digits as the hash they stand for.
pub fn from_hex(text: &str) -> Option<Digest> {
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

fn words(state: &[u32; 8]) -> Digest {
    let mut out = [0; 32];
    for (to, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *to = word.to_be_bytes();
    }
    out
}

/// Takes whole blocks of 64 bytes into `state`. The crate uses the processor's own instructions for it.
fn compress(state: &mut [u32; 8], blocks: &[u8]) {
    let (blocks, rest) = blocks.as_chunks::<64>();
    debug_assert!(rest.is_empty());
    // SAFETY: `GenericArray<u8, U64>` is 64 bytes and nothing else, exactly as `[u8; 64]` is, and the slice is
    // as long as the one it is made of.
    let blocks: &[GenericArray<u8, U64>] =
        unsafe { std::slice::from_raw_parts(blocks.as_ptr().cast(), blocks.len()) };
    sha2::compress256(state, blocks);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_as_the_other_crate_does() {
        let data: Vec<u8> = (0..100_003u32).map(|i| (i * 7 + i / 251) as u8).collect();
        for len in [0, 1, 55, 56, 63, 64, 65, 127, 128, 1000, 100_003] {
            assert_eq!(
                sha256(&data[..len]),
                baremetal_setup::sha256(&data[..len]),
                "{len}"
            );
            // In pieces that do not fit the blocks.
            let mut sha = Sha::default();
            data[..len].chunks(37).for_each(|piece| sha.update(piece));
            assert_eq!(sha.finish(), sha256(&data[..len]), "{len} in pieces");
        }
    }

    #[test]
    fn goes_on_where_it_was_put_aside() {
        let data: Vec<u8> = (0..10_000u32).map(|i| (i * 13) as u8).collect();
        let mut sha = Sha::default();
        sha.update(&data[..6400]);
        let state = sha.state().expect("6,400 bytes are 100 blocks");
        let mut again = Sha::resume(&state, 6400);
        again.update(&data[6400..]);
        assert_eq!(again.finish(), sha256(&data));
        sha.update(&data[6400..6401]);
        assert_eq!(sha.state(), None, "in the middle of a block");
    }

    #[test]
    fn reads_only_whole_hashes() {
        let digest = sha256(b"x");
        assert_eq!(from_hex(&baremetal_setup::hex(&digest)), Some(digest));
        for wrong in ["", "00", &"g".repeat(64), &"0".repeat(65), &"é".repeat(32)] {
            assert_eq!(from_hex(wrong), None, "{wrong}");
        }
    }
}
