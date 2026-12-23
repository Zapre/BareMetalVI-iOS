//! Small covered copies that keep their entries (`textures/kept.rs`).

use super::super::marks::{self, note, tests::Tables};
use super::super::patience::tests::shown as shown_textures;
use super::*;
use baremetal_backend::resources::HeapKind;
use crate::native::host::mirror_tests::{CoveredCopies, Recording, Step};
use crate::native::list::NativeHeap;

const KEEP: usize = 16 << 10;

/// A placed copy of `size` texels a side (RGBA8) that an entry shows, and a placement that begins
/// inside it, one submission later.
fn covered(size: u32, keep: usize) -> (CoveredCopies, usize, usize, Rc<NativeHeap<Recording>>) {
    let mut f = CoveredCopies::new();
    f.title.kept = Kept::new(keep);
    let old = f.place(0, size);
    let heap = f.show(old);
    let new = f.place(0x800, 16);
    assert!(f.title.covered.contains_key(&old));
    f.title.sync_dirty();
    (f, old, new, heap)
}

/// The entry of `heap` shows nothing any more.
fn hide(f: &mut CoveredCopies, heap: &NativeHeap<Recording>) {
    crate::descriptor::record(heap.start, crate::descriptor::View::Constant(0, 0));
    assert!(f.title.host.mirror(heap.start).unwrap());
}

/// A copy of 16 KiB another placement covers goes on being shown; without the switch its entry is
/// cleared, and one of 64 KiB loses it with the switch too.
#[test]
fn a_small_covered_copy_keeps_its_entry_and_a_large_one_loses_it() {
    for (size, keep, kept) in [(64, 0, false), (64, KEEP, true), (32, KEEP, true), (128, KEEP, false), (64, KEEP - 1, false)] {
        let (mut f, old, new, heap) = covered(size, keep);
        for _ in 0..4 {
            assert_eq!(heap.shows_texture(old), kept, "{size} texels a side, {keep} bytes kept");
            assert_eq!(f.title.host.is_covered(old), !kept);
            assert_eq!((f.title.kept.contains(old), f.title.is_covered(old)), (kept, kept));
            assert!(f.title.covered.is_empty() && f.title.host.knows(new));
            // It costs no walk over the tables of a submission.
            assert!(!f.title.covered_needs_names());
            f.title.sync_dirty();
        }
        assert_eq!((f.title.kept.len(), f.title.kept.bytes()), if kept { (1, u64::from(size * size * 4)) } else { (0, 0) });
    }
}

/// Once no entry shows a kept copy it is given up, and made again when a record names it.
#[test]
fn a_kept_copy_goes_when_no_entry_shows_it_and_a_record_brings_it_back() {
    let (mut f, old, _, heap) = covered(64, KEEP);
    let live = f.title.budget.live;
    let weak = Rc::downgrade(&f.title.host.texture_at(old).unwrap());
    hide(&mut f, &heap);
    f.title.sync_dirty();
    assert!(weak.upgrade().is_none() && !heap.shows_texture(old));
    assert!(f.title.host.is_evicted(old) && !f.title.host.is_covered(old));
    assert!(f.title.kept.is_empty() && f.title.kept.bytes() == 0 && f.title.budget.live < live);
    assert_eq!((f.title.kept.take_let_go(), f.title.kept.take_let_go()), (1, 0));
    // The host meets a record of it: one in a table, or one the title copies.
    let info = f.title.pending[&old].clone();
    f.title.placed_view(info.memory as u64, old, 1, info, false);
    assert!(f.title.host.knows(old) && !f.title.host.is_evicted(old), "made again");
    assert!(f.show(old).shows_texture(old));
}

/// Kept copies are out of the sweep over the covered ones, which looks at 512 a submission, and a
/// submission looks at a few of them, each in its turn.
#[test]
fn a_submission_looks_at_a_few_kept_copies() {
    let mut f = CoveredCopies::new();
    f.title.kept = Kept::new(KEEP);
    let records = vec![[0u32; 8]; 200];
    let heap = f.title.host.heap(HeapKind::Resource, records.as_ptr() as u64, 200).unwrap();
    let keys: Vec<usize> = (0..200).map(|i| f.place(0x100 * i, 8)).collect();
    for (i, &key) in keys.iter().enumerate() {
        heap.shows(i, Some(key));
    }
    f.place(0x40, 124);
    assert_eq!(f.title.covered.len(), 200);
    f.title.give_up_covered();
    assert_eq!((f.title.covered.len(), f.title.kept.len()), (0, 200));
    // The sweep of the covered ones has nothing left; a round over the kept takes seven.
    assert_eq!(f.title.kept.round.len(), 200 - LOOKS);
    for left in [136, 104, 72, 40, 8, 0, 168] {
        f.title.give_up_covered();
        assert!(f.title.covered_queue.is_empty());
        assert_eq!(f.title.kept.round.len(), left);
    }
    // Hidden, all of them are gone one round later.
    for i in 0..200 {
        heap.shows(i, None);
    }
    for _ in 0..14 {
        f.title.give_up_covered();
    }
    assert!(f.title.kept.is_empty() && keys.iter().all(|&k| f.title.host.is_evicted(k)));
}

