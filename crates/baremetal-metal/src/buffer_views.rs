//! The textures the title's typed buffer views are shown through, kept for the next time a view
//! asks for the same ones (`write_typed_buffer`): at most `BAREMETAL_TEXBUF_KEPT` over all buffers.
//!
//! Each is an object of Metal's on the process heap, and most are never asked for again: the
//! title's rings give a view a new start in every frame (some 400 to 900 new textures a frame on
//! the phone). Letting go of one is always safe: a heap entry that shows it holds it too.

use crate::gfx::TextureObject;
use baremetal_core::together::{Kept, Together};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Where the texture starts in its buffer, its width in elements, its pixel format, and whether
/// shaders can write it.
type Key = (usize, usize, usize, bool);

/// Kept over all buffers when `BAREMETAL_TEXBUF_KEPT` does not say.
pub(crate) const MOST: usize = 32_768;

/// Textures made since launch, and kept now, for the memory trace.
static MADE: AtomicU64 = AtomicU64::new(0);
static KEPT: AtomicU64 = AtomicU64::new(0);

/// The ones over one buffer. They retain it, so they go when its owner lets go of it, or the
/// title's pages stay held; the buffer does not retain them, so this is no cycle.
#[derive(Default)]
pub(crate) struct Views(Kept<Key, TextureObject>);

impl Views {
    pub(crate) fn clear(&self) {
        KEPT.fetch_sub(self.0.clear() as u64, Relaxed);
    }
}

/// The bound over the views of all buffers, one a [`crate::metal::Metal`].
pub(crate) struct AllViews(Together<Key, TextureObject>);

impl Default for AllViews {
    fn default() -> Self {
        Self(Together::new(most()))
    }
}

/// `BAREMETAL_TEXBUF_KEPT`; a bad value gives the default.
fn most() -> usize {
    baremetal_core::switches::TEXBUF_KEPT.var().ok().and_then(|v| v.parse().ok()).unwrap_or(MOST)
}

impl AllViews {
    pub(crate) fn get(&mut self, views: &Views, key: &Key) -> Option<TextureObject> {
        self.0.get(&views.0, key)
    }

    /// For a key [`Self::get`] did not find.
    pub(crate) fn insert(&mut self, views: &Views, key: Key, texture: TextureObject) {
        let gone = self.0.insert(&views.0, key, texture);
        MADE.fetch_add(1, Relaxed);
        if gone.is_none() {
            KEPT.fetch_add(1, Relaxed);
        }
    }
}

/// For the memory trace: how many there are, of how many made.
pub(crate) fn report() -> String {
    format!("texture views of buffers: {} kept (at most {}), {} made since launch", KEPT.load(Relaxed), most(), MADE.load(Relaxed))
}
