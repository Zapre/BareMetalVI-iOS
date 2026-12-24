//! Held covered copies where they meet the other parts: copies shared by pool memory mapped twice, the
//! budget's shrinking, and the turns of what is made whole again.

use super::*;

/// A pool of `blocks` blocks that the title maps twice: block `b` is at `b` and at `blocks + b`. Entry `e`
/// is a view the test places where it likes.
fn mapped_twice(blocks: usize, entries: usize, hold: u64) -> World {
    let w = World::of(entries, 2 * blocks * BLOCK, Kept { hold, ..Kept::default() });
    w.t.host.memory().mapped(w.pool.base + blocks * BLOCK, blocks * BLOCK, &w.pool, 0);
    w
}

impl World {
    /// The title fills `size` bytes at `at` of a pool of `blocks` blocks mapped twice: both see them.
    fn fill_both(&mut self, blocks: usize, at: usize, size: usize, value: u8) {
        for at in [at, at + blocks * BLOCK] {
            self.memory[at..at + size].fill(value);
            marks::note(self.pool.base + at, size);
        }
    }
}

/// The title makes a view of memory it has mapped twice, through the second mapping, right after another
/// texture was placed over the first one's: the picture is what the memory holds, not the covered copy's.
#[test]
fn a_view_through_a_second_mapping_does_not_take_a_covered_copy() {
    for hold in [0, 64 << 20] {
        let mut w = mapped_twice(1, 3, hold);
        w.place_at(0, 0, 512, 10, 0x22);
        submit(&mut w.t, &[]);
        assert_eq!(w.seen(0), 0x22);
        w.place_at(1, OVER, 64, 7, 0x77);
        w.fill_both(1, 0, layout(512, 10).size as usize, 0x44);
        w.place_at(2, BLOCK, 512, 10, 0x44);
        for i in 0..100 {
            submit(&mut w.t, &[]);
            assert_eq!(w.seen(2), 0x44, "hold {hold}, submission {i}");
        }
        w.check();
    }
}

/// The same with a view that had shared the copy before it was covered, placed again for the next picture.
#[test]
fn a_view_that_shares_a_covered_copy_follows_its_memory_when_placed_again() {
    for hold in [0, 64 << 20] {
        let mut w = mapped_twice(1, 3, hold);
        w.place_at(0, 0, 512, 10, 0x22);
        submit(&mut w.t, &[]);
        w.place_at(2, BLOCK, 512, 10, 0x22);
        submit(&mut w.t, &[]);
        assert_eq!((w.seen(0), w.seen(2), w.t.owner_of(w.keys[2])), (0x22, 0x22, w.keys[0]));
        w.place_at(1, OVER, 64, 7, 0x77);
        submit(&mut w.t, &[]);
        w.fill_both(1, 0, layout(512, 10).size as usize, 0x44);
        w.place_at(2, BLOCK, 512, 10, 0x44);
        for i in 0..100 {
            submit(&mut w.t, &[]);
            assert_eq!(w.seen(2), 0x44, "hold {hold}, submission {i}");
        }
        w.check();
    }
}

/// Shrunk textures that were covered and cannot be held, another view sharing their copy, stay as they are:
/// they do not take the turns of those the budget has room to make whole again.
#[test]
fn covered_ones_nobody_can_hold_take_no_turn_of_the_others() {
    const COVERED: usize = 12;
    let blocks = COVERED + 1;
    let mut w = mapped_twice(blocks, 3 * blocks, 64 << 20);
    w.t.set_texture_budget(1 << 30);
    for i in 0..blocks {
        w.place_at(i, i * BLOCK, 512, 10, 0x21 + i as u8);
    }
    for _ in 0..HEAP_READ_KEEP + 2 {
        submit(&mut w.t, &[]);
    }
    for i in 0..blocks {
        assert!(w.t.shrink(w.keys[i]) > 0);
    }
    submit(&mut w.t, &[]);
    assert!((0..blocks).all(|i| w.dropped(i) > 0));
    for i in 0..COVERED {
        w.memory.copy_within(i * BLOCK..(i + 1) * BLOCK, (blocks + i) * BLOCK);
        w.place_at(blocks + i, (blocks + i) * BLOCK, 512, 10, 0x21 + i as u8);
        w.place_at(2 * blocks + i, i * BLOCK + OVER, 64, 7, 0x77);
        assert_eq!(w.t.owner_of(w.keys[blocks + i]), w.keys[i]);
    }
    for _ in 0..4 * RECHECK {
        submit(&mut w.t, &[]);
    }
    assert_eq!((w.dropped(COVERED), w.seen(COVERED)), (0, 0x21 + COVERED as u8));
    w.check();
}

