//! Written by the reviewer of `marks.rs` and `incoming.rs`: what a play session does that the first
//! tests did not ask for.

use super::super::incoming::tests::{KEY, Scene};
use crate::native::host::mirror_tests::Step;
use super::tests::*;
use super::*;

/// A texture array of which the title has mapped one slice only: what it writes there still
/// arrives, as it does without the switch once the change is found.
#[test]
fn a_change_reaches_a_texture_whose_memory_is_not_all_mapped() {
    for on in [false, true] {
        let mut s = Tables::new(on);
        let (key, slice) = s.place_array(0, 0x20000, 2);
        s.submit(&[key]);
        assert_eq!(s.texel(0), 0x11);
        s.rest();
        s.unmap(0x20000 + slice, slice);
        s.submit(&[key]);
        s.memory[0x20000..0x20000 + slice].fill(0x22);
        note(s.address(0x20000), slice);
        // The scanner finds it as well, on or off.
        watch(|w| w.dirty.insert(key));
        for _ in 0..4 {
            s.submit(&[key]);
        }
        assert_eq!(s.texel(0), if on { 0x11 } else { 0x22 }, "a hole is not uploaded over a whole picture");
        s.map(0x20000 + slice, slice);
        s.memory[0x20000..0x20000 + 2 * slice].fill(0x33);
        note(s.address(0x20000), 2 * slice);
        for _ in 0..4 {
            s.submit(&[key]);
        }
        assert!(!on || s.texel(0) == 0x33);
    }
}

/// The same for one that was never whole: it was first read with a hole in it.
#[test]
fn a_change_reaches_a_texture_that_was_never_all_mapped() {
    for on in [false, true] {
        let mut s = Tables::new(on);
        let slice = s.array_slice();
        s.unmap(0x20000 + slice, slice);
        let (key, _) = s.place_array(0, 0x20000, 2);
        s.submit(&[key]);
        assert_eq!(s.texel(0), 0x11);
        s.rest();
        s.memory[0x20000..0x20000 + slice].fill(0x22);
        note(s.address(0x20000), slice);
        watch(|w| w.dirty.insert(key));
        for _ in 0..4 {
            s.submit(&[key]);
        }
        assert_eq!(s.texel(0), 0x22, "on: {on}");
    }
}

/// The block of a small texture no entry shows any more is used for something else, written every
/// submission. Nothing is read or uploaded for that.
#[test]
fn a_small_texture_nobody_shows_costs_nothing() {
    let mut s = Tables::new(true);
    s.place(0, 0x3000);
    s.submit(&[]);
    s.rest();
    // Its entry shows another texture from now on.
    s.place(0, 0x5000);
    s.submit(&[]);
    s.rest();
    let read = DONE[6].load(Relaxed);
    for i in 0..100u8 {
        s.fill(0x3000, i);
        note(s.address(0x3000), 256);
        s.submit(&[]);
    }
    assert_eq!(DONE[6].load(Relaxed) - read, 0);
    // Shown and named again: what memory holds now.
    let key = s.keys[0];
    s.submit(&[key]);
    let size = s.t.textures[&key].sync_size();
    let now = &s.memory[0x3000..0x3000 + size];
    assert_eq!(s.t.textures[&key].last, Some(crate::native::content_hash::hash(now)));
}

/// A large texture is read in by many small storage reads, a submission between each two.
#[test]
fn a_large_texture_that_streams_in_is_not_read_whole_every_time() {
    let mut s = large(true);
    rest(&mut s);
    let at = s.memory.as_ptr() as usize;
    let (count, bytes) = (DONE[6].load(Relaxed), DONE[7].load(Relaxed));
    const CHUNK: usize = 16 << 10;
    let chunks = s.info.size / CHUNK;
    for i in 0..chunks {
        let from = i * CHUNK;
        s.memory[from..from + CHUNK].fill(0x44);
        note(at + from, CHUNK);
        submit(&mut s.t, &[KEY]);
    }
    let (count, bytes) = (DONE[6].load(Relaxed) - count, DONE[7].load(Relaxed) - bytes);
    eprintln!("{chunks} chunks of a texture of {} KiB: read {count} times, {} KiB", s.info.size >> 10, bytes >> 10);
    for _ in 0..10 {
        submit(&mut s.t, &[KEY]);
    }
    assert_eq!((s.texel(s.floor()), s.texel(10)), (0x44, 0x44), "all of it in the end");
    assert!(count as usize * 3 <= chunks, "read {count} times for {chunks} writes");
}

