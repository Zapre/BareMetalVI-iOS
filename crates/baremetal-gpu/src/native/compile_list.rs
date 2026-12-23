//! The list of the title's pipeline creations that the compile-once stage makes (`compile_once`),
//! and its format, which is that of the record a PC run keeps of the title's creations: read on
//! the phone, cut on the PC (`examples/compile_once_list.rs`). Builds on every host.
//!
//! Two files. [`PIPELINES`]: the tag `VICPSOS1`, then each creation behind a little-endian u32
//! length: a count of shaders, each its stage number ([`STAGES`]) and the u64 of its container
//! hash; then whether it is a stream, and that stream's subobjects, each as its type, length and
//! data from +4 (an input layout's elements written out in place of its pointers). [`SHADERS`]:
//! the tag `VICPSHD1`, then each container behind its length. A container hash is the one the
//! host logs: the first 8 bytes of its BLAKE3. A reading ends at the first record cut short.

use super::state::Graphics;
use std::collections::HashMap;

/// The creations, and the containers they name.
pub const PIPELINES: &str = "created-pipelines.bin";
pub const SHADERS: &str = "created-shaders.bin";

const PIPELINES_TAG: &[u8; 8] = b"VICPSOS1";
const SHADERS_TAG: &[u8; 8] = b"VICPSHD1";
/// The stages a record names, by their number in it.
pub const STAGES: [&str; 8] = ["vertex", "pixel", "domain", "hull", "geometry", "compute", "amplification", "mesh"];
/// The input layout's subobject type: its data is written out in the list, not as the title's.
const INPUT_LAYOUT: u32 = 12;
/// A subobject is read from a copy at least this long: more than [`Graphics::read`] reads of any.
const SUBOBJECT_LEAST: usize = 512;

/// One listed creation: its shaders (stage, container hash as the host logs it) and, for a stream,
/// its subobjects (type, data from +4); `body` is its record as listed.
#[derive(Debug)]
pub struct Listed<'a> {
    pub body: &'a [u8],
    pub shaders: Vec<(&'static str, String)>,
    pub state: Option<Vec<(u32, &'a [u8])>>,
}

/// What the compile-once stage makes of a listed creation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Compute,
    Mesh,
}

impl Listed<'_> {
    /// A compute pipeline (one compute shader), a mesh pipeline (a stream with a mesh shader and at
    /// most a pixel one), or none: the host makes no pipeline of other stages
    /// (`glue::make_host_pipe`), and vertex pipelines depend on their draws.
    pub fn kind(&self) -> Option<Kind> {
        let count = |stage: &str| self.shaders.iter().filter(|s| s.0 == stage).count();
        match self.shaders.as_slice() {
            [("compute", _)] => Some(Kind::Compute),
            s if self.state.is_some() && count("mesh") == 1 && count("pixel") <= 1 && count("mesh") + count("pixel") == s.len() => {
                Some(Kind::Mesh)
            }
            _ => None,
        }
    }

    /// The container hash of its `stage` shader.
    pub fn shader(&self, stage: &str) -> Option<&str> {
        self.shaders.iter().find(|s| s.0 == stage).map(|s| s.1.as_str())
    }
}

/// The bodies of a list file behind `tag`, each behind its length; the reading ends at the first
/// that is cut short.
fn framed<'a>(file: &'a [u8], tag: &[u8; 8]) -> Vec<&'a [u8]> {
    let mut out = Vec::new();
    let Some(mut rest) = file.strip_prefix(tag.as_slice()) else { return out };
    while let Some((len, tail)) = rest.split_first_chunk::<4>() {
        let Some(body) = tail.get(..u32::from_le_bytes(*len) as usize) else { break };
        out.push(body);
        rest = &tail[body.len()..];
    }
    out
}

/// A list file of `bodies` behind `tag`.
fn frame<'a>(tag: &[u8; 8], bodies: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut out = tag.to_vec();
    for body in bodies {
        out.extend((body.len() as u32).to_le_bytes());
        out.extend(body);
    }
    out
}

fn listed(body: &[u8]) -> Option<Listed<'_>> {
    let (&count, mut rest) = body.split_first()?;
    let mut shaders = Vec::new();
    for _ in 0..count {
        let (&stage, tail) = rest.split_first()?;
        let (hash, tail) = tail.split_first_chunk::<8>()?;
        shaders.push((*STAGES.get(usize::from(stage))?, format!("{:016x}", u64::from_le_bytes(*hash))));
        rest = tail;
    }
    let (&stream, mut rest) = rest.split_first()?;
    let state = if stream == 0 {
        None
    } else {
        let mut subobjects = Vec::new();
        while let Some((kind, tail)) = rest.split_first_chunk::<4>() {
            let (len, tail) = tail.split_first_chunk::<4>()?;
            let data = tail.get(..u32::from_le_bytes(*len) as usize)?;
            subobjects.push((u32::from_le_bytes(*kind), data));
            rest = &tail[data.len()..];
        }
        Some(subobjects)
    };
    Some(Listed { body, shaders, state })
}

