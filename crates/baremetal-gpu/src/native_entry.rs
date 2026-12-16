//! The native host's translation entries alone: their key ([`build`], [`native_key`], [`ID`] and
//! [`VERSION`] for the content-addressed cache), their encoding ([`encode`], [`decode`]) and their
//! seal. A run's cache (`shader_cache`) and the PC's translation map tool
//! (`baremetal-metal/examples/translation_map.rs`, which builds this file too) both make entries
//! here, so the phone reads what the PC made byte for byte. This file's text is part of the key:
//! changing it makes every entry new. It uses nothing of this crate.

use std::sync::OnceLock;

use baremetal_pipeline::Converter;
use baremetal_shader::emit::{HostShader, StaticSampler, UserData};
use baremetal_shader::{HwStage, RootType};

/// The content-addressed cache's name for the native host's entries.
pub const ID: &str = "shader.dxil";
/// Its version: the build key in the input does the versioning.
pub const VERSION: u32 = 1;

/// A converter that only names entries ([`ID`], [`VERSION`]) for their keys.
struct KeyOnly;

impl Converter for KeyOnly {
    fn id(&self) -> &'static str {
        ID
    }
    fn version(&self) -> u32 {
        VERSION
    }
    fn convert(&self, _: &[u8]) -> anyhow::Result<Vec<u8>> {
        anyhow::bail!("names entries only")
    }
}

/// The name of this translator's folders: of the native host's cache, and of the translation map.
pub fn build_folder() -> String {
    blake3::Hash::from(*build()).to_hex()[..16].to_string()
}

/// The native host's cache entry for `container` translated with `settings` (the text of its
/// options, as `shader_cache::native_shader` is given it) by `translate`: its path under a translator's folder
/// (`xx/yyyy...`, as the cache and the map name it) and its bytes. For the translation map.
pub fn map_entry(
    container: &[u8],
    settings: &str,
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> (String, Vec<u8>) {
    (map_name(container, settings), seal(encode(&translate(container))))
}

/// [`map_entry`]'s path alone, without translating.
pub fn map_name(container: &[u8], settings: &str) -> String {
    let input = [&native_key(settings)[..], container].concat();
    let hex = baremetal_pipeline::CacheKey::new(&KeyOnly, &input).to_hex();
    format!("{}/{}", &hex[..2], &hex[2..])
}

/// The native host's build key for translations made with `settings`: [`build`] and the settings.
pub fn native_key(settings: &str) -> [u8; 32] {
    *blake3::Hasher::new().update(build()).update(settings.as_bytes()).finalize().as_bytes()
}

/// What a translation depends on besides its container: the translator
/// (`baremetal_shader::SOURCE_HASH`: its sources, manifest, the lock file and
/// the compiler), the entry's encoding (this file's text) and the
/// translation settings: the loop limit, which a diagnostics build can
/// change at run time, and the translator's environment switches
/// ([`baremetal_shader::emit::TRANSLATION_SWITCHES`]).
pub fn build() -> &'static [u8; 32] {
    static BUILD: OnceLock<[u8; 32]> = OnceLock::new();
    BUILD.get_or_init(|| {
        let limit = baremetal_shader::emit::loop_limit();
        if limit != baremetal_shader::emit::DEFAULT_LOOP_LIMIT {
            tracing::warn!(
                limit,
                "BAREMETAL_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        let switches = baremetal_shader::emit::translation_switches();
        if !switches.is_empty() {
            tracing::warn!(
                switches = switches.trim_end().replace('\n', " "),
                "translation switches set: translations are cached apart from those made without them"
            );
        }
        key(baremetal_shader::SOURCE_HASH, ENCODING, limit, switches)
    })
}

/// This file, whose `encode` and `decode` define the entries.
const ENCODING: &[u8] = include_bytes!("native_entry.rs");

fn key(translator: &str, encoding: &[u8], limit: u32, switches: &str) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(translator.as_bytes());
    h.update(blake3::hash(encoding).as_bytes());
    h.update(&limit.to_le_bytes());
    h.update(switches.as_bytes());
    *h.finalize().as_bytes()
}

const MAGIC: &[u8; 4] = b"VSH2";
/// A container that does not translate: the reason follows.
const REFUSED: &[u8; 4] = b"VSHE";
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

/// Little-endian words and length-prefixed lists; a refusal is its
/// reason's text.
pub fn encode(translation: &Result<HostShader, String>) -> Vec<u8> {
    let s = match translation {
        Ok(s) => s,
        Err(reason) => return [REFUSED.as_slice(), reason.as_bytes()].concat(),
    };
    // Every field by name: a field added to `HostShader` must be added here
    // (and to `decode`).
    let HostShader {
        stage,
        dxil,
        user_data,
        samplers,
        static_samplers,
        root_cbvs,
        root_srvs,
        root_uavs,
        memory,
        memory_writes,
        view_addresses,
        heap,
        heap_writes,
        view_marks,
        splits,
        table_entries,
    } = s;
    let mut out = MAGIC.to_vec();
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    let stage = STAGES.iter().position(|x| x == stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, dxil.len() as u32);
    out.extend(dxil);
    word(&mut out, user_data.len() as u32);
    for u in user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, samplers.len() as u32);
    for sampler in samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, static_samplers.len() as u32);
    for t in static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [root_cbvs, root_srvs, root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(
        &mut out,
        u32::from(*memory)
            | u32::from(*memory_writes) << 1
            | u32::from(*view_addresses) << 2
            | u32::from(*heap) << 3
            | u32::from(*heap_writes) << 4
            | u32::from(*view_marks) << 5,
    );
    word(&mut out, splits.len() as u32);
    for &(a, b) in splits {
        word(&mut out, a);
        word(&mut out, b);
    }
    word(&mut out, table_entries.len() as u32);
    for &(slot, n) in table_entries {
        word(&mut out, u32::from(slot));
        word(&mut out, n);
    }
    out
}

