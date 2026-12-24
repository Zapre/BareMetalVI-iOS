//! `BAREMETAL_TRACE_CLOTH=all` or `=<hash>[,<hash>...]` (diagnostics, off by default): what people's
//! cloth takes its colour from, and in which state each of those is.
//!
//! A cloth pixel shader (`aca064965cbaebb7`, with mesh `33298f350b29352f`, is one) samples a mask, whose
//! heap index is the first word of the material's block in a raw buffer, and looks up its green in a row
//! of a small colour table, with two more rows blended over it by red and blue. The colour table is in a
//! bound table, and beside it is a 48-byte constant buffer: a scale in its first four bytes, the three
//! row numbers in the bytes at 4 (255: no row). The first row is looked up unless it is 255 or
//! `(row + 0.5) x scale` is 0 or less. Shirts went from white to black and back on the phone, and no log
//! said which of these had changed, nor whether the table held on the GPU what title memory holds.
//!
//! Which draws: those of the pipelines whose name ([`Binding::name`]) has one of the hashes, and with the
//! word `all` every mesh draw whose pixel stage has, among its bounded table entries, such a block beside
//! a texture. A mesh pipeline's name has its mesh shader only, so a hash list names a cloth pixel shader
//! by the mesh shader it is linked with (the "first bind" lines of any log have both), and several
//! pipelines share one name: a name is cloth once one of its draws had the block ([`Pipelines`]).
//!
//! A line tells one draw: the scale, the rows and whether the first is looked up; the table (heap index,
//! key, size, format, what its entry shows, how it is covered, who has its address in the title's placed
//! map, uploads, serial, whether the GPU wrote it), with three texels of each row that is looked up as
//! the host texture has them and as title memory has them; and every texture the material's indices
//! name, with whether the smallest level of its host texture is all zeros.
//!
//! A line is written for a state that no draw of the picture before had, and for every state again each
//! [`AGAIN`]: at most [`LINES`] a second for garments the picture before had in another state, and as
//! many for the others. One held back is written in a later picture, while it lasts. A garment is a
//! pipeline name and the heap index of the material's first texture: many draws of one picture share
//! a pipeline and its rows. A colour table's heap index changes from picture to picture with its
//! descriptor table: a new one alone makes no line.
//!
//! Its cost while it is on: a comparison a draw; for a cloth draw some 20 words of title memory and
//! as many view records; for each table at most one read of its host texture and of its memory a
//! [`LOOK`] (64 KiB each at most), and 4 to 16 bytes of each material texture. The line it writes each
//! [`AGAIN`] counts them. Unset, the lists that ran are not kept, and nothing here runs.

use super::*;
use baremetal_backend::resources::{DrawCall, Format, TexDim};
use std::fmt::Write;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

/// Lines a second, of either kind.
const LINES: u32 = 4;
/// Bytes of the constant buffer with the scale and the row numbers.
const ROWS_BYTES: u32 = 48;
/// Every state is written again after this long, and the trace's own work is.
const AGAIN: Duration = Duration::from_secs(30);
/// Texels are read again after this long when nothing says they changed.
const LOOK: Duration = Duration::from_secs(1);
/// The largest table whose texels are read: bytes of its level on the host, and of it in title memory.
const TABLE_BYTES: usize = 64 << 10;
/// Textures of one material a line tells at most.
const TEXTURES: usize = 12;
/// Draws of a name without the block before `all` takes it for no cloth, and the pictures until it
/// is asked again.
const TRIES: u8 = 16;
const ASK_AGAIN: u64 = 512;
/// States a line is owed for at most; past that they are counted as left out.
const OWED: usize = 4096;
/// Looks remembered at most.
const LOOKS: usize = 4096;
/// What a read that did not happen leaves in its buffer.
const UNREAD: u8 = 0xA5;

/// What a heap entry shows.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Shows {
    Whole,
    /// All but this many of its top levels.
    Small(usize),
    /// A texture not filled yet, or with zeros.
    Unfilled,
    /// Nothing, though the title's record names a texture: the shader reads zeros.
    Empty,
    /// A texture the host has let go of since, or another than the record names.
    Old,
}

/// How a texture another placement covers stands.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Covered {
    No,
    /// Covered, and neither given up nor kept yet.
    Yes,
    /// Its entries go on showing its copy (`BAREMETAL_COVERED_KEEP_KIB`).
    Kept,
    /// The same with a bound to hold (`BAREMETAL_COVERED_HOLD_MIB`).
    Held,
    /// Its entries were emptied, and its records stay empty until the title places it again.
    Emptied,
}

