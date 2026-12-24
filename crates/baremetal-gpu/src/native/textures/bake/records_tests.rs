//! The title composes the pages the near ground is drawn from in a pixel program that blends the layers of
//! up to four materials. It finds a layer's texture in the record of the material, at the number a pixel has
//! read times the size of a record, which it reads as well. Those textures are named, or a page is composed
//! from an emptied or an old one and kept so.

use super::super::FastMode;
use super::super::cloth::tests::{Draw, MASK};
use super::tests::{cover, draw};
use super::*;
use crate::native::textures::marks::{Suspect, note};
use crate::native::textures::placed_key;
use baremetal_formats::texture::Swizzle;
use baremetal_shader::native::{NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource};
use baremetal_shader::{Container, HwStage, emit, io, ir, resource, structure};

/// The bytes of a material's record, where the numbers of its textures are in it, and how many there are.
pub(in crate::native::textures::bake) const RECORD: usize = 128;
pub(in crate::native::textures::bake) const WORDS: [usize; 3] = [112, 116, 120];
const MATERIALS: usize = 107;
/// A material past the first sixteen, and where the table and its layer are in the title's memory.
pub(in crate::native::textures::bake) const MATERIAL: usize = 40;
pub(in crate::native::textures::bake) const TABLE_AT: usize = 0x10000;
pub(in crate::native::textures::bake) const LAYER_AT: usize = 0x40000;
/// The layer: larger than what is read again whether it is named or not.
const SIDE: u32 = 256;

