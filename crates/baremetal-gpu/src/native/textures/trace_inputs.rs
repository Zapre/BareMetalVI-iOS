//! `BAREMETAL_TRACE_DRAW_INPUTS=<shader hash>[,<hash>]`: what the graphics chip has in front of it at
//! the draws and dispatches of these programs, against title memory.
//!
//! About once in 64 pictures (for a program that reads a tile once, `once.rs`, every time) the list
//! that holds such a command gets copies before and after it, in the same command buffer: the first
//! bytes of the buffers its tables and roots show and of its arguments, and a block of the textures it
//! reads and writes, into small textures of the trace's own. When the chip is done with them they are
//! compared with what title memory held as the submission was made, and one line says so. Nothing
//! waits for it; at most [`MOST`] commands are looked at at a time, [`PARTS`] things of each.
//!
//! A buffer is copied by its title address, not through the heap entry: what is compared is the
//! memory, and an entry that shows another buffer is not seen here. A texture is the host's copy the
//! entry shows.

use super::super::host::DescriptorBackend;
use super::super::list::{Binding, Cmd, Root};
use super::once::Reads;
use super::{NativeList, Title, to_host};
use crate::descriptor::{View, view_records};
use baremetal_backend::resources::{Format, HeapKind, PresentBackend, TexDim, TextureDesc};
use std::fmt::Write as _;
use std::rc::Rc;

/// Pictures between two looks at the same program.
const EVERY: u64 = 64;
/// Commands looked at at a time, and lines in all.
const MOST: usize = 12;
const LINES: u32 = 4000;
const PARTS: usize = 14;
/// Pictures a command is waited for.
const LONGEST: u64 = 600;
/// Bytes of a buffer: three records of the title's largest quad table.
const BYTES: usize = 256;
/// Texels a side of a texture's block.
const SIDE: usize = 256;
/// Title bytes of a texture that is compared.
const COMPARED: usize = 4 << 20;

/// What a copy is held against.
pub(super) enum Against {
    /// The same bytes in title memory; `None`: not mapped.
    Memory(Option<Vec<u8>>),
    /// The copy after the command.
    After,
    Nothing,
}

pub(super) struct Part<B: PresentBackend + DescriptorBackend> {
    pub(super) name: String,
    before: Rc<B::Texture>,
    after: Option<Rc<B::Texture>>,
    row: usize,
    rows: usize,
    /// Bytes of a texel or block.
    unit: usize,
    pub(super) against: Against,
}

pub(super) struct Look<B: PresentBackend + DescriptorBackend> {
    what: String,
    pub(super) parts: Vec<Part<B>>,
    frame: u64,
    /// Once the list has run: the mark of the work it was in.
    mark: Option<Option<u64>>,
}

pub(in crate::native) struct Inputs<B: PresentBackend + DescriptorBackend> {
    programs: Vec<String>,
    /// The picture each was last looked at in.
    last: Vec<Option<u64>>,
    pub(super) looks: Vec<Look<B>>,
    lines: u32,
}

impl<B: PresentBackend + DescriptorBackend> Inputs<B> {
    pub(in crate::native) fn from_env() -> Self {
        Self::new(&baremetal_core::switches::TRACE_DRAW_INPUTS.var().unwrap_or_default())
    }

    pub(super) fn new(programs: &str) -> Self {
        let hash = |p: &&str| p.len() >= 8 && p.bytes().all(|b| b.is_ascii_hexdigit());
        let programs: Vec<String> = programs.split(',').map(str::trim).filter(hash).map(str::to_lowercase).collect();
        Self { last: vec![None; programs.len()], programs, looks: Vec::new(), lines: 0 }
    }
}

/// The copies to put before and after a command.
struct Copies<B: PresentBackend + DescriptorBackend> {
    parts: Vec<Part<B>>,
    before: NativeList<B>,
    after: NativeList<B>,
}

