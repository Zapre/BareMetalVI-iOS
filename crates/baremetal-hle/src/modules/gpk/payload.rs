//! A stored payload's own form, told by its first bytes, and the two C libraries behind it
//! (`third_party/`, both compiled by `build_c.rs`):
//!
//! - **xz** (`FD 37 7A 58 5A 00`): what every pack before 23 December holds; [`super::xz`].
//! - **zstd** (`28 B5 2F FD`): about a tenth of the work of xz to unpack, about a fifth larger. For what every
//!   run asks for.
//! - **zstd with a dictionary** (`GPKD`, the dictionary's row in the block table, then a zstd frame): small streams
//!   that lie together share one dictionary, so each still unpacks alone. The dictionary is itself a block (xz or
//!   zstd, never one with a dictionary), kept with the other decoded blocks.
//!
//! The same three forms serve wherever a pack holds an xz payload: XZ rows, blocks and half copies. A CHUNKED
//! entry names its method per chunk, 3 being zstd. So packs of both kinds lie side by side, and one pack may mix them.
//!
//! [`deflate`] is the other direction: libdeflate level 12 with a zlib head, which is how the title's archives were
//! written, so it gives back a stream's original bytes for a plain read of them.
use super::{Error, xz};
use std::ffi::{c_int, c_void};

unsafe extern "C" {
    fn ZSTD_createDCtx() -> *mut c_void;
    fn ZSTD_freeDCtx(context: *mut c_void) -> usize;
    fn ZSTD_decompress_usingDict(
        context: *mut c_void, dst: *mut c_void, capacity: usize, src: *const c_void, size: usize,
        dict: *const c_void, dict_size: usize,
    ) -> usize;
    fn ZSTD_isError(code: usize) -> u32;
    fn libdeflate_alloc_compressor(level: c_int) -> *mut c_void;
    fn libdeflate_free_compressor(compressor: *mut c_void);
    fn libdeflate_deflate_compress_bound(compressor: *mut c_void, size: usize) -> usize;
    fn libdeflate_deflate_compress(compressor: *mut c_void, src: *const c_void, size: usize, dst: *mut c_void, capacity: usize) -> usize;
}

pub const ZSTD: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];
/// `GPKD`, u32 block row, zstd frame.
pub const WITH_DICT: [u8; 4] = *b"GPKD";

/// The block table row whose decoded bytes are this payload's dictionary.
pub fn dictionary_of(src: &[u8]) -> Option<u32> {
    let head = src.get(..8)?;
    (head[..4] == WITH_DICT).then(|| u32::from_le_bytes([head[4], head[5], head[6], head[7]]))
}

/// A payload of exactly `size` decoded bytes. `dict`: what [`dictionary_of`] names.
pub fn unpack(src: &[u8], size: usize, dict: Option<&[u8]>) -> Result<Vec<u8>, Error> {
    if src.starts_with(&ZSTD) {
        zstd(src, size, &[])
    } else if src.starts_with(&WITH_DICT) {
        let Some(dict) = dict else { return Err(Error::Format("a dictionary may not need another".into())) };
        zstd(src.get(8..).unwrap_or_default(), size, dict)
    } else {
        Ok(xz::decode_bounded(src, size)?)
    }
}

/// One thread's zstd state (about 160 KB, made at its first zstd payload).
struct Context(*mut c_void);
impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: made by ZSTD_createDCtx and freed once.
        unsafe { ZSTD_freeDCtx(self.0) };
    }
}

pub fn zstd(src: &[u8], size: usize, dict: &[u8]) -> Result<Vec<u8>, Error> {
    // SAFETY: no arguments; null is checked below.
    thread_local!(static CONTEXT: Context = Context(unsafe { ZSTD_createDCtx() }));
    let mut out: Vec<u8> = Vec::new();
    out.try_reserve_exact(size).map_err(|_| Error::Format("no memory for a zstd payload".into()))?;
    let n = CONTEXT.with(|c| {
        if c.0.is_null() {
            return usize::MAX;
        }
        // SAFETY: the context is this thread's; `out` has room for `size` bytes, and zstd writes no more than that.
        unsafe {
            ZSTD_decompress_usingDict(c.0, out.as_mut_ptr().cast(), size, src.as_ptr().cast(), src.len(), dict.as_ptr().cast(), dict.len())
        }
    });
    // SAFETY: a pure function of its argument.
    if unsafe { ZSTD_isError(n) } != 0 || n != size {
        return Err(Error::Format("zstd: damaged payload or another size".into()));
    }
    // SAFETY: zstd wrote the first `n == size` bytes.
    unsafe { out.set_len(n) };
    Ok(out)
}

/// The title's zlib stream of `data`: libdeflate level 12 behind the zlib head for "best compression".
/// The compressor (about 9 MB) lives for the call: such reads are rare, a few hundred in a run.
pub fn deflate(data: &[u8]) -> Option<Vec<u8>> {
    struct Compressor(*mut c_void);
    impl Drop for Compressor {
        fn drop(&mut self) {
            // SAFETY: made by libdeflate_alloc_compressor and freed once; null is allowed.
            unsafe { libdeflate_free_compressor(self.0) };
        }
    }
    // SAFETY: a plain level; null is checked.
    let c = Compressor(unsafe { libdeflate_alloc_compressor(12) });
    if c.0.is_null() {
        return None;
    }
    // SAFETY: `c` is a compressor.
    let bound = unsafe { libdeflate_deflate_compress_bound(c.0, data.len()) };
    let mut out = vec![0u8; bound + 6];
    out[..2].copy_from_slice(&[0x78, 0xDA]);
    // SAFETY: both buffers are given with their lengths.
    let n = unsafe { libdeflate_deflate_compress(c.0, data.as_ptr().cast(), data.len(), out[2..].as_mut_ptr().cast(), bound) };
    if n == 0 {
        return None;
    }
    out.truncate(2 + n);
    out.extend_from_slice(&zlib_rs::adler32::adler32(1, data).to_be_bytes());
    Some(out)
}
