//! The run spec (TOML): which program, what group counts, and what every input holds. See
//! README.md, "Run spec", for an annotated example.

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    /// Short hash (16 hex), a prefix naming one container, or a container file.
    pub shader: String,
    pub corpus: Option<String>,
    #[serde(default = "one_group")]
    pub groups: [u32; 3],
    #[serde(default = "one")]
    pub seed: u64,
    /// The child's deadline (WARP and each hardware step), seconds.
    pub timeout_s: Option<f64>,
    /// Apply the phone's two settings files first (default true).
    #[serde(default = "yes")]
    pub phone_env: bool,
    /// More settings files, after the phone's.
    #[serde(default)]
    pub env: Vec<String>,
    /// `NAME = "VALUE"` switches, after the files.
    #[serde(default)]
    pub set: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub user_data: UserData,
    /// Descriptor tables: the user-data dwords of a table-typed title slot get `base * 32`.
    #[serde(default)]
    pub table: Vec<Table>,
    /// Views written into the resource heap.
    #[serde(default)]
    pub view: Vec<View>,
    /// Zeroed buffers for table resources the program uses that no `[[view]]` gives
    /// (`auto_views`, default true), of this many dwords.
    #[serde(default = "yes")]
    pub auto_views: bool,
    #[serde(default = "auto_dwords")]
    pub auto_view_dwords: u32,
    /// Resource kinds of the DXIL listing (`TypedBuffer<4xF32>`, ...) besides raw buffers that the
    /// hardware ladder may run with: the spec's author has checked that its `[[view]]`s give each
    /// such handle's slot a view of that kind.
    #[serde(default)]
    pub allow_kinds: Vec<String>,
    /// What fills heap slots no view takes: `raw_srv` (default), `raw_uav` or `texture2d` nulls.
    #[serde(default = "raw_srv")]
    pub heap_fill: String,
    #[serde(default)]
    pub title_memory: Option<TitleMemory>,
    #[serde(default)]
    pub root_views: RootViews,
    #[serde(default)]
    pub faults: Faults,
    /// Largest hardware dispatch allowed, by its predicted time (ms).
    #[serde(default = "hw_budget")]
    pub hw_budget_ms: f64,
    /// The hardware ladder predicts the next loop-limit step as the last time times at least this
    /// (4: a nest two deep; 8 for three deep).
    #[serde(default = "growth")]
    pub ladder_growth: f64,
    /// The highest loop limit the hardware ladder goes to (default: the phone's, 16384).
    #[serde(default = "max_limit")]
    pub max_loop_limit: u32,
}

