//! Tables larger than the scan reads for its own sake, and the chains of a person's program, named by a draw whose
//! result the title keeps (`textures/keeps.rs`): the painter of the ground's pages, and what packs a colour table.
//! Each fault is shown with the gate off and gone with it on.

use super::cloth::tests::{Draw, MASK, NAME};
use super::words::records_tests::{layer_of, table_view, write_number};
use super::words::tests::{MASK_AT, cover, person};
use super::*;
use crate::native::host::mirror_tests::Recording;
use crate::native::list::NativeList;
use crate::native::textures::keeps::Counts;
use crate::native::textures::{marks, retained, watch};
use baremetal_backend::resources::DrawCall;
use std::time::Instant;

/// The entries of the layers, where they are in title memory, and the bytes of their finest level.
const ENTRIES: [usize; 3] = [4, 5, 6];
const LAYERS: [usize; 3] = [0x20000, 0x60000, 0xa0000];
const LAYER: usize = 256 * 256 * 4;

struct Page {
    d: Draw,
    keys: Vec<usize>,
}

/// A page to be painted of the layers of `materials`, the last one with four levels.
fn page_of(materials: &[usize]) -> Page {
    let mut d = Draw::in_heap(1, 8);
    let keys = (0..materials.len()).map(|n| layer_of(&mut d, ENTRIES[n], LAYERS[n], if n == 2 { 4 } else { 1 })).collect();
    table_view(&mut d);
    for (n, &material) in materials.iter().enumerate() {
        write_number(&mut d, material, ENTRIES[n]);
    }
    // Nothing was placed lately.
    d.s.rest();
    Page { d, keys }
}

fn list_of(d: &Draw) -> NativeList<Recording> {
    let mut lists = d.lists(NAME, DrawCall::Mesh { groups: [1, 1, 1] });
    Rc::try_unwrap(lists.pop().unwrap().pop().unwrap()).unwrap_or_else(|_| panic!("nobody else has it"))
}

/// The scans of a submission of `lists` and its sync.
fn submit(d: &mut Draw, lists: &[Rc<NativeList<Recording>>]) {
    d.s.t.keep_heap_draw_sources_in(lists.iter().map(|l| &**l), FastMode::On);
    if let Some(mut work) = d.s.t.kept_work() {
        lists.iter().for_each(|l| work.visit_list(&d.s.t, l));
        d.s.t.keep_work(work);
    }
    d.s.submit(&[]);
}

fn paint(d: &mut Draw) {
    let list = Rc::new(list_of(d));
    submit(d, &[list]);
}

/// Layers of the 107 materials of a table of 13,696 bytes: one was emptied, one got other bytes from the title's
/// own stores, one the budget had made small. One full-size draw into a scratch target paints a page of them, and the
/// title keeps it.
#[test]
fn every_layer_of_a_large_table_is_ready_for_the_painter() {
    for on in [false, true] {
        let retained = retained::force(false);
        let mut p = page_of(&[40, 90, 100]);
        ready(&mut p, on);
        let [emptied, other, small] = p.keys[..] else { panic!("three layers") };
        let at = LAYERS[1];
        p.d.s.t.host.backend.work.set(None);
        assert!(p.d.s.t.shrink_deep(small) > 0);
        p.d.s.t.sync_dirty();
        cover(&mut p.d, ENTRIES[0], emptied, LAYERS[0]);
        for &key in &p.keys {
            watch(|w| w.released(key));
        }
        p.d.s.memory[at..at + LAYER].fill(0x44);
        in_flight(&mut p);
        // The budget makes small only what nothing in flight has named.
        p.d.s.t.textures.get_mut(&small).unwrap().last_named_epoch = 6;
        paint(&mut p.d);
        let t = &p.d.s.t;
        let there = |key: usize| t.host.texture_at(key).is_some() && t.textures.get(&key).is_some_and(|t| t.uploads > 0 && t.dropped == 0);
        let texel = |n: usize| p.d.s.texel(ENTRIES[n]);
        assert_eq!((there(emptied), texel(0)), (true, 0x11));
        assert_eq!(texel(1) == 0x44, on, "other bytes in the block, which nobody heard of");
        assert_eq!(there(other), true);
        assert!(there(small), "nothing in flight reads the small one");
        drop(retained);
    }
}

