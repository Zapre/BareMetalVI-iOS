//! The cloth trace (`cloth.rs`), and that the scan notices what cloth draws read.

use super::*;
use crate::descriptor;
use crate::native::host::mirror_tests::Recording;
use crate::native::list::{StageHeapAccess, Targets};
use crate::native::textures::marks::tests::Tables;
use crate::native::textures::{TextureInfo, placed_key};
use baremetal_backend::resources::Topology;
use baremetal_formats::texture::{Desc, Dimension, Layout, Swizzle};

/// Entries of the one heap: the colour table and the row numbers (root table 1), the materials' buffer
/// (root table 0) and the mask, which only a word of that buffer names.
pub(in crate::native::textures::bake) const TABLE: usize = 0;
const ROWS: usize = 1;
const MATERIALS: usize = 2;
pub(in crate::native::textures::bake) const MASK: usize = 3;
/// Where the draw's material is in the buffer.
pub(in crate::native::textures::bake) const MATERIAL: usize = 0x120;
/// The name of the pipeline the draw is of.
pub(in crate::native::textures::bake) const NAME: &str = "mesh 33298f350b29352f";

/// The title makes a view of a table 13 texels wide and `high` high at `at` and writes its record into
/// entry `entry`, as [`Tables::place`] does for one a texel high. Its key and its description.
pub(in crate::native::textures::bake) fn place(s: &mut Tables, entry: usize, at: usize, high: u32) -> (usize, [u32; 14]) {
    if high == 1 {
        return (s.place(entry, at), [13; 14]);
    }
    let desc = Desc {
        dimension: Dimension::Tex2d,
        width: 13,
        height: high,
        depth: 1,
        mips: 1,
        element_bytes: 4,
        block: 1,
        samples: 1,
        swizzle: Swizzle::LINEAR,
    };
    let layout = Layout::new(&desc).unwrap();
    let (address, words) = (s.address(at) as u64, [13 + (high << 8); 14]);
    let key = placed_key(address, &words);
    let info = TextureInfo {
        dimension: Dimension::Tex2d,
        format: 28,
        width: 13,
        height: high,
        depth_or_layers: 1,
        flags: 0,
        size: layout.size as usize,
        layout,
        memory: address as *const u8,
    };
    // The pool of `Tables` is number 1.
    s.t.placed_view(address, key, 1, info, true);
    let mut srv = [0u32; 10];
    (srv[0], srv[1], srv[5]) = (28, 4, 1);
    let record = s.records[entry].as_ptr() as u64;
    descriptor::create_srv(std::ptr::null(), key as _, &srv, record);
    assert!(s.t.host.mirror(record).unwrap());
    s.keys.push(key);
    (key, words)
}

/// A cloth draw, bound as the host found `aca064965cbaebb7` to be: eight texture indices from the word
/// root constants 4 give on.
pub(in crate::native::textures::bake) struct Draw {
    pub(in crate::native::textures::bake) s: Tables,
    pub(in crate::native::textures::bake) b: Binding,
    pub(in crate::native::textures::bake) roots: Vec<(usize, Root<Recording>)>,
    /// The title's buffer object of the materials: each draw its own, for tests run beside each other.
    buffer: usize,
}

impl Draw {
    pub(in crate::native::textures::bake) fn new() -> Self {
        Self::with_table(1)
    }

    /// The draw with a colour table `high` texels high.
    fn with_table(high: u32) -> Self {
        Self::in_heap(high, crate::native::textures::marks::tests::ENTRIES)
    }

