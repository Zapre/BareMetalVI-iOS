//! `BAREMETAL_TRACE_CLOTH=<hash>[,<hash>...]` (diagnostics, off by default): what draws with those
//! shaders take the colour of people's cloth from.
//!
//! The hashes are looked for in the pipeline's name ([`Binding::name`]), and a mesh pipeline's name has
//! its mesh shader only: a cloth pixel shader drawn from a mesh one is named by the mesh shader it is
//! linked with (the "first bind" lines of any log have both).
//!
//! Such a pixel shader (`aca064965cbaebb7`, with mesh `33298f350b29352f`, is one) samples a mask, whose heap index is the first word of the
//! material's block in a raw buffer, and looks up its green in a row of a small colour table, with two
//! more rows blended over it by red and blue. The colour table is in a bound table, and beside it is a
//! 48-byte constant buffer with the three row numbers in the bytes at 4 (255: no row). A shirt went from
//! orange to red and back on the phone, and no log said which of the three had changed.
//!
//! A line is written when a draw has a program, row numbers, colour table and mask, in the states they
//! are in, that no draw of the picture before had: at most [`LINES`] a second of those whose textures
//! are whole, and as many of the others. A colour table's heap index changes from picture to picture
//! with its descriptor table: a new one alone makes no line.

use super::*;
use std::time::{Duration, Instant};

/// Lines a second, of either kind.
const LINES: u32 = 4;
/// Bytes of the constant buffer with the row numbers.
const ROWS_BYTES: u32 = 48;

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

/// A texture a cloth draw reads: its key, and what its entry shows.
type Read = (usize, Shows);

/// What a cloth draw takes its colour from.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Cloth {
    /// Place of its shader in the switch's list.
    program: usize,
    rows: Option<[u8; 3]>,
    table: Option<Read>,
    /// The mask, after its heap index.
    mask: Option<(usize, Read)>,
}

impl Cloth {
    fn is_whole(&self) -> bool {
        [self.table, self.mask.map(|m| m.1)].iter().all(|t| t.is_none_or(|t| t.1 == Shows::Whole))
    }
}

/// What the draws of this picture and of the one before had.
#[derive(Default)]
struct News {
    picture: u64,
    now: HashSet<Cloth>,
    before: HashSet<Cloth>,
    since: Option<Instant>,
    /// Lines written since then, with whole textures and with others.
    lines: [u32; 2],
    left_out: u64,
}

impl News {
    /// Whether to write a line for `cloth` of picture `picture`: how many were left out since the last.
    fn line(&mut self, picture: u64, cloth: Cloth, at: Instant) -> Option<u64> {
        if picture != self.picture {
            self.picture = picture;
            std::mem::swap(&mut self.now, &mut self.before);
            self.now.clear();
        }
        if !self.now.insert(cloth) || self.before.contains(&cloth) {
            return None;
        }
        if self.since.is_none_or(|s| at.duration_since(s) >= Duration::from_secs(1)) {
            (self.since, self.lines) = (Some(at), [0; 2]);
        }
        let lines = &mut self.lines[usize::from(!cloth.is_whole())];
        if *lines == LINES {
            self.left_out += 1;
            return None;
        }
        *lines += 1;
        Some(std::mem::take(&mut self.left_out))
    }
}

/// The shaders `BAREMETAL_TRACE_CLOTH` names.
fn programs() -> &'static [String] {
    static NAMED: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    NAMED.get_or_init(|| named(baremetal_core::switches::TRACE_CLOTH.var().ok().as_deref()))
}

fn named(list: Option<&str>) -> Vec<String> {
    list.unwrap_or("").split(',').map(|h| h.trim().to_ascii_lowercase()).filter(|h| h.len() >= 4).collect()
}

/// Place in `programs` of the first shader the pipeline called `name` has in its name.
fn program_of(programs: &[String], name: &str) -> Option<usize> {
    programs.iter().position(|h| name.contains(h.as_str()))
}