/// The texels of the first level of what entry `entry` shows.
fn row(s: &Tables, entry: usize) -> Vec<u8> {
    s.t.host.backend.texels.borrow()[&(s.shown(entry), 0, 0)].clone()
}

/// Colour tables in blocks that get other textures while entries still show them. `hot`: probes
/// look at the table's memory at every submission.
fn kept_table(hot: bool) -> (Tables, usize) {
    let mut s = Tables::new(true);
    s.t.covered_clear = true;
    s.t.kept = Kept::new(KEEP);
    let table = s.place(0, 0x3000);
    s.submit(&[]);
    s.rest();
    // Its row is 52 bytes of a block of 256; the other begins inside the block.
    s.place(1, 0x3080);
    s.submit(&[]);
    assert!(s.t.kept.contains(table) && s.t.covered.is_empty());
    if hot {
        s.t.textures.get_mut(&table).unwrap().hot_until = u64::MAX;
        s.t.hot_keys.push(table);
    }
    (s, table)
}

/// The block of a kept table is written anew, half after half, and submissions go by in between:
/// its entry shows the bytes its own placement had, all of them, whoever finds the write. Once
/// work names the table it shows the new ones, all of them, in another host texture.
#[test]
fn a_kept_copy_shows_its_own_bytes_until_work_names_it_and_never_half_of_two() {
    for hot in [false, true] {
        for heard in [false, true] {
            let (mut s, table) = kept_table(hot);
            let own = s.shown(0);
            let write = |s: &mut Tables, from: usize, to: usize, value: u8| {
                s.memory[from..to].fill(value);
                if heard {
                    note(s.address(from), to - from);
                } else {
                    // The scanner found it.
                    watch(|w| w.dirty.insert(table));
                }
            };
            for (from, to, value) in [(0x3000, 0x301a, 0x66), (0x301a, 0x3034, 0x66)] {
                write(&mut s, from, to, value);
                for _ in 0..40 {
                    s.submit(&[]);
                    assert_eq!(s.shown(0), own, "hot {hot}, heard {heard}");
                    assert!(row(&s, 0).iter().all(|&b| b == 0x11), "hot {hot}, heard {heard}: {:x?}", row(&s, 0));
                }
            }
            s.t.host.backend.steps.borrow_mut().clear();
            for _ in 0..2 {
                s.submit(&[table]);
            }
            assert_ne!(s.shown(0), own, "hot {hot}, heard {heard}: a new host texture");
            assert!(row(&s, 0).iter().all(|&b| b == 0x66), "hot {hot}, heard {heard}: {:x?}", row(&s, 0));
            let steps = s.t.host.backend.steps.borrow();
            assert!(!steps.contains(&Step::Filled(own)), "work in flight reads the old one: {steps:?}");
            let shown = s.shown(0);
            let filled = steps.iter().position(|x| *x == Step::Filled(shown));
            let entry = steps.iter().position(|x| *x == Step::Entry(shown));
            assert!(filled.unwrap() < entry.unwrap(), "filled first: {steps:?}");
        }
    }
}

/// Kept copies whose blocks were written wait for work to name them, and the other suspects do not
/// wait behind them.
#[test]
fn suspect_kept_copies_do_not_hold_up_the_others() {
    let mut m = marks::Marks::new(false);
    let mut kept = Kept::new(KEEP);
    for key in 0..100 {
        m.suspects.insert(key, marks::Suspect::Written);
        if key >= 20 {
            kept.keep(key, 1000, 1);
        }
    }
    m.waiting = (0..100).collect();
    assert_eq!(m.next_waiting(&kept), (4..20).rev().collect::<Vec<_>>());
    assert_eq!(m.next_waiting(&kept), (0..4).rev().collect::<Vec<_>>());
    // With none kept: the newest sixteen.
    m.waiting = (0..100).collect();
    assert_eq!(m.next_waiting(&Kept::default()), (84..100).rev().collect::<Vec<_>>());
}