    /// The same in a heap of `entries` entries.
    pub(in crate::native::textures::bake) fn in_heap(high: u32, entries: usize) -> Self {
        let mut s = Tables::with_entries(true, entries);
        s.t.covered_clear = true;
        for (entry, address, high) in [(TABLE, 0x3000, high), (MASK, 0x4000, 1)] {
            let (key, words) = place(&mut s, entry, address, high);
            // The record of a view placed there: no resource object of the title is behind the key.
            let at = s.address(address) as u64;
            assert_eq!(key, placed_key(at, &words));
            let mut view = [0; 16];
            (view[10], view[11]) = (at as u32, (at >> 32) as u32);
            descriptor::record(s.records[entry].as_ptr() as u64, View::Placed(false, words, view));
        }
        s.submit(&[]);
        s.memory[0x5000 + MATERIAL..][..4].copy_from_slice(&(MASK as u32).to_le_bytes());
        s.memory[0x6000..][..4].copy_from_slice(&(1.0f32 / 256.0).to_le_bytes());
        s.memory[0x6000 + 4..][..4].copy_from_slice(&[7, 9, 255, 0]);
        let at = |entry: usize| s.records[entry].as_ptr() as u64;
        static BUFFERS: AtomicU64 = AtomicU64::new(0x71230);
        let buffer = BUFFERS.fetch_add(0x10, Relaxed) as usize;
        s.t.host.register_buffer(buffer, s.address(0x5000) as u64, 0x1000);
        descriptor::record(at(MATERIALS), View::Shader(buffer, None));
        descriptor::record(at(ROWS), View::Constant(s.address(0x6000) as u64, ROWS_BYTES));
        let index = |i: u32| StageTextureIndex {
            table: 0, entry: 0, constants: 4, dword: 1, mask: !0, byte_offset: 4 * i, base_view: None, stride: 0, wide: false,
        };
        let entry = |slot, offset| StageHeapElem::Table { slot, offset, writes: false };
        let access = StageHeapAccess { unbounded: true, unbounded_writes: false, bounded: vec![entry(0, 0), entry(1, 0), entry(1, 1)] };
        let ps = Binding { texture_indices: (0..8).map(index).collect(), ..Binding::default() };
        let b = Binding { ps_heap_access: Some(access), table_entries: vec![(0, 1), (1, 2)], ps: Some(Rc::new(ps)), ..Binding::default() };
        let table = |at| Root::Table(s.heap.clone(), at);
        let roots = vec![(0, table(MATERIALS)), (1, table(TABLE)), (4, Root::Constants(vec![0, MATERIAL as u32]))];
        Self { s, b, roots, buffer }
    }

    fn roots(&self) -> impl Iterator<Item = (usize, RootRef<'_, Recording>)> + Clone {
        self.roots.iter().map(|(i, r)| (*i, RootRef::from_root(r)))
    }

    /// The draw as the trace finds it, with nothing read before.
    fn seen(&self) -> Seen {
        self.s.t.cloth_of(0, &self.b, &self.s.heap, self.roots(), &mut Looks::default(), Instant::now())
    }

    fn cloth(&self) -> Cloth {
        self.seen().cloth
    }

    fn line(&self) -> String {
        self.seen().line(NAME)
    }

    /// The block beside the table: the scale and the three row numbers.
    fn block(&mut self, scale: f32, rows: [u8; 3]) {
        self.s.memory[0x6000..][..4].copy_from_slice(&scale.to_le_bytes());
        self.s.memory[0x6000 + 4..][..3].copy_from_slice(&rows);
    }

    /// The lists of a submission with this draw alone, of a pipeline called `name`.
    pub(in crate::native::textures::bake) fn lists(&self, name: &str, call: DrawCall) -> Vec<Vec<Rc<NativeList<Recording>>>> {
        let mut root = vec![None; 5];
        for (slot, r) in &self.roots {
            root[*slot] = Some(r.clone());
        }
        let mut list = NativeList::default();
        list.cmds.push(Cmd::Draw {
            pso: Rc::new(()),
            binding: Some(Rc::new(Binding { name: name.into(), ..self.b.clone() })),
            topology: Topology::Triangles,
            root,
            heaps: (Some(self.s.heap.clone()), None),
            targets: Targets { color: Vec::new(), depth: None },
            vertex: Vec::new(),
            index: None,
            state: Default::default(),
            call,
            indirect: None,
            count: None,
            records: (0, 0),
        });
        vec![vec![Rc::new(list)]]
    }
}

impl Drop for Draw {
    fn drop(&mut self) {
        descriptor::forget(self.buffer);
    }
}

/// The host does see which mask a cloth draw reads, and the textures the block of row numbers names:
/// both are named by the draw, so neither is taken for one out of use.
#[test]
fn a_cloth_draws_mask_is_noticed() {
    for (fast, indexed) in [(false, true), (true, true), (false, false), (true, false)] {
        let mut d = Draw::new();
        // The overlays the same program reads, whose indices are in the constants from byte 36 on.
        d.s.memory[0x6000 + 36..][..4].copy_from_slice(&(MATERIALS as u32).to_le_bytes());
        if !indexed {
            d.b.ps = None;
        }
        let mut scan = HeapDrawScan::new_fast(d.s.t.host.memory(), fast);
        scan.visit(&d.s.t, &d.b, &d.s.heap, d.roots(), None, Work::Draws);
        let (found, _) = scan.found();
        assert_eq!((found.contains(&MASK), found.contains(&MATERIALS)), (indexed, true), "fast {fast}: {found:?}");
    }
}

