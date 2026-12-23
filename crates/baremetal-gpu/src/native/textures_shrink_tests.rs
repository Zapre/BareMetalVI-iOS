//! The texture budget shrinks textures heap entries show to their mip tails (`textures/shrink.rs`).

use super::*;
use crate::native::host::mirror_tests::Recording;
use baremetal_formats::texture::{Desc, Swizzle};

// On the iPhone profile this fixture starts at 512. A budget eviction
// still reduces it to 256 and a restoration returns to the starting size.
fn initial_1024() -> usize {
    usize::from(drop_top_mip_levels() != 0)
}

fn rgba_bytes_1024(skip: usize) -> u64 {
    (skip..=10).map(|mip| 4 * (1024u64 >> mip).pow(2)).sum()
}

fn check_1024(t: &Title<Recording>, skip: usize) {
    assert_eq!(t.textures[&1].dropped, skip);
    assert_eq!(t.host.dropped_count(1), skip);
    assert_eq!(t.textures[&1].host_bytes, rgba_bytes_1024(skip));
}


/// A Title with texture 1 of `side` texels a side and `mips` levels (RGBA8, in a vector of its own,
/// outside any pool), made, shown by entry 0 of a heap, the GPU work that named it retired.
fn shown_texture(side: u32, mips: u32) -> (Title<Recording>, Vec<u8>) {
    let layout = Layout::new(&Desc {
        dimension: Dimension::Tex2d,
        width: side,
        height: side,
        depth: 1,
        mips,
        element_bytes: 4,
        block: 1,
        samples: 1,
        swizzle: Swizzle::LINEAR,
    })
    .unwrap();
    let mem = vec![0x5au8; layout.size as usize];
    let mut t = Title::new(Recording::default(), Arc::new(PoolTable::default()));
    t.texture_created(
        1,
        TextureInfo {
            dimension: Dimension::Tex2d,
            format: 28,
            width: side,
            height: side,
            depth_or_layers: 1,
            flags: 0,
            layout,
            memory: mem.as_ptr(),
            size: mem.len(),
        },
    );
    assert!(t.realize(1));
    let heap = t.host.heap(baremetal_backend::resources::HeapKind::Resource, 0x1000, 4).unwrap();
    heap.shows(0, Some(1));
    assert!(t.host.texture_in_use(1));
    t.retired_epoch = 5;
    t.textures.get_mut(&1).unwrap().last_named_epoch = 4;
    (t, mem)
}

/// Over the budget, a texture a heap entry shows that no draw or table named lately is made again
/// as its mip tail (256 texels a side at most): the entry still shows a texture, and the budget
/// counts the smaller copy. Given up whole, its entry would show nothing to a shader that reads it
/// through an index the host's scan does not see (build 2314: black surfaces).
#[test]
fn over_budget_a_shown_texture_becomes_its_mip_tail_not_a_cleared_entry() {
    let (mut t, _mem) = shown_texture(1024, 11);
    let whole = t.textures[&1].host_bytes;
    check_1024(&t, initial_1024());
    t.set_texture_budget(1);
    t.budget.serial = 200;
    t.budget.next_check = 0;
    t.keep_to_budget();
    assert!(t.textures.contains_key(&1), "kept");
    assert!(!t.host.is_evicted(1), "not given up");
    assert!(t.shrunk.contains(&1));
    assert_eq!(t.textures[&1].dropped, 2, "1024 texels a side down to 256");
    check_1024(&t, 2);
    assert_eq!(t.budget.live, t.textures[&1].host_bytes, "the budget counts the tail");
    let registered = t.host.texture_at(1).expect("still a texture for its views");
    assert!(std::rc::Rc::ptr_eq(&registered, &t.textures[&1].texture), "the tail is what views of it get");
    assert!(t.unloaded.contains(&1), "filled from title memory at the next sync");
    assert!(!t.trimmed.contains(&1), "not grown back when pages are mapped");

    // Named by a submission's tables: whole again, filled again before the submission runs.
    t.unloaded.clear();
    let named: FastSet<usize> = [1].into_iter().collect();
    t.realize_names(&named);
    assert!(!t.shrunk.contains(&1));
    check_1024(&t, initial_1024());
    assert_eq!(t.textures[&1].host_bytes, whole);
    assert!(t.unloaded.contains(&1));
}