/// Who has the address a texture was placed at, in the title's placed map.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Address {
    Own,
    /// Another description, of this key.
    Taken(usize),
    None,
    /// Not placed: a resource object of the title.
    Object,
}

/// Whether title memory holds what the host texture holds, in the rows looked up.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Memory {
    Same,
    Differs,
    Unreadable,
}

/// The rows of a table a draw looks up, as its host texture has them.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Texels {
    /// The texel rows the row numbers fall in, the first `count` of them.
    rows: [u16; 3],
    count: u8,
    /// Of each: the texels in the first, the middle and the last column.
    host: [[u8; 4]; 9],
    /// All their bytes, hashed.
    host_rows: u32,
    memory: Memory,
}

/// The same rows as title memory has them: told, and no part of a state.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct InMemory {
    texels: [[u8; 4]; 9],
    rows: u32,
}

/// The colour table of a draw.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Table {
    key: usize,
    shows: Shows,
    covered: Covered,
    address: Address,
    texels: Option<Texels>,
}

/// What a cloth draw takes its colour from: a state, of which a line is written once.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Cloth {
    /// The number of its pipeline's name ([`Pipelines`]).
    pipeline: u32,
    /// The scale's bits and the three row numbers.
    rows: Option<(u32, [u8; 3])>,
    table: Option<Table>,
    /// The heap index in the material's first word: with the pipeline, which garment it is.
    first: Option<usize>,
    /// The keys and states of the material's textures, hashed.
    textures: u64,
}

impl Cloth {
    fn garment(&self) -> (u32, Option<usize>) {
        (self.pipeline, self.first)
    }
}

/// A texture a material's index names.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct Texture {
    /// Where its index is in the material's block.
    offset: u32,
    index: usize,
    key: usize,
    size: Option<(u32, u32)>,
    format: Option<u32>,
    shows: Shows,
    covered: Covered,
    /// The first byte of its memory is mapped.
    base_mapped: bool,
    uploads: Option<u64>,
    /// The smallest level of its host texture is all zeros.
    zero: Option<bool>,
}

/// What a line tells of a table beside its state.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
struct TableMore {
    index: usize,
    size: Option<(u32, u32)>,
    format: Option<u32>,
    uploads: Option<u64>,
    serial: Option<u64>,
    gpu_written: Option<bool>,
    memory: Option<InMemory>,
}

/// A cloth draw as it was found.
struct Seen {
    cloth: Cloth,
    table: TableMore,
    textures: Vec<Texture>,
}

/// Whether the shader looks the first row up.
fn looked_up(scale: u32, row: u8) -> bool {
    row != 255 && (f32::from(row) + 0.5) * f32::from_bits(scale) > 0.0
}

/// The texel rows of a table `high` texels high that row numbers `rows` fall in, each once, and how
/// many: none when the first is not looked up.
fn texel_rows(scale: u32, rows: [u8; 3], high: usize) -> ([u16; 3], u8) {
    let (mut found, mut count) = ([0; 3], 0);
    if !looked_up(scale, rows[0]) || high == 0 {
        return (found, 0);
    }
    for row in rows.into_iter().filter(|&r| r != 255) {
        let at = (f32::from(row) + 0.5) * f32::from_bits(scale) * high as f32;
        let at = (at.max(0.0) as usize).min(high - 1).min(usize::from(u16::MAX)) as u16;
        if !found[..count].contains(&at) {
            found[count] = at;
            count += 1;
        }
    }
    (found, count as u8)
}

fn hashed(bytes: impl Iterator<Item = u8>) -> u32 {
    bytes.fold(0x811c_9dc5, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193))
}

fn texels_text(texels: &[[u8; 4]]) -> String {
    let all: Vec<String> = texels.iter().map(|t| format!("{:02x}{:02x}{:02x}{:02x}", t[0], t[1], t[2], t[3])).collect();
    format!("[{}]", all.join(" "))
}

fn key_text(key: usize) -> String {
    format!("{key:#x}")
}

fn told<T: std::fmt::Display>(value: Option<T>) -> String {
    value.map_or_else(|| "?".to_owned(), |v| v.to_string())
}