/// The rows, the colour table and the mask, whole, made small and emptied.
#[test]
fn a_cloth_draw_is_read_as_its_shader_reads_it() {
    let mut d = Draw::new();
    let [table, mask] = d.s.keys[..] else { panic!("two textures") };
    let seen = d.seen();
    assert_eq!(seen.cloth.rows, Some(((1.0f32 / 256.0).to_bits(), [7, 9, 255])));
    let found = seen.cloth.table.map(|t| (t.key, t.shows, t.covered, t.address));
    assert_eq!(found, Some((table, Shows::Whole, Covered::No, Address::Own)));
    assert_eq!((seen.table.index, seen.table.size, seen.cloth.first), (TABLE, Some((13, 1)), Some(MASK)));
    let masks = |d: &Draw| d.seen().textures.iter().map(|t| (t.offset, t.index, t.key, t.shows, t.covered)).collect::<Vec<_>>();
    assert_eq!(masks(&d), [(0, MASK, mask, Shows::Whole, Covered::No)]);
    let whole = d.cloth();
    d.s.t.textures.get_mut(&mask).unwrap().dropped = 3;
    assert_eq!(masks(&d), [(0, MASK, mask, Shows::Small(3), Covered::No)]);
    assert_ne!(d.cloth(), whole, "a smaller mask is another state");
    // Another placement covers the mask, and the host empties its entry.
    d.s.t.textures.get_mut(&mask).unwrap().dropped = 0;
    assert_eq!(d.cloth(), whole);
    d.s.t.host.cover_texture(mask);
    assert_eq!(masks(&d), [(0, MASK, mask, Shows::Empty, Covered::Emptied)]);
    assert_ne!(d.cloth(), whole);
    d.s.memory[0x6000 + 4] = 255;
    assert_eq!(d.cloth().rows.map(|r| r.1), Some([255, 9, 255]));
    // No material there: nothing is read past the buffer.
    d.roots[2].1 = Root::Constants(vec![0, 0x1000]);
    let none = d.seen();
    assert_eq!((none.cloth.first, none.textures.len()), (None, 0));
}

fn state(first: usize, shows: Shows) -> Cloth {
    let table = Table { key: 5, shows, covered: Covered::No, address: Address::Own, texels: None };
    Cloth { pipeline: 0, rows: Some((0, [1, 2, 3])), table: Some(table), first: Some(first), textures: 0 }
}

/// One line for each change, not for each draw or picture, and a few a second at most.
#[test]
fn a_line_is_written_for_a_change_only() {
    let (whole, empty) = (state(9, Shows::Whole), state(9, Shows::Empty));
    let (mut news, start) = (News::default(), Instant::now());
    let mut line = |picture: u64, c, ms: u64| news.line(picture, c, start + Duration::from_millis(ms));
    assert_eq!([line(1, whole, 0), line(1, whole, 1), line(2, whole, 200), line(3, whole, 400)], [Some(0), None, None, None]);
    // Empty for one picture, and whole again.
    assert_eq!([line(4, empty, 600), line(5, whole, 800), line(6, whole, 1000)], [Some(0), Some(0), None]);
    // A cut to other people: no more than a few lines.
    let shown = (100..150).filter(|&n| line(7, state(n, Shows::Whole), 2000).is_some()).count();
    assert_eq!(shown, LINES as usize);
    // A garment the picture before had and that changes has lines of its own: those are not in the way.
    assert_eq!(line(7, empty, 2001), Some(50 - u64::from(LINES)));
    assert_eq!(line(8, state(201, Shows::Whole), 3100), Some(0), "the next second");
}

/// A state whose line was held back has it in a later picture, and every state has one again after
/// half a minute: a log that begins late, or lost lines, still says how each garment stands.
#[test]
fn a_line_held_back_is_written_later_and_every_state_again() {
    let start = Instant::now();
    let picture = |news: &mut News, n: u64, ms: u64| {
        (0..10).filter(|&g| news.line(n, state(g, Shows::Whole), start + Duration::from_millis(ms)).is_some()).count()
    };
    let mut news = News::default();
    let first: Vec<usize> = [(1, 0), (2, 200), (3, 1000), (4, 2000), (5, 3000)].map(|(n, ms)| picture(&mut news, n, ms)).to_vec();
    assert_eq!(first, [LINES as usize, 0, LINES as usize, 2, 0]);
    assert_eq!(picture(&mut news, 6, 29_000), 0, "nothing changed");
    let again: Vec<usize> = [(7, 30_500), (8, 31_500), (9, 32_500), (10, 33_500)].map(|(n, ms)| picture(&mut news, n, ms)).to_vec();
    assert_eq!(again, [LINES as usize, LINES as usize, 2, 0]);
}

