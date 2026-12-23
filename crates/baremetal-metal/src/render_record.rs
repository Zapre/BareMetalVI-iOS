//! The render and mesh pipeline descriptions the host asks Metal for, recorded for the warm-up at
//! boot (`render_warm`).
//!
//! A render or mesh pipeline needs the draw's state (targets, blending, depth) besides its
//! shaders, which nothing else keeps. Each description the host has Metal make for the first time
//! in a run is recorded ([`record`], `BAREMETAL_RENDER_RECORD=0` stops it): its state in a compact
//! form and its stages' DXIL by hash, each stage kept once under `render-dxil/` of the library
//! cache, the descriptions appended to `render-pipelines.bin` there by a thread of its own.
//!
//! Format (`render-pipelines.bin`): `BMRW` and a version byte, then records: a little-endian u32
//! length, the 32-byte `render_key` of the description, and the description: the stages (blake3
//! hashes of their DXIL, the file named by its hex in `render-dxil/`), the root layouts and the
//! state, enums as their index in declaration order. Readers check that a decoded description has
//! the key recorded with it, so a record from a build that changed an enum, or the key, is a miss
//! and never another pipeline. Builds on every host, so a PC can read a phone's records.

use baremetal_backend::backend::{RootLayout, RootParam};
use baremetal_backend::resources::{
    Blend, BlendFactor, BlendOp, ColorState, Compare, Cull, Format, MeshPipelineDesc, Raster, RenderPipelineDesc, StencilFace,
    StencilOp, StencilState, VertexAttr, VertexFormat, VertexStream,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAGIC: &[u8; 5] = b"BMRW\x01";
/// Records the file keeps at most; past it, new descriptions are not recorded.
const MOST: usize = 16384;

/// A stage's DXIL as recorded: its hash.
pub(crate) type Hash = [u8; 32];

/// Enum ↔ index in declaration order.
trait Code: Sized + Copy {
    fn code(self) -> u8;
    fn from_code(c: u8) -> Option<Self>;
}

macro_rules! codes {
    ($t:ident: $($v:ident),* $(,)?) => {
        impl Code for $t {
            fn code(self) -> u8 {
                const ALL: &[$t] = &[$($t::$v),*];
                ALL.iter().position(|&x| x == self).unwrap_or(0) as u8
            }
            fn from_code(c: u8) -> Option<Self> {
                const ALL: &[$t] = &[$($t::$v),*];
                ALL.get(usize::from(c)).copied()
            }
        }
    };
}

codes!(Format: Rgba8Unorm, Rgba8UnormSrgb, Bgra8Unorm, Bgra8UnormSrgb, Rgba16Float, R32Float, D32Float, D32FloatS8, Bc1, Bc2, Bc3, Bc4, Bc5, Bc6h, Bc7, R8Unorm, A8Unorm, R16Unorm, Rgba32Float, Rg32Float, Rgb10a2Unorm, Rg11b10Float, Rgba8Uint, Rg16Float, Rg16Unorm, R32Uint, R8Uint, Rgb9e5Float, Bc7Srgb, Rgba32Uint, Rgba16Unorm, Rgba16Snorm, Rg32Uint, Rg16Uint, Rg8Unorm, Rg8Uint, Rg8Snorm, R16Float, R16Uint, D16Unorm, Bc1Srgb, Bc3Srgb, Bgr5a1Unorm, Abgr4Unorm, Bc6hSigned, Rgba16Uint, Rgba8Snorm, Rg16Snorm, R16Snorm, R8Snorm, Rgb10a2Uint, Rgba32Sint, Rgba16Sint, Rg32Sint, Rgba8Sint, Rg16Sint, R32Sint, Rg8Sint, R16Sint, R8Sint, Bc4Snorm, Bc5Snorm, X32Stencil8);
codes!(VertexFormat: Float, Float2, Float3, Float4, Uint, Uint2, Uint3, Uint4, Sint, Sint2, Sint3, Sint4, Half, Half2, Half4, Unorm16, Unorm16x2, Unorm16x4, Snorm16, Snorm16x2, Snorm16x4, Uint16, Uint16x2, Uint16x4, Sint16, Sint16x2, Sint16x4, Unorm8, Unorm8x2, Unorm8x4, Snorm8, Snorm8x2, Snorm8x4, Uint8, Uint8x2, Uint8x4, Sint8, Sint8x2, Sint8x4, Unorm1010102, Snorm1010102, FloatRG11B10);
codes!(BlendFactor: Zero, One, SrcColor, InvSrcColor, SrcAlpha, InvSrcAlpha, DestAlpha, InvDestAlpha, DestColor, InvDestColor, SrcAlphaSat, Constant, InvConstant, Src1Color, InvSrc1Color, Src1Alpha, InvSrc1Alpha);
codes!(BlendOp: Add, Subtract, ReverseSubtract, Min, Max);
codes!(Compare: Never, Less, Equal, LessEqual, Greater, NotEqual, GreaterEqual, Always);
codes!(Cull: None, Front, Back, All);
codes!(StencilOp: Keep, Zero, Replace, IncrementClamp, DecrementClamp, Invert, IncrementWrap, DecrementWrap);

/// A writer of the little encoding.
#[derive(Default)]
struct Out(Vec<u8>);

impl Out {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend(v.to_le_bytes());
    }
    fn usize(&mut self, v: usize) {
        self.u32(v as u32);
    }
    fn f32(&mut self, v: f32) {
        self.u32(v.to_bits());
    }
    fn bool(&mut self, v: bool) {
        self.u8(u8::from(v));
    }
    fn code<T: Code>(&mut self, v: T) {
        self.u8(v.code());
    }
    fn hash(&mut self, h: &Hash) {
        self.0.extend(h);
    }
    fn layout(&mut self, l: Option<&RootLayout>) {
        let Some(l) = l else { return self.u8(0) };
        self.u8(1);
        self.bool(l.bounds_checked);
        self.usize(l.params.len());
        for p in &l.params {
            match *p {
                RootParam::Constants { register, space, dwords } => {
                    self.u8(0);
                    self.u32(register);
                    self.u32(space);
                    self.u32(dwords);
                }
                RootParam::Cbv { register, space } => {
                    self.u8(1);
                    self.u32(register);
                    self.u32(space);
                }
                RootParam::Srv { register, space } => {
                    self.u8(2);
                    self.u32(register);
                    self.u32(space);
                }
                RootParam::Uav { register, space } => {
                    self.u8(3);
                    self.u32(register);
                    self.u32(space);
                }
            }
        }
        self.usize(l.static_samplers.len());
        for s in &l.static_samplers {
            s.iter().for_each(|&w| self.u32(w));
        }
    }
    fn face(&mut self, f: &StencilFace) {
        self.code(f.fail);
        self.code(f.depth_fail);
        self.code(f.pass);
        self.code(f.compare);
    }
}

