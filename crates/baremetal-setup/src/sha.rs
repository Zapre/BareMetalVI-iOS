//! SHA-256, with the processor's own instructions.
//!
//! The `sha2` crate uses them on x86 but not on arm64: there it wants its feature `asm`, a file of assembly
//! that a C compiler has to build, and the iOS build here has none. So the arm64 half is written out below,
//! about forty lines around the four instructions made for this. Before it is trusted it has to agree with
//! `sha2` on a sample, once in a run; if it did not, `sha2`'s plain code would do the work, only slower.

use sha2::digest::generic_array::GenericArray;

pub type Digest = [u8; 32];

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
pub struct Sha256 {
    state: [u32; 8],
    /// The bytes since the last whole block of 64.
    rest: [u8; 64],
    held: usize,
    bytes: u64,
}

impl Default for Sha256 {
    fn default() -> Sha256 {
        Sha256 {
            state: START,
            rest: [0; 64],
            held: 0,
            bytes: 0,
        }
    }
}

impl Sha256 {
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
            compress(&mut self.state, &self.rest);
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
        let mut out = [0; 32];
        for (to, word) in out.as_chunks_mut().0.iter_mut().zip(self.state) {
            *to = word.to_be_bytes();
        }
        out
    }
}

pub fn sha256(data: &[u8]) -> Digest {
    let mut hash = Sha256::default();
    hash.update(data);
    hash.finish()
}

pub fn hex(digest: &[u8]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn from_hex(text: &str) -> Option<Digest> {
    let mut out = [0; 32];
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

/// Takes whole blocks of 64 bytes into `state`.
fn compress(state: &mut [u32; 8], blocks: &[u8]) {
    #[cfg(target_arch = "aarch64")]
    if arm::agrees() {
        // SAFETY: `agrees` found that the processor has the instructions.
        unsafe { arm::compress(state, blocks) };
        return;
    }
    plain(state, blocks);
}

fn plain(state: &mut [u32; 8], blocks: &[u8]) {
    for block in blocks.as_chunks::<64>().0 {
        sha2::compress256(state, std::slice::from_ref(GenericArray::from_slice(block)));
    }
}

#[cfg(target_arch = "aarch64")]
pub(crate) mod arm {
    use core::arch::aarch64::*;
    use std::sync::OnceLock;

    /// Whether the instructions are there and give what the plain code gives.
    pub fn agrees() -> bool {
        static AGREES: OnceLock<bool> = OnceLock::new();
        *AGREES.get_or_init(|| {
            if !std::arch::is_aarch64_feature_detected!("sha2") {
                return false;
            }
            let sample: [u8; 192] = std::array::from_fn(|i| (i * 167 + 13) as u8);
            let (mut a, mut b) = (super::START, super::START);
            // SAFETY: the processor has the instructions, asked for just above.
            unsafe { compress(&mut a, &sample) };
            super::plain(&mut b, &sample);
            a == b
        })
    }

    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    /// Sixteen rounds, four at a time, then the words for the next sixteen; the last sixteen need none after them.
    ///
    /// # Safety
    /// The processor must have the SHA-256 instructions.
    #[target_feature(enable = "neon,sha2")]
    pub unsafe fn compress(state: &mut [u32; 8], blocks: &[u8]) {
        // SAFETY: every load and store is inside `state` (two times four words), a block of 64 bytes or `K`.
        unsafe {
            let mut abcd = vld1q_u32(state.as_ptr());
            let mut efgh = vld1q_u32(state.as_ptr().add(4));
            for block in blocks.as_chunks::<64>().0 {
                let before = (abcd, efgh);
                let load = |i| vreinterpretq_u32_u8(vrev32q_u8(vld1q_u8(block.as_ptr().add(i))));
                let (mut a, mut b, mut c, mut d) = (load(0), load(16), load(32), load(48));
                for (turn, k) in K.as_chunks::<16>().0.iter().enumerate() {
                    for (i, w) in [a, b, c, d].into_iter().enumerate() {
                        let words = vaddq_u32(w, vld1q_u32(k.as_ptr().add(4 * i)));
                        let was = abcd;
                        abcd = vsha256hq_u32(abcd, efgh, words);
                        efgh = vsha256h2q_u32(efgh, was, words);
                    }
                    if turn < 3 {
                        a = vsha256su1q_u32(vsha256su0q_u32(a, b), c, d);
                        b = vsha256su1q_u32(vsha256su0q_u32(b, c), d, a);
                        c = vsha256su1q_u32(vsha256su0q_u32(c, d), a, b);
                        d = vsha256su1q_u32(vsha256su0q_u32(d, a), b, c);
                    }
                }
                abcd = vaddq_u32(abcd, before.0);
                efgh = vaddq_u32(efgh, before.1);
            }
            vst1q_u32(state.as_mut_ptr(), abcd);
            vst1q_u32(state.as_mut_ptr().add(4), efgh);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_hashes() {
        for (text, hash) in [
            (
                "",
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                "abc",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                "abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
                "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            ),
        ] {
            assert_eq!(hex(&sha256(text.as_bytes())), hash);
            assert_eq!(from_hex(hash), Some(sha256(text.as_bytes())));
        }
        assert_eq!(from_hex(&"x".repeat(64)), None);
        assert_eq!(from_hex("ab"), None);
    }

    /// Every length up to three blocks, in one go and in odd pieces.
    #[test]
    fn the_same_as_sha2_whatever_the_pieces() {
        use sha2::Digest as _;
        let data: Vec<u8> = (0..200u32).map(|i| (i * 31 + 7) as u8).collect();
        for len in 0..data.len() {
            let whole: Digest = sha2::Sha256::digest(&data[..len]).into();
            assert_eq!(sha256(&data[..len]), whole, "{len}");
            let mut pieces = Sha256::default();
            for piece in data[..len].chunks(1 + len % 77) {
                pieces.update(piece);
            }
            assert_eq!(pieces.finish(), whole, "{len}");
        }
    }
}
