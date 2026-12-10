//! Start-up checks that need no title: what the phone's Metal device offers, and whether frames
//! reach the screen through the app's `CAMetalLayer`. Plain messages to the Metal objects; the GPU
//! host (`baremetal-metal`) takes over this layer once it builds for iOS.

use std::time::{Duration, Instant};

use objc2::encode::{Encode, Encoding};
use objc2::rc::autoreleasepool;
use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
use objc2::{msg_send, sel};
use objc2_foundation::NSString;

use crate::logln;

unsafe extern "C" {
    fn MTLCreateSystemDefaultDevice() -> *mut AnyObject;
    fn dlopen(path: *const std::ffi::c_char, mode: std::ffi::c_int) -> *mut std::ffi::c_void;
    fn os_proc_available_memory() -> usize;
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ClearColor {
    red: f64,
    green: f64,
    blue: f64,
    alpha: f64,
}
// SAFETY: `MTLClearColor` is four doubles in an unnamed struct.
unsafe impl Encode for ClearColor {
    const ENCODING: Encoding = Encoding::Struct(
        "?",
        &[f64::ENCODING, f64::ENCODING, f64::ENCODING, f64::ENCODING],
    );
}

unsafe fn responds(object: *mut AnyObject, selector: Sel) -> bool {
    // SAFETY: any NSObject answers this.
    unsafe { msg_send![object, respondsToSelector: selector] }
}

unsafe fn flag(device: *mut AnyObject, name: &str, selector: Sel) {
    // SAFETY: the selector, when the device answers it, is a BOOL property.
    unsafe {
        if responds(device, selector) {
            let value = msg_send_bool(device, selector);
            logln!("  {name}: {}", if value.as_bool() { "yes" } else { "no" });
        } else {
            logln!("  {name}: (not available in this iOS)");
        }
    }
}

/// Sends a no-argument message that returns BOOL.
unsafe fn msg_send_bool(object: *mut AnyObject, selector: Sel) -> Bool {
    // SAFETY: the caller checked that the object answers `selector` with a BOOL.
    unsafe { objc2::runtime::MessageReceiver::send_message(object, selector, ()) }
}

/// Sends a no-argument message that returns an unsigned word.
unsafe fn msg_send_usize(object: *mut AnyObject, selector: Sel) -> usize {
    // SAFETY: the caller checked that the object answers `selector` with an NSUInteger.
    unsafe { objc2::runtime::MessageReceiver::send_message(object, selector, ()) }
}

pub fn run_checks(layer: *mut AnyObject) {
    autoreleasepool(|_| {
        // SAFETY: Metal objects used as their documentation describes, on one thread.
        unsafe {
            logln!("--- Metal device ---");
            logln!(
                "memory available to the app: {} MB",
                os_proc_available_memory() >> 20
            );
            let device = MTLCreateSystemDefaultDevice();
            if device.is_null() {
                logln!("RESULT Metal: no device");
                return;
            }
            let name: *mut NSString = msg_send![device, name];
            logln!(
                "RESULT Metal device: {}",
                if name.is_null() {
                    String::new()
                } else {
                    (*name).to_string()
                }
            );
            // MTLGPUFamily values: Apple1..Apple10 = 1001..1010, Common1..3 = 3001..3003,
            // Metal3 = 5001, Metal4 = 5002.
            let mut families = String::new();
            for (label, value) in [
                ("Apple7", 1007isize),
                ("Apple8", 1008),
                ("Apple9", 1009),
                ("Apple10", 1010),
                ("Common3", 3003),
                ("Metal3", 5001),
                ("Metal4", 5002),
            ] {
                let on: bool = msg_send![device, supportsFamily: value];
                families.push_str(&format!("{label}={} ", if on { "yes" } else { "no" }));
            }
            logln!("RESULT Metal families: {families}");
            logln!("  (Metal3 is the family that has mesh shaders)");
            flag(device, "ray tracing", sel!(supportsRaytracing));
            flag(
                device,
                "ray tracing from render stages",
                sel!(supportsRaytracingFromRender),
            );
            flag(
                device,
                "BC texture compression",
                sel!(supportsBCTextureCompression),
            );
            flag(
                device,
                "barycentric coordinates in shaders",
                sel!(supportsShaderBarycentricCoordinates),
            );
            flag(device, "function pointers", sel!(supportsFunctionPointers));
            flag(device, "dynamic libraries", sel!(supportsDynamicLibraries));
            flag(
                device,
                "32-bit float filtering",
                sel!(supports32BitFloatFiltering),
            );
            flag(device, "32-bit MSAA", sel!(supports32BitMSAA));
            flag(device, "query texture LOD", sel!(supportsQueryTextureLOD));
            flag(
                device,
                "pull-model interpolation",
                sel!(supportsPullModelInterpolation),
            );
            flag(device, "unified memory", sel!(hasUnifiedMemory));
            for (label, selector) in [
                (
                    "argument buffers tier (1 = tier 2)",
                    sel!(argumentBuffersSupport),
                ),
                ("read-write texture tier", sel!(readWriteTextureSupport)),
                ("max buffer length", sel!(maxBufferLength)),
                (
                    "recommended max working set",
                    sel!(recommendedMaxWorkingSetSize),
                ),
                ("currently allocated", sel!(currentAllocatedSize)),
                (
                    "max argument buffer samplers",
                    sel!(maxArgumentBufferSamplerCount),
                ),
                ("sparse tile size", sel!(sparseTileSizeInBytes)),
            ] {
                if responds(device, selector) {
                    let value = msg_send_usize(device, selector);
                    if value >= 1 << 20 {
                        logln!("  {label}: {} MB", value >> 20);
                    } else {
                        logln!("  {label}: {value}");
                    }
                } else {
                    logln!("  {label}: (not available in this iOS)");
                }
            }
            logln!(
                "  Metal 4 command queue: {}",
                if responds(device, sel!(newMTL4CommandQueue)) {
                    "yes"
                } else {
                    "no"
                }
            );
            // Counter sets (GPU timestamps for pass timing): which ones this GPU offers.
            let mut counters = String::new();
            if responds(device, sel!(counterSets)) {
                let sets: *mut AnyObject = msg_send![device, counterSets];
                let count: usize = if sets.is_null() {
                    0
                } else {
                    msg_send![sets, count]
                };
                for i in 0..count {
                    let set: *mut AnyObject = msg_send![sets, objectAtIndex: i];
                    let set_name: *mut NSString = msg_send![set, name];
                    if !set_name.is_null() {
                        counters.push_str(&(*set_name).to_string());
                        counters.push(' ');
                    }
                }
            }
            logln!(
                "  counter sets: {}",
                if counters.is_empty() {
                    "none"
                } else {
                    counters.trim_end()
                }
            );
            // MetalFX is a separate framework; ask its descriptor classes whether this device is supported.
            let fx = dlopen(
                c"/System/Library/Frameworks/MetalFX.framework/MetalFX".as_ptr(),
                2,
            );
            if fx.is_null() {
                logln!("  MetalFX: framework not loadable");
            } else {
                for (label, class_name) in [
                    ("MetalFX temporal scaler", c"MTLFXTemporalScalerDescriptor"),
                    ("MetalFX spatial scaler", c"MTLFXSpatialScalerDescriptor"),
                ] {
                    match AnyClass::get(class_name) {
                        Some(cls) => {
                            let on: bool = msg_send![cls, supportsDevice: device];
                            logln!("  {label}: {}", if on { "yes" } else { "no" });
                        }
                        None => logln!("  {label}: class missing"),
                    }
                }
            }

            if layer.is_null() {
                logln!("RESULT layer: no CAMetalLayer (window not up)");
            } else {
                present_frames(device, layer);
            }
        }
    });
    backend_checks();
}

/// The GPU host's own view of the device: its report (and, when a prebuilt library cache is on the
/// phone, how much of it the device loads), then the backend's constructor.
fn backend_checks() {
    logln!("--- baremetal-metal ---");
    // The library cache converted on the PC (Documents/library-cache), if it is on the phone.
    let cache = crate::data::library_cache();
    let cache = cache.is_dir().then_some(cache);
    if cache.is_none() {
        logln!("(no Documents/library-cache folder: device report only)");
    }
    for text in baremetal_metal::device_report::report(cache.as_deref(), 0).lines() {
        logln!("{text}");
    }
    match baremetal_metal::metal::Metal::new() {
        Ok(_metal) => logln!("RESULT backend: baremetal_metal::metal::Metal::new() succeeded"),
        Err(e) => logln!("RESULT backend: Metal::new() failed: {e}"),
    }
    // SAFETY: a plain query.
    logln!(
        "memory available to the app: {} MB",
        unsafe { os_proc_available_memory() } >> 20
    );
}

/// Leaves the app's layer as the GPU host expects one it is handed (`create_surface`): the system
/// device, BGRA, and not frame-buffer only, since the host also reads frames back.
pub fn prepare_layer_for_title(layer: *mut AnyObject) {
    if layer.is_null() {
        return;
    }
    // SAFETY: a CAMetalLayer; plain property sets. Pixel format 80 is BGRA8Unorm.
    unsafe {
        let device: *mut AnyObject = msg_send![layer, device];
        if device.is_null() {
            let _: () = msg_send![layer, setDevice: MTLCreateSystemDefaultDevice()];
        }
        let _: () = msg_send![layer, setPixelFormat: 80usize];
        let _: () = msg_send![layer, setFramebufferOnly: Bool::NO];
        let _: () = msg_send![objc2::class!(CATransaction), flush];
    }
}

/// Clears the layer to a changing colour for a few seconds and reports the frame pacing.
unsafe fn present_frames(device: *mut AnyObject, layer: *mut AnyObject) {
    // SAFETY: as in `run_checks`. Pixel format 80 is BGRA8Unorm; load action 2 clears, store
    // action 1 stores; command buffer status 4 is completed.
    unsafe {
        let _: () = msg_send![layer, setDevice: device];
        let _: () = msg_send![layer, setPixelFormat: 80usize];
        let _: () = msg_send![layer, setFramebufferOnly: Bool::YES];
        let _: () = msg_send![objc2::class!(CATransaction), flush];
        let queue: *mut AnyObject = msg_send![device, newCommandQueue];
        if queue.is_null() {
            logln!("RESULT layer: no command queue");
            return;
        }
        let start = Instant::now();
        let (mut frames, mut failed, mut no_drawable) = (0u32, 0u32, 0u32);
        while start.elapsed() < Duration::from_secs(3) {
            autoreleasepool(|_| {
                let drawable: *mut AnyObject = msg_send![layer, nextDrawable];
                if drawable.is_null() {
                    no_drawable += 1;
                    std::thread::sleep(Duration::from_millis(5));
                    return;
                }
                let texture: *mut AnyObject = msg_send![drawable, texture];
                let pass: *mut AnyObject =
                    msg_send![objc2::class!(MTLRenderPassDescriptor), renderPassDescriptor];
                let attachments: *mut AnyObject = msg_send![pass, colorAttachments];
                let attachment: *mut AnyObject =
                    msg_send![attachments, objectAtIndexedSubscript: 0usize];
                let t = start.elapsed().as_secs_f64();
                let colour = ClearColor {
                    red: 0.5 + 0.5 * (t * 2.0).sin(),
                    green: 0.3,
                    blue: 0.5 + 0.5 * (t * 3.0).cos(),
                    alpha: 1.0,
                };
                let _: () = msg_send![attachment, setTexture: texture];
                let _: () = msg_send![attachment, setLoadAction: 2usize];
                let _: () = msg_send![attachment, setStoreAction: 1usize];
                let _: () = msg_send![attachment, setClearColor: colour];
                let buffer: *mut AnyObject = msg_send![queue, commandBuffer];
                let encoder: *mut AnyObject =
                    msg_send![buffer, renderCommandEncoderWithDescriptor: pass];
                if buffer.is_null() || encoder.is_null() {
                    failed += 1;
                    return;
                }
                let _: () = msg_send![encoder, endEncoding];
                let _: () = msg_send![buffer, presentDrawable: drawable];
                let _: () = msg_send![buffer, commit];
                let _: () = msg_send![buffer, waitUntilCompleted];
                let status: usize = msg_send![buffer, status];
                if status == 4 {
                    frames += 1;
                } else {
                    failed += 1;
                }
            });
        }
        let seconds = start.elapsed().as_secs_f64();
        logln!(
            "RESULT layer: {frames} frames presented in {seconds:.1} s ({:.0} per second), {failed} failed, {no_drawable} without a drawable",
            f64::from(frames) / seconds
        );
        let _: () = msg_send![queue, release];
    }
}
