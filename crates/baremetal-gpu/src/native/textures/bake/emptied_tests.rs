//! An emptied texture in a draw's table (`emptied.rs`): shown again before a draw whose shader reads that entry,
//! and before no other.

use super::super::cloth::tests::{Draw, MASK, MATERIAL, TABLE, place};
use super::super::words::tests::{MASK_AT, TABLE_AT, cover, draw, real};
use super::super::{FastMode, Work};
use super::*;
use crate::native::list::{Root, StageHeapAccess};

/// A draw that names its two textures through table entries only: `TABLE` is read by its pixel stage,
/// `MASK` lies in the same table and is not.
fn tabled(heap: bool) -> (Draw, [usize; 2]) {
    let mut d = Draw::new();
    let keys = [real(&mut d, TABLE, TABLE_AT), real(&mut d, MASK, MASK_AT)];
    d.b.ps = None;
    d.b.ps_heap_access.as_mut().unwrap().unbounded = heap;
    d.b.table_entries = vec![(0, 1), (1, 4)];
    d.roots[2].1 = Root::Constants(vec![0x7777, MATERIAL as u32]);
    (d, keys)
}

#[test]
fn an_emptied_entry_the_shader_reads_is_shown_again_before_the_draw() {
    // Of draws that take textures by index besides, and of those that only have tables.
    for heap in [false, true] {
        for mode in [FastMode::Off, FastMode::On] {
            for on in [false, true] {
                HERE.set(Some(on));
                let (mut d, [table, mask]) = tabled(heap);
                cover(&mut d, MASK, mask, MASK_AT);
                cover(&mut d, TABLE, table, TABLE_AT);
                draw(&mut d, mode);
                assert_eq!(d.s.shown(TABLE) != 0, on, "heap {heap}, {mode:?}: the switch is {on}");
                if on {
                    assert_eq!(d.s.texel(TABLE), 0x11, "filled from the title's memory");
                    assert_eq!(d.s.heap.emptied.borrow().from(TABLE) & 1, 1, "cleared at the next look");
                    d.s.rest();
                    draw(&mut d, mode);
                    assert_ne!(d.s.shown(TABLE), 0);
                }
                assert_eq!(d.s.shown(MASK), 0, "an old record no shader reads stays empty");
                HERE.set(None);
            }
        }
    }
}

/// People's programs read textures from the 107th to the 181st entry of their table, a road's mesh program
/// reads the colour of the road, and compute programs compose skin: whoever reads it, and wherever it is.
#[test]
fn an_emptied_entry_is_shown_again_for_every_stage_and_place() {
    for entry in [5usize, 63, 64, 130, 180] {
        for (work, pixel) in [(Work::Draws, true), (Work::Draws, false), (Work::Dispatches, false)] {
            for fast in [false, true] {
                for on in [false, true] {
                    HERE.set(Some(on));
                    let mut d = Draw::in_heap(1, 200);
                    let (key, other) = (real(&mut d, entry, TABLE_AT), real(&mut d, entry + 1, MASK_AT));
                    let access = StageHeapAccess {
                        bounded: vec![StageHeapElem::Table { slot: 1, offset: entry as u32, writes: false }],
                        unbounded: false,
                        unbounded_writes: false,
                    };
                    d.b.ps = None;
                    d.b.ps_heap_access = pixel.then(|| access.clone());
                    d.b.heap_access = if pixel { StageHeapAccess::default() } else { access };
                    d.b.table_entries = vec![(1, 200)];
                    cover(&mut d, entry + 1, other, MASK_AT);
                    cover(&mut d, entry, key, TABLE_AT);
                    let mut scan = d.s.t.take_bake_scan_scratch(fast);
                    let roots = d.roots.iter().map(|(i, r)| (*i, RootRef::from_root(r)));
                    scan.visit(&d.s.t, &d.b, &d.s.heap, roots, None, work);
                    d.s.t.finish_heap_draw_scan(scan);
                    d.s.submit(&[]);
                    let what = format!("entry {entry}, {work:?}, pixel {pixel}, fast {fast}, the switch is {on}");
                    assert_eq!(d.s.shown(entry) != 0, on, "{what}");
                    assert_eq!(super::super::is_scanned(&d.b), on, "{what}");
                    if on {
                        assert_eq!(d.s.texel(entry), 0x11, "{what}");
                    }
                    assert_eq!(d.s.shown(entry + 1), 0, "nobody reads it: {what}");
                    HERE.set(None);
                }
            }
        }
    }
}

/// The title copies the record of an emptied texture into the table of its next draw with plain stores: that entry never
/// showed the texture, and is told apart from an old one all the same.
#[test]
fn a_record_copied_while_its_texture_is_emptied_is_shown_at_its_draw() {
    for mode in [FastMode::Off, FastMode::On] {
        for on in [false, true] {
            HERE.set(Some(on));
            let mut d = Draw::in_heap(1, 200);
            let (from, to) = (70, 90);
            let key = real(&mut d, from, TABLE_AT);
            let access = StageHeapAccess {
                bounded: vec![StageHeapElem::Table { slot: 1, offset: to as u32, writes: false }],
                unbounded: false,
                unbounded_writes: false,
            };
            (d.b.ps, d.b.ps_heap_access, d.b.table_entries) = (None, Some(access), vec![(1, 200)]);
            cover(&mut d, from, key, TABLE_AT);
            d.s.records[to] = d.s.records[from];
            assert!(d.s.t.host.mirror(d.s.records[to].as_ptr() as u64).unwrap());
            assert_eq!(d.s.shown(to), 0, "the host has no texture for it");
            draw(&mut d, mode);
            assert_eq!(d.s.shown(to) != 0, on, "{mode:?}: the switch is {on}");
            if on {
                assert_eq!(d.s.texel(to), 0x11, "{mode:?}: filled from the title's memory");
            }
            HERE.set(None);
        }
    }
}