/// The title writes a texture again after the sync read it and before the new copy is shown.
#[test]
fn a_write_while_the_new_copy_is_made_is_not_lost() {
    let mut s = Tables::new(true);
    let key = s.place(0, 0x3000);
    s.submit(&[key]);
    s.rest();
    s.fill(0x3000, 0x22);
    note(s.address(0x3000), 256);
    let jobs = s.t.dirty_jobs();
    let prepared = prepare(&jobs);
    s.fill(0x3000, 0x33);
    note(s.address(0x3000), 256);
    s.t.sync_apply(prepared);
    assert_eq!(s.texel(0), 0x22);
    s.submit(&[key]);
    assert_eq!(s.texel(0), 0x33);

    // And released and placed again meanwhile: the read for the old one shows nowhere.
    s.rest();
    s.fill(0x3000, 0x44);
    note(s.address(0x3000), 256);
    let prepared = prepare(&s.t.dirty_jobs());
    s.t.host.release_resource(key);
    s.t.texture_released(key);
    s.fill(0x3000, 0x55);
    s.place(0, 0x3000);
    s.t.sync_apply(prepared);
    s.submit(&[key]);
    assert_eq!(s.texel(0), 0x55);
    assert!(!s.t.incoming.is_wished(key));
}

/// Other threads write while textures come, go and are synced: no write is missed.
#[test]
fn writes_from_other_threads_all_arrive() {
    let mut s = Tables::new(true);
    let keys: Vec<usize> = (0..ENTRIES).map(|i| s.place(i, 0x4000 * (i + 1))).collect();
    s.submit(&keys);
    let base = s.address(0);
    for round in 0..200u32 {
        let value = (round % 250) as u8 + 2;
        std::thread::scope(|scope| {
            for i in 0..ENTRIES {
                scope.spawn(move || {
                    for _ in 0..20 {
                        // SAFETY: the test's own memory; whoever reads it meanwhile hashes bytes.
                        unsafe { std::ptr::write_bytes((base + 0x4000 * (i + 1)) as *mut u8, value, 256) };
                        note(base + 0x4000 * (i + 1), 256);
                    }
                });
            }
            for _ in 0..3 {
                s.t.marks.index.clear_blocks();
                submit(&mut s.t, &keys);
            }
        });
        submit(&mut s.t, &keys);
        for i in 0..ENTRIES {
            assert_eq!(s.texel(i), value, "round {round}");
        }
    }
}