/// The program, as the title's page writer has it: two numbers a pixel each pick a record of the buffer in
/// entry 0 of root table 0, and three textures of it are read.
fn page_writer() -> Binding {
    let mut code = vec![
        0xBE85_0380, // s_mov_b32 s5, 0
        0xBE83_0380, // s_mov_b32 s3, 0
        0xF408_0602, 0xFA00_0000, // s_load_dwordx4 s[24:27], s[4:5], 0
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x7E10_0F00, // v_cvt_u32_f32 v8, v0
        0x7E12_0F01, // v_cvt_u32_f32 v9, v1
        0x7E04_0280, // v_mov_b32 v2, 0
        0x7E06_0280, // v_mov_b32 v3, 0
        0x7E08_0280, // v_mov_b32 v4, 0
    ];
    for number in [8, 9] {
        for at in WORDS {
            code.extend([
                0xE030_2000 | at as u32, 0x8006_0A00 | number, // buffer_load_dword v10, v<number>, s[24:27], 0 idxen offset:<at>
                0xBF8C_0000, // s_waitcnt 0
                0x7E38_050A, // v_readfirstlane_b32 s28, v10
                0x8F1C_851C, // s_lshl_b32 s28, s28, 5
                0xF40C_0201, 0x3800_0000, // s_load_dwordx8 s[8:15], s[2:3], s28
                0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
                0xF000_1F08, 0x0002_0C02, // image_load v[12:15], v[2:3], s[8:15] dmask:0xf dim:2D unorm
                0xBF8C_3F70, // s_waitcnt vmcnt(0)
                0x0608_090C, // v_add_f32 v4, v12, v4
            ]);
        }
    }
    code.extend([
        0xF800_180F, 0x0404_0404, // exp mrt0 v4, v4, v4, v4 done vm
        0xBF81_0000, // s_endpgm
    ]);
    let param = |root, user_data, slot| RootParam {
        root, user_data, slot, sgprs: 1, table_offset_dwords: 0, base_register: 0,
    };
    let program = NativeProgram {
        stage: HwStage::Ps,
        wave64: false,
        vgprs: 24,
        layout: vec![param(RootType::ResourceHeap, 2, 252), param(RootType::Table, 4, 0)],
        used: vec![UsedResource {
            kind: ResourceType::Srv, root: RootType::Table, table_offset_dwords: 0, lower_bound: 0, stride: RECORD as _, dwords: 4,
            user_data: 4, slot: 0,
        }],
        io: StageIo::Ps { inputs: vec![], input_addr: 3 << 8, db_shader_control: 0, patches: vec![] },
        code: code.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let mut metadata = [0; 0x10];
    metadata[12] = 0x40;
    let data = emit::graphics::container(HwStage::Ps, &program.code, &metadata).unwrap();
    let container = Container::parse(&data).unwrap();
    let ir = ir::build(&program.code, program.wave64, program.vgprs).unwrap();
    let structured = structure::structure(&ir).unwrap();
    let resources = resource::track(&ir, &program.layout, program.stage, Some(&structured)).unwrap();
    let raised = io::raise(&ir, &program).unwrap();
    let options = crate::native::options::native_options(false);
    Binding::of(&emit::emit_with(&container, &program, &ir, &structured, &raised, &resources, options).unwrap())
}

/// The title places a texture of [`SIDE`] texels a side at `at` and writes the record of its view into entry `entry`.
fn layer(d: &mut Draw, entry: usize, at: usize) -> usize {
    layer_of(d, entry, at, 1)
}

/// The same with `mips` levels.
pub(in crate::native::textures::bake) fn layer_of(d: &mut Draw, entry: usize, at: usize, mips: u32) -> usize {
    let key = layer_sized(d, entry, at, [SIDE, SIDE], mips);
    d.s.submit(&[]);
    key
}

/// The same with a texture of this width and height, before the submission that reads it.
pub(in crate::native::textures::bake) fn layer_sized(d: &mut Draw, entry: usize, at: usize, [width, height]: [u32; 2], mips: u32) -> usize {
    let address = d.s.address(at) as u64;
    let swizzle = if mips > 1 { Swizzle::SW_64KB_S } else { Swizzle::LINEAR };
    let words = [3, 0, 0, 0, width, 0, height, 1 | mips << 16, 28, 1, 0, 0x100 | swizzle.0, 0, 0];
    let key = placed_key(address, &words);
    d.s.t.placed_view(address, key, 1, crate::resource::placed_info(address, &words).unwrap(), true);
    let mut view = [0; 16];
    (view[0], view[1], view[5], view[7]) = (28, 4, u32::MAX, 1);
    (view[10], view[11]) = (address as u32, (address >> 32) as u32);
    let record = d.s.records[entry].as_ptr() as u64;
    crate::descriptor::record(record, View::Placed(false, words, view));
    assert!(d.s.t.host.mirror(record).unwrap());
    d.s.keys.push(key);
    key
}

/// The title writes the number of the colour texture of material `material`.
pub(in crate::native::textures::bake) fn write_number(d: &mut Draw, material: usize, index: usize) {
    d.s.memory[TABLE_AT + material * RECORD + WORDS[2]..][..4].copy_from_slice(&(index as u32).to_le_bytes());
}

/// A page to be composed of the layer in entry [`MASK`], and the layer's key.
pub(in crate::native::textures::bake) fn page() -> (Draw, usize) {
    page_in(crate::native::textures::marks::tests::ENTRIES)
}

/// The same in a heap of `entries` entries.
pub(in crate::native::textures::bake) fn page_in(entries: usize) -> (Draw, usize) {
    let mut d = Draw::in_heap(1, entries);
    let key = layer(&mut d, MASK, LAYER_AT);
    table_view(&mut d);
    write_number(&mut d, MATERIAL, MASK);
    (d, key)
}

/// The program of `d` reads the table through a view with records of 128 bytes.
pub(in crate::native::textures::bake) fn table_view(d: &mut Draw) {
    let address = d.s.address(TABLE_AT) as u64;
    let (mut words, mut view) = ([0; 14], [0; 16]);
    words[0] = 1;
    (view[1], view[6], view[7]) = (1, MATERIALS as u32, RECORD as u32);
    (view[10], view[11]) = (address as u32, (address >> 32) as u32);
    crate::descriptor::record(d.s.records[2].as_ptr() as u64, View::Placed(false, words, view));
    d.b.ps = Some(Rc::new(page_writer()));
}

/// The analysis finds the three textures of a record whichever of its numbers a pixel uses, and loses none.
#[test]
fn a_record_of_a_size_that_is_read_is_followed() {
    let ps = page_writer();
    assert_eq!((ps.texture_indices.len(), ps.texture_words.lost), (0, 0), "samples whose texture nobody names");
    assert_eq!((ps.texture_words.indices.len(), ps.texture_records.indices.len()), (0, WORDS.len()), "each word of a record once");
}

/// A layer emptied because another placement covers it is shown again before the page is composed.
#[test]
fn an_emptied_layer_is_there_when_its_page_is_composed() {
    for mode in [FastMode::Off, FastMode::On] {
        let (mut d, key) = page();
        assert_eq!(d.s.texel(MASK), 0x11);
        cover(&mut d, MASK, key, LAYER_AT);
        draw(&mut d, mode);
        assert_ne!(d.s.shown(MASK), 0, "{mode:?}: the page is composed from nothing: black");
        assert_eq!(d.s.texel(MASK), 0x11, "filled from the title's memory");
        assert!(d.s.t.heap_read_lately(key), "in use: it gets its fine levels and keeps its entry");
    }
}

/// The title reads another texture into the block of a layer and composes a page of it.
#[test]
fn a_layer_with_other_bytes_is_read_before_its_page_is_composed() {
    for mode in [FastMode::Off, FastMode::On] {
        let (mut d, _) = page();
        d.s.rest();
        draw(&mut d, mode);
        d.s.memory[LAYER_AT..][..(SIDE * SIDE * 4) as usize].fill(0x44);
        note(d.s.address(LAYER_AT), (SIDE * SIDE * 4) as usize);
        // While a world streams in hundreds are heard of after it, and a sync looks at sixteen of those that
        // nobody names, the last heard of first.
        d.s.t.hear_marks();
        for other in 1..=64 {
            d.s.t.marks.suspects.insert(other, Suspect::Written);
            d.s.t.marks.waiting.push(other);
        }
        draw(&mut d, mode);
        assert_eq!(d.s.texel(MASK), 0x44, "{mode:?}: the page is composed from the last texture there");
    }
}

/// A layer comes in by many storage reads, and pages are composed all the while: each has what was there then.
#[test]
fn a_layer_read_in_piece_by_piece_is_never_behind() {
    for mode in [FastMode::Off, FastMode::On] {
        let (mut d, _) = page();
        d.s.rest();
        draw(&mut d, mode);
        for value in 0x21..0x2c {
            d.s.memory[LAYER_AT..][..(SIDE * SIDE * 4) as usize].fill(value);
            note(d.s.address(LAYER_AT), (SIDE * SIDE * 4) as usize);
            draw(&mut d, mode);
            assert_eq!(d.s.texel(MASK), value, "{mode:?}: the page is composed from an older piece");
        }
    }
}

/// More textures the submission reads were written than a sync looks at: the layers are among the first all the same.
/// What the others show is right a picture later, the page is kept as it was composed.
#[test]
fn layers_do_not_wait_behind_what_is_drawn_in_each_picture() {
    // In what order their keys lie is chance: with so many layers some are always behind.
    const LAYERS: usize = 100;
    const BUSY: usize = 600;
    let (mut d, _) = page_in(MASK + 1 + LAYERS + BUSY);
    for n in 0..LAYERS {
        layer_sized(&mut d, MASK + 1 + n, 0x80000 + n * 0x400, [13, 1], 1);
        write_number(&mut d, n, MASK + 1 + n);
    }
    let busy: Vec<_> = (0..BUSY).map(|n| d.s.place(MASK + 1 + LAYERS + n, 0x14000 + n * 0x100)).collect();
    d.s.rest();
    // Not placed lately either: such a texture is looked at now and then for a while.
    for _ in 0..1200 {
        draw(&mut d, FastMode::On);
    }
    let lists = d.lists(crate::native::textures::bake::cloth::tests::NAME, baremetal_backend::resources::DrawCall::Mesh { groups: [1, 1, 1] });
    // Its layers are named at one submission of eight, and written before any of them.
    for value in 0x41..0x59 {
        d.s.memory[0x80000..][..LAYERS * 0x400].fill(value);
        // Heard of by the sync, after the scan.
        note(d.s.address(0x80000), LAYERS * 0x400);
        for &other in &busy {
            d.s.t.marks.suspects.insert(other, Suspect::Written);
        }
        d.s.t.keep_heap_draw_sources_in(lists.iter().flatten().map(|l| &**l), FastMode::On);
        d.s.submit(&busy);
        let old = (0..LAYERS).filter(|n| d.s.texel(MASK + 1 + n) != value).count();
        assert_eq!(old, 0, "the page is composed from the last textures there: {value:x}");
    }
}

/// With the switch off all is as it was.
#[test]
fn without_the_switch_nobody_names_the_layers() {
    RECORDS_HERE.set(Some(false));
    let (mut d, key) = page();
    cover(&mut d, MASK, key, LAYER_AT);
    draw(&mut d, FastMode::On);
    assert_eq!((d.s.shown(MASK), d.s.t.heap_read_lately(key)), (0, false));
    RECORDS_HERE.set(None);
}

/// Which entries a submission's draw of `d` names.
fn names(d: &Draw, memo: &mut Memo, serial: u64) -> Vec<usize> {
    let mut n = Vec::new();
    let roots = d.roots.iter().map(|(i, r)| (*i, RootRef::from_root(r)));
    name(&d.s.t.host, &d.s.t.host.memory(), &d.b, &d.s.heap, roots, memo, (serial, true), |_| {}, |i| n.push(i));
    n
}

/// A list scanned on its own, whose result is kept: every scan names all, and tells what it read of the table, once
/// however many of its draws pick from it.
#[test]
fn a_kept_scan_reads_a_table_once() {
    let (d, _) = page();
    let mut memo = Memo::default();
    let mut scan = |first: bool| {
        if first {
            memo.new_scan();
        }
        let (mut n, mut read) = (Vec::new(), 0);
        let roots = d.roots.iter().map(|(i, r)| (*i, RootRef::from_root(r)));
        name(&d.s.t.host, &d.s.t.host.memory(), &d.b, &d.s.heap, roots, &mut memo, (1, false), |r| read += usize::from(matches!(r, Read::Word(..))), |i| n.push(i));
        n.retain(|&i| i == MASK);
        (n.len(), read)
    };
    let all = (1, MATERIALS * WORDS.len());
    assert_eq!([scan(true), scan(false), scan(false), scan(true)], [all, (0, 0), (0, 0), all]);
}

/// A page is composed once: a record or a heap entry the title wrote since is named at the very next submission,
/// what stays as it is every few, and every record of the table is.
#[test]
fn a_new_layer_is_named_at_the_next_page() {
    let (mut d, _) = page();
    let mut memo = Memo::default();
    write_number(&mut d, MATERIALS - 1, 1);
    assert_eq!(names(&d, &mut memo, 1), [MASK, 1], "the last record too");
    assert!(names(&d, &mut memo, 1).is_empty(), "once a submission");
    assert!(names(&d, &mut memo, 2).is_empty());
    write_number(&mut d, 3, 0);
    assert_eq!(names(&d, &mut memo, 3), [0, MASK, 1], "another number in a record");
    assert!(names(&d, &mut memo, 4).is_empty());
    layer(&mut d, 1, 0x90000);
    assert_eq!(names(&d, &mut memo, 5), [0, MASK, 1], "another view in an entry");
    let again: Vec<u64> = (6..=5 + 2 * AGAIN).filter(|&serial| !names(&d, &mut memo, serial).is_empty()).collect();
    assert_eq!(again, [5 + AGAIN, 5 + 2 * AGAIN], "in use");
}

/// Two places of the world each have a table of their own, read by the same program in one submission.
#[test]
fn a_table_at_another_address_is_another_table() {
    let (d, _) = page();
    let mut memo = Memo::default();
    assert_eq!(names(&d, &mut memo, 1), [MASK]);
    let handle = d.s.records[2].as_ptr() as u64;
    let Some(View::Placed(false, words, mut view)) = d.s.t.host.entry_view_of(&d.s.heap, 2) else { panic!("the table's view") };
    let address = d.s.address(TABLE_AT + 2 * RECORD) as u64;
    (view[10], view[11]) = (address as u32, (address >> 32) as u32);
    crate::descriptor::record(handle, View::Placed(false, words, view));
    assert_eq!(names(&d, &mut memo, 1), [MASK]);
}

/// Of a table of all things in the world the first records are other things': none is named.
#[test]
fn a_table_of_the_whole_world_is_not_followed() {
    let (d, _) = page();
    let Some(View::Placed(false, words, mut view)) = d.s.t.host.entry_view_of(&d.s.heap, 2) else { panic!("the table's view") };
    for (records, named) in [(256, vec![MASK]), (257, vec![]), (6000, vec![])] {
        view[6] = records;
        crate::descriptor::record(d.s.records[2].as_ptr() as u64, View::Placed(false, words, view));
        let mut n = names(&d, &mut Memo::default(), 1);
        n.retain(|&i| i == MASK);
        assert_eq!(n, named, "{records} records");
    }
}

/// The title writes the same table to another place for each picture: it is named as often as one that stays.
#[test]
fn a_copy_of_a_table_is_the_same_table() {
    let (mut d, _) = page();
    let Some(View::Placed(false, words, mut view)) = d.s.t.host.entry_view_of(&d.s.heap, 2) else { panic!("the table's view") };
    d.s.memory.copy_within(TABLE_AT..TABLE_AT + MATERIALS * RECORD, TABLE_AT + 0x4000);
    let mut memo = Memo::default();
    let named: Vec<u64> = (1..=2 * AGAIN)
        .filter(|serial| {
            view[10] = d.s.address(TABLE_AT + (serial % 2) as usize * 0x4000) as u32;
            crate::descriptor::record(d.s.records[2].as_ptr() as u64, View::Placed(false, words, view));
            !names(&d, &mut memo, *serial).is_empty()
        })
        .collect();
    assert_eq!(named, [1, 1 + AGAIN]);
}

/// A second program that picks from the same table has nothing to add in the same submission.
#[test]
fn programs_of_one_table_read_it_once() {
    let (mut d, _) = page();
    let mut memo = Memo::default();
    assert_eq!(names(&d, &mut memo, 1), [MASK]);
    d.b.ps = Some(Rc::new(page_writer()));
    assert!(names(&d, &mut memo, 1).is_empty());
}

/// Folders of the title's programs (`container.bin` in each), which are not in the repository: what the analysis
/// finds in them. BAREMETAL_TEST_PROGRAMS=<folder>
#[test]
#[ignore = "needs a folder of the title's programs"]
fn the_records_of_the_titles_programs() {
    let Ok(folder) = std::env::var("BAREMETAL_TEST_PROGRAMS") else { return };
    let mut all: Vec<_> = std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().path()).collect();
    all.sort();
    for of in all {
        let Ok(data) = std::fs::read(of.join("container.bin")) else { continue };
        let name = of.file_name().unwrap().to_string_lossy().into_owned();
        match crate::native::shaders::translate(&data) {
            Ok(shader) => {
                let b = Binding::of(&shader);
                println!(
                    "PROGRAM {name} exact {} words {} records {} lost {}",
                    b.texture_indices.len(), b.texture_words.indices.len(), b.texture_records.indices.len(), b.texture_words.lost
                );
                if b.texture_records.of_records() {
                    println!("RECORDS {name} {:?}", b.texture_records);
                }
            }
            Err(why) => println!("PROGRAM {name} refused: {why}"),
        }
    }
}

