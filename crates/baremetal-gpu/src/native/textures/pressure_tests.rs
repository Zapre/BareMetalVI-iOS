//! What a memory warning takes from shown textures, and what a failure of the GPU does (`pressure.rs`).

use super::*;
use crate::native::textures::patience::tests::shown;

const WARNING: Pressure = Pressure { warnings: 1, gpu_failures: 0, refused_allocations: 0 };

/// The shown textures made coarse, of eight of 512 texels a side, 1 the longest unnamed; and the bytes each freed.
fn coarse(pressure: Pressure, missing: impl Fn(u64) -> Option<u64>) -> Vec<usize> {
    let each = {
        let (mut t, _memory) = shown(1, 512);
        t.shrink(1)
    };
    assert!(each > 0);
    let (mut t, _memory) = shown(8, 512);
    t.release(pressure, missing(each));
    let mut keys: Vec<usize> = t.shrunk.iter().copied().collect();
    keys.sort_unstable();
    keys
}

#[test]
fn a_warning_takes_only_what_is_short_the_longest_unnamed_first() {
    assert_eq!(coarse(WARNING, |_| Some(0)), [0; 0], "the phone has room: iOS wants it for itself");
    assert_eq!(coarse(WARNING, |_| Some(1)), [1]);
    assert_eq!(coarse(WARNING, |each| Some(3 * each)), [1, 2, 3]);
    assert_eq!(coarse(WARNING, |_| Some(u64::MAX)).len(), 8, "all there is");
}

#[test]
fn a_failure_of_the_gpu_and_a_warning_without_the_switch_take_all() {
    let (mut t, _memory) = shown(8, 512);
    t.release_under_pressure(WARNING);
    assert_eq!(t.shrunk.len(), 8, "BAREMETAL_WIRED_ROOM_MB is not set");
    assert_eq!(coarse(Pressure { gpu_failures: 1, ..WARNING }, |_| Some(0)).len(), 8);
    assert_eq!(coarse(Pressure { warnings: 0, refused_allocations: 1, ..WARNING }, |_| Some(0)).len(), 8);
}

#[test]
fn what_nobody_sees_is_taken_off_what_is_short() {
    assert_eq!(wanted(WARNING, Some(100), 30), 70);
    assert_eq!(wanted(WARNING, Some(100), 130), 0);
    // Texture 1 is shown by no entry any more: it goes whole, and no shown one is asked.
    let (mut t, _memory) = shown(4, 512);
    t.host.heap_at(0x1000).unwrap().0.shows(0, None);
    t.release(WARNING, Some(t.textures[&1].host_bytes));
    assert!(!t.textures.contains_key(&1) && t.pending.contains_key(&1));
    assert!(t.shrunk.is_empty());
}

/// A wrap of 512 MiB of title pages nobody shows goes first, and frees nothing: the pages are the title's.
#[test]
fn a_wrap_of_title_pages_is_not_taken_off_what_is_short() {
    use crate::native::memory::{PoolInfo, PoolObserver};
    const HALF: usize = 256 << 20;
    const VA: usize = 0x23_5100_0000;
    let (mut t, _memory) = shown(8, 512);
    let memory = t.host.memory();
    // Two halves the wrong way round in their pool, so that the range needs a wrap of its own.
    let pool = PoolInfo { id: 89, base: 0x3100_0000, len: 2 * HALF, memory_entry: None };
    memory.pool_created(&pool);
    memory.mapped(VA, HALF, &pool, HALF);
    memory.mapped(VA + HALF, HALF, &pool, 0);
    assert!(t.host.title_alias(VA as u64, 2 * HALF as u64).is_some());
    t.release(WARNING, Some(300 << 20));
    assert_eq!(t.shrunk.len(), 8);
    assert_eq!(t.host.trim_under_pressure(), (0, 0), "it went");
}
