//! Libraries converted ahead of time, for a host that cannot load the shader converter.
//!
//! An iOS app cannot load `libmetalirconverter`, so a phone converts nothing: the library cache
//! ([`crate::disk`]) is filled on a PC, where Apple's converter for Windows has the same C API
//! (`examples/prebake.rs`), and shipped with the app. This module is what both sides share:
//!
//! - [`Manifest`]: a file in the cache folder that names the converter identity, GPU family and
//!   iOS version the libraries were made with. They are part of every cache key
//!   (`msc::library_key`), so the phone must use the same ones ([`crate::msc::Msc::prebuilt`]).
//! - [`layout_of`]: the root layout a translated shader is converted with, from the shader alone.
//! - [`note_miss`] and [`read_miss`]: a library the phone asked for and did not find is written
//!   out (its DXIL and how it was to be converted) under `<cache>/missing`. That folder goes back
//!   to the PC, which converts what is in it for the next build: translations a run makes that
//!   the PC did not foresee (variants chosen at a draw) arrive this way.

use std::path::{Path, PathBuf};

use baremetal_backend::backend::{RootLayout, RootParam};

/// The manifest's file name in the cache folder.
pub const MANIFEST: &str = "PREBUILT";
/// The folder of [`note_miss`]'s records, in the cache folder.
pub const MISSING: &str = "missing";

/// What the libraries of a prebuilt cache were made with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    /// The converter's identity in the cache keys: a fixed text, not the library file's path.
    pub id: String,
    /// `IRGPUFamily` (1010: Apple10).
    pub family: u32,
    /// The iOS major version the libraries target.
    pub ios: u32,
    /// The translator's options as the PC had them (`Debug` text), for the phone to compare
    /// with its own: other options make other DXIL, and no library is found.
    pub options: String,
}

impl Manifest {
    pub fn write(&self, dir: &Path) -> std::io::Result<()> {
        let text = format!("v1\nid={}\nfamily={}\nios={}\noptions={}\n", self.id, self.family, self.ios, self.options);
        std::fs::write(dir.join(MANIFEST), text)
    }

    /// The manifest of the cache in `dir`, if it has a readable one.
    pub fn read(dir: &Path) -> Option<Manifest> {
        let text = std::fs::read_to_string(dir.join(MANIFEST)).ok()?;
        let mut lines = text.lines();
        if lines.next()? != "v1" {
            return None;
        }
        let field = |name: &str| text.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix('=')).map(str::to_owned);
        Some(Manifest {
            id: field("id")?,
            family: field("family")?.parse().ok()?,
            ios: field("ios")?.parse().ok()?,
            options: field("options").unwrap_or_default(),
        })
    }
}

/// The root signature a translated shader is converted with, as the native host lays its
/// arguments out (`baremetal_gpu`'s `Binding::layout`, which this mirrors field for field: the
/// user-data block, the root views in the order constant, read, written, the page table, the view
/// addresses, the lock words). `None`: the shader has no arguments.
pub fn layout_of(shader: &baremetal_shader::emit::HostShader) -> Option<RootLayout> {
    use baremetal_shader::emit::{MEMORY_SPACE, ROOT_CBV_SPACE, USER_DATA_SPACE, VIEW_WRITES};
    let mut params = Vec::new();
    let dwords = shader.user_data_dwords();
    if dwords > 0 {
        params.push(RootParam::Constants { register: 0, space: USER_DATA_SPACE, dwords });
    }
    let view = |r: &u8| (u32::from(*r), ROOT_CBV_SPACE);
    params.extend(shader.root_cbvs.iter().map(view).map(|(register, space)| RootParam::Cbv { register, space }));
    params.extend(shader.root_srvs.iter().map(view).map(|(register, space)| RootParam::Srv { register, space }));
    params.extend(shader.root_uavs.iter().map(view).map(|(register, space)| RootParam::Uav { register, space }));
    if shader.memory {
        params.push(RootParam::Srv { register: 0, space: MEMORY_SPACE });
    }
    if shader.view_addresses {
        params.push(RootParam::Srv { register: 1, space: MEMORY_SPACE });
    }
    if shader.view_marks {
        params.push(RootParam::Uav { register: VIEW_WRITES, space: MEMORY_SPACE });
    }
    // The pages its lookups reach (`Options::memory_uses`), last.
    if shader.memory_writes {
        params.push(RootParam::Uav { register: 0, space: MEMORY_SPACE });
    }
    let static_samplers: Vec<[u32; 10]> = shader
        .static_samplers
        .iter()
        .map(|s| {
            let [u, v, w] = s.address;
            [s.filter_for_host(false), u, v, w, s.mip_lod_bias.to_bits(), s.max_anisotropy, s.comparison, s.border, s.min_lod.to_bits(), s.max_lod.to_bits()]
        })
        .collect();
    (!params.is_empty() || !static_samplers.is_empty()).then(|| RootLayout { params, bounds_checked: true, static_samplers })
}

/// A conversion a converter-less host asked for and did not find.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Miss {
    pub dxil: Vec<u8>,
    pub layout: Option<RootLayout>,
    pub dual_source: bool,
    /// Asked for with its mesh reflection (`Msc::convert_mesh_with`).
    pub mesh: bool,
}

