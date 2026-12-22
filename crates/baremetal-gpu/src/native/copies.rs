//! Texture copies (`CopyResource`, `CopyTextureRegion`, `ResolveSubresource`), over any backend.
//!
//! [`TextureCopy`] is what the title's call says, checked and measured against the descriptions of
//! its resources, none of which needs the title lock. [`TextureCopy::record`] is the part that
//! does: it makes the host textures, and with a level one of them lacks, the texture again. The
//! lock's holder runs it at the call, or later for a call that did not wait ([`super::later`]).

use super::host::DescriptorBackend;
use super::list::NativeList;
use super::title::Title;
use baremetal_backend::resources::{Format, PresentBackend};

/// The texel a copy starts at in a title texture: which level and slice, and where in it.
#[derive(Clone, Copy, Debug)]
pub(super) struct Start {
    pub(super) mip: usize,
    pub(super) slice: usize,
    pub(super) origin: [usize; 3],
}

/// Texels in rows in title memory.
#[derive(Clone, Copy, Debug)]
pub(super) struct Rows {
    pub(super) address: u64,
    pub(super) len: usize,
    pub(super) row_pitch: usize,
    pub(super) slice_pitch: usize,
}

/// One copy; the title's textures by the address of their resource object.
pub(super) enum TextureCopy {
    /// The levels both have, by size, in the slices both have.
    Whole {
        src: usize,
        dst: usize,
        sizes: Vec<[usize; 3]>,
        slices: usize,
        /// Whether texels of the first host format copy into the second.
        formats: fn(Format, Format) -> bool,
    },
    Region {
        src: (usize, Start),
        dst: (usize, Start),
        size: [usize; 3],
    },
    FromRows {
        src: Rows,
        dst: (usize, Start),
        size: [usize; 3],
    },
    ToRows {
        src: (usize, Start),
        dst: Rows,
        size: [usize; 3],
    },
}

/// What became of a copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Copied {
    /// The host cannot make one of the textures, or copy between the two.
    Refused,
    /// It names a level its host texture was made without and cannot be given
    /// (`Title::copy_level`, which counts it).
    Skipped,
    Recorded,
}

/// The host levels of the source and the destination of a [`TextureCopy::Region`].
pub(super) type Levels = (Option<usize>, Option<usize>);

impl TextureCopy {
    /// The texture it writes.
    pub(super) fn writes(&self) -> Option<usize> {
        match *self {
            TextureCopy::Whole { dst, .. }
            | TextureCopy::Region { dst: (dst, _), .. }
            | TextureCopy::FromRows { dst: (dst, _), .. } => Some(dst),
            TextureCopy::ToRows { .. } => None,
        }
    }

    /// By the lock's holder: records the copy at the end of `list`. The texture it writes is the
    /// GPU's from here on. `seen` is shown the host levels of a region.
    pub(super) fn record<B: PresentBackend + DescriptorBackend>(
        &self,
        t: &mut Title<B>,
        list: &mut NativeList<B>,
        seen: impl FnOnce(&Title<B>, Levels),
    ) -> Copied {
        let copied = self.record_commands(t, list, seen);
        if copied == Some(Copied::Recorded)
            && let Some(dst) = self.writes()
        {
            t.gpu_written(dst);
        }
        copied.unwrap_or(Copied::Refused)
    }