impl<B: PresentBackend + DescriptorBackend> Title<B> {
    /// Looks at the cloth draws of what was just encoded (module docs).
    #[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
    pub(crate) fn trace_cloth(&self, executed: &[Vec<Rc<NativeList<B>>>]) {
        let programs = programs();
        if programs.is_empty() {
            return;
        }
        static NEWS: std::sync::Mutex<Option<News>> = std::sync::Mutex::new(None);
        let mut news = NEWS.lock().unwrap_or_else(|e| e.into_inner());
        let news = news.get_or_insert_default();
        let picture = crate::frame::current();
        // Draws in a row mostly have one pipeline: its name is looked at once.
        let mut last: (*const Binding, Option<usize>) = (std::ptr::null(), None);
        for cmd in executed.iter().flatten().flat_map(|l| &l.cmds) {
            let Cmd::Draw { binding: Some(b), root, heaps: (Some(heap), _), .. } = cmd else { continue };
            if last.0 != Rc::as_ptr(b) {
                last = (Rc::as_ptr(b), program_of(programs, &b.name));
            }
            let Some(program) = last.1 else { continue };
            let roots = root.iter().enumerate().filter_map(|(i, r)| Some((i, RootRef::from_root(r.as_ref()?))));
            let (cloth, table_index) = self.cloth_of(program, b, heap, roots);
            let Some(left_out) = news.line(picture, cloth, Instant::now()) else { continue };
            let size = |t: Option<Read>| t.and_then(|(key, _)| self.tracked(key)).map(|t| (t.info.width, t.info.height));
            let mask = cloth.mask.map(|m| m.1);
            tracing::info!(
                frame = picture,
                program = %programs[program],
                rows = ?cloth.rows,
                ?table_index,
                table = ?cloth.table.map(|t| t.1),
                table_size = ?size(cloth.table),
                table_key = ?cloth.table.map(|t| t.0),
                mask_index = ?cloth.mask.map(|m| m.0),
                mask = ?mask.map(|t| t.1),
                mask_size = ?size(mask),
                mask_key = ?mask.map(|t| t.0),
                left_out,
                "cloth: the row numbers, colour table and mask of a draw are not those of the picture before"
            );
        }
    }

    /// What a draw with pipeline `b` takes its colour from, and the heap index of its colour table.
    fn cloth_of<'a>(
        &self,
        program: usize,
        b: &Binding,
        heap: &NativeHeap<B>,
        roots: impl Iterator<Item = (usize, RootRef<'a, B>)> + Clone,
    ) -> (Cloth, Option<usize>)
    where
        B: 'a,
    {
        let memory = self.host.memory();
        let mut cloth = Cloth { program, rows: None, table: None, mask: None };
        let mut table_index = None;
        // The first texture of the material.
        let first = texture_index_sources(b).map(|(_, s)| s).filter(|s| !s.wide).min_by_key(|s| s.byte_offset);
        let mut word = [0; 4];
        if let Some(address) = first.and_then(|s| texture_index_address(&self.host, &memory, s, roots.clone(), None))
            && read_title_bytes(&memory, address, &mut word)
        {
            let index = texture_index(word);
            cloth.mask = self.read_at(heap, index).map(|t| (index, t));
        }
        let bounded = |slot: usize| {
            b.ps_heap_access.iter().flat_map(|a| &a.bounded).filter_map(move |e| match e {
                StageHeapElem::Table { slot: s, offset, writes: false } if usize::from(*s) == slot => Some(*offset as usize),
                _ => None,
            })
        };
        for (slot, root) in roots {
            let RootRef::Table(table, at) = root else { continue };
            if table.kind != HeapKind::Resource {
                continue;
            }
            let rows = bounded(slot).find_map(|e| match self.host.entry_view_of(table, at + e) {
                Some(View::Constant(address, ROWS_BYTES)) if address != 0 => Some(address + 4),
                _ => None,
            });
            let Some(rows) = rows else { continue };
            cloth.rows = read_title_bytes(&memory, rows, &mut word).then_some([word[0], word[1], word[2]]);
            table_index = bounded(slot).map(|e| at + e).find(|&e| self.host.entry_texture(table, e).is_some());
            cloth.table = table_index.and_then(|e| self.read_at(table, e));
            break;
        }
        (cloth, table_index)
    }

    /// What has the texels of texture `key`.
    fn tracked(&self, key: usize) -> Option<&super::super::Tracked<B>> {
        let owner = self.owner_of(key);
        self.textures.get(&self.sharing_object(owner).unwrap_or(owner))
    }

    /// The texture the title's record in entry `index` names, and what the entry shows.
    fn read_at(&self, heap: &NativeHeap<B>, index: usize) -> Option<Read> {
        let (key, _) = self.host.entry_texture(heap, index)?;
        let shows = match (heap.shows_at(index), self.tracked(key)) {
            (None, _) => Shows::Empty,
            (Some(shown), Some(t)) if shown == key => match t.dropped {
                _ if !t.gpu_written && (t.uploads == 0 || t.blank) => Shows::Unfilled,
                0 => Shows::Whole,
                n => Shows::Small(n),
            },
            _ => Shows::Old,
        };
        Some((key, shows))
    }
}

#[cfg(test)]
#[path = "cloth_tests.rs"]
mod tests;