/// Views, stores, heard writes, mappings, releases and submissions in any order: once things are
/// quiet and the textures are named, each entry shows what its memory holds, and nothing is left.
#[test]
fn whatever_the_title_does_the_entries_end_up_right() {
    for seed in 1..60u64 {
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut random = move |n: usize| {
            state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            (state >> 33) as usize % n
        };
        let mut s = Tables::new(true);
        s.t.incoming.fill_first = seed % 2 == 0;
        const AT: [usize; ENTRIES] = [0x10000, 0x20000, 0x30000, 0x40000];
        for (i, at) in AT.into_iter().enumerate() {
            s.place(i, at);
        }
        let mut mapped = [true; ENTRIES];
        for _ in 0..300 {
            let i = random(ENTRIES);
            match random(10) {
                0 | 1 => _ = s.place(i, AT[i]),
                2 | 3 if mapped[i] => {
                    let value = random(4) as u8 * 0x11;
                    s.fill(AT[i], value);
                    note(s.address(AT[i]), 256);
                }
                4 if mapped[i] => {
                    s.fill(AT[i], random(250) as u8 + 1);
                    s.place(i, AT[i]);
                }
                5 if mapped[i] => {
                    s.unmap(AT[i], 0x10000);
                    s.memory[AT[i]..AT[i] + 0x10000].fill(0);
                    mapped[i] = false;
                }
                6 if !mapped[i] => {
                    s.map(AT[i], 0x10000);
                    s.fill(AT[i], random(250) as u8 + 1);
                    mapped[i] = true;
                }
                7 => {
                    let key = s.keys[i];
                    s.t.host.release_resource(key);
                    s.t.texture_released(key);
                    s.place(i, AT[i]);
                }
                _ => {
                    let named: Vec<usize> = (0..ENTRIES).filter(|_| random(2) == 0).map(|i| s.keys[i]).collect();
                    s.submit(&named);
                }
            }
        }
        for i in 0..ENTRIES {
            if !mapped[i] {
                s.map(AT[i], 0x10000);
            }
            s.fill(AT[i], 0x80 + i as u8);
            note(s.address(AT[i]), 256);
        }
        let named: Vec<usize> = s.keys[..ENTRIES].to_vec();
        for _ in 0..3 {
            s.submit(&named);
        }
        for i in 0..ENTRIES {
            assert_eq!(s.texel(i), 0x80 + i as u8, "seed {seed}, entry {i}");
        }
        s.rest();
        assert!(s.t.marks.suspects.is_empty() && s.t.marks.windows.is_empty() && s.t.marks.looks.is_empty(), "seed {seed}");
        assert!(s.t.marks.later.iter().all(VecDeque::is_empty) && s.t.marks.plain.is_empty());
        assert!(!named.iter().any(|&k| s.t.incoming.is_wished(k)));
        assert_eq!(s.t.marks.index.keys().count(), s.t.textures.len(), "seed {seed}: the index holds what has a copy");
    }
}

/// The worst syncs a burst can make: `cargo test --release ... marks_worst -- --ignored --nocapture`.
#[test]
#[ignore = "a release measurement"]
fn marks_worst() {
    const TABLES: usize = 2000;
    let time = |what: &str, s: &mut Tables, before: &mut dyn FnMut(&mut Tables), named: &[usize]| {
        let mut spent = Vec::new();
        for _ in 0..40 {
            before(s);
            let started = std::time::Instant::now();
            submit(&mut s.t, named);
            spent.push(started.elapsed().as_secs_f64() * 1e6);
        }
        spent.sort_by(f64::total_cmp);
        eprintln!("{what}: median {:.0} us, worst {:.0} us", spent[20], spent[39]);
    };
    for on in [false, true] {
        let mut s = Tables::new(on);
        let keys: Vec<usize> = (0..TABLES).map(|i| s.place(0, 0x10000 + 0x100 * i)).collect();
        s.submit(&keys);
        s.rest();
        s.rest();
        eprintln!("on {on}");
        time("  nothing", &mut s, &mut |_| {}, &[]);
        time("  500 named", &mut s, &mut |_| {}, &keys[..500]);
        // 16,384 writes that touch no texture, in the blocks of textures.
        let gap = 0x10000 + 0x100 * TABLES;
        time("  16,000 scattered writes near textures", &mut s, &mut |s| {
            for i in 0..16_000 {
                note(s.address(gap) + 16 * i, 4);
            }
        }, &[]);
        time("  1,000 scattered writes near textures", &mut s, &mut |s| {
            for i in 0..1000 {
                note(s.address(gap) + 16 * i, 4);
            }
        }, &[]);
        time("  every table placed", &mut s, &mut |s| {
            for &k in &keys {
                s.t.mark_placed(k);
            }
        }, &[]);
        for _ in 0..80 { s.submit(&[]); }
        time("  16,000 scattered writes over tables", &mut s, &mut |s| {
            for i in 0..16_000 {
                note(s.address(0x10000) + 32 * i, 4);
            }
        }, &[]);
        for _ in 0..80 { s.submit(&[]); }
        time("  notes lost", &mut s, &mut |_| if on { NOTES.lock().unwrap().lost = true }, &[]);
        for _ in 0..200 { s.submit(&[]); }
        time("  notes lost, 500 named", &mut s, &mut |_| if on { NOTES.lock().unwrap().lost = true }, &keys[..500]);
    }
    // The look-up alone, for textures of every size a world has over 4 GiB.
    let mut seed = 5u64;
    let mut random = |n: usize| {
        seed = seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
        (seed >> 33) as usize % n
    };
    let mut index = Index::default();
    let at: Vec<(usize, usize)> = (0..2500).map(|_| ((9 << 40) + (random(1 << 20) << 12), 256usize << random(17))).collect();
    for (key, &(at, size)) in at.iter().enumerate() {
        index.add(key, at, size);
    }
    for n in [100, 1000, 4000, 16_000] {
        let mut ranges: Vec<(usize, usize)> = (0..n).map(|_| { let t = at[random(at.len())]; let a = t.0 + random(t.1); (a, a + 64) }).collect();
        let started = std::time::Instant::now();
        ranges.sort_unstable();
        ranges.dedup_by(|next, last| next.0 <= last.1);
        let mut found = Vec::new();
        index.over_all(&ranges, &mut found);
        eprintln!("{n} ranges, {} classes: {:.0} us, {} found", index.classes.iter().filter(|c| !c.is_empty()).count(), started.elapsed().as_secs_f64() * 1e6, found.len());
    }
}

