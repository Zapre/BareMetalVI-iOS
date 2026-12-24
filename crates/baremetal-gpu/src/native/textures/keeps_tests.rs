//! Work whose result the title keeps (`textures/keeps.rs`): each fault is shown with the gate off, for a
//! program the host has no list of, and gone with it on. Work is in flight all the time, as on the phone.

use super::super::once::Runs;
use super::super::once::tests::{Scene, TILE};
use super::super::{marks, watch};
use super::*;
use crate::native::host::mirror_tests::Recording;
use crate::native::list::NativeList;
use crate::native::title::Wait;

const OTHER: &str = "compute 00c0ffee00c0ffee";

fn scene(on: bool, coarse: bool, swap: bool) -> Scene {
    let mut s = Scene::new(OTHER, coarse, swap);
    s.t.once.keeps.on = on;
    s
}

/// What is done in every picture keeps nothing, however long ago it began; what pauses does again. Now and then
/// a picture's submission falls into the next one's time.
#[test]
fn a_program_that_runs_in_every_picture_keeps_nothing() {
    let runs = Runs::default();
    let kept = (1..=2000).filter(|&p| runs.keeps(p)).count();
    assert_eq!(kept, 255);
    assert!(!runs.keeps(2000), "the next submission of the same picture");
    assert!(!runs.keeps(2002), "one picture without it, after so many");
    assert!(runs.keeps(2012), "ten without it");
    assert!((2013..2100).all(|p| runs.keeps(p)));
}

/// The painter of the ground's pages runs in nine pictures of ten while the camera moves.
#[test]
fn a_program_that_leaves_out_one_picture_in_ten_keeps_its_result() {
    let runs = Runs::default();
    assert!((1..=5000u64).filter(|p| p % 10 != 0).all(|p| runs.keeps(p)));
}

/// A tile of a program nobody listed is whole and up to date before its copy: its finest level just came, the
/// budget had made it small, bytes were written into it, the title stored them itself, it is not on the host.
#[test]
fn a_tile_program_nobody_listed_is_whole_before_its_copy() {
    for swap in [false, true] {
        for case in ["coarse", "small", "written", "stored", "given up"] {
            for on in [false, true] {
                let mut s = scene(on, case == "coarse", swap);
                let mut now = 0x33;
                s.rest();
                // The scanner of the process is a minute away, as on the phone.
                watch(|w| w.released(TILE));
                match case {
                    "coarse" => s.map_all(),
                    "small" => {
                        s.t.host.backend.work.set(None);
                        assert!(s.t.shrink(TILE) > 0);
                        s.t.sync_dirty();
                        assert!(s.dropped() > 0);
                        // The budget makes small only what nothing in flight has named.
                        (s.t.gpu_epoch, s.t.retired_epoch) = (8, 6);
                        s.t.textures.get_mut(&TILE).unwrap().last_named_epoch = 6;
                        s.t.host.backend.work.set(Some((5, 4)));
                    }
                    "written" | "stored" => {
                        let size = s.info.size;
                        s.memory[..size].fill(0x44);
                        now = 0x44;
                        if case == "written" {
                            marks::note(s.memory.as_ptr() as usize, size);
                            s.t.hear_marks();
                            // While a world streams in hundreds are heard of after it.
                            for other in 1..=1500 {
                                s.t.marks.suspects.insert(other, marks::Suspect::Written);
                                s.t.marks.waiting.push(other);
                            }
                        }
                    }
                    _ => s.give_up(TILE, true),
                }
                let list = s.copy(0);
                s.t.submit(0x10, vec![(list, Vec::new())]);
                let whole = s.t.textures.get(&TILE).is_some_and(|t| t.dropped == 0);
                let there = whole && s.seen() == (Some(TILE), Some(now));
                // Without the gate the swap's turns are what most of them wait for.
                assert!(there || !on, "{case}, swap {swap}: {:?}, whole {whole}", s.seen());
                if !on && swap && case != "given up" {
                    assert!(!there, "{case}: no fault without the gate");
                }
            }
        }
    }
}

