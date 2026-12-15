//! The texture budget shrinks textures heap entries show to their mip tails (`textures/shrink.rs`).

use super::*;
use crate::native::host::mirror_tests::Recording;
use baremetal_formats::texture::{Desc, Swizzle};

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
    assert_eq!(t.textures[&1].dropped, 0);
    t.set_texture_budget(1);
    t.budget.serial = 200;
    t.budget.next_check = 0;
    t.keep_to_budget();
    assert!(t.textures.contains_key(&1), "kept");
    assert!(!t.host.is_evicted(1), "not given up");
    assert!(t.shrunk.contains(&1));
    assert_eq!(t.textures[&1].dropped, 2, "1024 texels a side down to 256");
    assert!(t.textures[&1].host_bytes * 15 < whole, "about a sixteenth of the memory");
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
    assert_eq!(t.textures[&1].dropped, 0, "every level again");
    assert_eq!(t.textures[&1].host_bytes, whole);
    assert!(t.unloaded.contains(&1));
}

/// A texture a draw named lately, or one that is its tail already, is not shrunk; with nothing
/// left to shrink and `BAREMETAL_COLD_HEAP_EVICT=1`, the last resort gives an idle one up whole.
#[test]
fn only_the_last_resort_clears_an_entry_and_only_with_cold_eviction() {
    let (mut t, _mem) = shown_texture(64, 1);
    t.set_texture_budget(1);
    t.budget.serial = 200;
    t.budget.next_check = 0;
    t.keep_to_budget();
    assert!(t.textures.contains_key(&1), "too small to shrink, and no cold eviction: kept");
    assert!(!t.shrunk.contains(&1));

    t.cold_heap_evict = true;
    t.budget.serial = 400;
    t.budget.next_check = 0;
    t.keep_to_budget();
    assert!(!t.textures.contains_key(&1), "the last resort");
    assert!(t.host.is_evicted(1));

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
    assert_eq!(t.textures[&1].dropped, 0);

    // Not while the whole copy would leave less than a quarter of the budget free.
    let (mut t, _mem) = shown_texture(1024, 11);
    t.set_texture_budget(1);
    t.budget.serial = 200;
    t.budget.next_check = 0;
    t.keep_to_budget();
    let whole = t.textures[&1].info.host_desc_without(0).map(|d| host_texture_bytes(&d)).unwrap();
    t.set_texture_budget(whole + t.budget.live);
    t.budget.serial = RECHECK * 10 - 1;
    t.keep_to_budget();
    assert!(t.shrunk.contains(&1), "too little room");
}

/// The budget is for the copies it can give up or shrink: a render target's bytes do not count, so
/// a budget the sampled copies fit leaves them alone however large the targets are.
#[test]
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