/// The last resort (`BAREMETAL_COLD_HEAP_EVICT=1`) clears no entry: an idle shown texture that is
/// its tail already is made again as its last levels (4 texels a side), its entry still showing it;
/// one of a single level, which has nothing to leave off, stays whole. A texture a draw the scan saw
/// read lately is neither shrunk nor touched by the last resort.
#[test]
fn the_last_resort_shrinks_a_shown_texture_to_its_last_levels_and_never_clears_its_entry() {
    let (mut t, _mem) = shown_texture(64, 1);
    t.cold_heap_evict = true;
    t.set_texture_budget(1);
    t.budget.serial = 400;
    t.budget.next_check = 0;
    t.keep_to_budget();
    assert!(t.textures.contains_key(&1), "one level: nothing to leave off, kept whole");
    assert!(!t.host.is_evicted(1), "never given up");
    assert!(!t.shrunk.contains(&1));

    // 256 texels a side is its tail already: only the last resort leaves levels off.
    let (mut t, _mem) = shown_texture(256, 9);
    let whole = t.textures[&1].host_bytes;
    t.set_texture_budget(1);
    t.budget.serial = 200;
    t.budget.next_check = 0;
    t.keep_to_budget();
    assert_eq!(t.textures[&1].dropped, 0, "a tail already, and no cold eviction: kept as it is");
    t.cold_heap_evict = true;
    t.budget.serial = 400;
    t.budget.next_check = 0;
    t.keep_to_budget();
    assert!(t.textures.contains_key(&1), "the last resort keeps it");
    assert!(!t.host.is_evicted(1), "its entry is not cleared");
    assert!(t.host.texture_in_use(1), "the entry still shows it");
    assert!(t.shrunk.contains(&1));
    assert_eq!(t.textures[&1].dropped, 6, "256 texels a side down to 4");
    assert!(t.textures[&1].host_bytes * 1000 < whole, "about what giving it up frees");
    let registered = t.host.texture_at(1).expect("still a texture for its views");
    assert!(std::rc::Rc::ptr_eq(&registered, &t.textures[&1].texture), "the last levels are what views of it get");
    assert!(t.unloaded.contains(&1), "filled from title memory at the next sync");

    // Named again: whole.
    t.unloaded.clear();
    let named: FastSet<usize> = [1].into_iter().collect();
    t.realize_names(&named);
    assert!(!t.shrunk.contains(&1));
    assert_eq!(t.textures[&1].dropped, 0);
    assert_eq!(t.textures[&1].host_bytes, whole);

    // A tail made at an earlier check goes down to its last levels at a later one.
    let (mut t, _mem) = shown_texture(1024, 11);
    t.set_texture_budget(1);
    t.budget.serial = 200;
    t.budget.next_check = 0;
    t.keep_to_budget();
    assert_eq!(t.textures[&1].dropped, 2, "1024 down to its 256 tail first");
    t.cold_heap_evict = true;
    t.budget.serial = 400;
    t.budget.next_check = 0;
    t.keep_to_budget();
    assert_eq!(t.textures[&1].dropped, 8, "then 1024 down to 4");
    assert!(!t.host.is_evicted(1));

    // A texture read by a draw the scan saw is neither shrunk nor given up meanwhile.
    let (mut t, _mem) = shown_texture(1024, 11);
    t.cold_heap_evict = true;
    t.heap_read.insert(1, t.sync_serial);
    t.set_texture_budget(1);
    t.budget.serial = 400;
    t.budget.next_check = 0;
    t.keep_to_budget();
    assert!(t.textures.contains_key(&1));
    assert!(!t.shrunk.contains(&1));
}