#[test]
fn the_switch_lists_shaders_or_says_all() {
    assert_eq!(named(Some(" ACA064965cbaebb7, ,7fe75645c406cac6")).programs, ["aca064965cbaebb7", "7fe75645c406cac6"]);
    for off in [None, Some(""), Some("0"), Some("1")] {
        assert!(!named(off).any(), "{off:?}");
    }
    assert_eq!(named(Some("all")), Named { all: true, programs: Vec::new() });
    assert_eq!(named(Some("ALL, 33298f350b29352f")), Named { all: true, programs: vec!["33298f350b29352f".to_owned()] });
}

/// People are drawn with mesh pipelines, whose name has the mesh shader alone (`render_pipe`): the pixel
/// shader's hash finds none of them.
#[test]
fn a_mesh_pipeline_is_named_by_its_mesh_shader() {
    let programs = named(Some("aca064965cbaebb7,33298f350b29352f")).programs;
    assert_eq!(program_of(&programs, NAME), Some(1));
    assert_eq!(program_of(&programs[..1], NAME), None);
    assert_eq!(program_of(&programs, "vertex 51ff151f75cd5759 pixel aca064965cbaebb7"), Some(0));
}

/// With `BAREMETAL_TRACE_CLOTH` alone the pump keeps the lists it ran, and the trace reads them: it
/// needed `BAREMETAL_TRACE_HEAP_DRAWS` beside it, and no phone run had a line of it. Unset, no list is
/// kept and nothing is looked at.
#[test]
fn the_cloth_trace_runs_alone() {
    let pumped = |named: Option<&'static Named>| {
        NAMED_HERE.set(named);
        REACHED.set(0);
        let mut t = Title::new(Recording::default(), Default::default());
        t.host.backend.complete_on_submit.set(true);
        t.ensure_queue(1).unwrap();
        t.submit_synced(1, vec![(NativeList::default(), Vec::new())]);
        NAMED_HERE.set(None);
        REACHED.get()
    };
    let all: &'static Named = Box::leak(Box::new(named(Some("all"))));
    assert_eq!(pumped(Some(all)), 1, "the lists that ran did not reach the trace");
    if heap_draw_trace_spec().is_none() {
        assert_eq!(pumped(None), 0);
    }
}

/// Rows (0, 0, 0) are looked up at the scale the title gives (1/256): a zero row number is a row.
/// The lookup is skipped for row 255 and for a scale that is not above zero, and then no texel is read.
#[test]
fn the_first_row_is_looked_up_unless_it_is_255_or_the_scale_is_not_above_zero() {
    let mut d = Draw::new();
    d.block(1.0 / 256.0, [0, 0, 0]);
    let on = d.line();
    assert!(on.starts_with("cloth: pipeline=mesh 33298f350b29352f scale=0.00390625 rows=[0, 0, 0] lookup=on table{index=0 "), "{on}");
    assert!(on.contains(" texel_rows=[0] host_texels=[11111111 11111111 11111111] "), "{on}");
    for (scale, rows) in [(0.0, [0, 0, 0]), (-1.0, [3, 0, 0]), (f32::NAN, [0, 0, 0]), (1.0 / 256.0, [255, 0, 0])] {
        d.block(scale, rows);
        let skipped = d.line();
        assert!(skipped.contains(&format!(" rows={rows:?} lookup=skipped table{{")), "{skipped}");
        assert!(skipped.contains(" texels=unread}"), "{skipped}");
    }
    // The texel rows of a table 256 high, and of one four high.
    let scale = (1.0f32 / 256.0).to_bits();
    assert_eq!(texel_rows(scale, [17, 5, 5], 256), ([17, 5, 0], 2));
    assert_eq!(texel_rows(scale, [0, 128, 255], 4), ([0, 2, 0], 2));
    assert_eq!(texel_rows(scale, [255, 128, 3], 4).1, 0);
}