/// With `BAREMETAL_TEXTURE_TOPS_WHEN_NAMED=1` a texture no work has named waits for its finest
/// levels. A write into the levels it has does not bring them.
#[test]
fn a_heard_write_does_not_bring_levels_that_wait_to_be_named() {
    if !tops::on() {
        return;
    }
    let _kept = retained::force(true);
    let floor = large(true).floor();
    let coarse = incoming::kept_end(&large(true).info.layout, floor + 1);
    take_notes();
    let mut s = Scene::with(Some(coarse), |t| {
        t.marks = Marks::new(true);
        t.incoming.fill_first = true;
    });
    let _kept = retained::force(true);
    s.t.textures.get_mut(&KEY).unwrap().last_named_epoch = 0;
    s.map(coarse, s.info.size);
    s.memory.fill(0x44);
    note(s.memory.as_ptr() as usize, 256);
    for _ in 0..4 {
        submit(&mut s.t, &[]);
    }
    assert_eq!((s.dropped(), s.texel(floor + 1)), (floor + 1, 0x44));
    s.t.textures.get_mut(&KEY).unwrap().last_named_epoch = 1;
    for _ in 0..4 {
        submit(&mut s.t, &[KEY]);
        s.map(coarse, s.info.size);
    }
    assert_eq!((s.dropped(), s.texel(floor)), (floor, 0x44));
}