/// An entry: the blake3 sum of the encoding, then the encoding.
pub fn seal(encoding: Vec<u8>) -> Vec<u8> {
    [blake3::hash(&encoding).as_bytes().as_slice(), &encoding].concat()
}

/// The encoding in an entry; `None` if the sum does not match (a damaged or cut-short file).
pub fn unseal(entry: &[u8]) -> Option<&[u8]> {
    let (sum, encoding) = entry.split_at_checked(32)?;
    (blake3::hash(encoding).as_bytes() == sum).then_some(encoding)
}

pub fn decode(bytes: &[u8]) -> Option<Result<HostShader, String>> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    if let Some(reason) = bytes.strip_prefix(REFUSED) {
        return Some(Err(String::from_utf8(reason.to_vec()).ok()?));
    }
    let mut r = Reader(bytes);
    if r.take(4)? != MAGIC {
        return None;
    }
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let memory = r.word()?;
    let n = r.word()? as usize;
    let mut splits = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        splits.push((r.word()?, r.word()?));
    }
    let n = r.word()? as usize;
    let mut table_entries = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        table_entries.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    r.0.is_empty().then_some(Ok(HostShader {
        splits,
        table_entries,
        stage,
        dxil,
        user_data,
        samplers,
        static_samplers,
        root_cbvs,
        root_srvs,
        root_uavs,
        memory: memory & 1 != 0,
        memory_writes: memory & 2 != 0,
        view_addresses: memory & 4 != 0,
        heap: memory & 8 != 0,
        heap_writes: memory & 16 != 0,
        view_marks: memory & 32 != 0,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The key's parts: a change to any of them (the translator's sources,
    /// this file's encoding, the loop limit, the translation switches) makes
    /// another key, so no entry written before it is read.
    #[test]
    fn the_key_covers_translator_encoding_and_settings() {
        let k = key("0123456789abcdef", b"encoding", 1 << 20, "");
        assert_eq!(k, key("0123456789abcdef", b"encoding", 1 << 20, ""));
        assert_ne!(k, key("0123456789abcdee", b"encoding", 1 << 20, ""));
        assert_ne!(k, key("0123456789abcdef", b"encoding.", 1 << 20, ""));
        assert_ne!(k, key("0123456789abcdef", b"encoding", 1 << 19, ""));
        // A debug switch's translations are not those of a run without it.
        let with = |switches| key("0123456789abcdef", b"encoding", 1 << 20, switches);
        assert_eq!(k, with(""));
        assert_ne!(k, with("BAREMETAL_DEBUG_PS_RED=1\n"));
        assert_ne!(
            with("BAREMETAL_DEBUG_PS_RED=1\n"),
            with("BAREMETAL_DEBUG_VS_TRI=1\n")
        );
        assert_eq!(
            *build(),
            key(
                baremetal_shader::SOURCE_HASH,
                ENCODING,
                baremetal_shader::emit::loop_limit(),
                baremetal_shader::emit::translation_switches()
            )
        );
        // The encoding part is this file as built.
        assert!(
            std::str::from_utf8(ENCODING)
                .unwrap()
                .contains("fn encode(translation: &Result<HostShader, String>)")
        );
    }

    /// A map entry is the sealed encoding of what the translator made, refusals included.
    #[test]
    fn a_map_entry_reads_back_as_its_translation() {
        let (name, entry) = map_entry(b"container", "options", |_| Err("refused for a reason".into()));
        assert_eq!(name.len(), 64 + 1);
        assert_eq!(decode(unseal(&entry).unwrap()), Some(Err("refused for a reason".to_string())));
        // The name follows the container and the options, not the translation.
        assert_eq!(name, map_name(b"container", "options"));
        assert_ne!(name, map_name(b"container", "other options"));
        assert_ne!(name, map_name(b"another", "options"));
    }
}