/// `all` takes a mesh draw whose pixel stage reads a 48-byte block beside a texture, whatever its
/// shaders are: which mesh programs the phone draws people with is not known.
#[test]
fn all_finds_a_cloth_draw_without_its_hash() {
    // The picture is counted for the whole process: another test may have begun some.
    crate::frame::FOR_TEST.set(Some(0));
    let d = Draw::new();
    let mesh = DrawCall::Mesh { groups: [1, 1, 1] };
    let lines = |d: &Draw, named: &Named, name: &str, call| {
        d.s.t.cloth_lines(named, &mut Trace::default(), &d.lists(name, call), Instant::now())
    };
    let found = lines(&d, &named(Some("all")), NAME, mesh);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].starts_with("cloth: pipeline=mesh 33298f350b29352f scale=0.00390625 rows=[7, 9, 255] lookup=on table{index=0 "), "{}", found[0]);
    assert!(found[0].ends_with("} frame=0 left_out=0"), "{}", found[0]);
    // A list without its hash does not find it, and one with it does.
    assert!(lines(&d, &named(Some("aca064965cbaebb7")), NAME, mesh).is_empty());
    assert_eq!(lines(&d, &named(Some("33298f350b29352f")), NAME, mesh).len(), 1);
    // Not a draw of vertices, which no person is drawn with; a list names such a pipeline.
    let arrays = DrawCall::Arrays { vertex_count: 3, instance_count: 1, first_vertex: 0, first_instance: 0 };
    let vertex = "vertex 51ff151f75cd5759 pixel aca064965cbaebb7";
    assert!(lines(&d, &named(Some("all")), vertex, arrays).is_empty());
    assert_eq!(lines(&d, &named(Some("aca064965cbaebb7")), vertex, arrays).len(), 1);
    // A block of another size is no block of rows: after some draws the name is not asked any more.
    descriptor::record(d.s.records[ROWS].as_ptr() as u64, View::Constant(d.s.address(0x6000) as u64, 64));
    let (all, mut trace) = (named(Some("all")), Trace::default());
    for draw in 0..2 * u32::from(TRIES) {
        assert!(d.s.t.cloth_lines(&all, &mut trace, &d.lists(NAME, mesh), Instant::now()).is_empty(), "draw {draw}");
    }
    assert_eq!(trace.pipelines.known[0].1, Kind::Not(ASK_AGAIN));
    assert_eq!((trace.looks.work.draws, trace.looks.work.cloth_draws), (2 * u64::from(TRIES), 0));
    // Nor is a pipeline whose pixel stage reads one entry of a table: a pass that draws no colour.
    let mut d = Draw::new();
    d.b.ps_heap_access.as_mut().unwrap().bounded.truncate(2);
    assert!(lines(&d, &named(Some("all")), NAME, mesh).is_empty());
}

/// Whose the table's address is in the title's placed map, and how a covered table stands.
#[test]
fn a_table_whose_address_another_took_and_a_covered_one_say_so() {
    let mut d = Draw::new();
    let (table, at) = (d.s.keys[0], d.s.address(0x3000) as u64);
    let (own, state) = (d.line(), d.cloth());
    assert!(own.contains(" shows=Whole covered=no address=own "), "{own}");
    // Another description was placed at the table's address since: the map has that one.
    d.s.t.placed.insert(at, (0x8000_0000_0000_beef, 1));
    let taken = d.line();
    assert!(taken.contains(" shows=Whole covered=no address=taken(0x800000000000beef) "), "{taken}");
    assert_ne!(d.cloth(), state, "another owner is another state");
    d.s.t.placed.remove(&at);
    assert!(d.line().contains(" address=none "));
    // Another placement covers it; then the host empties its entries.
    d.s.t.covered.insert(table, 0x8000_0000_0000_beef);
    assert!(d.line().contains(" shows=Whole covered=yes "));
    d.s.t.host.cover_texture(table);
    let covered = d.line();
    assert!(covered.contains(" shows=Empty covered=emptied "), "{covered}");
}