/// A texture with levels is shrunk, restored, written, mapped, unmapped, placed and named in any
/// order, with things happening while its levels are read. No entry ever shows a texture nothing was
/// uploaded into, a level is never black, and in the end all of it is there. The second half has work
/// in flight all the time and entries that wait for it (`swap.rs`): what they show is resident first.
#[test]
fn whatever_happens_to_a_texture_with_levels_it_ends_up_whole() {
    for seed in 1..240u64 {
        let (waits, ahead) = (seed >= 120, seed % 3 != 0);
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut random = move |n: usize| {
            state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            (state >> 33) as usize % n
        };
        take_notes();
        let mut s = Scene::with(None, |t| {
            t.marks = Marks::new(true);
            t.incoming.fill_first = true;
            t.incoming.swap.on = waits;
            t.host.backend.ahead.set(ahead);
        });
        let _kept = retained::force(seed % 2 == 0);
        let since = s.step();
        let at = s.memory.as_ptr() as usize;
        let size = s.info.size;
        let ends: Vec<usize> = (1..5).map(|skip| incoming::kept_end(&s.info.layout, skip)).collect();
        let mut value = 0x33u8;
        let mut from = size;
        let event = |s: &mut Scene, value: &mut u8, from: &mut usize, r: usize, which: usize| match r {
            0 => _ = s.t.shrink(KEY),
            1 => s.t.restore_shrunk(KEY),
            2 | 3 => {
                *value = value.wrapping_mul(5).wrapping_add(0x11).max(1);
                let v = *value;
                s.memory[..*from].fill(v);
                note(at, *from);
            }
            4 if *from == size => {
                *from = ends[which];
                let f = *from;
                s.unmap(f, size);
            }
            5 if *from < size => {
                let f = *from;
                s.map(f, size);
                let v = *value;
                s.memory[f..size].fill(v);
                note(at + f, size - f);
                *from = size;
            }
            6 => s.t.mark_placed(KEY),
            7 => s.t.host.backend.refuse_textures.set(which == 0),
            8 => _ = watch(|w| w.dirty.insert(KEY)),
            _ => {}
        };
        for step in 0..200 {
            if waits {
                let done = s.t.host.backend.work.get().map_or(0, |w| w.1);
                s.t.host.backend.work.set(Some((step + 10, done.max(step + 9 - random(6) as u64))));
            }
            let (r, which) = (random(14), random(4));
            event(&mut s, &mut value, &mut from, r, which);
            if random(4) == 0 {
                let prepared = prepare(&s.t.dirty_jobs());
                let (r, which) = (random(9), random(4));
                event(&mut s, &mut value, &mut from, r, which);
                s.t.sync_apply(prepared);
            } else if random(2) == 0 {
                submit(&mut s.t, if random(2) == 0 { &[KEY] } else { &[] });
            }
            assert_ne!(s.texel(s.dropped()), 0, "seed {seed}, step {step}: its finest level is black");
            assert_ne!(s.texel(10), 0, "seed {seed}, step {step}: its coarsest level is black");
        }
        s.t.host.backend.refuse_textures.set(false);
        if from < size {
            s.map(from, size);
        }
        s.memory.fill(0x77);
        note(at, size);
        for mark in 0..700 {
            if waits {
                // The GPU never rests, unless that is what the entries wait for.
                s.t.host.backend.work.set(ahead.then_some((mark + 300, mark + 297)));
            }
            s.t.restore_shrunk(KEY);
            submit(&mut s.t, &[KEY]);
        }
        assert_eq!(s.seen_empty(since).0, [], "seed {seed}: shown before it was filled");
        if waits && ahead {
            let steps = s.t.host.backend.steps.borrow();
            for (i, step) in steps.iter().enumerate().skip(since) {
                if let Step::Entry(t) = step {
                    assert!(steps[..i].contains(&Step::Resident(*t)), "seed {seed}: shown before it was resident");
                }
            }
            assert_eq!(s.t.incoming.swap.held(), (0, 0), "seed {seed}");
        }
        let m = &s.t.marks;
        let state = (s.t.shrunk.contains(&KEY), s.t.trimmed.contains(&KEY), s.t.incoming.why(KEY), m.suspects.get(&KEY), m.plain.len());
        assert_eq!(s.dropped(), s.floor(), "seed {seed}: shrunk, trimmed, wish, suspect, plain {state:?}");
        assert!((s.floor()..11).all(|mip| s.texel(mip) == 0x77), "seed {seed}");
        assert!(!s.t.shrunk.contains(&KEY) && !s.t.trimmed.contains(&KEY) && !s.t.incoming.is_wished(KEY), "seed {seed}");
        assert!(s.t.marks.suspects.is_empty() && s.t.marks.plain.is_empty(), "seed {seed}");
        assert_eq!(s.t.budget.live, s.t.textures[&KEY].host_bytes, "seed {seed}");
    }
}

/// The title draws into a texture with its own stores, which nobody hears: once the scanner has
/// found that it changes, it is probed at every submission for a while, and follows.
#[test]
fn a_texture_the_title_goes_on_drawing_into_is_followed() {
    for on in [false, true] {
        let mut s = Tables::new(on);
        let (key, _) = s.place_array(0, 0x20000, 2);
        s.submit(&[key]);
        s.rest();
        let size = s.t.textures[&key].info.size;
        s.memory[0x20000..0x20000 + size].fill(0x20);
        watch(|w| w.dirty.insert(key));
        s.submit(&[key]);
        assert_eq!(s.texel(0), 0x20);
        for value in 0x21..0x60u8 {
            s.memory[0x20000..0x20000 + size].fill(value);
            s.submit(&[key]);
            assert_eq!(s.texel(0), value, "on: {on}");
        }
    }
}

