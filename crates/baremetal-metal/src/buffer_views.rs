//! The textures the title's typed buffer views are shown through, kept for the next time a view
//! asks for the same ones (`write_typed_buffer`): at most `BAREMETAL_TEXBUF_KEPT` over all buffers.
//! That has to be well over what one picture asks for (36,227 at most on the phone so far): were it
//! under, each picture would make the whole set anew (`baremetal_core::together`'s tests). Each
//! costs about 1.2 KiB, so the 65,536 of the default come to some 80 MiB at most.
//!
//! Each is an object of Metal's on the process heap, and most are never asked for again: the
//! title's rings give a view a new start in every frame (some 400 to 900 new textures a frame on
//! the phone). Letting go of one is always safe: a heap entry that shows it holds it too.

use crate::gfx::TextureObject;
use baremetal_core::switches::TEXBUF_KEPT;
use baremetal_core::together::{Kept, Together};
use baremetal_core::trace_counters::{BUFFER_VIEWS_KEPT, BUFFER_VIEWS_MADE};
use std::sync::atomic::Ordering::Relaxed;

/// Where the texture starts in its buffer, its width in elements, its pixel format, and whether
/// shaders can write it.
type Key = (usize, usize, usize, bool);

/// The ones over one buffer. They retain it, so they go when its owner lets go of it, or the
/// title's pages stay held; the buffer does not retain them, so this is no cycle.
#[derive(Default)]
pub(crate) struct Views(Kept<Key, TextureObject>);

impl Views {
    pub(crate) fn clear(&self) {
        BUFFER_VIEWS_KEPT.fetch_sub(self.0.clear() as u64, Relaxed);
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
pub(crate) fn most() -> usize {
    let kept = TEXBUF_KEPT.value().parse().or_else(|_| TEXBUF_KEPT.default.parse());
    kept.expect("the default is a number")
}

impl AllViews {
    pub(crate) fn get(&mut self, views: &Views, key: &Key) -> Option<TextureObject> {
        self.0.get(&views.0, key)
    }

    /// For a key [`Self::get`] did not find.
    pub(crate) fn insert(&mut self, views: &Views, key: Key, texture: TextureObject) {
        let gone = self.0.insert(&views.0, key, texture);
        BUFFER_VIEWS_MADE.fetch_add(1, Relaxed);
        if gone.is_none() {
            BUFFER_VIEWS_KEPT.fetch_add(1, Relaxed);
        }
    }
}

/// For the memory trace: how many there are, of how many made.
pub(crate) fn report() -> String {
    let [kept, made] = [&BUFFER_VIEWS_KEPT, &BUFFER_VIEWS_MADE].map(|n| n.load(Relaxed));
    format!("texture views of buffers: {kept} kept (at most {}), {made} made since launch", most())
}