/// A reader of it.
struct In<'a>(&'a [u8]);

impl In<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        if self.0.len() < n {
            return None;
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Some(a)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn usize(&mut self) -> Option<usize> {
        self.u32().map(|v| v as usize)
    }
    fn f32(&mut self) -> Option<f32> {
        self.u32().map(f32::from_bits)
    }
    fn bool(&mut self) -> Option<bool> {
        self.u8().map(|v| v != 0)
    }
    fn code<T: Code>(&mut self) -> Option<T> {
        T::from_code(self.u8()?)
    }
    fn hash(&mut self) -> Option<Hash> {
        self.take(32).map(|b| b.try_into().expect("32 bytes"))
    }
    fn layout(&mut self) -> Option<Option<RootLayout>> {
        if self.u8()? == 0 {
            return Some(None);
        }
        let bounds_checked = self.bool()?;
        let n = self.usize()?;
        let mut params = Vec::with_capacity(n.min(256));
        for _ in 0..n {
            params.push(match self.u8()? {
                0 => RootParam::Constants { register: self.u32()?, space: self.u32()?, dwords: self.u32()? },
                1 => RootParam::Cbv { register: self.u32()?, space: self.u32()? },
                2 => RootParam::Srv { register: self.u32()?, space: self.u32()? },
                3 => RootParam::Uav { register: self.u32()?, space: self.u32()? },
                _ => return None,
            });
        }
        let n = self.usize()?;
        let mut static_samplers = Vec::with_capacity(n.min(64));
        for _ in 0..n {
            let mut s = [0u32; 10];
            for w in &mut s {
                *w = self.u32()?;
            }
            static_samplers.push(s);
        }
        Some(Some(RootLayout { params, bounds_checked, static_samplers }))
    }
    fn face(&mut self) -> Option<StencilFace> {
        Some(StencilFace { fail: self.code()?, depth_fail: self.code()?, pass: self.code()?, compare: self.code()? })
    }
}

/// A mesh producer as recorded, with its DXIL loaded.
pub(crate) struct OwnedMesh {
    mesh: Vec<u8>,
    layout: Option<RootLayout>,
    amplification: Option<Vec<u8>>,
    amplification_layout: Option<RootLayout>,
    more: Vec<Vec<u8>>,
}

/// A recorded description with its DXIL loaded: what [`Recorded::desc`] lends as the description.
pub(crate) struct Recorded {
    vs: Vec<u8>,
    ps: Option<Vec<u8>>,
    mesh: Option<OwnedMesh>,
    vs_layout: Option<RootLayout>,
    ps_layout: Option<RootLayout>,
    attributes: Vec<VertexAttr>,
    streams: Vec<VertexStream>,
    color: Vec<Format>,
    depth: Option<Format>,
    depth_test: Option<(bool, Compare)>,
    cull: Cull,
    color_state: Vec<ColorState>,
    dual_source: bool,
    stencil: Option<StencilState>,
    raster: Raster,
}