fn size_text(size: Option<(u32, u32)>) -> String {
    size.map_or_else(|| "?x?".to_owned(), |(w, h)| format!("{w}x{h}"))
}

impl std::fmt::Display for Covered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Covered::No => "no",
            Covered::Yes => "yes",
            Covered::Kept => "kept",
            Covered::Held => "held",
            Covered::Emptied => "emptied",
        })
    }
}

impl std::fmt::Display for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Address::Own => f.write_str("own"),
            Address::Taken(key) => write!(f, "taken({key:#x})"),
            Address::None => f.write_str("none"),
            Address::Object => f.write_str("object"),
        }
    }
}

impl Seen {
    /// The line of this draw, of the pipeline called `pipeline`.
    fn line(&self, pipeline: &str) -> String {
        let mut s = format!("cloth: pipeline={pipeline}");
        match self.cloth.rows {
            Some((scale, rows)) => {
                let lookup = if looked_up(scale, rows[0]) { "on" } else { "skipped" };
                let _ = write!(s, " scale={} rows={rows:?} lookup={lookup}", f32::from_bits(scale));
            }
            None => s.push_str(" rows=none"),
        }
        match &self.cloth.table {
            Some(t) => {
                let m = &self.table;
                let _ = write!(
                    s,
                    " table{{index={} key={} {} format={} shows={:?} covered={} address={} uploads={} serial={} gpu_written={}",
                    m.index, key_text(t.key), size_text(m.size), told(m.format), t.shows, t.covered, t.address,
                    told(m.uploads), told(m.serial), told(m.gpu_written),
                );
                match (&t.texels, &m.memory) {
                    (Some(x), Some(mem)) => {
                        let n = usize::from(x.count);
                        let memory = match x.memory {
                            Memory::Same => "same",
                            Memory::Differs => "differs",
                            Memory::Unreadable => "unreadable",
                        };
                        let _ = write!(
                            s,
                            " texel_rows={:?} host_texels={} memory_texels={} host_rows={:08x} memory_rows={:08x} memory={memory}",
                            &x.rows[..n], texels_text(&x.host[..3 * n]), texels_text(&mem.texels[..3 * n]), x.host_rows, mem.rows,
                        );
                    }
                    _ => s.push_str(" texels=unread"),
                }
                s.push('}');
            }
            None => s.push_str(" table{none}"),
        }
        s.push_str(" textures{");
        for (n, t) in self.textures.iter().enumerate() {
            let zero = t.zero.map_or("unread", |z| if z { "yes" } else { "no" });
            let _ = write!(
                s,
                "{}+{:#x}: index={} key={} {} format={} shows={:?} covered={} base_mapped={} uploads={} zero={zero}",
                if n == 0 { "" } else { "; " }, t.offset, t.index, key_text(t.key), size_text(t.size), told(t.format), t.shows,
                t.covered, t.base_mapped, told(t.uploads),
            );
        }
        s.push('}');
        s
    }
}

/// Which lines there is room for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Class {
    /// A garment the picture before had, in another state.
    Changed,
    /// One it did not have, or a state told again.
    Other,
}

/// What the draws of this picture and of the one before had.
#[derive(Default)]
struct News {
    picture: u64,
    now: HashSet<Cloth>,
    before: HashSet<Cloth>,
    garments_now: HashSet<(u32, Option<usize>)>,
    garments_before: HashSet<(u32, Option<usize>)>,
    /// The states a line is owed for.
    owed: HashMap<Cloth, Class>,
    since: Option<Instant>,
    /// Lines written since then, of either class.
    lines: [u32; 2],
    left_out: u64,
    /// When every state was last owed a line again, and whether this picture's are.
    again: Option<Instant>,
    all_again: bool,
}