/// Many large textures get new contents at once: only so many live beside the old ones, the rest
/// are written into those they have.
#[test]
fn new_copies_beside_old_ones_are_bounded() {
    let mut s = Tables::new(true);
    s.t.incoming.swap.on = false;
    let keys: Vec<usize> = (0..ENTRIES).map(|i| s.place_array(i, 0x20000 * (i + 1), 2).0).collect();
    s.submit(&keys);
    s.rest();
    let size = s.t.textures[&keys[0]].host_bytes as usize;
    assert!(size > SMALL);
    s.t.marks.beside_most = 2 * size;
    let last: Vec<usize> = (0..ENTRIES).map(|i| s.shown(i)).collect();
    s.memory.fill(0x22);
    note(s.address(0), s.memory.len());
    s.submit(&keys);
    assert!((0..ENTRIES).all(|i| s.texel(i) == 0x22), "all of them have it");
    assert_eq!((0..ENTRIES).filter(|&i| s.shown(i) != last[i]).count(), 2);
    s.rest();
    s.memory.fill(0x33);
    note(s.address(0), s.memory.len());
    let last: Vec<usize> = (0..ENTRIES).map(|i| s.shown(i)).collect();
    s.submit(&keys);
    assert_eq!((0..ENTRIES).filter(|&i| s.shown(i) != last[i]).count(), 2, "and again later");
}

/// The block of a texture that was written in place lately goes to another of the same
/// description, of which only the coarse levels are there yet. Those are shown, not the last
/// picture for as long as the finest level is missing. (Filled with stores nobody hears, a texture
/// that is not probed waits for the scanner.)
#[test]
fn a_reused_block_with_fewer_levels_mapped_shows_the_new_texture() {
    for (hot, heard) in [(false, true), (true, true), (true, false)] {
        let mut s = large(true);
        rest(&mut s);
        let serial = s.t.sync_serial;
        if hot {
            let t = s.t.textures.get_mut(&KEY).unwrap();
            (t.hot_until, t.uploads) = (serial + 600, 2);
            s.t.hot_keys.push(KEY);
        }
        let coarse = incoming::kept_end(&s.info.layout, s.floor() + 1);
        let size = s.info.size;
        s.unmap(0, size);
        s.map(0, coarse);
        submit(&mut s.t, &[KEY]);
        assert_eq!(s.texel(s.dropped()), 0x33, "not the zeros of the pages just mapped");
        s.memory[..coarse].fill(0x55);
        if heard {
            note(s.memory.as_ptr() as usize, coarse);
        }
        for _ in 0..4 {
            submit(&mut s.t, &[KEY]);
        }
        let read = DONE[6].load(Relaxed);
        for _ in 0..40 {
            submit(&mut s.t, &[KEY]);
        }
        assert!(DONE[6].load(Relaxed) - read <= 2, "and is not read for ever");
        assert_eq!((s.dropped(), s.texel(s.floor() + 1)), (s.floor() + 1, 0x55), "hot: {hot}, heard: {heard}");
    }
}

/// `a_large_texture_that_streams_in_is_not_read_whole_every_time` with work in flight, the GPU so many
/// submissions behind: its finer levels go into the copy that is shown (`swap.rs`), and from the
/// second one on it counts as written all the time. It was read whole at every submission then.
#[test]
fn a_large_texture_that_streams_in_under_running_work_is_not_read_every_time() {
    for back in [false, true] {
        for (behind, on) in [(2u64, false), (1, true), (3, true), (18, true)] {
            let mut s = large(true);
            s.t.incoming.fill_first = true;
            s.t.incoming.swap.on = on;
            s.t.host.backend.ahead.set(true);
            rest(&mut s);
            let at = s.memory.as_ptr() as usize;
            let count = DONE[6].load(Relaxed);
            const CHUNK: usize = 16 << 10;
            let chunks = s.info.size / CHUNK;
            let mut mark = 100u64;
            let mut step = |s: &mut Scene| {
                s.t.host.backend.work.set(Some((mark, mark - behind)));
                mark += 1;
                submit(&mut s.t, &[KEY]);
            };
            for i in 0..chunks {
                let from = if back { chunks - 1 - i } else { i } * CHUNK;
                s.memory[from..from + CHUNK].fill(0x44);
                note(at + from, CHUNK);
                step(&mut s);
            }
            let count = DONE[6].load(Relaxed) - count;
            assert!(count * 3 <= chunks as u64, "last first {back}, GPU {behind} behind, on {on}: read {count} times for {chunks} writes");
            for _ in 0..LARGE_EVERY {
                step(&mut s);
            }
            assert_eq!((s.dropped(), s.texel(s.floor()), s.texel(10)), (s.floor(), 0x44, 0x44), "whole soon after the last");
        }
    }
}