    /// `None`: a texture the host cannot make.
    fn record_commands<B: PresentBackend + DescriptorBackend>(
        &self,
        t: &mut Title<B>,
        list: &mut NativeList<B>,
        seen: impl FnOnce(&Title<B>, Levels),
    ) -> Option<Copied> {
        match self {
            TextureCopy::Whole {
                src,
                dst,
                sizes,
                slices,
                formats,
            } => {
                let (src, dst) = (*src, *dst);
                t.texture_of(src)?;
                t.texture_of(dst)?;
                if !formats(t.format_of(src)?, t.format_of(dst)?) {
                    return Some(Copied::Refused);
                }
                // Host levels first: a level a host texture was made without may give it all of
                // them, and so another texture.
                let levels: Vec<Levels> = (0..sizes.len())
                    .map(|mip| (t.copy_level(src, mip), t.copy_level(dst, mip)))
                    .collect();
                let (from, to) = (t.texture_of(src)?, t.texture_of(dst)?);
                for slice in 0..*slices {
                    for (&size, &levels) in sizes.iter().zip(&levels) {
                        let (Some(src_mip), Some(dst_mip)) = levels else {
                            continue;
                        };
                        let start = [0; 3];
                        list.copy_texture_region(
                            &from, src_mip, slice, start, size, &to, dst_mip, slice, start,
                        );
                    }
                }
            }
            TextureCopy::Region { src, dst, size } => {
                let ((src, from), (dst, to)) = (*src, *dst);
                t.texture_of(src)?;
                t.texture_of(dst)?;
                let levels = (t.copy_level(src, from.mip), t.copy_level(dst, to.mip));
                seen(t, levels);
                let (Some(src_mip), Some(dst_mip)) = levels else {
                    return Some(Copied::Skipped);
                };
                list.copy_texture_region(
                    &t.texture_of(src)?,
                    src_mip,
                    from.slice,
                    from.origin,
                    *size,
                    &t.texture_of(dst)?,
                    dst_mip,
                    to.slice,
                    to.origin,
                );
            }
            TextureCopy::FromRows { src, dst, size } => {
                let (dst, to) = *dst;
                t.texture_of(dst)?;
                let Some(dst_mip) = t.copy_level(dst, to.mip) else {
                    return Some(Copied::Skipped);
                };
                list.copy_buffer_to_texture(
                    src.address,
                    src.len,
                    src.row_pitch,
                    src.slice_pitch,
                    *size,
                    &t.texture_of(dst)?,
                    dst_mip,
                    to.slice,
                    to.origin,
                );
            }
            TextureCopy::ToRows { src, dst, size } => {
                let (src, from) = *src;
                t.texture_of(src)?;
                let Some(src_mip) = t.copy_level(src, from.mip) else {
                    return Some(Copied::Skipped);
                };
                list.copy_texture_to_buffer(
                    &t.texture_of(src)?,
                    src_mip,
                    from.slice,
                    from.origin,
                    *size,
                    dst.address,
                    dst.len,
                    dst.row_pitch,
                    dst.slice_pitch,
                );
            }
        }
        Some(Copied::Recorded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::host::mirror_tests::Recording;
    use crate::native::off_lock::tests::*;

    fn start(mip: usize, slice: usize) -> Start {
        Start {
            mip,
            slice,
            origin: [mip + 1, slice + 2, 0],
        }
    }

    const SIZE: [usize; 3] = [4, 5, 1];

    fn region(src: usize, mip: usize, dst: usize, to: usize) -> TextureCopy {
        TextureCopy::Region {
            src: (src, start(mip, 1)),
            dst: (dst, start(to, 2)),
            size: SIZE,
        }
    }

    /// What copying `copy` records, the host textures by number.
    fn recorded(t: &mut Title<Recording>, copy: &TextureCopy) -> (Copied, Vec<Seen>) {
        let mut list = List::default();
        let done = copy.record(t, &mut list.title.list, |_, _| ());
        (done, list.commands(t, |texture| **texture))
    }

    /// Sampled textures of 3 levels and 4 slices under `keys`, their host textures numbered from
    /// 1 in this order.
    fn world(keys: &[usize]) -> World {
        let mut w = World::new();
        for (place, &key) in keys.iter().enumerate() {
            w.title.texture_created(key, info_in(place, Kind::Sampled));
            w.title.realize(key);
        }
        w
    }

    /// The host makes texture `key` again without its top level.
    fn drop_top(t: &mut Title<Recording>, key: usize) {
        let desc = info(Kind::Sampled).host_desc_without(1).unwrap();
        assert!(t.replace_levels(key, 1, &desc, 0).is_some());
    }

    #[test]
    fn a_copy_names_the_host_textures_and_makes_its_target_the_gpus() {
        let _one = one();
        let keys = keys(4);
        let mut w = world(&keys);
        let t = &mut w.title;
        let (from, to) = ([3, 3, 0], [2, 4, 0]);
        let copied = Seen::Copy {
            src: Ok((1, 2, 1, from)),
            dst: Ok((2, 1, 2, to)),
            size: SIZE,
        };
        let copy = region(keys[0], 2, keys[1], 1);
        assert_eq!(recorded(t, &copy), (Copied::Recorded, vec![copied]));
        assert_eq!(copy.writes(), Some(keys[1]));

        let rows = Rows {
            address: 0x1234,
            len: 99,
            row_pitch: 16,
            slice_pitch: 80,
        };
        let copy = TextureCopy::FromRows {
            src: rows,
            dst: (keys[2], start(1, 2)),
            size: SIZE,
        };
        let copied = Seen::Copy {
            src: Err((0x1234, 99, 16, 80)),
            dst: Ok((3, 1, 2, to)),
            size: SIZE,
        };
        assert_eq!(recorded(t, &copy), (Copied::Recorded, vec![copied]));
        assert_eq!(copy.writes(), Some(keys[2]));

        let copy = TextureCopy::ToRows {
            src: (keys[3], start(2, 1)),
            dst: rows,
            size: SIZE,
        };
        let copied = Seen::Copy {
            src: Ok((4, 2, 1, from)),
            dst: Err((0x1234, 99, 16, 80)),
            size: SIZE,
        };
        assert_eq!(recorded(t, &copy), (Copied::Recorded, vec![copied]));
        assert_eq!(copy.writes(), None);
        let written = keys.iter().map(|&k| t.written_by_gpu(k));
        assert_eq!(written.collect::<Vec<_>>(), [false, true, true, false]);
    }

    #[test]
    fn a_whole_copy_is_every_level_of_every_slice() {
        let _one = one();
        let keys = keys(2);
        let mut w = world(&keys);
        let sizes = vec![[64, 64, 1], [32, 32, 1]];
        let mut copy = TextureCopy::Whole {
            src: keys[0],
            dst: keys[1],
            sizes: sizes.clone(),
            slices: 2,
            formats: |_, _| false,
        };
        assert_eq!(recorded(&mut w.title, &copy), (Copied::Refused, vec![]));
        assert!(!w.title.written_by_gpu(keys[1]));
        if let TextureCopy::Whole { formats, .. } = &mut copy {
            *formats = |a, b| a == b;
        }
        let at = |texture, mip, slice| Ok((texture, mip, slice, [0; 3]));
        let all = [(0, 0), (0, 1), (1, 0), (1, 1)].map(|(slice, mip)| Seen::Copy {
            src: at(1, mip, slice),
            dst: at(2, mip, slice),
            size: sizes[mip],
        });
        let (done, copied) = recorded(&mut w.title, &copy);
        assert_eq!((done, copied), (Copied::Recorded, Vec::from(all)));
        assert!(w.title.written_by_gpu(keys[1]));
    }

    /// A level the host texture was made without gives it all of them, and so another texture,
    /// which every part of the copy names. Where that cannot be, nothing is copied.
    #[test]
    fn a_copy_of_a_level_the_host_left_off() {
        let _one = one();
        let keys = keys(4);
        let mut w = world(&keys[..3]);
        let t = &mut w.title;
        // Host textures 1 to 3 are the first made; 4 is the first key's without its top level.
        drop_top(t, keys[0]);
        let mut levels = None;
        let mut list = List::default();
        let copy = region(keys[0], 2, keys[1], 0);
        let done = copy.record(t, &mut list.title.list, |_, seen| levels = Some(seen));
        assert_eq!((done, levels), (Copied::Recorded, Some((Some(1), Some(0)))));
        let names = |seen: &[Seen]| -> Vec<(usize, usize, usize, usize)> {
            let ends = seen.iter().map(|seen| match seen {
                Seen::Copy {
                    src: Ok(src),
                    dst: Ok(dst),
                    ..
                } => (src.0, src.1, dst.0, dst.1),
                _ => unreachable!(),
            });
            ends.collect()
        };
        let seen = list.commands(t, |texture| **texture);
        assert_eq!(names(&seen), [(4, 1, 2, 0)]);
        // Level 0 is named: host texture 5 has every level.
        let (done, seen) = recorded(t, &region(keys[0], 0, keys[1], 0));
        assert_eq!((done, names(&seen)), (Copied::Recorded, vec![(5, 0, 2, 0)]));
        // A whole copy that finds that out at its first level.
        drop_top(t, keys[0]);
        let whole = TextureCopy::Whole {
            src: keys[0],
            dst: keys[1],
            sizes: vec![[64, 64, 1], [32, 32, 1]],
            slices: 1,
            formats: |a, b| a == b,
        };
        let (done, seen) = recorded(t, &whole);
        assert_eq!(done, Copied::Recorded);
        assert_eq!(names(&seen), [(7, 0, 2, 0), (7, 1, 2, 1)]);

        // What the GPU wrote is not in title memory, which would fill the new texture.
        drop_top(t, keys[0]);
        t.gpu_owned_by_barrier(keys[0]);
        let copy = region(keys[0], 0, keys[2], 0);
        assert_eq!(recorded(t, &copy), (Copied::Skipped, vec![]));
        assert!(!t.written_by_gpu(keys[2]));
        let to = TextureCopy::FromRows {
            src: Rows {
                address: 0,
                len: 1,
                row_pitch: 1,
                slice_pitch: 1,
            },
            dst: (keys[0], start(0, 0)),
            size: SIZE,
        };
        assert_eq!(recorded(t, &to), (Copied::Skipped, vec![]));
        // No texture there.
        let copy = region(keys[2], 0, keys[3], 0);
        assert_eq!(recorded(t, &copy), (Copied::Refused, vec![]));
    }
}