impl Recorded {
    pub(crate) fn desc(&self) -> RenderPipelineDesc<'_> {
        RenderPipelineDesc {
            vs: &self.vs,
            mesh: self.mesh.as_ref().map(|m| MeshPipelineDesc {
                mesh: &m.mesh,
                layout: m.layout.as_ref(),
                amplification: m.amplification.as_deref(),
                amplification_layout: m.amplification_layout.as_ref(),
                more: &m.more,
            }),
            ps: self.ps.as_deref(),
            vs_layout: self.vs_layout.as_ref(),
            ps_layout: self.ps_layout.as_ref(),
            attributes: &self.attributes,
            streams: &self.streams,
            color: &self.color,
            depth: self.depth,
            depth_test: self.depth_test,
            cull: self.cull,
            color_state: &self.color_state,
            dual_source: self.dual_source,
            stencil: self.stencil,
            raster: self.raster,
        }
    }
}

pub(crate) fn dxil_hash(dxil: &[u8]) -> Hash {
    *blake3::hash(dxil).as_bytes()
}

/// Identity of all stages and state owned by an off-thread render compile.
pub(crate) fn render_key(d: &RenderPipelineDesc<'_>) -> [u8; 32] {
    let state = format!(
        "{} {:?}",
        d.vs.len(),
        (d.vs_layout, d.ps_layout, d.attributes, d.streams, d.color, d.depth, d.depth_test, d.cull, d.color_state, d.dual_source, d.stencil, d.raster)
    );
    let mut key = blake3::Hasher::new();
    key.update(d.vs).update(d.ps.unwrap_or_default()).update(state.as_bytes());
    if let Some(m) = &d.mesh {
        key.update(b"mesh").update(&m.mesh.len().to_le_bytes()).update(m.mesh);
        for pass in m.more {
            key.update(b"pass").update(&pass.len().to_le_bytes()).update(pass);
        }
        key.update(m.amplification.unwrap_or_default());
        key.update(format!("{:?} {:?} {:?}", m.layout, m.amplification.map(<[u8]>::len), m.amplification_layout).as_bytes());
    }
    *key.finalize().as_bytes()
}

/// The description `d` in the record's form; `keep` is given each stage's DXIL and its hash.
pub(crate) fn encode(d: &RenderPipelineDesc<'_>, keep: &mut dyn FnMut(&Hash, &[u8])) -> Vec<u8> {
    let mut o = Out::default();
    let mut stage = |o: &mut Out, dxil: &[u8]| {
        let h = dxil_hash(dxil);
        keep(&h, dxil);
        o.hash(&h);
    };
    stage(&mut o, d.vs);
    match d.ps {
        Some(ps) => {
            o.u8(1);
            stage(&mut o, ps);
        }
        None => o.u8(0),
    }
    match &d.mesh {
        Some(m) => {
            o.u8(1);
            stage(&mut o, m.mesh);
            o.layout(m.layout);
            match m.amplification {
                Some(a) => {
                    o.u8(1);
                    stage(&mut o, a);
                }
                None => o.u8(0),
            }
            o.layout(m.amplification_layout);
            o.usize(m.more.len());
            for pass in m.more {
                stage(&mut o, pass);
            }
        }
        None => o.u8(0),
    }
    o.layout(d.vs_layout);
    o.layout(d.ps_layout);
    o.usize(d.attributes.len());
    for a in d.attributes {
        o.code(a.format);
        o.usize(a.slot);
        o.usize(a.offset);
    }
    o.usize(d.streams.len());
    for s in d.streams {
        o.usize(s.slot);
        o.usize(s.stride);
        o.bool(s.per_instance);
        o.bool(s.constant);
    }
    o.usize(d.color.len());
    for &c in d.color {
        o.code(c);
    }
    match d.depth {
        Some(f) => {
            o.u8(1);
            o.code(f);
        }
        None => o.u8(0),
    }
    match d.depth_test {
        Some((write, cmp)) => {
            o.u8(1);
            o.bool(write);
            o.code(cmp);
        }
        None => o.u8(0),
    }
    o.code(d.cull);
    o.usize(d.color_state.len());
    for c in d.color_state {
        o.u8(c.write_mask);
        match c.blend {
            Some(b) => {
                o.u8(1);
                o.code(b.src);
                o.code(b.dst);
                o.code(b.op);
                o.code(b.src_alpha);
                o.code(b.dst_alpha);
                o.code(b.op_alpha);
            }
            None => o.u8(0),
        }
    }
    o.bool(d.dual_source);
    match &d.stencil {
        Some(s) => {
            o.u8(1);
            o.u8(s.read_mask);
            o.u8(s.write_mask);
            o.u8(s.back_masks.0);
            o.u8(s.back_masks.1);
            o.face(&s.front);
            o.face(&s.back);
        }
        None => o.u8(0),
    }
    o.bool(d.raster.front_ccw);
    o.bool(d.raster.wireframe);
    o.bool(d.raster.depth_clip);
    o.f32(d.raster.depth_bias.0);
    o.f32(d.raster.depth_bias.1);
    o.f32(d.raster.depth_bias.2);
    o.0
}