/// Once the budget has room again (a quarter of it free after), shrunk textures are made whole
/// again at the checks that come every `RECHECK` submissions.
#[test]
fn shrunk_textures_come_back_whole_when_the_budget_has_room() {
    let (mut t, _mem) = shown_texture(1024, 11);
    t.set_texture_budget(1);
    t.budget.serial = 200;
    t.budget.next_check = 0;
    t.keep_to_budget();
    assert!(t.shrunk.contains(&1));
    t.set_texture_budget(1 << 30);
    t.budget.serial = RECHECK * 10 - 1;
    t.keep_to_budget();
    assert!(!t.shrunk.contains(&1), "room: whole again");
    check_1024(&t, initial_1024());

    // Not while the whole copy would leave less than a quarter of the budget free.
    let (mut t, _mem) = shown_texture(1024, 11);
    t.set_texture_budget(1);
    t.budget.serial = 200;
    t.budget.next_check = 0;
    t.keep_to_budget();
    let whole = rgba_bytes_1024(initial_1024());
    t.set_texture_budget(whole + t.budget.live);
    t.budget.serial = RECHECK * 10 - 1;
    t.keep_to_budget();
    assert!(t.shrunk.contains(&1), "too little room");
}

/// The budget is for the copies it can give up or shrink: a render target's bytes do not count, so
/// a budget the sampled copies fit leaves them alone however large the targets are.
#[test]
#[cfg_attr(not(target_vendor = "apple"), ignore = "its setup expects the target's copy to be larger than it is off Apple")]
fn targets_and_depth_do_not_count_against_the_budget() {
    let (mut t, _mem) = shown_texture(1024, 11);
    let layout = Layout::new(&Desc {
        dimension: Dimension::Tex2d,
        width: 2048,
        height: 2048,
        depth: 1,
        mips: 1,
        element_bytes: 4,
        block: 1,
        samples: 1,
        swizzle: Swizzle::LINEAR,
    })
    .unwrap();
    let target = vec![0u8; layout.size as usize];
    t.texture_created(
        2,
        TextureInfo {
            dimension: Dimension::Tex2d,
            format: 28,
            width: 2048,
            height: 2048,
            depth_or_layers: 1,
            flags: RENDER_TARGET,
            layout,
            memory: target.as_ptr(),
            size: target.len(),
        },
    );
    assert!(t.realize(2));
    let sampled = t.textures[&1].host_bytes;
    assert!(t.budget.live > sampled + (16 << 20), "the target is most of the copies");
    t.set_texture_budget(sampled + (1 << 20));
    t.budget.serial = 200;
    t.budget.next_check = 0;
    t.keep_to_budget();
    assert_eq!(t.budget.fixed, t.textures[&2].host_bytes, "the target is what the budget cannot touch");
    assert!(!t.shrunk.contains(&1), "the sampled copy fits its budget: not shrunk");
    assert_eq!(t.textures[&1].dropped, 0);
}