/// The texels of the rows that are looked up, as the host texture has them and as title memory has
/// them: a table the host did not read again after the title wrote it says `differs`, with both.
#[test]
fn a_host_texture_whose_rows_differ_from_memory_says_so_with_both() {
    let mut d = Draw::with_table(4);
    d.block(1.0 / 256.0, [0, 128, 255]);
    let six = |byte: &str| vec![byte.repeat(4); 6].join(" ");
    let (same, state) = (d.line(), d.cloth());
    let both = format!(" 13x4 format=28 shows=Whole covered=no address=own uploads=1 serial={} gpu_written=false texel_rows=[0, 2] host_texels=[{}] memory_texels=[{}] ", d.s.t.textures[&d.s.keys[0]].serial, six("11"), six("11"));
    assert!(same.contains(&both), "{same}");
    assert!(same.contains(" memory=same}"), "{same}");
    // The title's own stores into the table's block: nobody hears of them.
    let size = d.s.t.textures[&d.s.keys[0]].info.size;
    d.s.memory[0x3000..0x3000 + size].fill(0x22);
    let differs = d.line();
    assert!(differs.contains(&format!(" texel_rows=[0, 2] host_texels=[{}] memory_texels=[{}] ", six("11"), six("22"))), "{differs}");
    assert!(differs.contains(" memory=differs}"), "{differs}");
    assert_ne!(d.cloth(), state);
    // One row of the two written: the table differs.
    d.s.memory[0x3000..0x3000 + size].fill(0x11);
    assert!(d.line().contains(" memory=same}"));
    d.s.memory[0x3000 + size - 4] = 0x33;
    let last = d.line();
    assert!(last.contains(" memory=same}"), "the last texel is of row 3, which is not looked up: {last}");
    d.block(1.0 / 256.0, [0, 255, 255]);
    d.s.memory[0x3000 + 4] = 0x33;
    let second = d.line();
    assert!(second.contains(&format!(" texel_rows=[0] host_texels=[{}] ", vec!["11111111"; 3].join(" "))), "{second}");
    assert!(second.contains(" memory=differs}"), "a texel between the three that are told: {second}");
}

/// What the trace costs while it is on: a table is read when it is another texture or was filled
/// again, and once a second; a material texture's smallest level the same.
#[test]
fn a_table_is_read_once_a_second_or_when_it_was_filled_again() {
    let mut d = Draw::with_table(4);
    d.block(1.0 / 256.0, [0, 128, 255]);
    let (table, start) = (d.s.keys[0], Instant::now());
    let size = d.s.t.textures[&table].info.size as u64;
    let mut looks = Looks::default();
    let mut look = |d: &Draw, ms: u64| {
        d.s.t.cloth_of(0, &d.b, &d.s.heap, d.roots(), &mut looks, start + Duration::from_millis(ms));
        let w = looks.work;
        (w.table_reads, w.table_bytes, w.zero_reads, w.zero_bytes)
    };
    let once = (1, 13 * 4 * 4 + size, 1, 13 * 4);
    assert_eq!([look(&d, 0), look(&d, 1), look(&d, 999)], [once; 3]);
    assert_eq!(look(&d, 1000), (2, 2 * once.1, 2, 2 * once.3));
    d.s.t.textures.get_mut(&table).unwrap().uploads += 1;
    assert_eq!(look(&d, 1001), (3, 3 * once.1, 2, 2 * once.3));
}

/// Every texture the material's indices name is told, not the first alone, with whether its smallest
/// level is zeros on the host and whether its memory begins on a mapped page.
#[test]
fn every_texture_of_the_material_is_told() {
    let mut d = Draw::new();
    let first = |line: &str| line[line.find(" textures{").unwrap()..].split(';').next().unwrap().to_owned();
    // Kept here: another `Draw` that goes takes the materials' buffer with it.
    let state = d.cloth().textures;
    let one = d.line();
    assert!(first(&one).starts_with(" textures{+0x0: index=3 key=0x"), "{one}");
    assert!(first(&one).ends_with(" 13x1 format=28 shows=Whole covered=no base_mapped=true uploads=1 zero=no}"), "{one}");
    // The material's second word names another texture: the table's entry will do.
    d.s.memory[0x5000 + MATERIAL + 4..][..4].copy_from_slice(&(TABLE as u32).to_le_bytes());
    let two = d.line();
    assert!(two.contains("; +0x4: index=0 key=0x") && two.ends_with(" zero=no}"), "{two}");
    assert_ne!(d.cloth().textures, state);
    // The mask's picture is zeros on the host, and then its memory is unmapped.
    let shown = d.s.shown(MASK);
    d.s.t.host.backend.texels.borrow_mut().insert((shown, 0, 0), vec![0; 13 * 4]);
    let zero = d.line();
    assert!(first(&zero).ends_with(" base_mapped=true uploads=1 zero=yes"), "{zero}");
    assert_ne!(zero, two);
    d.s.unmap(0x4000, 0x1000);
    let unmapped = d.line();
    assert!(first(&unmapped).ends_with(" base_mapped=false uploads=1 zero=yes"), "{unmapped}");
}