/// A record's description, its stages' DXIL from `load` (`None` where one is missing or the record
/// does not read).
pub(crate) fn decode(bytes: &[u8], load: &dyn Fn(&Hash) -> Option<Vec<u8>>) -> Option<Recorded> {
    let mut i = In(bytes);
    let vs = load(&i.hash()?)?;
    let ps = match i.u8()? {
        0 => None,
        _ => Some(load(&i.hash()?)?),
    };
    let mesh = match i.u8()? {
        0 => None,
        _ => {
            let mesh = load(&i.hash()?)?;
            let layout = i.layout()?;
            let amplification = match i.u8()? {
                0 => None,
                _ => Some(load(&i.hash()?)?),
            };
            let amplification_layout = i.layout()?;
            let n = i.usize()?;
            let mut more = Vec::with_capacity(n.min(16));
            for _ in 0..n {
                more.push(load(&i.hash()?)?);
            }
            Some(OwnedMesh { mesh, layout, amplification, amplification_layout, more })
        }
    };
    let vs_layout = i.layout()?;
    let ps_layout = i.layout()?;
    let n = i.usize()?;
    let mut attributes = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        attributes.push(VertexAttr { format: i.code::<VertexFormat>()?, slot: i.usize()?, offset: i.usize()? });
    }
    let n = i.usize()?;
    let mut streams = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        streams.push(VertexStream { slot: i.usize()?, stride: i.usize()?, per_instance: i.bool()?, constant: i.bool()? });
    }
    let n = i.usize()?;
    let mut color = Vec::with_capacity(n.min(8));
    for _ in 0..n {
        color.push(i.code::<Format>()?);
    }
    let depth = match i.u8()? {
        0 => None,
        _ => Some(i.code::<Format>()?),
    };
    let depth_test = match i.u8()? {
        0 => None,
        _ => Some((i.bool()?, i.code::<Compare>()?)),
    };
    let cull = i.code::<Cull>()?;
    let n = i.usize()?;
    let mut color_state = Vec::with_capacity(n.min(8));
    for _ in 0..n {
        let write_mask = i.u8()?;
        let blend = match i.u8()? {
            0 => None,
            _ => Some(Blend {
                src: i.code::<BlendFactor>()?,
                dst: i.code::<BlendFactor>()?,
                op: i.code::<BlendOp>()?,
                src_alpha: i.code::<BlendFactor>()?,
                dst_alpha: i.code::<BlendFactor>()?,
                op_alpha: i.code::<BlendOp>()?,
            }),
        };
        color_state.push(ColorState { blend, write_mask });
    }
    let dual_source = i.bool()?;
    let stencil = match i.u8()? {
        0 => None,
        _ => Some(StencilState {
            read_mask: i.u8()?,
            write_mask: i.u8()?,
            back_masks: (i.u8()?, i.u8()?),
            front: i.face()?,
            back: i.face()?,
        }),
    };
    let raster = Raster {
        front_ccw: i.bool()?,
        wireframe: i.bool()?,
        depth_clip: i.bool()?,
        depth_bias: (i.f32()?, i.f32()?, i.f32()?),
    };
    i.0.is_empty().then_some(Recorded {
        vs,
        ps,
        mesh,
        vs_layout,
        ps_layout,
        attributes,
        streams,
        color,
        depth,
        depth_test,
        cull,
        color_state,
        dual_source,
        stencil,
        raster,
    })
}

/// The records of a file's bytes: `(render_key, description bytes)`, in order.
pub(crate) fn records(file: &[u8]) -> Vec<(Hash, &[u8])> {
    parse(file).0
}

/// [`records`], and how many bytes of the file they and the magic take: a record cut short (the
/// app ended mid-write) and anything after it are not read, and the recorder cuts the file there
/// before it appends. 0: not a record file.
fn parse(file: &[u8]) -> (Vec<(Hash, &[u8])>, usize) {
    let Some(mut rest) = file.strip_prefix(MAGIC.as_slice()) else { return (Vec::new(), 0) };
    let mut out = Vec::new();
    let mut whole = MAGIC.len();
    while rest.len() >= 4 {
        let len = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
        let Some(body) = rest.get(4..4 + len) else { break };
        if len < 32 {
            break;
        }
        out.push((body[..32].try_into().expect("32 bytes"), &body[32..]));
        rest = &rest[4 + len..];
        whole += 4 + len;
    }
    (out, whole)
}

