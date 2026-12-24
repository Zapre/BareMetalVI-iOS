//! The cloth trace (`cloth.rs`), and that the scan notices what cloth draws read.

use super::*;
use crate::descriptor;
use crate::native::host::mirror_tests::Recording;
use crate::native::list::StageHeapAccess;
use crate::native::textures::marks::tests::Tables;

/// Entries of the one heap: the colour table and the row numbers (root table 1), the materials' buffer
/// (root table 0) and the mask, which only a word of that buffer names.
const TABLE: usize = 0;
const ROWS: usize = 1;
const MATERIALS: usize = 2;
const MASK: usize = 3;
/// Where the draw's material is in the buffer.
const MATERIAL: usize = 0x120;
const BUFFER: usize = 0x71230;

/// A cloth draw, bound as the host found `aca064965cbaebb7` to be: eight texture indices from the word
/// root constants 4 give on.
struct Draw {
    s: Tables,
    b: Binding,
    roots: Vec<(usize, Root<Recording>)>,
}

impl Draw {
    fn new() -> Self {
        let mut s = Tables::new(true);
        s.t.covered_clear = true;
        for (entry, address) in [(TABLE, 0x3000), (MASK, 0x4000)] {
            let key = s.place(entry, address);
            // The record of a view placed there: no resource object of the title is behind the key.
            let (at, words) = (s.address(address) as u64, [13; 14]);
            assert_eq!(key, crate::native::textures::placed_key(at, &words));
            let mut view = [0; 16];
            (view[10], view[11]) = (at as u32, (at >> 32) as u32);
            descriptor::record(s.records[entry].as_ptr() as u64, View::Placed(false, words, view));
        }
        s.submit(&[]);
        s.memory[0x5000 + MATERIAL..][..4].copy_from_slice(&(MASK as u32).to_le_bytes());
        s.memory[0x6000 + 4..][..4].copy_from_slice(&[7, 9, 255, 0]);
        let at = |entry: usize| s.records[entry].as_ptr() as u64;
        s.t.host.register_buffer(BUFFER, s.address(0x5000) as u64, 0x1000);
        descriptor::record(at(MATERIALS), View::Shader(BUFFER, None));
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
        Self { s, b, roots }
    }

    fn roots(&self) -> impl Iterator<Item = (usize, RootRef<'_, Recording>)> + Clone {
        self.roots.iter().map(|(i, r)| (*i, RootRef::from_root(r)))
    }

    fn cloth(&self) -> Cloth {
        let (cloth, table) = self.s.t.cloth_of(0, &self.b, &self.s.heap, self.roots());
        assert_eq!(table, Some(TABLE));
        cloth
    }
}

impl Drop for Draw {
    fn drop(&mut self) {
        descriptor::forget(BUFFER);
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
    let whole = Cloth {
        program: 0,
        rows: Some([7, 9, 255]),
        table: Some((table, Shows::Whole)),
        mask: Some((MASK, (mask, Shows::Whole))),
    };
    assert_eq!(d.cloth(), whole);
    assert!(whole.is_whole());
    d.s.t.textures.get_mut(&mask).unwrap().dropped = 3;
    assert_eq!(d.cloth(), Cloth { mask: Some((MASK, (mask, Shows::Small(3)))), ..whole });
    // Another placement covers the mask, and the host empties its entry.
    d.s.t.textures.get_mut(&mask).unwrap().dropped = 0;
    d.s.t.host.cover_texture(mask);
    let empty = Cloth { mask: Some((MASK, (mask, Shows::Empty))), ..whole };
    assert_eq!(d.cloth(), empty);
    assert!(!empty.is_whole());
    d.s.memory[0x6000 + 4] = 255;
    assert_eq!(d.cloth().rows, Some([255, 9, 255]));
    // No material there: nothing is read past the buffer.
    d.roots[2].1 = Root::Constants(vec![0, 0x1000]);
    assert_eq!(d.cloth().mask, None);
}

/// One line for each change, not for each draw or picture, and a few a second at most.
#[test]
fn a_line_is_written_for_a_change_only() {
    let cloth = |n: usize, shows| Cloth { program: 0, rows: Some([1, 2, 3]), table: Some((5, Shows::Whole)), mask: Some((n, (n, shows))) };
    let (whole, empty) = (cloth(9, Shows::Whole), cloth(9, Shows::Empty));
    let (mut news, start) = (News::default(), Instant::now());
    let mut line = |picture: u64, c, ms: u64| news.line(picture, c, start + Duration::from_millis(ms));
    assert_eq!([line(1, whole, 0), line(1, whole, 1), line(2, whole, 200), line(3, whole, 400)], [Some(0), None, None, None]);
    // Empty for one picture, and whole again.
    assert_eq!([line(4, empty, 600), line(5, whole, 800), line(6, whole, 1000)], [Some(0), Some(0), None]);
    // A cut to other people: no more than a few lines, and the empty ones have their own.
    let shown = (100..150).filter(|&n| line(7, cloth(n, Shows::Whole), 2000).is_some()).count();
    assert_eq!(shown, LINES as usize);
    assert_eq!(line(7, cloth(200, Shows::Empty), 2001), Some(50 - u64::from(LINES)));
    assert_eq!(line(8, cloth(201, Shows::Whole), 3100), Some(0), "the next second");
}

#[test]
fn the_switch_lists_shaders() {
    assert_eq!(named(Some(" ACA064965cbaebb7, ,7fe75645c406cac6")), ["aca064965cbaebb7", "7fe75645c406cac6"]);
    for off in [None, Some(""), Some("0"), Some("1")] {
        assert!(named(off).is_empty(), "{off:?}");
    }
}

/// People are drawn with mesh pipelines, whose name has the mesh shader alone (`render_pipe`): the pixel
/// shader's hash finds none of them.
#[test]
fn a_mesh_pipeline_is_named_by_its_mesh_shader() {
    let programs = named(Some("aca064965cbaebb7,33298f350b29352f"));
    assert_eq!(program_of(&programs, "mesh 33298f350b29352f"), Some(1));
    assert_eq!(program_of(&programs[..1], "mesh 33298f350b29352f"), None);
    assert_eq!(program_of(&programs, "vertex 51ff151f75cd5759 pixel aca064965cbaebb7"), Some(0));
}