/// The page painter's draw has the size of its scratch target and begins at its corner: only what its pipeline did
/// before tells that its result is kept. One with a depth target is the picture itself.
#[test]
fn a_full_size_draw_into_a_scratch_target_counts_as_keeping() {
    for depth in [false, true] {
        let mut p = page_of(&[40]);
        ready(&mut p, true);
        let mut list = list_of(&p.d);
        if depth {
            let texture = p.d.s.t.host.texture_at(p.keys[0]);
            let Cmd::Draw { targets, .. } = &mut list.cmds[0] else { panic!("a draw") };
            targets.depth = texture;
        }
        p.d.s.t.once.keeps.counts = Counts::default();
        submit(&mut p.d, &[Rc::new(list)]);
        let c = p.d.s.t.once.keeps.counts;
        assert_eq!((c.work, c.sources > 0), if depth { (0, false) } else { (1, true) });
    }
}

/// At a few pictures a second somebody who drives has pages to paint in every picture, for minutes. Each is painted
/// once all the same: what composes its pictures of a table's records never counts as done anew.
#[test]
fn a_painter_that_paints_in_every_picture_keeps_its_pages() {
    let mut p = page_of(&[90]);
    ready(&mut p, true);
    p.d.b.runs = Default::default();
    let list = Rc::new(list_of(&p.d));
    for picture in 1..=600 {
        crate::frame::FOR_TEST.set(Some(picture));
        submit(&mut p.d, std::slice::from_ref(&list));
    }
    watch(|w| w.released(p.keys[0]));
    p.d.s.memory[LAYERS[0]..][..LAYER].fill(0x44);
    crate::frame::FOR_TEST.set(Some(601));
    submit(&mut p.d, &[list]);
    crate::frame::FOR_TEST.set(None);
    assert_eq!(p.d.s.texel(ENTRIES[0]), 0x44);
}

/// A layer that was never filled, since no page of it is there, is named with every submission. It takes nothing from
/// what may be read for the others; those have it once a picture, not once a submission.
#[test]
fn what_is_not_there_takes_nothing_from_the_rest() {
    let mut p = page_of(&[40, 90]);
    ready(&mut p, true);
    crate::frame::FOR_TEST.set(Some(1));
    paint(&mut p.d);
    p.d.s.unmap(LAYERS[0], LAYER);
    p.d.s.t.textures.get_mut(&p.keys[0]).unwrap().uploads = 0;
    let store = |p: &mut Page, value: u8| {
        watch(|w| w.released(p.keys[1]));
        p.d.s.memory[LAYERS[1]..][..LAYER].fill(value);
        paint(&mut p.d);
        (p.d.s.texel(ENTRIES[1]), std::mem::take(&mut p.d.s.t.once.keeps.counts).put_off > 0)
    };
    p.d.s.t.once.keeps.left = 1;
    assert_eq!(store(&mut p, 0x44), (0x44, false));
    assert!(store(&mut p, 0x55).1, "all of this picture's is read: it goes the usual way");
    crate::frame::FOR_TEST.set(Some(2));
    assert_eq!(store(&mut p, 0x66), (0x66, false));
    crate::frame::FOR_TEST.set(None);
}

/// A person's colour table is packed into a target once, right after the title stored it in the block of the last
/// one's. Nobody hears of the store, and work named the block a moment ago, so no pause gives it a look.
#[test]
fn a_persons_table_is_read_before_it_is_packed() {
    for on in [false, true] {
        let (mut d, _) = person();
        d.s.t.once.keeps.on = on;
        for _ in 0..50 {
            paint(&mut d);
        }
        assert_eq!(d.s.texel(MASK), 0x11);
        for &key in &d.s.keys {
            watch(|w| w.released(key));
        }
        d.s.memory[MASK_AT..][..32 * 32 * 4].fill(0x44);
        paint(&mut d);
        assert_eq!(d.s.texel(MASK), if on { 0x44 } else { 0x11 });
    }
}

fn ready(p: &mut Page, on: bool) {
    let t = &mut p.d.s.t;
    t.once.keeps.on = on;
    t.incoming.fill_first = true;
    t.incoming.swap.on = true;
    t.host.backend.ahead.set(true);
    in_flight(p);
}