/// `BAREMETAL_TEXTURE_SHRINK_FAR_OVER`: far over the budget, a shown texture no submission named
/// for `FAR_IDLE` submissions becomes its mip tail at once, not after 128; its entry still shows a
/// texture. Off, or only a little over, the 128-submission wait stands.
#[test]
fn far_over_the_budget_a_shown_texture_unnamed_lately_is_shrunk_without_the_long_wait() {
    // Off: named 20 submissions ago, kept whole however far over.
    let (mut t, _mem) = shown_texture(1024, 11);
    t.set_texture_budget(1);
    t.budget.serial = 200;
    t.textures.get_mut(&1).unwrap().used = 181;
    t.budget.next_check = 0;
    t.keep_to_budget();
    assert!(!t.shrunk.contains(&1), "off: the 128-submission wait");
    check_1024(&t, initial_1024());

    // On, 50% over: the same texture is made again as its tail, and stays a texture for its views.
    let (mut t, _mem) = shown_texture(1024, 11);
    check_1024(&t, initial_1024());
    t.shrink_far_over = 50;
    t.set_texture_budget(1);
    t.budget.serial = 200;
    t.textures.get_mut(&1).unwrap().used = 181;
    t.budget.next_check = 0;
    t.keep_to_budget();
    assert!(t.shrunk.contains(&1), "far over: shrunk after 20 unnamed submissions");
    assert_eq!(t.textures[&1].dropped, 2);
    check_1024(&t, 2);
    assert!(!t.host.is_evicted(1), "not given up");
    let registered = t.host.texture_at(1).expect("still a texture for its views");
    assert!(std::rc::Rc::ptr_eq(&registered, &t.textures[&1].texture), "its entry shows the tail, never nothing");

    // On, but named within FAR_IDLE submissions: kept whole.
    let (mut t, _mem) = shown_texture(1024, 11);
    t.shrink_far_over = 50;
    t.set_texture_budget(1);
    t.budget.serial = 200;
    t.textures.get_mut(&1).unwrap().used = 201 - (super::shrink::FAR_IDLE - 1);
    t.budget.next_check = 0;
    t.keep_to_budget();
    assert!(!t.shrunk.contains(&1), "named in the last FAR_IDLE submissions");

    // On, but only a third over a 50% mark: the long wait stands.
    let (mut t, _mem) = shown_texture(1024, 11);
    t.shrink_far_over = 50;
    let whole = t.textures[&1].host_bytes;
    t.set_texture_budget(whole / 4 * 3);
    t.budget.serial = 200;
    t.textures.get_mut(&1).unwrap().used = 181;
    t.budget.next_check = 0;
    t.keep_to_budget();
    assert!(!t.shrunk.contains(&1), "over, not far over");
}

/// Far over the budget, what a draw or the submission being made names is never shrunk early.
#[test]
fn far_over_the_budget_textures_a_draw_or_the_submission_names_stay_whole() {
    let (mut t, _mem) = shown_texture(1024, 11);
    t.shrink_far_over = 50;
    t.heap_read.insert(1, t.sync_serial);
    t.set_texture_budget(1);
    t.budget.serial = 200;
    t.textures.get_mut(&1).unwrap().used = 181;
    t.budget.next_check = 0;
    t.keep_to_budget();
    assert!(!t.shrunk.contains(&1), "a draw the scan saw read it lately");

    let (mut t, _mem) = shown_texture(1024, 11);
    t.shrink_far_over = 50;
    t.budget.named.insert(1, 1);
    t.set_texture_budget(1);
    t.budget.serial = 200;
    t.textures.get_mut(&1).unwrap().used = 181;
    t.budget.next_check = 0;
    t.keep_to_budget();
    assert!(!t.shrunk.contains(&1), "the submission being made names it");
    check_1024(&t, initial_1024());
}

#[test]
fn budget_scan_stamps_named_textures_and_protects_held_or_unretired_copies() {
    let (mut t, _mem) = shown_texture(512, 10);
    t.set_texture_budget(1);
    t.cold_heap_evict = true;
    t.shrink_far_over = 0;
    let check = |t: &mut Title<Recording>, serial: u64| {
        t.budget.serial = serial - 1;
        t.budget.next_check = 0;
        t.keep_to_budget();
    };
    t.budget.named.insert(1, 1);
    check(&mut t, 400);
    assert_eq!(t.textures[&1].used, 400);
    t.budget.named.remove(&1);
    check(&mut t, 527);
    assert_eq!(t.textures[&1].dropped, 0, "only 127 idle submissions");

    let held = t.textures[&1].texture.clone();
    check(&mut t, 528);
    assert_eq!(t.textures[&1].dropped, 0, "a third owner still holds the copy");
    drop(held);
    t.retired_epoch = 4;
    check(&mut t, 529);
    assert_eq!(t.textures[&1].dropped, 0, "last named at the retirement boundary");
    assert_eq!(t.textures[&1].used, 400, "a heap entry alone does not refresh use");
    t.retired_epoch = 5;
    check(&mut t, 530);
    assert_eq!(t.textures[&1].dropped, 1, "eligible for its ordinary tail first");
    assert!(t.host.texture_in_use(1));
}