impl News {
    /// Whether to write a line for `cloth` of picture `picture`: how many were held back since the last.
    fn line(&mut self, picture: u64, cloth: Cloth, at: Instant) -> Option<u64> {
        if picture != self.picture {
            self.picture = picture;
            std::mem::swap(&mut self.now, &mut self.before);
            self.now.clear();
            std::mem::swap(&mut self.garments_now, &mut self.garments_before);
            self.garments_now.clear();
            self.all_again = self.again.is_some_and(|a| at.duration_since(a) >= AGAIN);
            if self.all_again || self.again.is_none() {
                self.again = Some(at);
            }
            if self.owed.len() > OWED {
                self.left_out += self.owed.len() as u64;
                self.owed.clear();
            }
        }
        if !self.now.insert(cloth) {
            return None;
        }
        let garment = cloth.garment();
        self.garments_now.insert(garment);
        if !self.before.contains(&cloth) {
            let class = if self.garments_before.contains(&garment) { Class::Changed } else { Class::Other };
            self.owed.insert(cloth, class);
        } else if self.all_again {
            self.owed.entry(cloth).or_insert(Class::Other);
        }
        let class = *self.owed.get(&cloth)?;
        if self.since.is_none_or(|s| at.duration_since(s) >= Duration::from_secs(1)) {
            (self.since, self.lines) = (Some(at), [0; 2]);
        }
        let lines = &mut self.lines[class as usize];
        if *lines == LINES {
            self.left_out += 1;
            return None;
        }
        *lines += 1;
        self.owed.remove(&cloth);
        Some(std::mem::take(&mut self.left_out))
    }
}

/// What `BAREMETAL_TRACE_CLOTH` names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Named {
    /// The word `all`.
    all: bool,
    programs: Vec<String>,
}

impl Named {
    fn any(&self) -> bool {
        self.all || !self.programs.is_empty()
    }
}

fn named(list: Option<&str>) -> Named {
    let mut named = Named::default();
    for word in list.unwrap_or("").split(',').map(|h| h.trim().to_ascii_lowercase()) {
        if word == "all" {
            named.all = true;
        } else if word.len() >= 4 {
            named.programs.push(word);
        }
    }
    named
}

#[cfg(test)]
thread_local! {
    /// What a test has the switch name on its thread: tests never read the environment.
    static NAMED_HERE: std::cell::Cell<Option<&'static Named>> = const { std::cell::Cell::new(None) };
    /// How often the trace was reached on this thread.
    static REACHED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn spec() -> &'static Named {
    static NOTHING: Named = Named { all: false, programs: Vec::new() };
    NAMED_HERE.get().unwrap_or(&NOTHING)
}

#[cfg(not(test))]
fn spec() -> &'static Named {
    static NAMED: std::sync::OnceLock<Named> = std::sync::OnceLock::new();
    NAMED.get_or_init(|| named(baremetal_core::switches::TRACE_CLOTH.var().ok().as_deref()))
}

/// Whether `BAREMETAL_TRACE_CLOTH` names anything: then the lists that ran are kept for
/// [`Title::trace_cloth`], as they are for the trace of heap draws.
pub(super) fn on() -> bool {
    spec().any()
}

/// Place in `programs` of the first shader the pipeline called `name` has in its name.
fn program_of(programs: &[String], name: &str) -> Option<usize> {
    programs.iter().position(|h| name.contains(h.as_str()))
}

/// Whether the pixel stage of `b` reads two entries of one bound table: a block of rows and a table
/// could be those.
fn may_have_block(b: &Binding) -> bool {
    let (mut once, mut twice) = (0u64, 0u64);
    for e in b.ps_heap_access.iter().flat_map(|a| &a.bounded) {
        if let StageHeapElem::Table { slot, writes: false, .. } = e {
            let bit = 1u64 << (slot & 63);
            twice |= once & bit;
            once |= bit;
        }
    }
    twice != 0
}

/// What is known of the pipelines of one name.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// The switch has one of its hashes: every draw is looked at.
    Named,
    /// `all`: one of its draws had the block of rows beside a texture.
    Cloth,
    /// `all`: this many had not.
    Asked(u8),
    /// No cloth: not asked again before this picture.
    Not(u64),
}

/// The pipeline names met so far, each with a number.
#[derive(Default)]
struct Pipelines {
    numbers: HashMap<Box<str>, u32>,
    known: Vec<(Box<str>, Kind)>,
}

impl Pipelines {
    /// The number of the name of pipeline `b`, if a draw of it is looked at: `mesh` says it is a mesh draw.
    fn of(&mut self, named: &Named, b: &Binding, mesh: bool, picture: u64) -> Option<u32> {
        let number = match self.numbers.get(&*b.name) {
            Some(&number) => number,
            None => {
                let kind = match program_of(&named.programs, &b.name) {
                    Some(_) => Kind::Named,
                    None if named.all => Kind::Asked(0),
                    None => Kind::Not(u64::MAX),
                };
                self.known.push(((*b.name).into(), kind));
                let number = self.known.len() as u32 - 1;
                self.numbers.insert((*b.name).into(), number);
                number
            }
        };
        let kind = &mut self.known[number as usize].1;
        match *kind {
            Kind::Named => Some(number),
            Kind::Not(until) if picture < until => None,
            // Pipelines of one name differ: a pass without colour has the mesh shader alone.
            _ if !mesh || !may_have_block(b) => None,
            Kind::Not(_) => {
                *kind = Kind::Asked(0);
                Some(number)
            }
            Kind::Cloth | Kind::Asked(_) => Some(number),
        }
    }

