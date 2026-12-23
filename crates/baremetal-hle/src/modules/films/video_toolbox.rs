//! AV1 pictures from the phone's video hardware.
//!
//! The four system libraries are opened by name when the first film is wanted, so the app is linked without them. The
//! decoder is asked for in hardware or not at all: in software the system has none for this format on a phone, and the
//! title's own library is the better fallback.

use super::pack::Stream;
use super::picture::Raw;
use super::player::{Decoder, Make, Picture};
use std::collections::VecDeque;
use std::ffi::{CStr, c_void};
use std::sync::{Arc, Mutex};

type Ref = *mut c_void;

const AV1: u32 = u32::from_be_bytes(*b"av01");
/// 10 bits in the upper ones of 16, luma and pairs of chroma: the limited range (colour) and the full one (mattes).
const LIMITED: u32 = u32::from_be_bytes(*b"x420");
const FULL: u32 = u32::from_be_bytes(*b"xf20");
const READ_ONLY: u64 = 1;
/// `kCFNumberSInt32Type`
const INT: isize = 3;
/// `kCMTimeFlags_Valid`
const VALID: u32 = 1;

#[repr(C)]
#[derive(Clone, Copy)]
struct Time {
    value: i64,
    scale: i32,
    flags: u32,
    epoch: i64,
}

#[repr(C)]
struct Timing {
    duration: Time,
    shown: Time,
    decoded: Time,
}

#[repr(C)]
struct Callback {
    call: unsafe extern "C" fn(Ref, Ref, i32, u32, Ref, Time, Time),
    context: Ref,
}

macro_rules! library {
    ($($field:ident: $lib:ident $name:literal $type:ty,)*) => {
        /// The functions (and constants, whose places these are) used here.
        struct Api { $($field: $type,)* }

        impl Api {
            fn load() -> Result<Api, String> {
                let libs = Libs::open()?;
                Ok(Api { $($field: {
                    let at = symbol(libs.$lib, $name)?;
                    // SAFETY: the system's function of this name has this type; a constant's place is a pointer.
                    unsafe { std::mem::transmute::<Ref, $type>(at) }
                },)* })
            }
        }
    };
}

struct Libs {
    cf: Ref,
    cm: Ref,
    cv: Ref,
    vt: Ref,
}

impl Libs {
    fn open() -> Result<Libs, String> {
        let open = |name: &str| {
            let path = format!("/System/Library/Frameworks/{name}.framework/{name}\0");
            let path = CStr::from_bytes_with_nul(path.as_bytes()).map_err(|e| e.to_string())?;
            // SAFETY: a system library, which stays open.
            let lib = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW) };
            if lib.is_null() { Err(format!("{name} does not open")) } else { Ok(lib) }
        };
        Ok(Libs {
            cf: open("CoreFoundation")?,
            cm: open("CoreMedia")?,
            cv: open("CoreVideo")?,
            vt: open("VideoToolbox")?,
        })
    }
}

fn symbol(lib: Ref, name: &CStr) -> Result<Ref, String> {
    // SAFETY: a library that is open.
    let at = unsafe { libc::dlsym(lib, name.as_ptr()) };
    if at.is_null() { Err(format!("the system has no {}", name.to_string_lossy())) } else { Ok(at) }
}

library! {
    release: cf c"CFRelease" unsafe extern "C" fn(Ref),
    retain: cf c"CFRetain" unsafe extern "C" fn(Ref) -> Ref,
    data: cf c"CFDataCreate" unsafe extern "C" fn(Ref, *const u8, isize) -> Ref,
    number: cf c"CFNumberCreate" unsafe extern "C" fn(Ref, isize, *const c_void) -> Ref,
    string: cf c"CFStringCreateWithCString" unsafe extern "C" fn(Ref, *const libc::c_char, u32) -> Ref,
    dictionary: cf c"CFDictionaryCreate" unsafe extern "C" fn(Ref, *const Ref, *const Ref, isize, Ref, Ref) -> Ref,
    dictionary_keys: cf c"kCFTypeDictionaryKeyCallBacks" Ref,
    dictionary_values: cf c"kCFTypeDictionaryValueCallBacks" Ref,
    yes: cf c"kCFBooleanTrue" *const Ref,
    describe: cm c"CMVideoFormatDescriptionCreate" unsafe extern "C" fn(Ref, u32, i32, i32, Ref, *mut Ref) -> i32,
    atoms: cm c"kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms" *const Ref,
    block: cm c"CMBlockBufferCreateWithMemoryBlock"
        unsafe extern "C" fn(Ref, *mut u8, usize, Ref, *const c_void, usize, usize, u32, *mut Ref) -> i32,
    fill_block: cm c"CMBlockBufferReplaceDataBytes" unsafe extern "C" fn(*const u8, Ref, usize, usize) -> i32,
    sample: cm c"CMSampleBufferCreateReady"
        unsafe extern "C" fn(Ref, Ref, Ref, isize, isize, *const Timing, isize, *const usize, *mut Ref) -> i32,
    lock: cv c"CVPixelBufferLockBaseAddress" unsafe extern "C" fn(Ref, u64) -> i32,
    unlock: cv c"CVPixelBufferUnlockBaseAddress" unsafe extern "C" fn(Ref, u64) -> i32,
    plane: cv c"CVPixelBufferGetBaseAddressOfPlane" unsafe extern "C" fn(Ref, usize) -> *const u8,
    stride: cv c"CVPixelBufferGetBytesPerRowOfPlane" unsafe extern "C" fn(Ref, usize) -> usize,
    plane_width: cv c"CVPixelBufferGetWidthOfPlane" unsafe extern "C" fn(Ref, usize) -> usize,
    plane_height: cv c"CVPixelBufferGetHeightOfPlane" unsafe extern "C" fn(Ref, usize) -> usize,
    format: cv c"CVPixelBufferGetPixelFormatType" unsafe extern "C" fn(Ref) -> u32,
    format_key: cv c"kCVPixelBufferPixelFormatTypeKey" *const Ref,
    supported: vt c"VTIsHardwareDecodeSupported" unsafe extern "C" fn(u32) -> u8,
    session: vt c"VTDecompressionSessionCreate"
        unsafe extern "C" fn(Ref, Ref, Ref, Ref, *const Callback, *mut Ref) -> i32,
    decode: vt c"VTDecompressionSessionDecodeFrame" unsafe extern "C" fn(Ref, Ref, u32, Ref, *mut u32) -> i32,
    finish: vt c"VTDecompressionSessionWaitForAsynchronousFrames" unsafe extern "C" fn(Ref) -> i32,
    end: vt c"VTDecompressionSessionInvalidate" unsafe extern "C" fn(Ref),
    require_hardware: vt c"kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder" *const Ref,
}

