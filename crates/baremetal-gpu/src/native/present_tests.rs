//! A whole present on any host: the title clears its planes, submits, and presents two of them.
//! The recording backend keeps a one-texel picture of each texture (its last whole clear) and puts
//! a present together as `PresentBackend::present` promises: the first plane as it is, each later
//! one blended over it by its own alpha. So these tests say what the owner sees for what the host
//! hands the GPU, and in which order; the blend itself on Metal is the Metal tests' to check.

use crate::native::host::mirror_tests::{Recording, Shown};
use crate::native::list::NativeList;
use crate::native::memory::PoolTable;
use crate::native::textures::TextureInfo;
use crate::native::title::{Title, Wait};
use baremetal_formats::texture::{Desc, Dimension, Layout, Swizzle};
use std::rc::Rc;
use std::sync::Arc;

const QUEUE: usize = 0x51_0000;
/// The title's world plane and its UI plane (their keys), and a plane it never made.
const WORLD: usize = 0x7200_0001;
const UI: usize = 0x7200_0002;
const NEVER_MADE: usize = 0x7200_0003;
/// `D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET`.
const RENDER_TARGET: u32 = 1;
/// A value wait's comparison (`hold.rs`): the value equals the reference.
const EQUAL: u32 = 3;

struct Frame {
    title: Title<Recording>,
    world: Rc<usize>,
    ui: Rc<usize>,
    /// The title memory under the two planes, alive as long as the title.
    _memory: Vec<Vec<u8>>,
}

/// A title with a surface and its two planes made: the world at 1280x720, the UI at 1920x1080,
/// both RGBA8 render targets.
fn frame() -> Frame {
    let mut title = Title::new(Recording::default(), Arc::new(PoolTable::default()));
    title.set_surface(std::ptr::null_mut()).unwrap();
    let mut memory = Vec::new();
    for (key, width, height) in [(WORLD, 1280, 720), (UI, 1920, 1080)] {
        let layout = Layout::new(&Desc {
            dimension: Dimension::Tex2d, width, height, depth: 1, mips: 1,
            element_bytes: 4, block: 1, samples: 1, swizzle: Swizzle::LINEAR,
        }).unwrap();
        memory.push(vec![0u8; layout.size as usize]);
        title.texture_created(key, TextureInfo {
            dimension: Dimension::Tex2d, format: 28, width, height, depth_or_layers: 1,
            flags: RENDER_TARGET, memory: memory.last().unwrap().as_ptr(), size: layout.size as usize, layout,
        });
    }
    let world = title.texture_of(WORLD).expect("the world plane's texture");
    let ui = title.texture_of(UI).expect("the UI plane's texture");
    title.host.backend.take_shown();
    Frame { title, world, ui, _memory: memory }
}

/// A list that clears the world plane and the UI plane to these colours.
fn clears(f: &Frame, world: [f32; 4], ui: [f32; 4]) -> NativeList<Recording> {
    let mut list = NativeList::default();
    list.clear_render_target(&f.world, world);
    list.clear_render_target(&f.ui, ui);
    list
}

fn close(a: [f64; 4], b: [f64; 4]) -> bool {
    a.iter().zip(&b).all(|(x, y)| (x - y).abs() < 1e-6)
}

/// The screen of the one present in `shown`, which must come after all the work in it.
fn screen_after_the_work(shown: &[Shown], planes: &[usize]) -> [f64; 4] {
    let (last, before) = shown.split_last().expect("something reached the GPU");
    assert!(!before.is_empty() && before.iter().all(|s| matches!(s, Shown::Work(_))), "the frame's work goes first: {shown:?}");
    match last {
        Shown::Present(sources, Some(screen)) if sources == planes => *screen,
        other => panic!("the present of {planes:?} comes last, each plane with its picture: {other:?}"),
    }
}

