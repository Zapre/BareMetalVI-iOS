use super::*;
use zlib_rs::{InflateConfig, ReturnCode, decompress_slice};

/// A small generator, so that a failure can be repeated (xorshift64*).
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    /// Bytes as archives have them: noise, runs, small numbers and copies from near and far.
    fn data(&mut self, size: usize) -> Vec<u8> {
        let mut data = Vec::with_capacity(size + 300);
        while data.len() < size {
            let n = 1 + self.below(300);
            match self.below(5) {
                0 => data.extend((0..n).map(|_| self.next() as u8)),
                1 => data.extend(std::iter::repeat_n(self.next() as u8, n)),
                2 => data.extend((0..n).map(|_| self.below(6) as u8)),
                _ if data.is_empty() => {}
                _ => {
                    let back = 1 + self.below(data.len().min(if n & 1 == 0 { 20 } else { 32_768 }));
                    for _ in 0..n {
                        data.push(data[data.len() - back]);
                    }
                }
            }
        }
        data.truncate(size);
        data
    }
}

/// What zlib-rs, the decoder of the requests until now, makes of it.
fn before(source: &[u8], room: usize) -> Option<Vec<u8>> {
    let mut out = vec![0; room];
    let (done, status) = decompress_slice(&mut out, source, InflateConfig::default());
    let n = done.len();
    (status == ReturnCode::Ok).then(|| out[..n].to_vec())
}

fn now(source: &[u8], room: usize) -> Option<Vec<u8>> {
    let mut out = vec![0; room];
    let n = zlib(source, &mut out).ok()?;
    out.truncate(n);
    Some(out)
}

#[test]
fn whole_streams_give_their_data() {
    let mut r = Random(0x9E37_79B9_7F4A_7C15);
    for i in 0..400 {
        let size = if i % 4 == 0 { r.below(40) } else { r.below(200_000) };
        let data = r.data(size);
        let level = (i % 11) as u8;
        let stream = miniz_oxide::deflate::compress_to_vec_zlib(&data, level);
        assert!(now(&stream, size) == Some(data.clone()), "stream {i}, {size} bytes, level {level}");
        assert!(now(&stream, size + 77) == Some(data.clone()), "stream {i} with room to spare");
        let mut out = vec![0; size];
        assert_eq!(raw(&miniz_oxide::deflate::compress_to_vec(&data, level), &mut out), Ok(size));
        assert!(out == data, "raw stream {i}");
        if size > 0 {
            assert_eq!(zlib(&stream, &mut vec![0; size - 1]), Err(Error::Room), "stream {i} without the room");
        }
    }
}

/// Bytes past `out` belong to someone else: the title's buffers lie side by side.
#[test]
fn nothing_is_written_past_the_room() {
    let mut r = Random(77);
    for i in 0..200 {
        let size = 1 + r.below(5_000);
        let data = r.data(size);
        let stream = miniz_oxide::deflate::compress_to_vec_zlib(&data, 6);
        let mut block = vec![0xA5; size + 600];
        let room = if i % 3 == 0 { r.below(size) } else { size };
        let result = zlib(&stream, &mut block[300..300 + room]);
        assert_eq!(result.is_ok(), room == size);
        assert!(block[..300].iter().chain(&block[300 + room..]).all(|&b| b == 0xA5), "stream {i}, {room} of {size}");
    }
}

/// Damaged and cut streams: refused, or the right bytes all the same (a flipped bit in the header's level, or in a code
/// that is not used, changes nothing; zlib-rs refuses some of the latter).
#[test]
fn a_damaged_stream_never_gives_other_bytes() {
    let mut r = Random(4242);
    let (mut refused, mut taken) = (0, 0);
    for _ in 0..4_000 {
        let size = r.below(3_000);
        let data = r.data(size);
        let mut stream = miniz_oxide::deflate::compress_to_vec_zlib(&data, 1 + r.below(9) as u8);
        match r.below(3) {
            0 => stream.truncate(r.below(stream.len())),
            1 => {
                let at = r.below(stream.len());
                stream[at] ^= 1 << r.below(8);
            }
            _ => stream.extend((0..r.below(20)).map(|i| i as u8)),
        }
        match now(&stream, size) {
            Some(got) => {
                taken += 1;
                assert!(got == data || before(&stream, size) == Some(got), "other bytes are taken for good");
            }
            None => refused += 1,
        }
    }
    assert!(refused > 2_000 && taken > 1_000, "{refused} refused, {taken} taken");
}