/// The finest level comes while work of the last submission still reads the coarser copy. Its entry shows no other host
/// texture until that work is done: it would find nothing there, and the page it paints would stay black. New contents
/// do not wait: they go into the copy that is shown.
#[test]
fn no_other_texture_is_shown_under_the_work_that_reads_one() {
    for named_by_epoch in [false, true] {
        let mut s = scene(true, true, true);
        let list = s.copy(0);
        if named_by_epoch {
            (s.t.gpu_epoch, s.t.retired_epoch) = (8, 6);
            s.t.textures.get_mut(&TILE).unwrap().last_named_epoch = 7;
        } else {
            s.submit(std::slice::from_ref(&list));
        }
        s.map_all();
        let entry = |s: &Scene| s.heap.heap.borrow()[&0].0;
        let shown = entry(&s);
        for _ in 0..4 {
            s.submit(std::slice::from_ref(&list));
            assert_eq!((s.dropped(), entry(&s)), (1, shown), "under work in flight");
        }
        assert!(s.t.once.keeps.counts.flight > 0);
        // The title stores another tile there meanwhile.
        let size = s.info.size;
        watch(|w| w.released(TILE));
        s.memory[..size].fill(0x44);
        s.submit(std::slice::from_ref(&list));
        let first = s.t.host.backend.texels.borrow().get(&(shown, 0, 0)).map(|t| t[0]);
        assert_eq!((entry(&s), first), (shown, Some(0x44)), "new contents, in the copy that is shown");
        // That is read once more to be sure, not with every submission.
        for _ in 0..4 {
            s.submit(std::slice::from_ref(&list));
        }
        assert!(s.t.once.keeps.counts.silent <= 2);
        s.t.retired_epoch = 8;
        for mark in 6..12 {
            s.t.host.backend.work.set(Some((mark, mark - 1)));
            s.submit(std::slice::from_ref(&list));
        }
        assert_eq!((s.dropped(), s.texel()), (0, 0x44), "its turn");
    }
}

/// Another texture of the same description is in the block of the last one, stored by the title long after it made
/// the view. Work that runs once reads the new one, also where the copy of the old one is held for its picture.
#[test]
fn memory_reused_by_another_texture_is_read_before_work_that_keeps() {
    for on in [false, true] {
        let mut s = scene(on, false, true);
        s.t.covered_clear = true;
        s.t.kept.hold = 128 << 20;
        s.t.host.backend.work.set(None);
        s.t.cover(TILE, 0x61f80);
        s.rest();
        s.rest();
        assert!(s.t.kept.contains(TILE));
        watch(|w| w.released(TILE));
        let size = s.info.size;
        s.memory[..size].fill(0x44);
        s.t.host.backend.work.set(Some((5, 4)));
        let list = s.copy(0);
        s.t.submit(0x10, vec![(list, Vec::new())]);
        assert_eq!(s.texel(), if on { 0x44 } else { 0x33 });
    }
}

/// Work done in every picture goes the usual way: its textures wait for their turn, and nothing is compared.
#[test]
fn work_of_every_picture_is_left_alone() {
    let mut s = scene(true, false, true);
    let list = s.copy(0);
    for picture in 1..=300 {
        crate::frame::FOR_TEST.set(Some(picture));
        s.submit(std::slice::from_ref(&list));
    }
    s.t.once.keeps.counts = Counts::default();
    crate::frame::FOR_TEST.set(Some(301));
    s.submit(&[list]);
    crate::frame::FOR_TEST.set(None);
    let c = s.t.once.keeps.counts;
    assert_eq!((c.submissions, c.work, c.sources), (1, 0, 0));
}

