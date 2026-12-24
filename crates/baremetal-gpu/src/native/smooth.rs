//! `BAREMETAL_SMOOTH` in the title's work: `baremetal_metal::smooth` shows pictures between the
//! title's own frames and needs three things of each. The depth and motion planes the title's
//! temporal upscaler reads are copied right behind its dispatch, in the same recording
//! ([`Cmd::Planes`]). The camera is read while that dispatch is recorded: the title is drawing
//! the frame then ([`set_camera`]). And each present keeps the number its frame was handed over
//! with, however long it waits for the submit thread and in the title's queue.
//!
//! Off, each of these is one load of a pointer that is not set.

use super::glue::MetalList;
use super::host::{DescriptorBackend, NativeHost};
use super::list::{Cmd, Root};
use crate::object::This;
use baremetal_backend::resources::PlanesPass;
use baremetal_backend::smooth::view::View;
use baremetal_metal::smooth::hub;
use std::sync::{Once, OnceLock, PoisonError};

/// The title's temporal upscaler, its resolve pass, in both its builds.
const RESOLVE: [&str; 2] = ["22f4971293b8fdcc", "df11dcd012cd7382"];
/// Where that pass is given them, as `(root slot, table entry)`: depth (reversed, 0 the farthest)
/// and motion vectors (render pixels, to the frame before); and its constants, which begin with the
/// render size, width and height as floats.
const DEPTH: (usize, usize) = (1, 4);
const MOTION: (usize, usize) = (1, 10);
const CONSTANTS: (usize, usize) = (1, 22);

/// The right stick as the controller gives it, for the late turn of the pictures shown
/// (`BAREMETAL_SMOOTH=<rate>:<behind>:turn`). Off, one load of a pointer that is not set.
pub use baremetal_backend::smooth::turn::stick;

static CAMERA: OnceLock<fn() -> Option<View>> = OnceLock::new();

/// `read` gives the camera of the frame the title is drawing, on the thread that draws it.
pub fn set_camera(read: fn() -> Option<View>) {
    let _ = CAMERA.set(read);
}

/// A dispatch of the pipeline bound in `l` was recorded: the number its planes go by when it is the
/// upscaler's.
pub(super) fn recorded(l: &mut MetalList) -> Option<u64> {
    let hub = hub()?;
    let shader = crate::pipeline::compute_shader(l.pipeline as This)?;
    if !RESOLVE.contains(&&*shader.hash) {
        return None;
    }
    let number = hub.recorded(CAMERA.get().and_then(|read| read()));
    l.fast.planes = Some(number);
    Some(number)
}

/// [`recorded`] for a dispatch under the title lock: the planes are kept behind it.
pub(super) fn after(l: &mut MetalList) {
    if let Some(number) = recorded(l) {
        let root = l.list.compute_args().to_vec();
        l.list.cmds.push(Cmd::Planes { number, root });
    }
}

/// The title submits `lists`.
pub(super) fn submitted(lists: &[This]) {
    let Some(hub) = hub() else { return };
    for &l in lists.iter().filter(|l| !l.is_null()) {
        let list = crate::list::native(l)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(number) = list.fast.planes {
            hub.submitted(number);
        }
    }
}

/// The size the title renders at, from the upscaler's constants.
fn render_size<B: DescriptorBackend>(
    host: &NativeHost<B>,
    root: &[Option<Root<B>>],
) -> Option<[usize; 2]> {
    let Some(Some(Root::Table(heap, start))) = root.get(CONSTANTS.0) else {
        return None;
    };
    let entry = start + CONSTANTS.1;
    let (at, len) = (entry < heap.count).then(|| host.entry_buffer(heap, entry))??;
    let mut words = [[0; 4]; 2];
    if len < 8 || !super::safe_read(at as *const u8, words.as_flattened_mut()) {
        return None;
    }
    let size = words.map(f32::from_le_bytes);
    let whole = |n: &f32| (16.0..=8192.0).contains(n) && n.fract() == 0.0;
    size.iter().all(whole).then(|| size.map(|n| n as usize))
}

/// The pass of each [`Cmd::Planes`] among `cmds`, from the root its dispatch was given; none when
/// the switch is off. `image`: the texture bound at a place of a root, to read.
pub(super) fn passes<'a, B: DescriptorBackend + 'a, T>(
    host: &NativeHost<B>,
    cmds: impl Iterator<Item = Option<&'a Cmd<B>>>,
    image: impl Fn(&[Option<Root<B>>], (usize, usize)) -> Option<T>,
) -> Vec<Option<PlanesPass<T>>> {
    if hub().is_none() {
        return Vec::new();
    }
    let pass = |cmd: Option<&Cmd<B>>| {
        let Some(Cmd::Planes { number, root }) = cmd else {
            return None;
        };
        let planes = image(root, MOTION).zip(image(root, DEPTH));
        if planes.is_none() {
            static SAID: Once = Once::new();
            SAID.call_once(|| tracing::warn!("smooth: the title's upscaler has no motion vectors or depth where they were (said once)"));
        }
        planes.map(|(motion, depth)| PlanesPass {
            number: *number,
            size: render_size(host, root),
            motion,
            depth,
        })
    };
    cmds.map(pass).collect()
}

/// The title hands a frame over: the number its present carries from here on.
pub(super) fn handed_over() -> Option<u64> {
    hub().map(|hub| hub.handed_over())
}

/// Runs `present`, the present of frame `number`; `shown` says whether it was accepted.
pub(super) fn presenting<T>(
    number: Option<u64>,
    present: impl FnOnce() -> T,
    shown: impl FnOnce(&T) -> bool,
) -> T {
    let Some((hub, number)) = hub().zip(number) else {
        return present();
    };
    // Before it, because the picture may be taken within it.
    hub.accept(number);
    let done = present();
    if !shown(&done) {
        hub.refuse(number);
    }
    done
}