/// Far over the budget, checks come every `FAR_RECHECK` submissions, not every `RECHECK`.
#[test]
fn far_over_the_budget_checks_come_sooner() {
    for (percent, due) in [(50, true), (0, false)] {
        let (mut t, _mem) = shown_texture(1024, 11);
        t.shrink_far_over = percent;
        t.set_texture_budget(1);
        t.budget.serial = 200;
        t.budget.next_check = 0;
        t.textures.get_mut(&1).unwrap().used = 200;
        t.keep_to_budget();
        assert!(!t.shrunk.contains(&1), "named a submission ago: kept at this check");
        assert_eq!(t.budget.next_check, 201 + RECHECK);
        // FAR_IDLE submissions later, unnamed meanwhile: a far check is due again, a usual one is not.
        let later = 201 + super::shrink::FAR_IDLE.max(super::shrink::FAR_RECHECK);
        t.budget.serial = later - 1;
        t.keep_to_budget();
        assert_eq!(t.shrunk.contains(&1), due, "{percent}% far mark");
        assert_eq!(t.budget.next_check, if due { later + RECHECK } else { 201 + RECHECK }, "checked again only far over");
    }
}

#[test]
fn released_shrink_does_not_replace_a_new_gpu_image_with_the_same_key() {
    let (mut t, _mem) = shown_texture(1024, 11);
    let mut info = t.textures[&1].info.clone();
    assert!(t.shrink(1) > 0);
    assert!(t.shrunk.contains(&1));
    t.texture_released(1);
    assert!(!t.shrunk.contains(&1));
    info.flags |= RENDER_TARGET;
    t.texture_created(1, info);
    assert!(t.realize(1));
    t.gpu_written(1);
    let before = t.textures[&1].texture.clone();
    assert!(t.textures[&1].kept_from_memory());
    t.restore_shrunk(1);
    assert!(Rc::ptr_eq(&before, &t.textures[&1].texture), "discarded a new GPU image");
    t.texture_released(1);
}

#[test]
fn a_completed_gpu_write_prevents_restoring_a_sampled_copy_from_memory() {
    let (mut t, _mem) = shown_texture(512, 10);
    assert!(t.shrink(1) > 0);
    let jobs = t.dirty_jobs();
    t.sync(jobs);
    t.gpu_written(1);
    assert!(t.textures[&1].kept_from_memory());
    let before = t.textures[&1].texture.clone();
    t.restore_shrunk(1);
    assert!(Rc::ptr_eq(&before, &t.textures[&1].texture), "discarded a GPU write");
    t.texture_released(1);
}

/// The count of the copies the budget cannot give up: at every `RECHECK` while copies come and go,
/// else at `BAREMETAL_BUDGET_RECOUNT`; at its old value (64) as before.
#[test]
fn fixed_copies_are_counted_again_early_only_when_copies_moved() {
    use super::shrink::recount_due;
    for (since, moved, every, due) in [
        (RECHECK - 1, u64::MAX, 256, false), (RECHECK, 0, 256, false), (RECHECK, 32 << 20, 256, true),
        (255, (32 << 20) - 1, 256, false), (256, 0, 256, true), (RECHECK - 1, 0, 64, false), (RECHECK, 0, 64, true),
        (RECHECK - 1, 0, 0, false), (RECHECK, 0, 0, true),
    ] {
        assert_eq!(recount_due(since, moved, every), due, "{since} {moved} {every}");
    }
}