/// A walk with the budget too small for what is shown, memory warnings, wired memory past its ceiling now and
/// then and views through a second mapping, beside held textures and tables: no entry is ever empty, none
/// shows a picture that was not its own or in its memory, what work names is what its memory holds, and with
/// room again every texture that is not covered is whole though no work names it.
#[test]
fn a_walk_over_the_budget_with_warnings_and_a_second_mapping() {
    const BLOCKS: usize = 10;
    // By entry modulo 4: where in its block, its side, and through which mapping. The first and the last are
    // the same memory.
    const PLACES: [(usize, u32, usize); 4] = [(0, 512, 0), (BLOCK / 2, 512, 0), (OVER, 64, 0), (0, 512, 1)];
    const ROOM: usize = 3;
    const ALL: usize = 4 * BLOCKS;
    let (mut late_most, mut small, mut shrunk, mut shared) = (0, 0, 0, 0);
    for seed in 1..=8u64 {
        let blocks = ROOM * BLOCKS;
        let mut w = mapped_twice(blocks, ALL, 3 * LARGE);
        w.t.shrink_far_over = 25;
        w.t.retired_epoch = 1;
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut random = |n: usize| {
            state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            (state >> 33) as usize % n
        };
        let in_pool = |e: usize| e / 4 * ROOM * BLOCK + PLACES[e % 4].0;
        let at = |e: usize| in_pool(e) + PLACES[e % 4].2 * blocks * BLOCK;
        let mips = |e: usize| PLACES[e % 4].1.ilog2() + 1;
        let size = |e: usize| layout(PLACES[e % 4].1, mips(e)).size as usize;
        let mut values = vec![Vec::<u8>::new(); ALL];
        let (mut own, mut late, mut strange) = (vec![false; ALL], vec![0; ALL], vec![false; ALL]);
        let mut value = 0u8;
        for step in 0..2000u64 {
            let e = random(ALL);
            match random(12) {
                0..4 if e % 4 != 3 || random(6) == 0 => {
                    value = value % 250 + 1;
                    w.fill_both(blocks, in_pool(e), size(e), value);
                    w.place_at(e, at(e), PLACES[e % 4].1, mips(e), value);
                    if values[e].is_empty() && e % 4 % 3 == 0 {
                        // It may begin with the picture of the view that has the memory already.
                        values[e] = values[e / 4 * 4 + 3 - e % 4].clone();
                    }
                    for other in e / 4 * 4..e / 4 * 4 + 4 {
                        if in_pool(other) == in_pool(e) {
                            if other == e || !values[other].is_empty() {
                                values[other].push(value);
                                (own[other], late[other]) = (true, 0);
                            }
                        } else {
                            own[other] &= in_pool(other) >= in_pool(e) + size(e) || in_pool(e) >= in_pool(other) + size(other);
                        }
                    }
                }
                4 if random(20) == 0 => wire(&mut w.t, if random(2) == 0 { 7202 } else { 5000 }),
                5 if random(40) == 0 => {
                    w.t.release_under_pressure(baremetal_metal::pressure::Pressure { warnings: 1, gpu_failures: 0, refused_allocations: 0 });
                }
                6 if random(20) == 0 => w.t.set_texture_budget([4 * LARGE, 12 * LARGE, 1 << 30][random(3)]),
                7 if !values[e].is_empty() && random(4) == 0 => _ = w.t.copied_while_covered(w.keys[e]),
                _ => {}
            }
            let names: Vec<usize> = (0..random(3)).map(|_| random(ALL)).filter(|&e| own[e]).collect();
            let keys: Vec<usize> = names.iter().map(|&e| w.t.owner_of(w.keys[e])).collect();
            for &key in &keys {
                w.t.restore_shrunk(key);
                w.t.textures.get_mut(&key).unwrap().used = w.t.budget.serial;
            }
            submit(&mut w.t, &keys);
            w.check();
            small += w.t.kept.take_made_small();
            shrunk += usize::from(w.t.shrunk.len() > w.t.kept.cuts());
            shared += w.t.copies_of.len();
            for e in (0..ALL).filter(|&e| !values[e].is_empty()) {
                let (seen, had, key) = (w.seen(e), &values[e], w.keys[e]);
                strange[e] |= !own[e] && !w.t.is_covered(w.t.owner_of(key));
                let its_own = had[had.len().saturating_sub(6)..].contains(&seen);
                let empty = !w.heap.heap.borrow().contains_key(&e);
                assert!(its_own || strange[e] && !empty, "seed {seed}, step {step}, entry {e}: {seen}, given {had:?}, empty {empty}, strange {}", strange[e]);
                strange[e] &= !(own[e] && its_own);
                if names.contains(&e) {
                    late[e] = if seen == *had.last().unwrap() { 0 } else { late[e] + 1 };
                    late_most = late_most.max(late[e]);
                }
            }
        }
        wire(&mut w.t, 5000);
        w.t.set_texture_budget(1 << 30);
        (0..12 * RECHECK).for_each(|_| submit(&mut w.t, &[]));
        for e in (0..ALL).filter(|&e| own[e]) {
            let owner = w.t.owner_of(w.keys[e]);
            if !w.t.is_covered(owner) {
                assert_eq!((w.seen(e), w.t.textures[&owner].dropped), (*values[e].last().unwrap(), 0), "seed {seed}, entry {e} at the end");
            }
        }
        w.check();
        assert_eq!(w.t.kept.take_tables_cleared(), 0);
    }
    assert!(late_most <= 1, "work saw what was there before for {late_most} submissions");
    assert!(small > 20 && shrunk > 500 && shared > 500, "{small} made small, {shrunk} submissions with shrunk ones, {shared} shared");
}