/// What lacks nothing is not touched: no read, no upload, the same texture, submission after submission.
#[test]
fn a_whole_texture_costs_kept_work_no_read() {
    let mut s = scene(true, false, true);
    let (list, shown, uploads) = (s.copy(0), s.seen(), s.t.uploads_of(TILE));
    s.t.once.keeps.counts = Counts::default();
    for _ in 0..20 {
        s.submit(std::slice::from_ref(&list));
    }
    let c = s.t.once.keeps.counts;
    assert_eq!((c.sources, c.bytes, c.silent), (20, 0, 0));
    assert_eq!((s.seen(), s.t.uploads_of(TILE)), (shown, uploads));
}

/// A dispatch writes the bytes of a texture through a view of a buffer over them. The copy follows once it has run.
#[test]
fn bytes_a_dispatch_wrote_are_heard() {
    for on in [false, true] {
        let mut s = scene(on, false, true);
        s.rest();
        watch(|w| w.released(TILE));
        // Entry 4 of the second table, where the map's view is otherwise.
        s.write_table(1);
        let (address, size) = (s.memory.as_ptr() as u64, s.info.size);
        let (mut words, mut view) = ([0; 14], [0; 16]);
        words[0] = 1;
        (view[1], view[4], view[5]) = (1, (size / 4) as u32, 4);
        (view[10], view[11]) = (address as u32, (address >> 32) as u32);
        crate::descriptor::record(s.records[4].as_ptr() as u64, View::Placed(true, words, view));
        // The constants alone beside it: the tile itself is not named.
        crate::descriptor::create_cbv(std::ptr::null(), &[(address + size as u64) as u32, ((address + size as u64) >> 32) as u32, 32, 0], s.records[3].as_ptr() as u64);
        let list = s.copy(1);
        s.submit(&[list]);
        s.memory[..size].fill(0x44);
        for _ in 0..8 {
            s.submit(&[]);
        }
        assert_eq!(s.texel(), 0x33, "it has not run");
        s.t.host.backend.work.set(Some((9, 9)));
        for _ in 0..8 {
            s.submit(&[]);
        }
        assert_eq!(s.texel(), if on { 0x44 } else { 0x33 });
    }
}

/// Work held for another queue is looked after with the submissions that come meanwhile.
#[test]
fn work_that_waits_for_another_queue_is_looked_after() {
    let mut s = scene(true, false, true);
    let list = s.copy(0);
    let word = Box::new(0u64);
    let wait = Wait { address: &raw const *word as u64, bytes: 4, comparison: 3, reference: 1, mask: u64::MAX };
    s.t.submit(0x10, vec![(list, vec![wait])]);
    watch(|w| w.released(TILE));
    let size = s.info.size;
    s.memory[..size].fill(0x44);
    s.t.submit(0x20, vec![(NativeList::default(), Vec::new())]);
    assert_eq!(s.texel(), 0x44, "stored before the work it waits with runs");
    assert!(s.t.once.keeps.counts.waiting > 0);
    // However long it waits, that is not running.
    for picture in 2..600 {
        crate::frame::FOR_TEST.set(Some(picture));
        s.t.submit(0x20, vec![(NativeList::default(), Vec::new())]);
    }
    crate::frame::FOR_TEST.set(None);
    assert!(s.pso.binding.as_ref().unwrap().runs.is_kept());
}

/// What the gate takes with the work of a picture in town: `cargo test --release -- --ignored the_time`.
#[test]
#[ignore = "a time, not a check"]
fn the_time_of_kept_work() {
    let mut s = scene(true, false, true);
    let lists: Vec<NativeList<Recording>> = (0..250).map(|_| s.copy(0)).collect();
    s.submit(&lists);
    let t = Instant::now();
    for _ in 0..200 {
        s.submit(&lists);
    }
    println!("250 dispatches of one table: {:?} a submission", t.elapsed() / 200);
    s.t.once.keeps.on = false;
    let t = Instant::now();
    for _ in 0..200 {
        s.submit(&lists);
    }
    println!("the same without the gate: {:?}", t.elapsed() / 200);
}