/// One record as the file holds it.
pub(crate) fn record_bytes(key: &Hash, desc: &[u8]) -> Vec<u8> {
    let mut r = Vec::with_capacity(4 + 32 + desc.len());
    r.extend(((32 + desc.len()) as u32).to_le_bytes());
    r.extend(key);
    r.extend(desc);
    r
}

/// Whether descriptions are recorded (`BAREMETAL_RENDER_RECORD`, on unless 0).
fn recording() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| baremetal_core::switches::RENDER_RECORD.on())
}

/// The files in the library cache: the records and the DXIL store.
pub(crate) fn files() -> Option<(PathBuf, PathBuf)> {
    let dir = crate::disk::dir()?;
    Some((dir.join("render-pipelines.bin"), dir.join("render-dxil")))
}

/// A stage's DXIL from the store, if it is there whole.
pub(crate) fn load(dxil_dir: &Path, h: &Hash) -> Option<Vec<u8>> {
    std::fs::read(dxil_dir.join(hex(h))).ok().filter(|b| dxil_hash(b) == *h)
}

pub(crate) fn hex(h: &Hash) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}

/// What the recorder thread is sent: a key, the description's bytes and the DXIL it names that
/// this run has not sent before.
type Job = (Hash, Vec<u8>, Vec<(Hash, Vec<u8>)>);

/// What this run sent the recorder thread.
struct Sent {
    keys: HashSet<Hash>,
    dxil: HashSet<Hash>,
    tx: std::sync::mpsc::Sender<Job>,
}

/// Records description `d` (its `render_key` `key`), made for the first time this run: encoded
/// here, written by the recorder thread, which skips the descriptions the file already holds.
pub(crate) fn record(key: &Hash, d: &RenderPipelineDesc<'_>) {
    static SENT: Mutex<Option<Sent>> = Mutex::new(None);
    if !recording() {
        return;
    }
    let mut sent = SENT.lock().unwrap_or_else(|e| e.into_inner());
    if sent.is_none() {
        let Some((records, dxil_dir)) = files() else { return };
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        let spawned = std::thread::Builder::new().name("render-record".into()).spawn(move || write_records(&records, &dxil_dir, rx));
        if spawned.is_err() {
            return;
        }
        *sent = Some(Sent { keys: HashSet::new(), dxil: HashSet::new(), tx });
    }
    let Some(sent) = sent.as_mut() else { return };
    if sent.keys.len() >= MOST || !sent.keys.insert(*key) {
        return;
    }
    let mut dxil = Vec::new();
    let desc = encode(d, &mut |h, bytes| {
        if sent.dxil.insert(*h) {
            dxil.push((*h, bytes.to_vec()));
        }
    });
    let _ = sent.tx.send((*key, desc, dxil));
}

/// The recorder thread: appends each description the file does not hold yet, after cutting off a
/// record an earlier run left unfinished, and writes each stage's DXIL once.
fn write_records(records: &Path, dxil_dir: &Path, rx: std::sync::mpsc::Receiver<Job>) {
    use std::io::Write;
    let _ = std::fs::create_dir_all(dxil_dir);
    let old = std::fs::read(records).unwrap_or_default();
    let (held, whole) = parse(&old);
    let mut known: HashSet<Hash> = held.iter().map(|(k, _)| *k).collect();
    drop(held);
    let Ok(mut file) = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(records) else { return };
    let start = if whole == 0 {
        // Not a record file (or none yet): started again.
        if file.set_len(0).is_err() || file.write_all(MAGIC).is_err() {
            return;
        }
        MAGIC.len() as u64
    } else {
        whole as u64
    };
    if file.set_len(start).is_err() || std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(start)).is_err() {
        return;
    }
    drop(old);
    for (key, desc, dxil) in rx {
        for (h, bytes) in dxil {
            let path = dxil_dir.join(hex(&h));
            if !path.exists() {
                let tmp = path.with_extension("tmp");
                if std::fs::write(&tmp, &bytes).is_ok() {
                    let _ = std::fs::rename(&tmp, &path);
                }
            }
        }
        if known.len() >= MOST || !known.insert(key) {
            continue;
        }
        if file.write_all(&record_bytes(&key, &desc)).is_err() {
            return;
        }
        if known.len().is_power_of_two() {
            tracing::info!(records = known.len(), "render and mesh pipeline descriptions recorded for the warm-up at boot (BAREMETAL_RENDER_WARM)");
        }
    }
}

/// The key and the record's description of `d`, for a PC tool that makes a records file; `keep` is
/// given each stage's DXIL and the name of its file in the store.
pub fn describe(d: &RenderPipelineDesc<'_>, keep: &mut dyn FnMut(String, &[u8])) -> (Hash, Vec<u8>) {
    (render_key(d), encode(d, &mut |h, dxil| keep(hex(h), dxil)))
}