/// The creations of a [`PIPELINES`] file, in order, up to the first that does not read.
pub fn records(file: &[u8]) -> Vec<Listed<'_>> {
    framed(file, PIPELINES_TAG).into_iter().map_while(listed).collect()
}

/// A [`PIPELINES`] file of these creations' records.
pub fn records_file<'a>(listed: impl IntoIterator<Item = &'a Listed<'a>>) -> Vec<u8> {
    frame(PIPELINES_TAG, listed.into_iter().map(|l| l.body))
}

/// The containers of a [`SHADERS`] file by their hash as the host logs it.
pub fn containers(file: &[u8]) -> HashMap<String, &[u8]> {
    framed(file, SHADERS_TAG).into_iter().map(|c| (blake3::hash(c).to_hex()[..16].to_owned(), c)).collect()
}

/// A [`SHADERS`] file of `containers`.
pub fn containers_file<'a>(containers: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    frame(SHADERS_TAG, containers)
}

/// The graphics state of a stream's listed subobjects, read as the title's stream is
/// (`pipeline::read_stream`); `None` with an input layout, which the list writes out in place of
/// its pointers (no mesh pipeline has one).
pub fn graphics(state: &[(u32, &[u8])]) -> Option<Graphics> {
    let mut g = Graphics::default();
    for &(kind, data) in state {
        if kind == INPUT_LAYOUT {
            return None;
        }
        let mut subobject = kind.to_le_bytes().to_vec();
        subobject.extend_from_slice(data);
        subobject.resize(subobject.len().max(SUBOBJECT_LEAST), 0);
        // SAFETY: a whole subobject of `kind` without pointers, zeros past its data up to more
        // than any kind is read for.
        unsafe { g.read(kind, subobject.as_ptr()) };
    }
    Some(g)
}