/// The title places the covered view again, or copies its record: both views are in use, and the
/// large one is not covered in turn, as without the switch.
#[test]
fn a_pair_the_title_uses_by_turns_is_exempt() {
    for copied in [false, true] {
        let mut f = CoveredCopies::new();
        f.title.kept = Kept::new(KEEP);
        let small = f.place(0, 32);
        let heap = f.show(small);
        let large = f.place(0x800, 100);
        f.title.sync_dirty();
        assert!(f.title.kept.contains(small));
        if copied {
            assert!(f.title.copied_while_covered(small) && !f.title.copied_while_covered(small));
        } else {
            f.place(0, 32);
        }
        for _ in 0..3 {
            f.title.sync_dirty();
            assert!(f.title.kept.is_empty() && f.title.covered.is_empty(), "copied {copied}");
            assert!(heap.shows_texture(small) && f.title.host.knows(large));
            f.place(0x800, 100);
            f.place(0, 32);
        }
        assert_eq!((f.title.covered_history.copied, f.title.covered_history.ping_pong), (1, 0));
    }
    // One given up in between: its next placement is the reverse of the one that covered it.
    let mut f = CoveredCopies::new();
    f.title.kept = Kept::new(KEEP);
    let small = f.place(0, 32);
    let heap = f.show(small);
    let large = f.place(0x800, 100);
    f.title.sync_dirty();
    hide(&mut f, &heap);
    f.title.sync_dirty();
    assert!(f.title.host.is_evicted(small));
    f.place(0, 32);
    f.title.sync_dirty();
    assert!(f.title.covered.is_empty() && f.title.host.knows(large));
    assert_eq!(f.title.covered_history.ping_pong, 1);
}

/// A covered copy another texture shares stays as without the switch: neither kept nor given up.
/// And a texture made at the memory of a kept copy gets its own, with what the memory holds now.
#[test]
fn a_kept_copy_is_shared_with_no_other_texture() {
    const OBJECT: usize = 0x71230;
    for first in [true, false] {
        let mut s = Tables::new(true);
        s.t.covered_clear = true;
        s.t.kept = Kept::new(KEEP);
        let table = s.place(0, 0x3000);
        s.submit(&[]);
        let info = s.t.textures[&table].info.clone();
        if first {
            s.t.texture_created(OBJECT, info.clone());
            assert!(s.t.realize(OBJECT));
            assert_eq!(s.t.owner_of(OBJECT), table);
        }
        s.place(1, 0x3080);
        s.submit(&[]);
        assert_eq!((s.t.kept.contains(table), s.t.covered.contains_key(&table)), (!first, first));
        s.memory[0x3000..0x3034].fill(0x66);
        if !first {
            s.t.texture_created(OBJECT, info);
            assert!(s.t.realize(OBJECT));
            s.submit(&[]);
            assert_eq!(s.texel(0), 0x11, "the kept one shows what it had");
            let own = Rc::as_ptr(&s.t.textures[&OBJECT].texture);
            assert_ne!(own, Rc::as_ptr(&s.t.textures[&table].texture));
            assert_eq!(s.texel_of(*s.t.textures[&OBJECT].texture), 0x66);
        }
        assert_eq!(s.t.owner_of(OBJECT), if first { table } else { OBJECT });
        s.t.host.release_resource(OBJECT);
        s.t.texture_released(OBJECT);
    }
}

/// The budget leaves a kept copy the levels it has: they could not be read back from its memory.
/// One it had made smaller before stays so until work names it.
#[test]
fn the_budget_does_not_read_a_kept_copy_again() {
    let (mut t, _memory) = shown_textures(2, 64);
    let whole = t.textures[&1].host_bytes;
    t.kept = Kept::new(64 << 10);
    t.kept.keep(1, 99, whole);
    assert_eq!((t.shrink_deep(1), t.textures[&1].dropped), (0, 0));
    // The other one was cut first and covered then.
    assert!(t.shrink_deep_to(vec![(2, whole, 0)], u64::MAX) > 0);
    t.kept.keep(2, 99, t.textures[&2].host_bytes);
    t.set_texture_budget(1 << 40);
    for _ in 0..130 {
        t.keep_to_budget();
    }
    assert!(t.textures[&2].dropped == 4 && t.shrunk.contains(&2), "not brought back for the room");
    t.restore_shrunk(2);
    assert_eq!(t.textures[&2].dropped, 0, "named: whole, from what its memory holds now");
}

/// Kept copies hold a bounded number of bytes: past it a covered copy goes as without the switch.
#[test]
fn past_the_most_bytes_a_covered_copy_goes_as_before() {
    for (held, kept) in [(MOST - (16 << 10), true), (MOST - (16 << 10) + 1, false)] {
        let mut f = CoveredCopies::new();
        f.title.kept = Kept::new(KEEP);
        f.title.kept.bytes = held;
        let old = f.place(0, 64);
        let heap = f.show(old);
        f.place(0x800, 16);
        f.title.sync_dirty();
        assert_eq!((heap.shows_texture(old), f.title.kept.contains(old)), (kept, kept));
    }
}