pub(crate) fn describe(layout: Option<&RootLayout>, dual_source: bool, mesh: bool) -> String {
    let mut text = format!("v1 dual={} mesh={}\n", u8::from(dual_source), u8::from(mesh));
    let Some(l) = layout else {
        text.push_str("none\n");
        return text;
    };
    text.push_str(&format!("bounds={}\n", u8::from(l.bounds_checked)));
    for p in &l.params {
        text.push_str(&match *p {
            RootParam::Constants { register, space, dwords } => format!("c {register} {space} {dwords}\n"),
            RootParam::Cbv { register, space } => format!("b {register} {space}\n"),
            RootParam::Srv { register, space } => format!("t {register} {space}\n"),
            RootParam::Uav { register, space } => format!("u {register} {space}\n"),
        });
    }
    for s in &l.static_samplers {
        text.push_str(&format!("s {}\n", s.map(|w| w.to_string()).join(" ")));
    }
    text
}

/// Writes the conversion that key `key` stands for under `<dir>/missing`, once: `<key>.dxil` and
/// `<key>.txt` (the layout, a line a parameter). Failures are ignored: the miss is logged by the
/// refusal that follows, and a full disk must not stop a frame.
pub fn note_miss(dir: &Path, key: &str, dxil: &[u8], layout: Option<&RootLayout>, dual_source: bool, mesh: bool) {
    let folder = dir.join(MISSING);
    let text = folder.join(format!("{key}.txt"));
    if text.exists() || std::fs::create_dir_all(&folder).is_err() {
        return;
    }
    let written = std::fs::write(folder.join(format!("{key}.dxil")), dxil).is_ok()
        && std::fs::write(&text, describe(layout, dual_source, mesh)).is_ok();
    // One line a library, at its first miss: what to look for in the log of a boot that shows
    // nothing. The refusal that follows names the shader it belongs to.
    tracing::warn!(
        "metal: prebuilt library missing: {} ({} bytes of DXIL{}{}); {}",
        &key[..key.len().min(16)],
        dxil.len(),
        if mesh { ", mesh" } else { "" },
        if dual_source { ", dual-source" } else { "" },
        if written {
            format!("noted in {} for the next prebake --misses", folder.display())
        } else {
            format!("and {} could not be written", folder.display())
        }
    );
}

/// The record [`note_miss`] wrote as `<stem>.dxil` and `<stem>.txt`.
pub fn read_miss(text_file: &Path) -> Option<Miss> {
    let text = std::fs::read_to_string(text_file).ok()?;
    let dxil = std::fs::read(text_file.with_extension("dxil")).ok()?;
    let mut lines = text.lines();
    let head = lines.next()?;
    let flag = |name: &str| head.split(' ').find_map(|w| w.strip_prefix(name)).map(|v| v == "1");
    if !head.starts_with("v1 ") {
        return None;
    }
    let (dual_source, mesh) = (flag("dual=")?, flag("mesh=")?);
    let mut layout = None;
    for line in lines {
        let mut words = line.split(' ');
        let kind = words.next()?;
        if kind == "none" {
            break;
        }
        let l = layout.get_or_insert_with(RootLayout::default);
        if let Some(v) = kind.strip_prefix("bounds=") {
            l.bounds_checked = v == "1";
            continue;
        }
        let numbers: Vec<u32> = words.map(|w| w.parse().ok()).collect::<Option<_>>()?;
        match (kind, numbers.as_slice()) {
            ("c", &[register, space, dwords]) => l.params.push(RootParam::Constants { register, space, dwords }),
            ("b", &[register, space]) => l.params.push(RootParam::Cbv { register, space }),
            ("t", &[register, space]) => l.params.push(RootParam::Srv { register, space }),
            ("u", &[register, space]) => l.params.push(RootParam::Uav { register, space }),
            ("s", words) => l.static_samplers.push(words.try_into().ok()?),
            _ => return None,
        }
    }
    Some(Miss { dxil, layout, dual_source, mesh })
}

/// The `.txt` records under `<dir>/missing`.
pub fn misses(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir.join(MISSING)) else { return Vec::new() };
    let mut files: Vec<PathBuf> =
        entries.filter_map(|e| Some(e.ok()?.path())).filter(|p| p.extension().is_some_and(|x| x == "txt")).collect();
    files.sort();
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_miss_reads_back_as_it_was_noted() {
        let dir = tempfile::tempdir().unwrap();
        let layout = RootLayout {
            params: vec![
                RootParam::Constants { register: 0, space: 0, dwords: 12 },
                RootParam::Cbv { register: 3, space: 1 },
                RootParam::Srv { register: 255, space: 1 },
                RootParam::Uav { register: 7, space: 2 },
            ],
            bounds_checked: true,
            static_samplers: vec![[0x15, 1, 1, 1, 0, 1, 0, 0, 0, 0x7f7f_ffff]],
        };
        note_miss(dir.path(), "k1", b"dxil bytes", Some(&layout), true, false);
        note_miss(dir.path(), "k2", b"mesh", None, false, true);
        // A second note of the same key changes nothing.
        note_miss(dir.path(), "k1", b"other", None, false, false);
        let files = misses(dir.path());
        assert_eq!(files.len(), 2);
        let first = read_miss(&files[0]).unwrap();
        assert_eq!(first, Miss { dxil: b"dxil bytes".to_vec(), layout: Some(layout), dual_source: true, mesh: false });
        let second = read_miss(&files[1]).unwrap();
        assert_eq!(second, Miss { dxil: b"mesh".to_vec(), layout: None, dual_source: false, mesh: true });
    }

    #[test]
    fn a_manifest_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let m = Manifest { id: "msc 4.0.3 windows".into(), family: 1010, ios: 26, options: "Options { wave32_host: true }".into() };
        m.write(dir.path()).unwrap();
        assert_eq!(Manifest::read(dir.path()), Some(m));
        assert_eq!(Manifest::read(&dir.path().join("absent")), None);
    }
}