/// What the owner sees of a frame: the world plane, with the UI plane over it where the UI
/// plane's alpha says so. The planes go to the backend in the title's order, after the frame's
/// work.
#[test]
fn a_present_shows_the_world_with_the_ui_blended_over_it() {
    let mut f = frame();
    let planes = [*f.world, *f.ui];
    // A blue world, and a UI plane that is red at a quarter's alpha.
    let list = clears(&f, [0.0, 0.0, 1.0, 1.0], [1.0, 0.0, 0.0, 0.25]);
    f.title.submit(QUEUE, vec![(list, Vec::new())]);
    assert_eq!(f.title.present(QUEUE, &[WORLD, UI]), Ok(true));
    let screen = screen_after_the_work(&f.title.host.backend.take_shown(), &planes);
    assert!(close(screen, [0.25, 0.0, 0.75, 1.0]), "{screen:?}");

    // Where the UI plane has nothing (alpha 0), the world shows through whole.
    let list = clears(&f, [0.0, 0.5, 0.0, 1.0], [0.0, 0.0, 0.0, 0.0]);
    f.title.submit(QUEUE, vec![(list, Vec::new())]);
    assert_eq!(f.title.present(QUEUE, &[WORLD, UI]), Ok(true));
    let screen = screen_after_the_work(&f.title.host.backend.take_shown(), &planes);
    assert!(close(screen, [0.0, 0.5, 0.0, 1.0]), "{screen:?}");

    // An opaque UI plane hides the world, whatever the world holds: a UI plane the title has
    // not cleared to transparent shows as this (the black screens of build 202612162314).
    let list = clears(&f, [0.0, 0.5, 0.0, 1.0], [0.0, 0.0, 0.0, 1.0]);
    f.title.submit(QUEUE, vec![(list, Vec::new())]);
    assert_eq!(f.title.present(QUEUE, &[WORLD, UI]), Ok(true));
    let screen = screen_after_the_work(&f.title.host.backend.take_shown(), &planes);
    assert!(close(screen, [0.0, 0.0, 0.0, 1.0]), "{screen:?}");

    // The world plane alone is shown as it is: its alpha hides nothing.
    let list = clears(&f, [0.2, 0.4, 0.6, 0.0], [0.0, 0.0, 0.0, 0.0]);
    f.title.submit(QUEUE, vec![(list, Vec::new())]);
    assert_eq!(f.title.present(QUEUE, &[WORLD]), Ok(true));
    let screen = screen_after_the_work(&f.title.host.backend.take_shown(), &planes[..1]);
    assert!(close(screen, [0.2, 0.4, 0.6, 1.0]), "{screen:?}");
}

/// A present follows the work its queue still holds: while a list waits for a value in title
/// memory, neither it nor the present behind it reaches the GPU, and when the value comes they go
/// in the title's order. A present ahead of the frame it shows would show the frame before.
#[test]
fn a_present_waits_behind_the_work_its_queue_holds() {
    let mut f = frame();
    let planes = [*f.world, *f.ui];
    let gate = Box::new(0u32);
    let wait = Wait { address: &raw const *gate as u64, bytes: 4, comparison: EQUAL, reference: 1, mask: u64::MAX };
    let list = clears(&f, [0.0, 0.0, 1.0, 1.0], [0.0, 0.0, 0.0, 0.0]);
    f.title.submit(QUEUE, vec![(list, vec![wait])]);
    assert_eq!(f.title.present(QUEUE, &[WORLD, UI]), Ok(true), "taken, and held");
    assert_eq!(f.title.host.backend.take_shown(), [], "nothing while the wait does not hold");
    assert!(f.title.holds());

    // SAFETY: the box is alive, and the title only reads it.
    unsafe { (&raw const *gate).cast_mut().write_volatile(1) };
    f.title.pump();
    let screen = screen_after_the_work(&f.title.host.backend.take_shown(), &planes);
    assert!(close(screen, [0.0, 0.0, 1.0, 1.0]), "{screen:?}");
    assert!(!f.title.holds());
}

/// A plane the host has no texture for is left out and the rest are shown, so the next plane
/// becomes the first and is drawn as it is. With none of the planes there is no present, and
/// none without a surface.
#[test]
fn a_plane_without_a_texture_is_left_out_of_the_present() {
    let mut f = frame();
    let list = clears(&f, [0.0, 0.0, 1.0, 1.0], [1.0, 0.0, 0.0, 0.25]);
    f.title.submit(QUEUE, vec![(list, Vec::new())]);
    assert_eq!(f.title.present(QUEUE, &[NEVER_MADE, UI]), Ok(true));
    let screen = screen_after_the_work(&f.title.host.backend.take_shown(), &[*f.ui]);
    assert!(close(screen, [1.0, 0.0, 0.0, 1.0]), "the UI plane as it is, its alpha ignored: {screen:?}");

    assert_eq!(f.title.present(QUEUE, &[NEVER_MADE]), Ok(false));
    assert_eq!(f.title.host.backend.take_shown(), []);

    let mut bare = Title::new(Recording::default(), Arc::new(PoolTable::default()));
    assert_eq!(bare.present(QUEUE, &[WORLD, UI]), Ok(false), "no surface to present to");
}