/// [`graphics`] of a stream with an input layout too: the list has the layout as a count, then an
/// element's name behind its length and the six words that follow the name's pointer in
/// `D3D12_INPUT_ELEMENT_DESC`. `None` where that is cut short.
pub fn graphics_with_inputs(state: &[(u32, &[u8])]) -> Option<Graphics> {
    let plain: Vec<(u32, &[u8])> = state.iter().copied().filter(|s| s.0 != INPUT_LAYOUT).collect();
    let mut g = graphics(&plain)?;
    let Some(&(_, mut rest)) = state.iter().rev().find(|s| s.0 == INPUT_LAYOUT) else { return Some(g) };
    let mut take = |n: usize| -> Option<&[u8]> {
        let (head, tail) = (rest.get(..n)?, rest.get(n..)?);
        rest = tail;
        Some(head)
    };
    let number = |b: &[u8]| u32::from_le_bytes(b.try_into().expect("four bytes"));
    let count = number(take(4)?);
    let (mut names, mut words) = (Vec::new(), Vec::new());
    for _ in 0..count {
        let len = number(take(4)?) as usize;
        names.push(std::ffi::CString::new(take(len)?).ok()?);
        words.push(take(24)?.to_vec());
    }
    let mut elements: Vec<u8> = Vec::new();
    for (name, words) in names.iter().zip(&words) {
        elements.extend((name.as_ptr() as u64).to_le_bytes());
        elements.extend(words);
    }
    let mut subobject = vec![0u8; SUBOBJECT_LEAST];
    subobject[..4].copy_from_slice(&INPUT_LAYOUT.to_le_bytes());
    subobject[8..16].copy_from_slice(&(elements.as_ptr() as u64).to_le_bytes());
    subobject[16..20].copy_from_slice(&count.to_le_bytes());
    // SAFETY: an input layout of `count` elements that live through the call, as their names do;
    // the reader copies what it keeps.
    unsafe { g.read(INPUT_LAYOUT, subobject.as_ptr()) };
    Some(g)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An input layout in the list's form reads as the title's own does.
    #[test]
    fn a_listed_input_layout_is_read_with_its_names_formats_and_offsets() {
        let mut layout = 2u32.to_le_bytes().to_vec();
        // R32G32B32_FLOAT at 0 of slot 1, then R8G8B8A8_UNORM appended, a step an instance.
        for (name, words) in [("POSITION", [0u32, 6, 1, 0, 0, 0]), ("TEXCOORD", [3, 28, 1, u32::MAX, 1, 1])] {
            layout.extend((name.len() as u32).to_le_bytes());
            layout.extend(name.as_bytes());
            words.iter().for_each(|w| layout.extend(w.to_le_bytes()));
        }
        let depth = 40u32.to_le_bytes();
        let g = graphics_with_inputs(&[(16, &depth), (INPUT_LAYOUT, &layout)]).expect("reads");
        let seen: Vec<_> = g.inputs().iter().map(|i| (i.name.as_str(), i.index, i.format, i.slot, i.offset, i.per_instance)).collect();
        assert_eq!(seen, [("POSITION", 0, 6, 1, 0, false), ("TEXCOORD", 3, 28, 1, 12, true)]);
        assert_eq!(g.depth_format(), Ok(Some(Format::D32Float)));
        assert!(graphics_with_inputs(&[(INPUT_LAYOUT, &layout[..layout.len() - 1])]).is_none(), "cut short");
        assert!(graphics(&[(INPUT_LAYOUT, &layout)]).is_none(), "the mesh list still refuses one");
    }
    use baremetal_backend::resources::{Cull, Format};

    /// A record: its shaders (stage number, hash), then its subobjects (type, words) if a stream.
    fn record(shaders: &[(u8, u64)], state: Option<&[(u32, &[u32])]>) -> Vec<u8> {
        let mut out = vec![shaders.len() as u8];
        for &(stage, hash) in shaders {
            out.push(stage);
            out.extend(hash.to_le_bytes());
        }
        out.push(u8::from(state.is_some()));
        for &(kind, words) in state.unwrap_or_default() {
            out.extend(kind.to_le_bytes());
            out.extend((4 * words.len() as u32).to_le_bytes());
            words.iter().for_each(|w| out.extend(w.to_le_bytes()));
        }
        out
    }

    #[test]
    fn a_list_reads_as_the_pc_writes_it_and_says_what_each_creation_makes() {
        let (compute, mesh, pixel) = (0x0001_6378_f245_f610u64, 0xbea2_37f1_6913_71df, 0x23a0_4b50_4b45_5885);
        // Rasterizer: solid, no culling; one target RGBA8; depth D32.
        let mut formats = [0u32; 9];
        formats[0] = 28;
        formats[8] = 1;
        let state: &[(u32, &[u32])] = &[(10, &[3, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0]), (15, &formats), (16, &[40])];
        let bodies = [
            record(&[(5, compute)], None),
            record(&[(7, mesh), (1, pixel)], Some(state)),
            // Vertex and pixel, with an input layout: not made here.
            record(&[(0, 7), (1, pixel)], Some(&[(12, &[0])])),
            // Amplification beside a mesh shader; a mesh pipeline that names no targets.
            record(&[(6, 8), (7, mesh)], Some(&[])),
            record(&[(7, mesh)], Some(&[(10, &[3, 3, 0, 0, 0, 0, 1, 0, 0, 0, 0])])),
            // A mesh shader that is no stream: not a creation the host makes as a mesh pipeline.
            record(&[(7, mesh)], None),
        ];
        let mut list = frame(PIPELINES_TAG, bodies.iter().map(Vec::as_slice));
        // One cut short by a kill: the reading ends there.
        list.extend(100u32.to_le_bytes());
        list.extend([5u8; 10]);
        let listed = records(&list);
        assert_eq!(listed.len(), 6);
        let kinds: Vec<_> = listed.iter().map(Listed::kind).collect();
        assert_eq!(kinds, [Some(Kind::Compute), Some(Kind::Mesh), None, None, Some(Kind::Mesh), None]);
        assert_eq!(listed[0].shader("compute"), Some("00016378f245f610"));
        assert_eq!((listed[1].shader("mesh"), listed[1].shader("pixel")), (Some("bea237f1691371df"), Some("23a04b504b455885")));

        let g = graphics(listed[1].state.as_deref().unwrap()).unwrap();
        assert!(g.names_targets());
        assert_eq!(g.cull(), Cull::None);
        assert_eq!(g.color_formats(), Ok(vec![Format::Rgba8Unorm]));
        assert_eq!(g.depth_format(), Ok(Some(Format::D32Float)));
        let g = graphics(listed[4].state.as_deref().unwrap()).unwrap();
        assert!(!g.names_targets(), "its targets come from the draw");
        assert_eq!(g.cull(), Cull::Back);
        assert!(graphics(listed[2].state.as_deref().unwrap()).is_none(), "an input layout");

        // Written back, a cut of the list reads as the same records.
        let cut = records_file([&listed[1], &listed[0]]);
        let again = records(&cut);
        assert_eq!(again.iter().map(|l| l.body).collect::<Vec<_>>(), [&bodies[1][..], &bodies[0][..]]);

        // A record that does not read ends the list; another tag is no list.
        let bad = [record(&[(5, 1)], None), vec![1, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0], record(&[(5, 2)], None)];
        assert_eq!(records(&frame(PIPELINES_TAG, bad.iter().map(Vec::as_slice))).len(), 1);
        assert!(records(&frame(SHADERS_TAG, bodies.iter().map(Vec::as_slice))).is_empty());
    }

    #[test]
    fn containers_are_found_by_the_hash_the_host_logs() {
        let (a, b) = (&b"DXBC one container"[..], &b"DXBC another"[..]);
        let shaders = containers_file([a, b]);
        let found = containers(&shaders);
        assert_eq!(found.len(), 2);
        assert_eq!(found[&blake3::hash(a).to_hex()[..16]], a);
        assert_eq!(found[&blake3::hash(b).to_hex()[..16]], b);
        assert!(containers(&frame(PIPELINES_TAG, [a])).is_empty());
    }
}