#[test]
fn the_bits_of_64_entries_from_any_on() {
    let mut e = crate::native::list::EmptiedEntries::default();
    assert_eq!(e.from(0) | e.from(1000), 0);
    for i in [0, 63, 64, 130] {
        e.set(i);
    }
    assert_eq!(e.from(0), 1 | 1 << 63);
    assert_eq!(e.from(63), 0b11);
    assert_eq!(e.from(70), 1 << 60);
    assert_eq!(e.from(130), 1);
    e.clear(130);
    e.clear(5000);
    assert_eq!(e.from(128), 0);
}

/// A texture that came back stays: the pair is exempt from then on, so that it is not emptied and made again by
/// turns while it is drawn. That is so as well when its clearing is no longer in the history, which holds the
/// last 4,096 of the 57,000 and more of a phone's run. One whose very address another placement takes is not emptied.
#[test]
fn a_texture_that_came_back_is_not_emptied_and_made_again_by_turns() {
    for (same, forgotten) in [(false, false), (false, true), (true, false), (true, true)] {
        HERE.set(Some(true));
        let (mut d, [table, _]) = tabled(false);
        if same {
            d.s.t.kept = crate::native::textures::kept::Kept::new(0);
            place(&mut d.s, 1, TABLE_AT, 8);
            let rows = d.s.address(0x6000) as u64;
            crate::descriptor::record(d.s.records[1].as_ptr() as u64, View::Constant(rows, 48));
            d.s.rest();
            // Another description of the same address takes its place, and the entry goes on showing it.
            assert!(!d.s.t.host.is_covered(table) && d.s.shown(TABLE) != 0);
        } else {
            cover(&mut d, TABLE, table, TABLE_AT);
        }
        if forgotten {
            d.s.t.covered_history = Default::default();
        }
        let mut shown = Vec::new();
        for _ in 0..6 * crate::native::textures::HEAP_READ_KEEP {
            draw(&mut d, FastMode::On);
            assert_eq!(d.s.texel(TABLE), 0x11, "never black at its draw: same address {same}, forgotten {forgotten}");
            shown.push(d.s.shown(TABLE));
        }
        let made = 1 + shown.windows(2).filter(|w| w[0] != w[1]).count();
        assert_eq!(made, 1, "same address {same}, forgotten {forgotten}");
        HERE.set(None);
    }
}

/// The same the whole way of a submission, with the town's way of checking a table: as far as its shaders declare it
/// (`table_reach.rs`), and once a submission, in which two draws bind it. A texture that comes back, and new contents of
/// one that is shown, are in the entry the draws read, with the gate for kept work (`keeps.rs`) and without.
#[test]
fn what_comes_back_or_changes_is_shown_by_a_table_checked_as_declared() {
    use crate::native::table_reach::{FORCED, Mode, declared};
    use crate::native::textures::marks;
    use crate::native::typed_entries::TypedEntries;
    use baremetal_backend::resources::DrawCall;
    for mode in [Mode::Floor, Mode::Declared, Mode::Check] {
        for keeps in [false, true] {
            HERE.set(Some(true));
            FORCED.set(Some(mode));
            let (mut d, [table, _]) = tabled(false);
            let mut reads = TypedEntries::default();
            assert!(reads.add(0, 0) && reads.add(1, TABLE as u32));
            d.b.table_reads = Some(reads);
            assert_eq!([0, 1].map(|slot| declared(Some(&d.b), slot)), [Some(1), Some(4)], "less than the 16 of before");
            d.s.t.once.keeps.on = keeps;
            let whole = |d: &mut Draw| {
                let list = || {
                    let list = d.lists("mesh", DrawCall::Mesh { groups: [1, 1, 1] }).pop().unwrap().pop().unwrap();
                    (Rc::try_unwrap(list).unwrap_or_else(|_| panic!("nobody else has it")), Vec::new())
                };
                let lists: Vec<(crate::native::list::NativeList<_>, _)> = vec![list(), list()];
                // `Title::submit` has the scan on the phone and the Mac only.
                d.s.t.keep_heap_draw_sources_in(lists.iter().map(|(l, _)| l), FastMode::On);
                d.s.t.submit(0x10, lists);
            };
            let what = format!("{mode:?}, the gate is {keeps}");
            whole(&mut d);
            assert_eq!(d.s.texel(TABLE), 0x11, "{what}");
            cover(&mut d, TABLE, table, TABLE_AT);
            whole(&mut d);
            assert_eq!(d.s.texel(TABLE), 0x11, "back: {what}");
            let shown = d.s.shown(TABLE);
            for _ in 0..20 {
                whole(&mut d);
                assert_eq!(d.s.shown(TABLE), shown, "stays: {what}");
            }
            for value in [0x44, 0x55] {
                d.s.memory[TABLE_AT..][..32 * 32 * 4].fill(value);
                marks::note(d.s.address(TABLE_AT), 32 * 32 * 4);
                whole(&mut d);
                assert_eq!(d.s.texel(TABLE), value, "new contents: {what}");
                assert_eq!(Some(d.s.shown(TABLE)), d.s.t.host.texture_at(table).map(|t| *t), "the entry has the copy that is kept: {what}");
            }
            FORCED.set(None);
            HERE.set(None);
        }
    }
}