    /// A draw of name `number` had the block of rows beside a texture, or had not: whether it is cloth.
    fn answer(&mut self, number: u32, has: bool, picture: u64) -> bool {
        let kind = &mut self.known[number as usize].1;
        match *kind {
            Kind::Named | Kind::Cloth => true,
            Kind::Asked(_) if has => {
                *kind = Kind::Cloth;
                true
            }
            Kind::Asked(n) => {
                *kind = if n + 1 >= TRIES { Kind::Not(picture.saturating_add(ASK_AGAIN)) } else { Kind::Asked(n + 1) };
                false
            }
            Kind::Not(_) => false,
        }
    }

    fn name(&self, number: u32) -> &str {
        &self.known[number as usize].0
    }
}

/// What was read of a texture, and what the texture was then.
struct Look<T> {
    serial: u64,
    uploads: u64,
    at: Instant,
    value: T,
}

/// The trace's own work.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Spent {
    draws: u64,
    cloth_draws: u64,
    /// Reads of a table's host texture and of its memory, and their bytes together.
    table_reads: u64,
    table_bytes: u64,
    /// Reads of a material texture's smallest level.
    zero_reads: u64,
    zero_bytes: u64,
    lines: u64,
}

/// The textures read so far.
#[derive(Default)]
struct Looks {
    /// By the table's key and the texel rows looked up.
    tables: HashMap<(usize, [u16; 3], u8), Look<Option<(Texels, InMemory)>>>,
    zeros: HashMap<usize, Look<Option<bool>>>,
    work: Spent,
}

/// All the trace keeps between pumps.
#[derive(Default)]
struct Trace {
    news: News,
    pipelines: Pipelines,
    looks: Looks,
    said: Option<Instant>,
}

impl<B: PresentBackend + DescriptorBackend> Title<B> {
    /// Looks at the cloth draws of what was just encoded (module docs).
    pub(crate) fn trace_cloth(&self, executed: &[Vec<Rc<NativeList<B>>>]) {
        #[cfg(test)]
        REACHED.set(REACHED.get() + 1);
        let named = spec();
        if !named.any() {
            return;
        }
        static TRACE: std::sync::Mutex<Option<Trace>> = std::sync::Mutex::new(None);
        let mut trace = TRACE.lock().unwrap_or_else(|e| e.into_inner());
        for line in self.cloth_lines(named, trace.get_or_insert_default(), executed, Instant::now()) {
            tracing::info!("{line}");
        }
    }

    /// The lines to write for the draws of `executed`.
    fn cloth_lines(&self, named: &Named, trace: &mut Trace, executed: &[Vec<Rc<NativeList<B>>>], at: Instant) -> Vec<String> {
        let picture = crate::frame::current();
        let mut lines = Vec::new();
        // Draws in a row mostly have one pipeline: its name is looked at once.
        let mut last: (*const Binding, Option<u32>) = (std::ptr::null(), None);
        for cmd in executed.iter().flatten().flat_map(|l| &l.cmds) {
            let Cmd::Draw { binding: Some(b), root, heaps: (Some(heap), _), call, .. } = cmd else { continue };
            trace.looks.work.draws += 1;
            if last.0 != Rc::as_ptr(b) {
                let mesh = matches!(call, DrawCall::Mesh { .. });
                last = (Rc::as_ptr(b), trace.pipelines.of(named, b, mesh, picture));
            }
            let Some(pipeline) = last.1 else { continue };
            let roots = root.iter().enumerate().filter_map(|(i, r)| Some((i, RootRef::from_root(r.as_ref()?))));
            let seen = self.cloth_of(pipeline, b, heap, roots, &mut trace.looks, at);
            let has = seen.cloth.rows.is_some() && seen.cloth.table.is_some();
            if !trace.pipelines.answer(pipeline, has, picture) {
                // Asked again at its next draw: the name is not known for cloth yet.
                last.0 = std::ptr::null();
                continue;
            }
            trace.looks.work.cloth_draws += 1;
            let Some(left_out) = trace.news.line(picture, seen.cloth, at) else { continue };
            trace.looks.work.lines += 1;
            lines.push(format!("{} frame={picture} left_out={left_out}", seen.line(trace.pipelines.name(pipeline))));
        }
        if trace.said.is_none_or(|said| at.duration_since(said) >= AGAIN) {
            if let Some(said) = trace.said {
                let w = std::mem::take(&mut trace.looks.work);
                let cloth = trace.pipelines.known.iter().filter(|k| matches!(k.1, Kind::Named | Kind::Cloth)).count();
                lines.push(format!(
                    "cloth: the trace's own work in {:.0} s: draws={} cloth_draws={} table_reads={} table_bytes={} zero_reads={} zero_bytes={} lines={} owed={} names={} cloth_names={cloth}",
                    at.duration_since(said).as_secs_f32(), w.draws, w.cloth_draws, w.table_reads, w.table_bytes, w.zero_reads,
                    w.zero_bytes, w.lines, trace.news.owed.len(), trace.pipelines.known.len(),
                ));
            }
            trace.said = Some(at);
        }
        lines
    }

