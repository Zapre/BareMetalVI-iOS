//! The host's null texture views (`baremetal_shader::emit`, "Heap kind guard"): a zeroed texture
//! of one texel of each kind a translated shader reads, in every resource heap just below the null
//! buffer views. A shader that reads a texture at a heap index each lane has its own of (a
//! waterfall loop over the heap itself) cannot branch around the read where the lane's slot holds
//! no texture of the kind it reads, since the read's derivatives would be undefined; it reads the
//! null texture of that kind instead. Metal leaves a texture read through an empty entry, a
//! buffer's or another kind of texture's undefined, and an Apple GPU was seen to hang in draws
//! that sample at indices from data. Made at the first heap whose view-stride table is made with
//! `BAREMETAL_SHADER_HEAP_KIND_GUARD` on; every heap's entries name the same four textures.

use super::*;
use baremetal_shader::emit::{VIEW_KIND_2D, VIEW_KIND_2D_ARRAY, VIEW_KIND_3D, VIEW_KIND_CUBE, VIEW_KINDS, null_texture_view};

/// The view kinds the host keeps a null texture of, in the order of their heap entries.
pub(super) const KINDS: [u32; 4] = [VIEW_KIND_2D, VIEW_KIND_2D_ARRAY, VIEW_KIND_3D, VIEW_KIND_CUBE];

/// The null textures, by [`KINDS`]. The cube is a view of the six slices of `faces`.
pub(super) struct NullTextures<T> {
    views: [T; 4],
    _faces: T,
}

impl<T> NullTextures<T> {
    /// A texture of one texel, all zeros, of each kind (a new texture's texels are not the
    /// backend's promise, so each is written).
    fn make<B: DescriptorBackend<Texture = T>>(backend: &B) -> Result<Self, String> {
        const FORMAT: Format = Format::Rgba8Unorm;
        let texture = |dim: TexDim, depth_or_layers: usize| -> Result<T, String> {
            let made = backend.create_texture(&TextureDesc { dim, depth_or_layers, ..TextureDesc::d2(FORMAT, 1, 1) })?;
            let slices = if dim == TexDim::D2Array { depth_or_layers } else { 1 };
            for slice in 0..slices {
                backend.upload_texture(&made, 0, slice, &[0; 4], 4, 4);
            }
            Ok(made)
        };
        let faces = texture(TexDim::D2Array, 6)?;
        let cube = ViewDesc { format: FORMAT, dim: Some(ViewDim::Cube), mips: (0, 1), slices: (0, 6), swizzle: ViewDesc::IDENTITY };
        let cube = backend.create_texture_view(&faces, &cube)?;
        Ok(NullTextures { views: [texture(TexDim::D2, 1)?, texture(TexDim::D2Array, 1)?, texture(TexDim::D3, 1)?, cube], _faces: faces })
    }
}

impl<B: DescriptorBackend> NativeHost<B> {
    /// Writes the null texture views into `heap`, whose title entries and view pairs end below
    /// them ([`addr::fits`], which [`Self::write_null_buffers`] has checked), and their kinds into
    /// its view-stride table `pages`, made with the view-kind words.
    pub(super) fn write_null_textures(&self, heap: &NativeHeap<B>, pages: &Pages<B>) -> Result<(), String> {
        let mut made = self.null_textures.borrow_mut();
        if made.is_none() {
            *made = Some(NullTextures::make(&self.backend)?);
        }
        let textures = made.as_ref().expect("made above");
        for (&kind, texture) in KINDS.iter().zip(&textures.views) {
            let index = null_texture_view(kind) as usize;
            self.backend.write_texture(&heap.heap, index, texture, 0.0);
            pages.write_at(VIEW_KINDS as usize + index, &[kind]);
        }
        Ok(())
    }
}