fn one_group() -> [u32; 3] {
    [1, 1, 1]
}
fn one() -> u64 {
    1
}
fn yes() -> bool {
    true
}
fn auto_dwords() -> u32 {
    16384
}
fn raw_srv() -> String {
    "raw_srv".into()
}
fn hw_budget() -> f64 {
    250.0
}
fn growth() -> f64 {
    4.0
}
fn max_limit() -> u32 {
    baremetal_shader::emit::DEFAULT_LOOP_LIMIT
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserData {
    /// `zero` (default), `random` or `const` (with `value`).
    #[serde(default)]
    pub fill: Option<String>,
    #[serde(default)]
    pub value: u32,
    /// Dword index (as a string) to value; applied last.
    #[serde(default)]
    pub values: std::collections::BTreeMap<String, u32>,
    /// Dword index to a title address: `[index_low, index_high, offset]` gets the title memory's
    /// base + offset.
    #[serde(default)]
    pub title_address: Vec<[u64; 3]>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Table {
    /// The title's root-parameter slot of the table.
    pub slot: u8,
    /// Heap index of the table's first descriptor.
    pub base: u32,
}

/// How a buffer's dwords start.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Fill {
    /// `zero` (default), `random`, `const` (`value`), `file` (`path`), or `chain`: a linked list
    /// of `nodes` nodes of `node_dwords` dwords whose dword `next_at` holds the next node's index
    /// (the last one 0xFFFFFFFF), other dwords random.
    #[serde(default)]
    pub fill: Option<String>,
    #[serde(default)]
    pub value: u32,
    pub path: Option<String>,
    #[serde(default)]
    pub nodes: u32,
    #[serde(default = "one_u32")]
    pub node_dwords: u32,
    #[serde(default)]
    pub next_at: u32,
    /// Dwords written over the fill: `[[at, [w, w, ...]], ...]` (`at` in dwords).
    #[serde(default)]
    pub patch: Vec<(u32, Vec<u32>)>,
}

fn one_u32() -> u32 {
    1
}

#[derive(Debug, Clone, Deserialize)]
pub struct View {
    /// Heap index.
    pub index: u32,
    /// `raw_srv`, `raw_uav`, `raw_pair` (SRV here, UAV at the next index, one buffer),
    /// `structured_srv` (`stride`), `typed_srv`, `typed_uav` (RGBA32F typed buffers), `texture_srv`,
    /// `texture_uav` (RGBA32F, `width` x `height`).
    pub kind: String,
    #[serde(default)]
    pub dwords: u32,
    #[serde(default)]
    pub stride: u32,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(flatten)]
    pub data: Fill,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TitleMemory {
    /// Title address of the first page (64 KiB aligned).
    pub base: u64,
    pub pages: u32,
    #[serde(flatten)]
    pub data: Fill,
    /// Pages (`"3"` or `"4-7"`, page numbers from `base`) whose bytes are zeroed after the fill.
    #[serde(default)]
    pub zero_pages: Vec<String>,
    /// Pages the page table leaves out (null view: reads 0, writes dropped), as a dropped run.
    #[serde(default)]
    pub drop_pages: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RootViews {
    /// Size of each title root CBV/SRV/UAV buffer, dwords.
    #[serde(default = "auto_dwords")]
    pub dwords: u32,
    #[serde(flatten)]
    pub data: Fill,
}

impl Default for RootViews {
    fn default() -> Self {
        RootViews {
            dwords: auto_dwords(),
            data: Fill::default(),
        }
    }
}

/// Fault injection: buffers (or parts) zeroed after their fill, as memory the phone dropped.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Faults {
    /// Heap indices whose whole buffer is zeroed.
    #[serde(default)]
    pub zero_views: Vec<u32>,
    /// `[index, first dword, count]`: part of a view's buffer zeroed.
    #[serde(default)]
    pub zero_ranges: Vec<[u32; 3]>,
    /// Title root slots whose root view buffer is zeroed.
    #[serde(default)]
    pub zero_root_views: Vec<u8>,
}

pub fn load(path: &std::path::Path) -> Result<Spec, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Page numbers of `"3"` / `"4-7"` items.
pub fn pages(items: &[String]) -> Result<Vec<u32>, String> {
    let mut out = Vec::new();
    for it in items {
        let num = |s: &str| s.trim().parse::<u32>().map_err(|_| format!("page {it:?}"));
        match it.split_once('-') {
            Some((a, b)) => out.extend(num(a)?..=num(b)?),
            None => out.push(num(it)?),
        }
    }
    Ok(out)
}

/// A seeded generator (splitmix64), so random inputs repeat run to run.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed)
    }
    pub fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) as u32
    }
}

impl Fill {
    /// `n` dwords as this fill says.
    pub fn make(&self, n: usize, rng: &mut Rng) -> Result<Vec<u32>, String> {
        let mut w = match self.fill.as_deref().unwrap_or("zero") {
            "zero" => vec![0; n],
            "const" => vec![self.value; n],
            "random" => (0..n).map(|_| rng.next()).collect(),
            "file" => {
                let p = self.path.as_deref().ok_or("fill = \"file\" needs path")?;
                let b = std::fs::read(p).map_err(|e| format!("{p}: {e}"))?;
                let mut w: Vec<u32> = b
                    .chunks(4)
                    .map(|c| {
                        let mut x = [0u8; 4];
                        x[..c.len()].copy_from_slice(c);
                        u32::from_le_bytes(x)
                    })
                    .collect();
                w.resize(n, 0);
                w
            }
            "chain" => {
                let mut w: Vec<u32> = (0..n).map(|_| rng.next()).collect();
                let nd = self.node_dwords.max(1) as usize;
                for k in 0..self.nodes as usize {
                    let at = k * nd + self.next_at as usize;
                    if at < n {
                        w[at] = if k + 1 == self.nodes as usize {
                            u32::MAX
                        } else {
                            (k + 1) as u32
                        };
                    }
                }
                w
            }
            other => {
                return Err(format!(
                    "fill {other:?}: zero, random, const, file or chain"
                ));
            }
        };
        for (at, words) in &self.patch {
            for (i, x) in words.iter().enumerate() {
                if let Some(d) = w.get_mut(*at as usize + i) {
                    *d = *x;
                }
            }
        }
        Ok(w)
    }
}
