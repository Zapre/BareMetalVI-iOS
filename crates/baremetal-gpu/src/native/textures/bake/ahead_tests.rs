//! What the helper finds ahead (`native::submit_ahead`) and what the submit thread adds for a covered list
//! ([`HeapDrawScan::visit_covered`]) are together what its own scan finds. The helper reads the title's memory without the
//! title's state: it does not know which textures were emptied, and does not follow words further away or the
//! records of a table. Without the addition such textures stay emptied, and what is drawn with them is black.

use super::cloth::tests::{Draw, MASK, MATERIAL, TABLE};
use super::words::records_tests::page;
use super::words::tests::{MASK_AT, TABLE_AT, cover, person, real};
use super::*;
use crate::native::host::mirror_tests::Recording;
use crate::native::submit_ahead::{self, BindingFacts, Env, FastRootEntry, HeapFacts, ListWork, Piece, Span};

type Scan = HeapDrawScan<Recording>;
/// The heap entries found for draws and for dispatches, and the commands counted.
type Finds = ([Vec<(u64, Vec<usize>)>; 2], [u64; 2]);

/// What the helper finds of `times` commands of `d`.
fn helper(d: &Draw, dispatch: bool, times: u32) -> HeapFound<Recording> {
    let heap = &d.s.heap;
    let slots = d.roots.iter().map(|r| r.0 + 1).max().unwrap_or(0);
    let (mut roots, mut words) = (vec![FastRootEntry::None; slots], Vec::new());
    for (slot, root) in &d.roots {
        roots[*slot] = match root {
            Root::Constants(c) => {
                let span = Span { start: words.len() as u32, len: c.len() as u16 };
                words.extend_from_slice(c);
                FastRootEntry::Constants(span)
            }
            Root::View(at) => FastRootEntry::View(*at),
            Root::Table(_, at) => FastRootEntry::Table(0, *at),
        };
    }
    let facts = vec![Some(BindingFacts::of(&d.b))];
    let piece = Piece { dispatch, pipe: 0, heap: 0, roots: Span { start: 0, len: slots as u16 } };
    let work = ListWork {
        heaps: vec![Some(HeapFacts { start: heap.start, count: heap.count, resource: true, owned: true })],
        compute: facts.clone(),
        graphics: facts,
        roots,
        words,
        pieces: vec![(piece, times)],
    };
    let env = Env { memory: d.s.t.host.memory(), guest: false, buffers: d.s.t.host.copy_buffers(), readable: |_, _| true };
    submit_ahead::heap_made(heap.start, heap.count);
    let found = submit_ahead::draws(&env, &[Some(work)], &mut submit_ahead::Memo::default(), &|| false);
    submit_ahead::heap_gone(heap.start);
    let found = found.expect("nothing in its way").found.into_iter();
    found.map(|f| (heap.clone(), f.indices, "ahead".into(), f.commands, if f.dispatch { Work::Dispatches } else { Work::Draws })).collect()
}

fn roots(d: &Draw) -> impl Iterator<Item = (usize, RootRef<'_, Recording>)> + Clone {
    d.roots.iter().map(|(i, r)| (*i, RootRef::from_root(r)))
}

fn finds(d: &Draw, fill: impl Fn(&mut Scan)) -> Finds {
    let mut scan = Scan::new_fast(d.s.t.host.memory(), true);
    fill(&mut scan);
    (scan.found_sorted_by_work(), [&scan.draws, &scan.dispatches].map(|p| p.by_heap.values().map(|e| e.3).sum()))
}

/// The submit thread's own scan of two commands of `d`; the helper's alone; and with what is added for a covered list.
fn three(d: &Draw, work: Work) -> [Finds; 3] {
    let dispatch = work == Work::Dispatches;
    let ahead = helper(d, dispatch, 2);
    let own = finds(d, |s| (0..2).for_each(|_| s.visit(&d.s.t, &d.b, &d.s.heap, roots(d), None, work)));
    let alone = finds(d, |s| s.absorb(&d.s.t, &ahead));
    let both = finds(d, |s| {
        (0..2).for_each(|_| s.visit_covered(&d.s.t, &d.b, &d.s.heap, roots(d), work));
        s.absorb(&d.s.t, &ahead);
    });
    [own, alone, both]
}