/// SAFETY: addresses of functions and constants of libraries that stay open.
unsafe impl Send for Api {}
/// SAFETY: as above.
unsafe impl Sync for Api {}

/// An object of the system's, released when dropped.
struct Owned {
    api: Arc<Api>,
    at: Ref,
}

impl Owned {
    fn new(api: &Arc<Api>, at: Ref, what: &str) -> Result<Owned, String> {
        if at.is_null() { Err(format!("no {what}")) } else { Ok(Owned { api: api.clone(), at }) }
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: an object this owns one reference of.
        unsafe { (self.api.release)(self.at) }
    }
}

/// SAFETY: the system's objects may be used and released on any thread.
unsafe impl Send for Owned {}

/// A decoder maker for [`super::Films`], or why this phone has none.
pub fn maker() -> Result<Box<Make>, String> {
    let api = Arc::new(Api::load()?);
    // SAFETY: a plain question.
    if unsafe { (api.supported)(AV1) } == 0 {
        return Err("this device has no video hardware for AV1".into());
    }
    Ok(Box::new(move |stream| Ok(Box::new(Session::new(&api, stream)?) as Box<dyn Decoder>)))
}

/// What the system's callback leaves for the thread that decodes.
#[derive(Default)]
struct Out {
    pictures: VecDeque<Result<Owned, i32>>,
}

struct Sink {
    api: Arc<Api>,
    out: Mutex<Out>,
}

/// One decompression session. Units go in one by one, and each is done when the call returns.
struct Session {
    session: Owned,
    describe: Owned,
    sink: Box<Sink>,
    api: Arc<Api>,
    size: (u32, u32),
    format: u32,
    units: i64,
}

unsafe extern "C" fn done(context: Ref, _: Ref, status: i32, _: u32, image: Ref, _: Time, _: Time) {
    // SAFETY: the session's sink, which outlives the session.
    let sink = unsafe { &*context.cast::<Sink>() };
    let picture = if status != 0 || image.is_null() {
        Err(status)
    } else {
        // SAFETY: the picture is kept beyond the callback, so it is retained.
        let at = unsafe { (sink.api.retain)(image) };
        Ok(Owned { api: sink.api.clone(), at })
    };
    sink.out.lock().unwrap_or_else(|e| e.into_inner()).pictures.push_back(picture);
}

fn good(status: i32, what: &str) -> Result<(), String> {
    if status == 0 { Ok(()) } else { Err(format!("{what} failed ({status})")) }
}

