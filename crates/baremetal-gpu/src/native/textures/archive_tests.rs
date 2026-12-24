use super::*;
use crate::native::memory::{PoolInfo, PoolObserver};

/// A pool of `pages` pages whose own mapping is at 16 GiB, shown to the title at 32 GiB with its halves swapped.
const BASE: usize = 1 << 34;
const TITLE: usize = 1 << 35;
fn pools(pages: usize) -> PoolTable {
    let pool = PoolInfo { id: 7, base: BASE, len: pages * PAGE, memory_entry: None };
    let table = PoolTable::default();
    table.pool_created(&pool);
    let half = pages / 2 * PAGE;
    table.mapped(TITLE, half, &pool, half);
    table.mapped(TITLE + half, half, &pool, 0);
    table
}

fn read(notes: &mut Notes, pools: &PoolTable, page: usize, pages: usize, format: u32) {
    notes.place(pools);
    notes.compare(pools, TITLE + page * PAGE, pages * PAGE, format, 512);
}

#[test]
fn the_title_s_format_is_compared_with_the_archive_s_over_the_shown_pages() {
    let pools = pools(16);
    let mut n = Notes::default();
    // Title page 0 is pool page 8: written through the pool's own mapping, and page 1 through the title's address.
    n.wrote(BASE + 8 * PAGE, PAGE, Wrote::Level(98));
    n.wrote(TITLE + PAGE, PAGE, Wrote::Rebuilt(98));
    read(&mut n, &pools, 0, 1, 98);
    assert_eq!(n.totals, Totals { compared: 1, rebuilt_streams: 1, ..Default::default() }, "the rebuilt level is not shown");
    read(&mut n, &pools, 0, 2, 99);
    let seen = Totals { compared: 2, other_format: 1, other_rule: 1, rebuilt_shown: 1, rebuilt_streams: 1, ..Default::default() };
    assert_eq!(n.totals, seen, "taken for colour by the title: shows the rebuilt level");
    read(&mut n, &pools, 0, 1, 71);
    assert_eq!(n.totals, Totals { compared: 3, other_format: 2, ..seen }, "another format under the same rule");
    // Pages 7 and 8 of the title lie at the two ends of the pool.
    n.wrote(TITLE + 7 * PAGE, 2 * PAGE, Wrote::Nothing(72));
    read(&mut n, &pools, 8, 1, 72);
    assert_eq!((n.totals.old_shown, n.totals.compared), (1, 4));
    read(&mut n, &pools, 7, 1, 72);
    assert_eq!((n.totals.old_shown, n.totals.compared), (2, 5));
}

#[test]
fn a_read_is_named_by_what_the_pack_gave() {
    let of = |rebuilt, len, written| Wrote::of(Some((98, rebuilt)), len, written);
    assert_eq!(of(false, 65536, Some(65536)), Wrote::Level(98));
    assert_eq!(of(true, 65536, Some(65536)), Wrote::Rebuilt(98));
    assert_eq!(of(true, 65536, Some(16)), Wrote::Nothing(98));
    assert_eq!(of(false, 2048, Some(2048)), Wrote::Level(98), "a small stream, whole");
    assert_eq!((of(false, 65536, None), Wrote::of(None, 9, Some(9))), (Wrote::Other, Wrote::Other));
}

#[test]
fn a_later_read_of_something_else_takes_the_note_away() {
    let pools = pools(4);
    let mut n = Notes::default();
    n.wrote(TITLE, 2 * PAGE, Wrote::Level(98));
    n.wrote(TITLE + 5, 100, Wrote::Other);
    read(&mut n, &pools, 0, 1, 99);
    assert_eq!((n.totals.unknown, n.totals.compared), (1, 0));
    read(&mut n, &pools, 1, 1, 98);
    assert_eq!((n.totals.unknown, n.totals.compared), (1, 1));
    n.wrote(12345, 10, Wrote::Level(98));
    n.place(&pools);
    assert_eq!((n.totals.lost_streams, n.waiting.len()), (1, 0), "in no pool");
}

/// Through the real texture read, and only with the setting.
#[test]
fn a_texture_read_is_compared_only_with_the_setting() {
    let totals = || NOTES.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|n| n.totals).unwrap_or_default();
    for (value, more) in [("2,retained", 0), ("3,retained", 1)] {
        let _setting = retained::force_value(value);
        let scene = incoming::tests::Scene::with(None, |_| {});
        let before = totals();
        wrote(scene.info.memory as usize, scene.info.size, Wrote::Level(98));
        let mut t = scene;
        t.memory.fill(0x44);
        let jobs = t.t.jobs(vec![incoming::tests::KEY]);
        assert_eq!(jobs.len(), 1);
        jobs[0].read(&mut Vec::new()).unwrap();
        let after = totals();
        assert_eq!((after.compared - before.compared, after.other_rule - before.other_rule), (more, more), "{value}");
    }
}