/// A draw that reads the emptied entry `TABLE` of its table, whose program indexes the heap besides or does not.
fn emptied(heap: bool) -> Draw {
    let mut d = Draw::new();
    let key = real(&mut d, TABLE, TABLE_AT);
    d.b.ps = None;
    d.b.ps_heap_access.as_mut().unwrap().unbounded = heap;
    d.b.table_entries = vec![(0, 1), (1, 4)];
    d.roots[2].1 = Root::Constants(vec![0x7777, MATERIAL as u32]);
    cover(&mut d, TABLE, key, TABLE_AT);
    d
}

fn has(finds: &Finds, index: usize) -> bool {
    finds.0.iter().flatten().any(|(_, found)| found.contains(&index))
}

fn switches(on: Option<bool>) {
    emptied::HERE.set(on);
    words::HERE.set(on);
    words::RECORDS_HERE.set(on);
}

#[test]
fn a_covered_list_finds_what_the_submit_threads_own_scan_finds() {
    let far = || {
        let (mut d, mask) = person();
        cover(&mut d, MASK, mask, MASK_AT);
        d
    };
    let cases: [(&str, Draw, usize); 4] = [
        ("an emptied entry of a table", emptied(true), TABLE),
        ("the same of a program that does not index the heap", emptied(false), TABLE),
        ("words further away", far(), MASK),
        ("the records of a table", page().0, MASK),
    ];
    for (what, d, index) in &cases {
        for work in [Work::Draws, Work::Dispatches] {
            switches(Some(true));
            assert!(needs_title(&d.b), "{what}");
            let [own, alone, both] = three(d, work);
            assert!(has(&own, *index), "{what}: {own:?}");
            assert!(!has(&alone, *index), "{what}: the helper does not know it");
            assert_eq!(both, own, "{what}");
            // Switched off the submit thread finds no more than the helper, and looks at no covered list.
            switches(Some(false));
            assert!(!needs_title(&d.b), "{what}");
            let [own, alone, both] = three(d, work);
            assert!(!has(&own, *index), "{what}");
            assert_eq!((&alone, &both), (&own, &own), "{what}");
        }
    }
    switches(None);
}

/// A draw whose textures the helper finds all by itself costs the submit thread one question a pipeline.
#[test]
fn a_program_without_such_reads_is_left_to_the_helper() {
    let mut d = Draw::new();
    d.b.ps_heap_access.as_mut().unwrap().bounded.clear();
    assert!(is_heap_draw(&d.b) && !needs_title(&d.b));
    let [own, alone, both] = three(&d, Work::Draws);
    assert!(own.0[0].iter().any(|(_, found)| !found.is_empty()));
    assert_eq!((&alone, &both), (&own, &own));
}

/// What a covered draw costs the submit thread beside a scan of its own.
#[test]
#[ignore = "a time, not a check"]
fn the_time_of_a_covered_draw() {
    const DRAWS: u32 = 600;
    switches(Some(true));
    for (what, d) in [("a cloth draw", Draw::new()), ("words further away", person().0), ("records of a table", page().0)] {
        d.s.heap.records.set(crate::native::list::Records::Owned);
        let memory = d.s.t.host.memory();
        let time = |covered: bool| {
            let mut scan = Scan::new_fast(memory.clone(), true);
            let mut best = std::time::Duration::MAX;
            for _ in 0..80 {
                let start = std::time::Instant::now();
                for _ in 0..DRAWS {
                    if covered {
                        scan.visit_covered(&d.s.t, &d.b, &d.s.heap, roots(&d), Work::Draws);
                    } else {
                        scan.visit(&d.s.t, &d.b, &d.s.heap, roots(&d), None, Work::Draws);
                    }
                }
                best = best.min(start.elapsed());
                scan.clear_reuse(memory.clone(), true);
            }
            best.as_nanos() as u32 / DRAWS
        };
        println!("TIME {what}: {} ns by itself, {} ns covered", time(false), time(true));
    }
    switches(None);
}
