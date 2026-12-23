//! A submission, and what makes a pipeline, a texture or a heap, leave nothing in their caller's
//! autorelease pool. The title's threads have none, so whatever Metal autoreleases there (command
//! buffers, encoders, names) would live until the thread exits.

#![cfg(target_vendor = "apple")]

mod common;

use common::*;
use baremetal_metal::backend::ComputeBackend;
use baremetal_metal::metal::Metal;
use baremetal_metal::resources::*;

unsafe extern "C" {
    fn objc_autoreleasePoolPush() -> *mut std::ffi::c_void;
    fn objc_autoreleasePoolPop(token: *mut std::ffi::c_void);
}

/// How far the top of the current autorelease pool moved while `f` ran, in bytes. Relies on the
/// runtime's pool layout: a push returns the address of the boundary it writes on the pool's
/// page, so two pushes around `f` are one slot apart when `f` autoreleased nothing (and further
/// apart, or on another page, when it did). Compared with an empty bracket's distance, not a
/// constant.
fn pool_growth(f: impl FnOnce()) -> isize {
    // SAFETY: pushes and pops are paired, innermost first.
    unsafe {
        let before = objc_autoreleasePoolPush();
        f();
        let after = objc_autoreleasePoolPush();
        objc_autoreleasePoolPop(after);
        objc_autoreleasePoolPop(before);
        (after as isize) - (before as isize)
    }
}

/// The names of a library's functions, the archive's files, a descriptor made by a class method: a
/// title thread that makes these keeps none of them.
#[test]
fn what_a_title_thread_makes_leaves_nothing_in_its_pool() {
    let Some(m) = backend() else { return };
    objc2::rc::autoreleasepool(|_| {
        let empty = pool_growth(|| {});
        let left = |f: &mut dyn FnMut()| (pool_growth(f) - empty) / std::mem::size_of::<usize>() as isize;
        let mut kept = Vec::new();
        for format in [Format::Rgba8Unorm, Format::D32Float] {
            let mut d = TextureDesc::d2(format, 8, 8);
            d.render_target = true;
            assert_eq!(left(&mut || kept.push(m.create_texture(&d).unwrap())), 0, "a texture");
        }
        assert_eq!(left(&mut || drop(m.create_heap(HeapKind::Resource, 64).unwrap())), 0, "a heap");
        let sampler = SamplerDesc { max_anisotropy: 7, ..Default::default() };
        assert_eq!(left(&mut || drop(m.create_sampler(&sampler).unwrap())), 0, "a sampler");
        // The first one opens the pipeline archive.
        for name in ["heap_rw", "uint_fill"] {
            assert_eq!(left(&mut || drop(m.create_compute_pipeline(&fixture(name)).unwrap())), 0, "a compute pipeline");
        }
        // Still whole after the pools they were made in.
        for t in &kept {
            assert!(m.texture_bytes(t) > 0);
        }
    });
}

/// `drained`, the pool of a job of our own threads, with the runtime itself.
#[test]
fn a_job_of_our_own_threads_drains_what_it_leaves() {
    use objc2_metal::{MTLPixelFormat, MTLTextureDescriptor};
    objc2::rc::autoreleasepool(|_| {
        let empty = pool_growth(|| {});
        let job = || {
            for _ in 0..10 {
                // SAFETY: plain sizes. This class method autoreleases what it makes.
                drop(unsafe {
                    MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(MTLPixelFormat::R8Unorm, 4, 4, false)
                });
            }
        };
        assert!(pool_growth(job) > empty, "nothing to drain: the test tests nothing");
        assert_eq!(pool_growth(|| baremetal_core::autorelease::drained(job)), empty);
        let panics = || drop(std::panic::catch_unwind(|| baremetal_core::autorelease::drained(|| { job(); panic!("made by the test") })));
        assert_eq!(pool_growth(panics), empty, "a panic drains the pool too");
    });
}

#[test]
fn a_submission_drains_what_metal_autoreleases() {
    let Some(m) = baremetal_metal::msc::test_resource(Metal::new()) else { return };
    let q = m.create_queue().unwrap();
    let f = m.create_fence(0).unwrap();
    let a = Arena::new(&m, 1);
    objc2::rc::autoreleasepool(|_| {
        let empty = pool_growth(|| {});
        for n in 1..=3u64 {
            let passes = [Pass::Blit(vec![BlitOp::Fill { dst: (&a.buf, a.at(0) as *const u8), len: 64, value: n as u8 }])];
            let grown = pool_growth(|| {
                m.submit_passes(&q, &PassSubmission { waits: &[], passes: &passes, signals: &[(&f, n)] })
                    .unwrap();
            });
            assert!(m.wait(&f, n, 5000));
            assert_eq!(
                grown,
                empty,
                "submission {n} left {} objects in the caller's autorelease pool",
                (grown - empty) / std::mem::size_of::<usize>() as isize
            );
        }
        assert_eq!(a.read::<u8>(0, 64), vec![3u8; 64]);
    });
}
