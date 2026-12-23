//! Decoding of Zstandard frames into memory of known size, with or without a dictionary: `zstd/zstddeclib.c`, the
//! decoder of zstd 1.5.7 as Meta combines it into one unit (BSD licence, `zstd/LICENSE`), and nothing of the compressor.

use std::ffi::c_void;
use std::ptr::NonNull;

unsafe extern "C" {
    fn ZSTD_createDCtx() -> *mut c_void;
    fn ZSTD_freeDCtx(context: *mut c_void) -> usize;
    fn ZSTD_createDDict(dictionary: *const u8, size: usize) -> *mut c_void;
    fn ZSTD_freeDDict(dictionary: *mut c_void) -> usize;
    fn ZSTD_sizeof_DDict(dictionary: *const c_void) -> usize;
    fn ZSTD_decompressDCtx(
        context: *mut c_void,
        out: *mut u8,
        room: usize,
        source: *const u8,
        size: usize,
    ) -> usize;
    fn ZSTD_decompress_usingDDict(
        context: *mut c_void,
        out: *mut u8,
        room: usize,
        source: *const u8,
        size: usize,
        dictionary: *const c_void,
    ) -> usize;
    fn ZSTD_isError(code: usize) -> u32;
}

/// Why a frame was refused: zstd's error number (`zstd/zstd_errors.h`), or the size it gave when that is not the one
/// asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Frame(usize),
    Size(usize),
    Memory,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Frame(code) => write!(f, "zstd: error {code}"),
            Error::Size(size) => write!(
                f,
                "zstd: the frame gives {size} bytes, another size was expected"
            ),
            Error::Memory => write!(f, "zstd: out of memory"),
        }
    }
}

impl std::error::Error for Error {}

/// A dictionary made ready for decoding; it keeps its own copy of the bytes.
pub struct Dictionary(NonNull<c_void>);

// SAFETY: after ZSTD_createDDict the object is only read, by any number of threads at once (zstd.h).
unsafe impl Send for Dictionary {}
// SAFETY: as above.
unsafe impl Sync for Dictionary {}

impl Dictionary {
    pub fn new(bytes: &[u8]) -> Result<Dictionary, Error> {
        // SAFETY: the pointer and length are one slice; zstd copies it.
        NonNull::new(unsafe { ZSTD_createDDict(bytes.as_ptr(), bytes.len()) })
            .map(Dictionary)
            .ok_or(Error::Memory)
    }

    /// Bytes of memory it takes.
    pub fn size(&self) -> usize {
        // SAFETY: a live dictionary.
        unsafe { ZSTD_sizeof_DDict(self.0.as_ptr()) }
    }
}

impl Drop for Dictionary {
    fn drop(&mut self) {
        // SAFETY: made by ZSTD_createDDict, freed once.
        unsafe { ZSTD_freeDDict(self.0.as_ptr()) };
    }
}

struct Context(NonNull<c_void>);

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: made by ZSTD_createDCtx, freed once.
        unsafe { ZSTD_freeDCtx(self.0.as_ptr()) };
    }
}

thread_local! {
    /// About 160 KB, kept by each thread that decodes.
    // SAFETY: no arguments; null when out of memory.
    static CONTEXT: Option<Context> = NonNull::new(unsafe { ZSTD_createDCtx() }).map(Context);
}

/// What the frame `source` decodes to, which must be `room` bytes. A frame's own checksum, if it has one, is checked.
pub fn decode(
    source: &[u8],
    room: usize,
    dictionary: Option<&Dictionary>,
) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    out.try_reserve_exact(room).map_err(|_| Error::Memory)?;
    CONTEXT.with(|context| {
        let context = context.as_ref().ok_or(Error::Memory)?.0.as_ptr();
        let size = source.len();
        // SAFETY: `source` is a live slice and `out` has room for `room` bytes, which zstd only writes; the context
        // is this thread's own, and the dictionary outlives the call.
        let done = unsafe {
            match dictionary {
                None => ZSTD_decompressDCtx(context, out.as_mut_ptr(), room, source.as_ptr(), size),
                Some(d) => ZSTD_decompress_usingDDict(
                    context,
                    out.as_mut_ptr(),
                    room,
                    source.as_ptr(),
                    size,
                    d.0.as_ptr(),
                ),
            }
        };
        // SAFETY: a plain function of a number.
        if unsafe { ZSTD_isError(done) } != 0 {
            Err(Error::Frame(done.wrapping_neg()))
        } else if done != room {
            Err(Error::Size(done))
        } else {
            // SAFETY: zstd wrote the first `done` == `room` bytes.
            unsafe { out.set_len(room) };
            Ok(out)
        }
    })
}