fn in_flight(p: &mut Page) {
    let t = &mut p.d.s.t;
    t.host.backend.work.set(Some((5, 4)));
    (t.gpu_epoch, t.retired_epoch) = (8, 6);
    for &key in &p.keys {
        if let Some(t) = t.textures.get_mut(&key) {
            t.last_named_epoch = 7;
        }
    }
}

/// A layer that three rules name in one submission: the records of a table (`words.rs`), an entry of the draw's own table
/// (`emptied.rs`) and the gate. It is made once and read once, and nothing is done again while nothing changes.
#[test]
fn a_layer_three_rules_name_is_made_and_read_once() {
    let mut p = page_of(&[40]);
    ready(&mut p, true);
    let key = p.keys[0];
    let entry = StageHeapElem::Table { slot: 1, offset: ENTRIES[0] as u32, writes: false };
    p.d.b.ps_heap_access.as_mut().unwrap().bounded.push(entry);
    p.d.b.table_entries = vec![(0, 1), (1, 8)];
    p.d.s.t.host.backend.work.set(None);
    cover(&mut p.d, ENTRIES[0], key, LAYERS[0]);
    in_flight(&mut p);
    let copy = |p: &Page| p.d.s.t.textures.get(&key).map(|t| (t.serial, t.uploads));
    paint(&mut p.d);
    assert_eq!((p.d.s.texel(ENTRIES[0]), p.d.s.t.uploads_of(key)), (0x11, 1), "made again");
    for value in [None, Some(0x44)] {
        if let Some(value) = value {
            p.d.s.memory[LAYERS[0]..][..LAYER].fill(value);
            marks::note(p.d.s.address(LAYERS[0]), LAYER);
            let uploads = p.d.s.t.uploads_of(key);
            paint(&mut p.d);
            assert_eq!((p.d.s.texel(ENTRIES[0]), p.d.s.t.uploads_of(key)), (value, uploads + 1), "read once, before the page");
        }
        let was = copy(&p);
        for i in 0..40 {
            paint(&mut p.d);
            assert_eq!(copy(&p), was, "submission {i} after {value:?}");
        }
    }
}

/// What the gate takes with a page of a full table: `cargo test --release -- --ignored the_time`.
#[test]
#[ignore = "a time, not a check"]
fn the_time_of_a_kept_page() {
    let mut p = page_of(&[40, 90, 100]);
    ready(&mut p, true);
    for on in [true, false] {
        p.d.s.t.once.keeps.on = on;
        paint(&mut p.d);
        let t = Instant::now();
        for _ in 0..200 {
            paint(&mut p.d);
        }
        println!("one page of a table of 107 records, gate {on}: {:?} a submission", t.elapsed() / 200);
    }
}

/// The same for as many draws and dispatches as town has a picture whose result may be kept, each with a table of
/// its own of eight textures.
#[test]
#[ignore = "a time, not a check"]
fn the_time_of_kept_work_in_town() {
    const WORK: usize = 250;
    let mut d = Draw::in_heap(1, 4 + 8 * WORK);
    d.s.t.once.keeps.on = true;
    for i in 0..8 * WORK {
        d.s.place(4 + i, 0x10000 + 256 * i);
    }
    d.b = Binding { table_entries: vec![(0, 8)], ..Binding::default() };
    let lists: Vec<_> = (0..WORK)
        .map(|n| {
            d.roots = vec![(0, Root::Table(d.s.heap.clone(), 4 + 8 * n))];
            Rc::new(list_of(&d))
        })
        .collect();
    for on in [true, false] {
        d.s.t.once.keeps.on = on;
        submit(&mut d, &lists);
        let t = Instant::now();
        for _ in 0..200 {
            submit(&mut d, &lists);
        }
        println!("{WORK} tables of 8 textures, gate {on}: {:?} a submission", t.elapsed() / 200);
    }
    let c = d.s.t.once.keeps.counts;
    println!("{} sources, {} not compared, the gate itself {:?}, longest {:?}", c.sources, c.unseen, c.time / c.submissions as u32, c.longest);
}