    /// What a draw with pipeline `b`, of name number `pipeline`, takes its colour from.
    fn cloth_of<'a>(
        &self,
        pipeline: u32,
        b: &Binding,
        heap: &NativeHeap<B>,
        roots: impl Iterator<Item = (usize, RootRef<'a, B>)> + Clone,
        looks: &mut Looks,
        at: Instant,
    ) -> Seen
    where
        B: 'a,
    {
        let memory = self.host.memory();
        let mut seen = Seen {
            cloth: Cloth { pipeline, rows: None, table: None, first: None, textures: 0 },
            table: TableMore::default(),
            textures: Vec::new(),
        };
        // The heap index in the material's first word: the mask's.
        let mut word = [0; 4];
        let first = texture_index_sources(b).map(|(_, s)| s).filter(|s| !s.wide).min_by_key(|s| s.byte_offset);
        if let Some(address) = first.and_then(|s| texture_index_address(&self.host, &memory, s, roots.clone(), None))
            && read_title_bytes(&memory, address, &mut word)
        {
            seen.cloth.first = Some(texture_index(word));
        }
        // The textures the material's indices name.
        'sources: for (_, source) in texture_index_sources(b) {
            for slot in texture_index_slots(source) {
                let Some(address) = texture_index_address(&self.host, &memory, slot, roots.clone(), None) else { break };
                if !read_title_bytes(&memory, address, &mut word) {
                    continue;
                }
                let index = texture_index(word);
                if seen.textures.iter().any(|t| (t.offset, t.index) == (slot.byte_offset, index)) {
                    continue;
                }
                let Some((key, placed)) = self.host.entry_texture(heap, index) else { continue };
                let t = self.tracked(key);
                let base = placed.map(|p| p.0).or(t.map(|t| t.info.memory as u64));
                seen.textures.push(Texture {
                    offset: slot.byte_offset,
                    index,
                    key,
                    size: t.map(|t| (t.info.width, t.info.height)),
                    format: t.map(|t| t.info.format),
                    shows: self.shows_at(heap, index, key),
                    covered: self.covered_as(key),
                    base_mapped: base.is_some_and(|a| memory.resolve(a, 1).is_some()),
                    uploads: t.map(|t| t.uploads),
                    zero: self.smallest_is_zero(key, looks, at),
                });
                if seen.textures.len() == TEXTURES {
                    break 'sources;
                }
            }
        }
        seen.textures.sort_by_key(|t| (t.offset, t.index));
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for t in &seen.textures {
            (t.offset, t.index, t.key, t.shows, t.covered, t.base_mapped, t.zero).hash(&mut hasher);
        }
        seen.cloth.textures = hasher.finish();
        let bounded = |slot: usize| {
            b.ps_heap_access.iter().flat_map(|a| &a.bounded).filter_map(move |e| match e {
                StageHeapElem::Table { slot: s, offset, writes: false } if usize::from(*s) == slot => Some(*offset as usize),
                _ => None,
            })
        };
        for (slot, root) in roots {
            let RootRef::Table(table, start) = root else { continue };
            if table.kind != HeapKind::Resource {
                continue;
            }
            let block = bounded(slot).find_map(|e| match self.host.entry_view_of(table, start + e) {
                Some(View::Constant(address, ROWS_BYTES)) if address != 0 => Some(address),
                _ => None,
            });
            let Some(block) = block else { continue };
            let mut head = [0; 8];
            seen.cloth.rows = read_title_bytes(&memory, block, &mut head)
                .then(|| (u32::from_le_bytes([head[0], head[1], head[2], head[3]]), [head[4], head[5], head[6]]));
            let found = bounded(slot).map(|e| start + e).find_map(|e| Some((e, self.host.entry_texture(table, e)?)));
            if let Some((index, (key, placed))) = found {
                let t = self.tracked(key);
                seen.table = TableMore {
                    index,
                    size: t.map(|t| (t.info.width, t.info.height)),
                    format: t.map(|t| t.info.format),
                    uploads: t.map(|t| t.uploads),
                    serial: t.map(|t| t.serial),
                    gpu_written: t.map(|t| t.gpu_written),
                    memory: None,
                };
                let texels = seen.cloth.rows.and_then(|(scale, rows)| self.table_texels(key, scale, rows, looks, at));
                seen.table.memory = texels.map(|x| x.1);
                let address = match placed {
                    None => Address::Object,
                    Some((address, _)) => match self.placed.get(&address) {
                        Some(&(owner, _)) if owner == key => Address::Own,
                        Some(&(owner, _)) => Address::Taken(owner),
                        None => Address::None,
                    },
                };
                seen.cloth.table = Some(Table {
                    key,
                    shows: self.shows_at(table, index, key),
                    covered: self.covered_as(key),
                    address,
                    texels: texels.map(|x| x.0),
                });
            }
            break;
        }
        seen
    }

    /// What has the texels of texture `key`.
    pub(super) fn tracked(&self, key: usize) -> Option<&super::super::Tracked<B>> {
        let owner = self.owner_of(key);
        self.textures.get(&self.sharing_object(owner).unwrap_or(owner))
    }

    /// What entry `index` of `heap` shows, the title's record there naming texture `key`.
    fn shows_at(&self, heap: &NativeHeap<B>, index: usize, key: usize) -> Shows {
        match (heap.shows_at(index), self.tracked(key)) {
            (None, _) => Shows::Empty,
            (Some(shown), Some(t)) if shown == key => match t.dropped {
                _ if !t.gpu_written && (t.uploads == 0 || t.blank) => Shows::Unfilled,
                0 => Shows::Whole,
                n => Shows::Small(n),
            },
            _ => Shows::Old,
        }
    }

    fn covered_as(&self, key: usize) -> Covered {
        if self.host.is_covered(key) {
            Covered::Emptied
        } else if self.kept.contains(key) {
            if self.kept.hold > 0 { Covered::Held } else { Covered::Kept }
        } else if self.covered.contains_key(&key) {
            Covered::Yes
        } else {
            Covered::No
        }
    }

    /// The host texture entries of `key` show, the first level it has, and that level's size in bytes
    /// a row and in rows.
    pub(super) fn host_level(&self, key: usize, t: &super::super::Tracked<B>, last: bool) -> Option<(Rc<B::Texture>, usize, usize, usize)> {
        let desc = t.info.host_desc_without(t.dropped)?;
        if desc.dim == TexDim::D3 || desc.format.is_depth() {
            return None;
        }
        let level = if last { desc.mips.max(1) - 1 } else { 0 };
        let (wide, high) = ((desc.width >> level).max(1), (desc.height >> level).max(1));
        let texture = self.host.texture_at(key).unwrap_or_else(|| t.texture.clone());
        Some((texture, level, desc.format.row_bytes(wide), high.div_ceil(desc.format.block().0)))
    }

    /// Whether the smallest level of the host texture of `key` is all zeros: read when the texture is
    /// another or was filled again, and each [`LOOK`].
    fn smallest_is_zero(&self, key: usize, looks: &mut Looks, at: Instant) -> Option<bool> {
        let t = self.tracked(key)?;
        if let Some(look) = looks.zeros.get(&key)
            && (look.serial, look.uploads) == (t.serial, t.uploads)
            && at.duration_since(look.at) < LOOK
        {
            return look.value;
        }
        let value = self.host_level(key, t, true).and_then(|(texture, level, row, rows)| {
            let mut bytes = vec![UNREAD; row * rows];
            self.host.backend.read_texture(&texture, level, 0, &mut bytes, row, row * rows);
            looks.work.zero_reads += 1;
            looks.work.zero_bytes += bytes.len() as u64;
            bytes.iter().any(|&b| b != UNREAD).then(|| bytes.iter().all(|&b| b == 0))
        });
        if looks.zeros.len() >= LOOKS {
            looks.zeros.clear();
        }
        looks.zeros.insert(key, Look { serial: t.serial, uploads: t.uploads, at, value });
        value
    }

    /// The rows of table `key` that row numbers `rows` at `scale` fall in, on the host and in title
    /// memory: for a plain texture of four bytes a texel, of at most [`TABLE_BYTES`]. Read when the
    /// texture is another or was filled again, and each [`LOOK`].
    fn table_texels(&self, key: usize, scale: u32, rows: [u8; 3], looks: &mut Looks, at: Instant) -> Option<(Texels, InMemory)> {
        let t = self.tracked(key)?;
        let desc = t.info.host_desc_without(t.dropped)?;
        let plain = matches!(desc.format, Format::Rgba8Unorm | Format::Rgba8UnormSrgb | Format::Bgra8Unorm | Format::Bgra8UnormSrgb);
        if !plain || desc.dim != TexDim::D2 || t.info.size > TABLE_BYTES {
            return None;
        }
        let (texture, _, row, high) = self.host_level(key, t, false)?;
        let (found, count) = texel_rows(scale, rows, high);
        if count == 0 || row * high > TABLE_BYTES {
            return None;
        }
        if let Some(look) = looks.tables.get(&(key, found, count))
            && (look.serial, look.uploads) == (t.serial, t.uploads)
            && at.duration_since(look.at) < LOOK
        {
            return look.value;
        }
        let mut host = vec![UNREAD; row * high];
        self.host.backend.read_texture(&texture, 0, 0, &mut host, row, row * high);
        // Title memory's level the host texture begins at, as an upload would make it.
        let layout = &t.info.layout;
        let mut tiled = vec![0; t.info.size];
        let unreadable = super::super::read_into(Some(&self.host.memory()), t.info.memory as usize, &mut tiled, t.partial);
        let level = layout.mips.get(t.dropped).filter(|m| m.width as usize * 4 == row && m.height as usize == high);
        let mut memory = vec![0; row * high];
        let detiled = level.is_some() && layout.detile(&tiled, t.dropped as u32, 0, &mut memory, row, row * high).is_ok();
        super::super::to_host(t.info.format, &mut memory);
        looks.work.table_reads += 1;
        looks.work.table_bytes += (host.len() + tiled.len()) as u64;
        let used = &found[..usize::from(count)];
        let of = |bytes: &[u8], y: u16| bytes[usize::from(y) * row..][..row].to_vec();
        let value = used.iter().any(|&y| of(&host, y).iter().any(|&b| b != UNREAD)).then(|| {
            let (mut texels, mut in_memory) = ([[0; 4]; 9], [[0; 4]; 9]);
            let columns = [0, row / 8, row / 4 - 1];
            for (n, &y) in used.iter().enumerate() {
                for (c, &x) in columns.iter().enumerate() {
                    let texel = |bytes: &[u8]| -> [u8; 4] { bytes[usize::from(y) * row + x * 4..][..4].try_into().expect("four bytes") };
                    (texels[n * 3 + c], in_memory[n * 3 + c]) = (texel(&host), texel(&memory));
                }
            }
            let same = used.iter().all(|&y| of(&host, y) == of(&memory, y));
            let rows_hash = |bytes: &[u8]| hashed(used.iter().flat_map(|&y| of(bytes, y)));
            let verdict = match (unreadable || !detiled, same) {
                (true, _) => Memory::Unreadable,
                (false, true) => Memory::Same,
                (false, false) => Memory::Differs,
            };
            (
                Texels { rows: found, count, host: texels, host_rows: rows_hash(&host), memory: verdict },
                InMemory { texels: in_memory, rows: rows_hash(&memory) },
            )
        });
        if looks.tables.len() >= LOOKS {
            looks.tables.clear();
        }
        looks.tables.insert((key, found, count), Look { serial: t.serial, uploads: t.uploads, at, value });
        value
    }
}

#[cfg(test)]
#[path = "cloth_tests.rs"]
pub(super) mod tests;