/// A picture whose memory the title took a part of away, and which may not lack levels: nothing new can be made of
/// what is left. Work goes on naming it. The phone read some twenty of these again in every frame (23 December 2026).
#[test]
fn a_picture_that_lost_pages_is_not_read_again_for_every_submission() {
    let mut s = large(true);
    rest(&mut s);
    s.t.full.insert(KEY);
    let coarse = incoming::kept_end(&s.info.layout, s.floor() + 1);
    s.unmap(coarse, s.info.size);
    s.memory[..coarse].fill(0x44);
    note(s.memory.as_ptr() as usize, coarse);
    let read = DONE[6].load(Relaxed);
    for _ in 0..200 {
        submit(&mut s.t, &[KEY]);
    }
    let read = DONE[6].load(Relaxed) - read;
    assert_eq!(s.texel(s.floor()), 0x33, "the picture stays");
    assert!(read <= 6, "read {read} times in 200 submissions that name it");
    // Its pages come back with something else in them: shown at once, however long the wait was.
    s.map(coarse, s.info.size);
    s.memory.fill(0x55);
    for _ in 0..3 {
        submit(&mut s.t, &[KEY]);
    }
    assert_eq!(s.texel(s.floor()), 0x55);
}

/// With the wait off a refused read is tried again whenever the texture is named, as before.
#[test]
fn without_the_wait_a_refused_texture_is_read_as_often_as_it_is_named() {
    let mut s = large(true);
    s.t.marks.refused_longest = 0;
    rest(&mut s);
    s.t.full.insert(KEY);
    let coarse = incoming::kept_end(&s.info.layout, s.floor() + 1);
    s.unmap(coarse, s.info.size);
    s.memory[..coarse].fill(0x44);
    note(s.memory.as_ptr() as usize, coarse);
    let read = DONE[6].load(Relaxed);
    for _ in 0..200 {
        submit(&mut s.t, &[KEY]);
    }
    assert!(DONE[6].load(Relaxed) - read >= 90);
}

/// The system refuses memory for the new texture for a while. Once it does not, the new picture shows as soon as
/// without the wait: nobody says when there is room again. Before, up to 416 submissions later.
#[test]
fn a_picture_shows_at_once_when_there_is_room_again() {
    let late = |wait: u64, refused: usize| {
        let mut s = large(true);
        s.t.marks.refused_longest = wait;
        rest(&mut s);
        let coarse = incoming::kept_end(&s.info.layout, s.floor() + 1);
        s.unmap(coarse, s.info.size);
        s.memory[..coarse].fill(0x44);
        note(s.memory.as_ptr() as usize, coarse);
        s.t.host.backend.refuse_textures.set(true);
        (0..refused).for_each(|_| submit(&mut s.t, &[KEY]));
        assert_eq!(s.texel(s.dropped()), 0x33, "no room: the picture stays");
        s.t.host.backend.refuse_textures.set(false);
        (0..1000).take_while(|_| { submit(&mut s.t, &[KEY]); s.texel(s.dropped()) != 0x44 }).count()
    };
    for refused in [2, 20, 60, 200, 600, 2000] {
        let (before, now) = (late(0, refused), late(REFUSED_LONGEST, refused));
        assert!(now <= before + 1, "room again after {refused} submissions: {now} submissions late, {before} without the wait");
    }
}

