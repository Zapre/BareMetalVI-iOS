//! An emptied texture in a draw's table (`emptied.rs`): shown again before a draw whose shader reads that entry,
//! and before no other.

use super::super::cloth::tests::{Draw, MASK, MATERIAL, TABLE};
use super::super::words::tests::{MASK_AT, TABLE_AT, cover, draw, real};
use super::super::FastMode;
use super::*;
use crate::native::list::Root;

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