/// A records file of these descriptions.
pub fn file_of<'a>(records: impl IntoIterator<Item = &'a (Hash, Vec<u8>)>) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    records.into_iter().for_each(|(key, desc)| out.extend(record_bytes(key, desc)));
    out
}

/// `file` with only the records whose key `keep` takes, as they are.
pub fn only(file: &[u8], keep: &dyn Fn(&Hash) -> bool) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    records(file).into_iter().filter(|(key, _)| keep(key)).for_each(|(key, desc)| out.extend(record_bytes(&key, desc)));
    out
}

/// The keys of a records file, in order.
pub fn keys(file: &[u8]) -> Vec<Hash> {
    records(file).into_iter().map(|r| r.0).collect()
}

/// What a records file holds (`examples/render_records.rs`, for a phone's file pulled to a PC).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub records: usize,
    /// Records whose description reads back whole, its stages all in the store.
    pub whole: usize,
    pub mesh: usize,
    pub with_pixel: usize,
    /// Distinct stages named, and those of them missing from the store.
    pub stages: usize,
    pub stages_missing: usize,
    pub dxil_bytes: u64,
    /// Bytes past the last whole record (an unfinished write the recorder will cut off).
    pub cut_bytes: usize,
}

/// Summarizes records file `file`, its DXIL in `dxil_dir`.
pub fn summarize(file: &[u8], dxil_dir: &Path) -> Summary {
    let (records, whole_len) = parse(file);
    let mut sum = Summary { records: records.len(), cut_bytes: file.len().saturating_sub(whole_len.max(MAGIC.len())), ..Summary::default() };
    let mut seen: std::collections::HashMap<Hash, bool> = std::collections::HashMap::new();
    for (_, desc) in records {
        let named = std::cell::RefCell::new(Vec::new());
        let rec = decode(desc, &|h| {
            named.borrow_mut().push(*h);
            load(dxil_dir, h)
        });
        for h in named.into_inner() {
            if let std::collections::hash_map::Entry::Vacant(e) = seen.entry(h) {
                let len = std::fs::metadata(dxil_dir.join(hex(&h))).map(|m| m.len()).ok();
                sum.dxil_bytes += len.unwrap_or(0);
                e.insert(len.is_some());
            }
        }
        if let Some(rec) = rec {
            sum.whole += 1;
            sum.mesh += usize::from(rec.mesh.is_some());
            sum.with_pixel += usize::from(rec.ps.is_some());
        }
    }
    sum.stages = seen.len();
    sum.stages_missing = seen.values().filter(|&&there| !there).count();
    sum
}

/// One record of a file as [`list`] tells it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub key: Hash,
    /// The stages' DXIL hashes: the vertex program's or the mesh program's, then the pixel's.
    pub first: Hash,
    pub pixel: Option<Hash>,
    pub mesh: bool,
    pub color: Vec<Format>,
    pub depth: Option<Format>,
    pub depth_test: Option<(bool, Compare)>,
    /// The pixel program exports a depth value (which Metal refuses without a depth target).
    pub exports_depth: bool,
}