/// A texture whose memory went twice, with its new picture shown in between: the second time it starts anew, not with
/// the wait the first time ended with.
#[test]
fn a_read_that_arrives_ends_the_wait_for_good() {
    let mut s = large(true);
    rest(&mut s);
    s.t.full.insert(KEY);
    let coarse = incoming::kept_end(&s.info.layout, s.floor() + 1);
    let at = s.memory.as_ptr() as usize;
    s.unmap(coarse, s.info.size);
    s.memory[..coarse].fill(0x44);
    note(at, coarse);
    (0..200).for_each(|_| submit(&mut s.t, &[KEY]));
    assert!(s.t.marks.refusals.contains_key(&KEY));
    // It may lack levels now, and the rest of its memory was written.
    s.t.full.remove(&KEY);
    note(at, coarse);
    (0..3).for_each(|_| submit(&mut s.t, &[KEY]));
    assert_eq!(s.texel(s.dropped()), 0x44);
    assert!(s.t.marks.refusals.is_empty(), "the picture arrived");
}

/// Random lives of a texture whose pages come and go, on a host that now and then has no room: with the wait it shows
/// what its memory holds no later than without, but for a few submissions, and a submission that names it with room
/// there sees it wrong no longer than a large one that changes all the time is left alone.
///
/// The scanner thread finds what it finds by the clock, in one life and not in the other: it is kept away from the
/// texture, or the lives differ by its luck (half of the runs did with `BAREMETAL_TEXTURE_FILL_FIRST=1`). With it at
/// work, as on the phone, the second holds all the same.
#[test]
fn the_wait_shows_nothing_later_in_random_lives() {
    // For each step whether the picture is what the mapped memory holds, and the longest it was not.
    let life = |seed: u64, wait: u64, scanned: bool| -> (Vec<bool>, u64) {
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut random = move |n: u64| {
            state = state.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            (state >> 33) % n
        };
        take_notes();
        let mut s = large(true);
        s.t.marks.refused_longest = wait;
        rest(&mut s);
        let (at, size) = (s.memory.as_ptr() as usize, s.info.size);
        let coarse = incoming::kept_end(&s.info.layout, s.floor() + 1);
        let (mut value, mut whole, mut refused) = (0x33u8, true, false);
        let mut right = Vec::new();
        let (mut wrong, mut longest) = (0, 0);
        for _ in 0..400 {
            match random(24) {
                0 | 1 => {
                    value = value.wrapping_mul(5).wrapping_add(0x11).max(1);
                    let held = if whole { size } else { coarse };
                    s.memory[..held].fill(value);
                    note(at, held);
                    wrong = 0;
                }
                2 if whole => {
                    s.unmap(coarse, size);
                    whole = false;
                }
                3 if !whole => {
                    s.map(coarse, size);
                    s.memory[coarse..size].fill(value);
                    note(at + coarse, size - coarse);
                    whole = true;
                }
                4 => refused = true,
                5 | 6 => refused = false,
                _ => {}
            }
            s.t.host.backend.refuse_textures.set(refused);
            let named = random(4) != 0;
            submit(&mut s.t, if named { &[KEY] } else { &[] });
            if !scanned {
                watch(|w| {
                    w.entries.remove(&KEY);
                    w.seen.remove(&KEY);
                });
            }
            let is_right = s.texel(s.dropped()) == value;
            right.push(is_right);
            wrong = if is_right || refused { 0 } else { wrong + u64::from(named) };
            longest = longest.max(wrong);
        }
        (right, longest)
    };
    for seed in 1..=30 {
        let ((before, _), (now, wrong)) = (life(seed, 0, false), life(seed, REFUSED_LONGEST, false));
        let late: Vec<bool> = before.iter().zip(&now).map(|(b, n)| *b && !*n).collect();
        let longest = late.split(|l| !l).map(<[bool]>::len).max().unwrap();
        assert!(longest <= 2, "seed {seed}: {longest} steps later than without the wait");
        for wrong in [wrong, life(seed, REFUSED_LONGEST, true).1] {
            assert!(wrong < LARGE_EVERY, "seed {seed}: named, with room and wrong for {wrong} submissions");
        }
    }
}