impl<B: PresentBackend + DescriptorBackend> Title<B> {
    /// The submission being made runs `lists`: those with a command to look at get its copies.
    pub(in crate::native) fn trace_inputs<'a>(&mut self, lists: impl Iterator<Item = &'a mut NativeList<B>>)
    where
        B: 'a,
    {
        if self.inputs.programs.is_empty() {
            return;
        }
        self.say_inputs();
        let frame = crate::frame::current();
        for list in lists {
            let mut more = Vec::new();
            for at in 0..list.cmds.len() {
                if self.inputs.looks.len() >= MOST || self.inputs.lines >= LINES {
                    break;
                }
                let Some(binding) = binding_of(&list.cmds[at]) else { continue };
                let Some(n) = self.inputs.programs.iter().position(|p| binding.name.contains(p.as_str())) else { continue };
                let due = binding.reads != Reads::Often || self.inputs.last[n].is_none_or(|last| frame >= last + EVERY);
                if !due {
                    continue;
                }
                self.inputs.last[n] = Some(frame);
                let what = format!("{} frame={frame} {}", binding.name, call_of(&list.cmds[at]));
                let copies = self.copies_for(&list.cmds[at]);
                more.extend(copies.before.cmds.into_iter().map(|c| (at, c)));
                more.extend(copies.after.cmds.into_iter().map(|c| (at + 1, c)));
                self.inputs.looks.push(Look { what, parts: copies.parts, frame, mark: None });
            }
            list.merge_cmds(more);
        }
    }

    fn copies_for(&self, cmd: &Cmd<B>) -> Copies<B> {
        let mut c = Copies { parts: Vec::new(), before: NativeList::default(), after: NativeList::default() };
        let (root, indirect) = match cmd {
            Cmd::Dispatch { root, indirect, .. } | Cmd::Draw { root, indirect, .. } => (root, indirect),
            _ => return c,
        };
        let binding = binding_of(cmd);
        // Where a tile goes in its map.
        let mut to = [0; 2];
        for (slot, root) in root.iter().enumerate() {
            match root {
                Some(Root::View(address)) => self.buffer(&mut c, format!("root{slot}"), *address, BYTES),
                Some(Root::Table(heap, at)) if heap.kind == HeapKind::Resource => {
                    let count = binding.and_then(|b| b.table_entries.iter().find(|e| usize::from(e.0) == slot)).map_or(8, |e| e.1);
                    let views: Vec<Option<View>> = {
                        let views = view_records();
                        (*at..*at + count).map(|i| views.get(self.host.entry_record(heap, i)).ok().cloned()).collect()
                    };
                    if binding.is_some_and(|b| b.reads != Reads::Often)
                        && let Some(Some(View::Constant(address, _))) = views.get(2)
                    {
                        to = self.words(*address + 16).unwrap_or_default();
                    }
                    for (i, view) in views.iter().enumerate() {
                        let name = format!("t{slot}[{i}]");
                        match view {
                            Some(View::Constant(address, size)) => self.buffer(&mut c, name, *address, *size as usize),
                            Some(view) => match self.host.view_buffer(view) {
                                Some((address, size)) => self.buffer(&mut c, name, address, size as usize),
                                None => {
                                    let written = matches!(view, View::Unordered(..) | View::Placed(true, ..));
                                    if let Some(key) = key_of(view) {
                                        self.texture(&mut c, name, key, written, if written { to } else { [0; 2] });
                                    }
                                }
                            },
                            None => {}
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(address) = indirect {
            self.buffer(&mut c, "arguments".into(), *address, 20);
        }
        if let Cmd::Draw { targets, .. } = cmd
            && let Some(target) = targets.color.first()
        {
            let found = self.textures.iter().find(|(_, t)| Rc::ptr_eq(&t.texture, target)).map(|(&k, _)| k);
            if let Some(key) = found {
                self.texture(&mut c, "target".into(), key, true, [0; 2]);
            }
        }
        c
    }

    fn words(&self, address: u64) -> Option<[usize; 2]> {
        let mut b = [0; 8];
        let word = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
        super::bake::read_title_bytes(&self.host.memory(), address, &mut b).then(|| [word(&b), word(&b[4..])])
    }

    fn buffer(&self, c: &mut Copies<B>, name: String, address: u64, size: usize) {
        let len = size.min(BYTES) & !3;
        if c.parts.len() >= PARTS || len == 0 || address == 0 {
            return;
        }
        let Ok(before) = self.host.texture(&TextureDesc::d2(Format::R32Uint, len / 4, 1)) else { return };
        c.before.copy_buffer_to_texture(address, len, len, len, [len / 4, 1, 1], &before, 0, 0, [0; 3]);
        let mut held = vec![0; len];
        let held = super::bake::read_title_bytes(&self.host.memory(), address, &mut held).then_some(held);
        let name = format!("{name} {address:#x}+{size}");
        c.parts.push(Part { name, before, after: None, row: len, rows: 1, unit: 4, against: Against::Memory(held) });
    }

    /// The block from texel `to` on (from the start of the block of [`SIDE`] it is in) of what texture
    /// `key` shows, at the finest level it has.
    fn texture(&self, c: &mut Copies<B>, name: String, key: usize, written: bool, to: [usize; 2]) {
        let owner = self.owner_of(key);
        let owner = self.sharing_object(owner).unwrap_or(owner);
        let (Some(t), Some(shown)) = (self.textures.get(&owner), self.host.texture_at(key)) else {
            // Nothing the chip could read texels from.
            if c.parts.len() < PARTS
                && let Ok(before) = self.host.texture(&TextureDesc::d2(Format::R32Uint, 1, 1))
            {
                let name = format!("{name} {key:#x} NO TEXTURE");
                c.parts.push(Part { name, before, after: None, row: 4, rows: 1, unit: 4, against: Against::Nothing });
            }
            return;
        };
        let Some(desc) = t.info.host_desc_without(t.dropped) else { return };
        if c.parts.len() >= PARTS || desc.format.is_depth() {
            return;
        }
        let (block, unit) = desc.format.block();
        let from = [to[0] / SIDE * SIDE, to[1] / SIDE * SIDE];
        let from = if from[0] < desc.width && from[1] < desc.height { from } else { [0; 2] };
        let size = [(desc.width - from[0]).min(SIDE), (desc.height - from[1]).min(SIDE)];
        let own = TextureDesc::d2(desc.format, size[0].next_multiple_of(block), size[1].next_multiple_of(block));
        let Ok(before) = self.host.texture(&own) else { return };
        let copy = |list: &mut NativeList<B>, into: &Rc<B::Texture>| {
            list.copy_texture_region(&shown, 0, 0, [from[0], from[1], 0], [size[0], size[1], 1], into, 0, 0, [0; 3]);
        };
        copy(&mut c.before, &before);
        let (row, rows) = (size[0].div_ceil(block) * unit, size[1].div_ceil(block));
        let mut after = None;
        let against = if written {
            after = self.host.texture(&own).ok();
            if let Some(after) = &after {
                copy(&mut c.after, after);
            }
            Against::After
        } else if t.kept_from_memory() || t.info.size > COMPARED || desc.dim == TexDim::D3 || from != [0; 2] {
            Against::Nothing
        } else {
            Against::Memory(self.level_in_memory(owner, row, rows, unit))
        };
        let mut name = format!("{name} {key:#x} {}x{} {:?} of {}", desc.width, desc.height, desc.format, t.info.width);
        let _ = write!(name, " uploads={} left_off={}", t.uploads, t.dropped);
        for (is, word) in [
            (t.kept_from_memory(), "gpu"),
            (self.marks.suspects.contains_key(&owner), "behind"),
            (self.shrunk.contains(&owner), "small"),
            (self.trimmed.contains(&owner), "trimmed"),
            (self.incoming.is_coming(owner), "coming"),
        ] {
            if is {
                let _ = write!(name, " {word}");
            }
        }
        c.parts.push(Part { name, before, after, row, rows, unit, against });
    }

    /// The block of the finest level texture `key` has, as title memory holds it.
    fn level_in_memory(&self, key: usize, row: usize, rows: usize, unit: usize) -> Option<Vec<u8>> {
        let t = self.textures.get(&key)?;
        let mut tiled = vec![0; t.info.size];
        if !super::bake::read_title_bytes(&self.host.memory(), t.info.memory as u64, &mut tiled) {
            return None;
        }
        let m = t.info.layout.mips.get(t.dropped)?;
        let pitch = m.width as usize * unit;
        let whole = pitch * m.height as usize;
        let mut linear = vec![0; whole];
        t.info.layout.detile(&tiled, t.dropped as u32, 0, &mut linear, pitch, whole).ok()?;
        let mut block = Vec::with_capacity(row * rows);
        for y in 0..rows {
            block.extend_from_slice(linear.get(y * pitch..)?.get(..row)?);
        }
        to_host(t.info.format, &mut block);
        Some(block)
    }

    /// Says what the chip had for the commands it is done with.
    fn say_inputs(&mut self) {
        let backend = &self.host.backend;
        for look in &mut self.inputs.looks {
            // The list that ran held the only other handles on the trace's textures.
            if look.mark.is_none() && look.parts.iter().all(|p| Rc::strong_count(&p.before) == 1) {
                look.mark = Some(backend.work_mark());
            }
        }
        let (over, looks): (Vec<_>, Vec<_>) = std::mem::take(&mut self.inputs.looks)
            .into_iter()
            .partition(|l| l.mark.is_some_and(|m| m.is_none_or(|m| backend.work_done(m))));
        self.inputs.looks = looks;
        // A queue that is held for good does not end the trace.
        let frame = crate::frame::current();
        self.inputs.looks.retain(|l| frame <= l.frame + LONGEST);
        for look in over {
            self.inputs.lines += 1;
            let line = line(&self.host.backend, &look);
            tracing::info!(command = look.what, "draw inputs:{line}");
        }
    }
}

fn line<B: PresentBackend + DescriptorBackend>(backend: &B, look: &Look<B>) -> String {
    let mut line = String::new();
    for p in &look.parts {
        let read = |t: &B::Texture| {
            let mut texels = vec![0; p.row * p.rows];
            backend.read_texture(t, 0, 0, &mut texels, p.row, p.row * p.rows);
            texels
        };
        let _ = write!(line, "; {}", p.name);
        let before = read(&p.before);
        let zeros = |b: &[u8]| b.chunks(p.unit).filter(|t| t.iter().all(|&b| b == 0)).count();
        let of = before.len() / p.unit;
        match &p.against {
            Against::Nothing => _ = write!(line, " zeros={}/{of}", zeros(&before)),
            Against::Memory(None) => _ = write!(line, " zeros={}/{of} MEMORY NOT READ", zeros(&before)),
            Against::Memory(Some(held)) => {
                let _ = write!(line, " zeros={}/{of} {}", zeros(&before), compared(&before, held, p.unit));
            }
            Against::After => {
                let Some(after) = p.after.as_ref().map(|t| read(t)) else { continue };
                let changed = before.chunks(p.unit).zip(after.chunks(p.unit)).filter(|(a, b)| a != b).count();
                let _ = write!(line, " changed={changed}/{of} zeros={}->{}", zeros(&before), zeros(&after));
            }
        }
    }
    line
}

/// How what the chip had compares with title memory, in units.
fn compared(chip: &[u8], memory: &[u8], unit: usize) -> String {
    let mut other = chip.chunks(unit).zip(memory.chunks(unit)).enumerate().filter(|(_, (a, b))| a != b);
    let Some((at, (chip, memory))) = other.next() else { return "equal".into() };
    let hex = |b: &[u8]| b.iter().take(8).rev().map(|b| format!("{b:02x}")).collect::<String>();
    format!("OTHER {} from {at}: chip {} memory {}", 1 + other.count(), hex(chip), hex(memory))
}

fn binding_of<B: PresentBackend + DescriptorBackend>(cmd: &Cmd<B>) -> Option<&Binding> {
    match cmd {
        Cmd::Dispatch { pso, .. } => pso.binding.as_ref(),
        Cmd::Draw { binding, .. } => binding.as_deref(),
        _ => None,
    }
}

fn call_of<B: PresentBackend + DescriptorBackend>(cmd: &Cmd<B>) -> String {
    match cmd {
        Cmd::Dispatch { groups, root, .. } => format!("groups={groups:?}{}", constants(root)),
        Cmd::Draw { call, state, root, .. } => format!("{call:?} {state:?}{}", constants(root)),
        _ => String::new(),
    }
}

fn constants<B: PresentBackend + DescriptorBackend>(root: &[Option<Root<B>>]) -> String {
    let mut s = String::new();
    for (slot, r) in root.iter().enumerate() {
        if let Some(Root::Constants(words)) = r {
            let _ = write!(s, " root{slot}={:x?}", &words[..words.len().min(16)]);
        }
    }
    s
}

fn key_of(view: &View) -> Option<usize> {
    match view {
        &View::Shader(r, _) | &View::Unordered(r, ..) if r != 0 => Some(r),
        View::Placed(_, res, d) if res[0] > 1 => Some(super::placed_key(u64::from(d[10]) | u64::from(d[11]) << 32, res)),
        _ => None,
    }
}

#[cfg(test)]
#[path = "trace_inputs_tests.rs"]
mod tests;