/// What following a full table takes.
#[test]
#[ignore = "a time, not a check"]
fn the_time_of_a_table() {
    let (mut d, _) = page();
    for m in 0..MATERIALS {
        for word in WORDS {
            d.s.memory[TABLE_AT + m * RECORD + word..][..4].copy_from_slice(&(MASK as u32).to_le_bytes());
        }
    }
    // As on the phone: the heap's records are read with plain loads.
    d.s.heap.records.set(crate::native::list::Records::Owned);
    let Some(View::Placed(false, words, mut view)) = d.s.t.host.entry_view_of(&d.s.heap, 2) else { panic!("the table's view") };
    d.s.memory.copy_within(TABLE_AT..TABLE_AT + MATERIALS * RECORD, TABLE_AT + 0x4000);
    let mut memo = Memo::default();
    for (what, step, places) in [("read, nothing new", 1, 1), ("a copy at another place", 1, 2), ("a second draw of the submission", 0, 1)] {
        let mut time = std::time::Duration::ZERO;
        let mut serial = 1;
        for _ in 0..8000 {
            serial += step;
            if places > 1 {
                view[10] = d.s.address(TABLE_AT + (serial % places) as usize * 0x4000) as u32;
                crate::descriptor::record(d.s.records[2].as_ptr() as u64, View::Placed(false, words, view));
            }
            let start = std::time::Instant::now();
            std::hint::black_box(names(&d, &mut memo, serial));
            time += start.elapsed();
        }
        println!("TIME {what}: {:?}", time / 8000);
    }
}

