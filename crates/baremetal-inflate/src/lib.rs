//! Decoding of zlib and raw deflate streams that lie whole in memory: the decompressor of libdeflate 1.27 (Eric
//! Biggers, MIT licence, `libdeflate/LICENSE`), and nothing of the compressor. With the whole stream and all the room
//! at hand it needs about half the time of a decoder that may be fed in pieces.

use std::ffi::c_void;
use std::ptr::NonNull;

unsafe extern "C" {
    fn libdeflate_alloc_decompressor() -> *mut c_void;
    fn libdeflate_free_decompressor(d: *mut c_void);
    fn libdeflate_zlib_decompress_ex(d: *mut c_void, source: *const u8, size: usize, out: *mut u8, room: usize, read: *mut usize, written: *mut usize) -> i32;
    fn libdeflate_deflate_decompress_ex(d: *mut c_void, source: *const u8, size: usize, out: *mut u8, room: usize, read: *mut usize, written: *mut usize) -> i32;
}

/// Why a stream was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Not a stream of this kind, cut short, damaged, or (zlib) its Adler-32 is another.
    Data,
    /// It holds more than there is room for.
    Room,
    Memory,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Error::Data => "deflate: not a whole, undamaged stream",
            Error::Room => "deflate: the stream holds more than was expected",
            Error::Memory => "deflate: out of memory",
        })
    }
}

impl std::error::Error for Error {}

/// The decoder's tables, about 12 KB: one for each thread, used again for every stream.
struct Decoder(NonNull<c_void>);

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: made by libdeflate_alloc_decompressor, freed once.
        unsafe { libdeflate_free_decompressor(self.0.as_ptr()) }
    }
}

type Decode = unsafe extern "C" fn(*mut c_void, *const u8, usize, *mut u8, usize, *mut usize, *mut usize) -> i32;

fn decode(with: Decode, source: &[u8], out: &mut [u8]) -> Result<usize, Error> {
    thread_local!(static DECODER: Option<Decoder> = {
        // SAFETY: takes nothing; null when there is no memory.
        NonNull::new(unsafe { libdeflate_alloc_decompressor() }).map(Decoder)
    });
    DECODER.with(|d| {
        let d = d.as_ref().ok_or(Error::Memory)?;
        let (mut read, mut written) = (0, 0);
        // SAFETY: a live decoder only this thread uses, `source` readable, `out` writable, the two apart.
        match unsafe { with(d.0.as_ptr(), source.as_ptr(), source.len(), out.as_mut_ptr(), out.len(), &mut read, &mut written) } {
            0 => Ok(written),
            3 => Err(Error::Room),
            _ => Err(Error::Data),
        }
    })
}

/// The zlib stream (RFC 1950) at the start of `source` into `out`: the bytes written, which may be fewer than `out`
/// holds. Its Adler-32 is checked. After an error the contents of `out` are undefined.
pub fn zlib(source: &[u8], out: &mut [u8]) -> Result<usize, Error> {
    decode(libdeflate_zlib_decompress_ex, source, out)
}

/// As [`zlib`], for a raw deflate stream (RFC 1951), which has no checksum.
pub fn raw(source: &[u8], out: &mut [u8]) -> Result<usize, Error> {
    decode(libdeflate_deflate_decompress_ex, source, out)
}

#[cfg(test)]
mod tests;