/// The records of file `file` that read back whole, in order, with where each stands in the file.
pub fn list(file: &[u8], dxil_dir: &Path) -> Vec<(usize, Listed)> {
    let read = |(at, (key, desc)): (usize, (Hash, &[u8]))| {
        let rec = decode(desc, &|h| load(dxil_dir, h))?;
        let first = rec.mesh.as_ref().map_or(&rec.vs, |m| &m.mesh);
        Some((at, Listed {
            key,
            first: dxil_hash(first),
            pixel: rec.ps.as_deref().map(dxil_hash),
            mesh: rec.mesh.is_some(),
            color: rec.color.clone(),
            depth: rec.depth,
            depth_test: rec.depth_test,
            exports_depth: rec.ps.as_deref().is_some_and(crate::depth_export::exports_depth),
        }))
    };
    records(file).into_iter().enumerate().filter_map(read).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashMap;

    fn layout() -> RootLayout {
        RootLayout {
            params: vec![
                RootParam::Constants { register: 0, space: 0, dwords: 4 },
                RootParam::Cbv { register: 3, space: 0 },
                RootParam::Srv { register: 1, space: 2 },
                RootParam::Uav { register: 5, space: 1 },
            ],
            bounds_checked: true,
            static_samplers: vec![[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]],
        }
    }

    /// What `gfx::render_key` hashes of a description, as text: two descriptions with the same
    /// text and the same DXIL have the same key.
    fn keyed(d: &RenderPipelineDesc<'_>) -> String {
        let mut text = format!(
            "{:?} {:?}",
            (d.vs, d.ps),
            (d.vs_layout, d.ps_layout, d.attributes, d.streams, d.color, d.depth, d.depth_test, d.cull, d.color_state, d.dual_source, d.stencil, d.raster)
        );
        if let Some(m) = &d.mesh {
            text += &format!("{:?}", (m.mesh, m.more, m.amplification, m.layout, m.amplification_layout));
        }
        text
    }

    pub(crate) struct Case {
        vs: Vec<u8>,
        ps: Vec<u8>,
        mesh: Vec<u8>,
        amp: Vec<u8>,
        more: Vec<Vec<u8>>,
        layout: RootLayout,
        attributes: Vec<VertexAttr>,
        streams: Vec<VertexStream>,
        color: Vec<Format>,
        color_state: Vec<ColorState>,
    }

    pub(crate) fn case() -> Case {
        let blend = Blend {
            src: BlendFactor::SrcAlpha,
            dst: BlendFactor::InvSrcAlpha,
            op: BlendOp::Add,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::Zero,
            op_alpha: BlendOp::Max,
        };
        Case {
            vs: vec![1, 2, 3],
            ps: vec![4, 5],
            mesh: vec![6; 9],
            amp: vec![8; 5],
            more: vec![vec![7; 3], vec![9; 2]],
            layout: layout(),
            attributes: vec![VertexAttr { format: VertexFormat::Float3, slot: 1, offset: 12 }],
            streams: vec![VertexStream { slot: 1, stride: 24, per_instance: true, constant: false }],
            color: vec![Format::Rgba16Float, Format::Rg11b10Float],
            color_state: vec![ColorState { blend: Some(blend), write_mask: 0x7 }, ColorState::default()],
        }
    }

    pub(crate) fn full(c: &Case) -> RenderPipelineDesc<'_> {
        let face = StencilFace { fail: StencilOp::Keep, depth_fail: StencilOp::Zero, pass: StencilOp::Replace, compare: Compare::Equal };
        RenderPipelineDesc {
            vs: &c.vs,
            mesh: Some(MeshPipelineDesc {
                mesh: &c.mesh,
                layout: Some(&c.layout),
                amplification: Some(&c.amp),
                amplification_layout: Some(&c.layout),
                more: &c.more,
            }),
            ps: Some(&c.ps),
            vs_layout: Some(&c.layout),
            ps_layout: None,
            attributes: &c.attributes,
            streams: &c.streams,
            color: &c.color,
            depth: Some(Format::D32FloatS8),
            depth_test: Some((true, Compare::LessEqual)),
            cull: Cull::Back,
            color_state: &c.color_state,
            dual_source: true,
            stencil: Some(StencilState { read_mask: 0xf0, write_mask: 0x0f, back_masks: (1, 2), front: face, back: face }),
            raster: Raster { front_ccw: true, wireframe: false, depth_clip: false, depth_bias: (1.5, -2.0, 0.25) },
        }
    }

    fn plain(c: &Case) -> RenderPipelineDesc<'_> {
        RenderPipelineDesc {
            vs: &c.vs,
            mesh: None,
            ps: None,
            vs_layout: None,
            ps_layout: None,
            attributes: &[],
            streams: &[],
            color: &[],
            depth: None,
            depth_test: None,
            cull: Cull::None,
            color_state: &[],
            dual_source: false,
            stencil: None,
            raster: Raster::default(),
        }
    }

    /// A description with every field set survives the record whole, and so does one with every
    /// field empty: what each decodes to is keyed the same and encodes to the same bytes.
    #[test]
    fn a_description_decodes_to_the_same_one() {
        let c = case();
        for d in [full(&c), plain(&c)] {
            let mut store: HashMap<Hash, Vec<u8>> = HashMap::new();
            let bytes = encode(&d, &mut |h, b| drop(store.insert(*h, b.to_vec())));
            let back = decode(&bytes, &|h| store.get(h).cloned()).expect("decodes");
            assert_eq!(keyed(&back.desc()), keyed(&d));
            assert_eq!(encode(&back.desc(), &mut |_, _| ()), bytes);
            // A missing stage, a cut record or one with a byte too many decodes to nothing.
            assert!(decode(&bytes, &|_| None).is_none());
            assert!(decode(&bytes[..bytes.len() - 1], &|h| store.get(h).cloned()).is_none());
            let longer = [bytes.as_slice(), &[0]].concat();
            assert!(decode(&longer, &|h| store.get(h).cloned()).is_none());
        }
        let mut stages = 0;
        encode(&full(&c), &mut |_, _| stages += 1);
        assert_eq!(stages, 6, "vertex, pixel, mesh, amplification and the two further passes");
    }

    #[test]
    fn records_are_read_back_in_order_and_a_cut_one_ends_the_list() {
        let mut file = MAGIC.to_vec();
        file.extend(record_bytes(&[1; 32], b"abc"));
        file.extend(record_bytes(&[2; 32], b""));
        let whole = file.len();
        let read = records(&file);
        assert_eq!(read.len(), 2);
        assert_eq!((read[0].0, read[0].1), ([1; 32], &b"abc"[..]));
        file.extend(record_bytes(&[3; 32], b"defg"));
        file.pop();
        assert_eq!(parse(&file).0.len(), 2, "a record cut short is not read");
        assert_eq!(parse(&file).1, whole, "and the file is whole up to it");
        assert_eq!(parse(b"nope"), (Vec::new(), 0), "not a record file");
    }

    /// A file made or thinned out by the PC tool is read as the phone's own.
    #[test]
    fn a_file_of_chosen_records_reads_back_as_the_phones_does() {
        let made = [([1; 32], b"abc".to_vec()), ([2; 32], Vec::new()), ([3; 32], b"d".to_vec())];
        let file = file_of(&made);
        assert_eq!(keys(&file), [[1; 32], [2; 32], [3; 32]]);
        let kept = only(&file, &|key| *key != [2; 32]);
        assert_eq!(records(&kept), [([1; 32], &b"abc"[..]), ([3; 32], &b"d"[..])]);
        assert_eq!(parse(&kept).1, kept.len(), "whole, so the recorder appends to it");
        assert_eq!(only(&file, &|_| true), file);
    }

    /// The recorder appends what the file does not hold, after cutting off an unfinished record,
    /// and keeps each stage's DXIL once.
    #[test]
    fn the_recorder_appends_new_descriptions_and_keeps_each_stage_once() {
        let dir = tempfile::tempdir().unwrap();
        let (records_path, dxil_dir) = (dir.path().join("render-pipelines.bin"), dir.path().join("render-dxil"));
        let mut old = MAGIC.to_vec();
        old.extend(record_bytes(&[1; 32], b"held"));
        old.extend(&record_bytes(&[9; 32], b"cut short")[..10]);
        std::fs::write(&records_path, &old).unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        let stage = |b: &[u8]| (dxil_hash(b), b.to_vec());
        tx.send(([1; 32], b"held again".to_vec(), vec![stage(b"vs")])).unwrap();
        tx.send(([2; 32], b"new".to_vec(), vec![stage(b"vs"), stage(b"ps")])).unwrap();
        tx.send(([2; 32], b"new".to_vec(), vec![])).unwrap();
        drop(tx);
        write_records(&records_path, &dxil_dir, rx);
        let file = std::fs::read(&records_path).unwrap();
        let read = records(&file);
        assert_eq!(read.iter().map(|(k, d)| (k[0], *d)).collect::<Vec<_>>(), [(1, &b"held"[..]), (2, &b"new"[..])]);
        assert_eq!(parse(&file).1, file.len(), "nothing left of the cut record");
        assert_eq!(load(&dxil_dir, &dxil_hash(b"ps")), Some(b"ps".to_vec()));
        assert_eq!(std::fs::read_dir(&dxil_dir).unwrap().count(), 2);
        assert_eq!(load(&dxil_dir, &dxil_hash(b"gs")), None);
    }

    #[test]
    fn every_enum_value_has_a_code_that_maps_back() {
        fn round<T: Code + PartialEq + std::fmt::Debug>() -> usize {
            let mut n = 0;
            for c in 0..=255u8 {
                if let Some(v) = T::from_code(c) {
                    assert_eq!(v.code(), c, "{v:?} listed twice");
                    n += 1;
                }
            }
            n
        }
        assert_eq!(round::<Format>(), 63);
        assert_eq!(round::<VertexFormat>(), 42);
        assert_eq!(round::<BlendFactor>(), 17);
        assert_eq!(round::<BlendOp>(), 5);
        assert_eq!(round::<Compare>(), 8);
        assert_eq!(round::<Cull>(), 4);
        assert_eq!(round::<StencilOp>(), 8);
    }

    #[test]
    fn a_summary_counts_whole_records_and_missing_stages() {
        let dir = tempfile::tempdir().unwrap();
        let c = case();
        let d = full(&c);
        let mut store: HashMap<Hash, Vec<u8>> = HashMap::new();
        let bytes = encode(&d, &mut |h, b| drop(store.insert(*h, b.to_vec())));
        let plain_bytes = encode(&plain(&c), &mut |_, _| ());
        let mut file = MAGIC.to_vec();
        file.extend(record_bytes(&[1; 32], &bytes));
        file.extend(record_bytes(&[2; 32], &plain_bytes));
        file.extend([7, 7]);
        // Every stage but the amplification stage is stored.
        for (h, b) in &store {
            if b != &c.amp {
                std::fs::write(dir.path().join(hex(h)), b).unwrap();
            }
        }
        let sum = summarize(&file, dir.path());
        assert_eq!((sum.records, sum.whole, sum.mesh, sum.with_pixel), (2, 1, 0, 0), "the mesh record misses a stage");
        assert_eq!((sum.stages, sum.stages_missing, sum.cut_bytes), (4, 1, 2), "vs, ps, mesh read before the missing one");
        assert_eq!(sum.dxil_bytes, (c.vs.len() + c.ps.len() + c.mesh.len()) as u64);
    }
}