/// The whole of a submission that composes a page, with and without the layers of its table: `RECORDS_HERE`.
#[test]
#[ignore = "a time, not a check"]
fn the_time_of_a_submission() {
    for on in [false, true] {
        RECORDS_HERE.set(Some(on));
        // A texture of its own for each number.
        let (mut d, _) = page_in(MASK + 1 + MATERIALS * WORDS.len());
        d.s.heap.records.set(crate::native::list::Records::Owned);
        for (n, (m, w)) in (0..MATERIALS).flat_map(|m| WORDS.map(|w| (m, w))).enumerate() {
            let entry = MASK + 1 + n;
            d.s.place(entry, 0x80000 + n * 0x400);
            d.s.memory[TABLE_AT + m * RECORD + w..][..4].copy_from_slice(&(entry as u32).to_le_bytes());
        }
        let start = std::time::Instant::now();
        draw(&mut d, FastMode::On);
        println!("TIME layers {on}: the first submission {:?}", start.elapsed());
        let mut times: Vec<_> = (0..1600)
            .map(|_| {
                let start = std::time::Instant::now();
                draw(&mut d, FastMode::On);
                start.elapsed()
            })
            .collect();
        let mean = times.iter().sum::<std::time::Duration>() / 1600;
        times.sort_unstable();
        println!("TIME layers {on}: mean {mean:?} median {:?} 95 % {:?} most {:?}", times[800], times[1520], times[1599]);
    }
    RECORDS_HERE.set(None);
}

#[path = "cost_tests.rs"]
mod cost_tests;