impl Session {
    fn new(api: &Arc<Api>, stream: &Stream) -> Result<Session, String> {
        let null = std::ptr::null_mut();
        // SAFETY: the system's functions as documented; every object made here is owned by an `Owned`, and the
        // dictionaries retain what is put into them.
        unsafe {
            let dictionary = |key: Ref, value: Ref| {
                let at = (api.dictionary)(null, &key, &value, 1, api.dictionary_keys, api.dictionary_values);
                Owned::new(api, at, "dictionary")
            };
            let config = (api.data)(null, stream.config.as_ptr(), stream.config.len() as isize);
            let config = Owned::new(api, config, "data")?;
            const ASCII: u32 = 0x600;
            let name = Owned::new(api, (api.string)(null, c"av1C".as_ptr(), ASCII), "string")?;
            let atoms = dictionary(name.at, config.at)?;
            let extensions = dictionary(*api.atoms, atoms.at)?;
            let mut describe = null;
            let (w, h) = (stream.size.0 as i32, stream.size.1 as i32);
            good((api.describe)(null, AV1, w, h, extensions.at, &mut describe), "describing the format")?;
            let describe = Owned::new(api, describe, "description")?;
            let hardware = dictionary(*api.require_hardware, *api.yes)?;
            let format = if stream.full { FULL } else { LIMITED };
            let number = (api.number)(null, INT, (&raw const format).cast());
            let number = Owned::new(api, number, "number")?;
            let wanted = dictionary(*api.format_key, number.at)?;
            let sink = Box::new(Sink { api: api.clone(), out: Mutex::default() });
            let callback = Callback { call: done, context: (&raw const *sink).cast_mut().cast() };
            let mut session = null;
            good(
                (api.session)(null, describe.at, hardware.at, wanted.at, &callback, &mut session),
                "making a hardware decoder",
            )?;
            let session = Owned::new(api, session, "decoder")?;
            Ok(Session { session, describe, sink, api: api.clone(), size: stream.size, format, units: 0 })
        }
    }
}

impl Decoder for Session {
    fn decode(&mut self, unit: &[u8]) -> Result<(), String> {
        let api = &self.api;
        let null = std::ptr::null_mut();
        /// `kCMBlockBufferAssureMemoryNowFlag`
        const NOW: u32 = 1;
        // SAFETY: as in `new`; the block gets a copy of the unit, so nothing here is borrowed after the call.
        unsafe {
            let mut block = null;
            good(
                (api.block)(null, std::ptr::null_mut(), unit.len(), null, std::ptr::null(), 0, unit.len(), NOW, &mut block),
                "a buffer",
            )?;
            let block = Owned::new(api, block, "buffer")?;
            good((api.fill_block)(unit.as_ptr(), block.at, 0, unit.len()), "filling a buffer")?;
            let time = |value| Time { value, scale: 30, flags: VALID, epoch: 0 };
            let none = Time { value: 0, scale: 0, flags: 0, epoch: 0 };
            let timing = Timing { duration: time(1), shown: time(self.units), decoded: none };
            let size = unit.len();
            let mut sample = null;
            good(
                (api.sample)(null, block.at, self.describe.at, 1, 1, &timing, 1, &size, &mut sample),
                "a sample",
            )?;
            let sample = Owned::new(api, sample, "sample")?;
            let mut info = 0;
            good((api.decode)(self.session.at, sample.at, 0, null, &mut info), "decoding a picture")?;
            // (with no flags the callback has run by now; this holds for a decoder that sees it otherwise)
            good((api.finish)(self.session.at), "waiting for a picture")?;
        }
        self.units += 1;
        Ok(())
    }

    fn picture(&mut self) -> Result<Option<Box<dyn Picture>>, String> {
        let next = self.sink.out.lock().unwrap_or_else(|e| e.into_inner()).pictures.pop_front();
        match next {
            None => Ok(None),
            Some(Err(status)) => Err(format!("the decoder gave no picture ({status})")),
            Some(Ok(image)) => Ok(Some(Box::new(Image { image, size: self.size, format: self.format }))),
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: the session is ended before its sink is let go: no callback comes after this.
        unsafe {
            (self.api.finish)(self.session.at);
            (self.api.end)(self.session.at);
        }
    }
}

struct Image {
    image: Owned,
    size: (u32, u32),
    format: u32,
}

impl Picture for Image {
    fn look(&self, with: &mut dyn FnMut(&Raw<'_>)) -> Result<(), String> {
        let (api, at) = (&self.image.api, self.image.at);
        let (width, height) = (self.size.0 as usize, self.size.1 as usize);
        let half = (width.div_ceil(2), height.div_ceil(2));
        // SAFETY: the picture's planes, which stay where they are while it is locked.
        unsafe {
            let format = (api.format)(at);
            if format != self.format {
                return Err(format!("a picture in the format {:?}", format.to_be_bytes().map(char::from)));
            }
            good((api.lock)(at, READ_ONLY), "locking a picture")?;
            let plane = |i: usize, samples: usize, rows: usize, size: (usize, usize)| {
                let (from, stride) = ((api.plane)(at, i), (api.stride)(at, i));
                let has = ((api.plane_width)(at, i), (api.plane_height)(at, i));
                if from.is_null() || !from.cast::<u16>().is_aligned() || has.0 < size.0 || has.1 < rows || stride < 2 * samples {
                    return Err(format!("plane {i} of a picture is {has:?} at {stride} bytes a row"));
                }
                let len = stride / 2 * (rows - 1) + samples;
                Ok((std::slice::from_raw_parts(from.cast::<u16>(), len), stride / 2))
            };
            let result = plane(0, width, height, (width, height)).and_then(|(luma, luma_stride)| {
                let (chroma, chroma_stride) = plane(1, 2 * half.0, half.1, half)?;
                with(&Raw { width, height, luma, luma_stride, chroma, chroma_stride });
                Ok(())
            });
            (api.unlock)(at, READ_ONLY);
            result
        }
    }
}
