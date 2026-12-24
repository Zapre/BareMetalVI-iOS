//! What the scan of a whole submission takes with the parts that bring emptied and old textures back, one by one and
//! together: draws of people and roads, and one page of the ground.
//! `cargo test --release -p baremetal-gpu the_time_of_the_repairs -- --ignored --nocapture`.

use super::*;
use crate::native::list::{NativeList, Root, StageHeapElem, WordStep};
use crate::native::textures::bake::cloth::tests::NAME;
use baremetal_backend::resources::DrawCall;

const PEOPLE: usize = 100;
/// Places of a material's number in the buffer, and the materials behind them.
const PLACES: usize = 600;
const NUMBERS: usize = 48;

/// Eight textures of a material of 32 bytes, whose number is at the word a root constant gives.
fn eight() -> TextureWords {
    let mut w = TextureWords::default();
    let mut step = |s| w.step(s).unwrap();
    let place = step(WordStep::Root { slot: 4, dword: 1 });
    let number = step(WordStep::Word { table: 0, entry: 0, at: place });
    let size = step(WordStep::Const(32));
    let start = step(WordStep::Mul(number, size));
    let words: Vec<_> = (0..8u32)
        .map(|i| {
            let offset = step(WordStep::Const(PLACES as u32 * 4 + 4 * i));
            let at = step(WordStep::Add(start, offset));
            step(WordStep::Word { table: 0, entry: 0, at })
        })
        .collect();
    w.indices.extend(words);
    w.done()
}

#[test]
#[ignore = "a time, not a check"]
fn the_time_of_the_repairs() {
    let first = MASK + 1 + MATERIALS * WORDS.len();
    let (mut d, _) = page_in(first + PEOPLE + 1);
    d.s.heap.records.set(crate::native::list::Records::Owned);
    for (n, (m, w)) in (0..MATERIALS).flat_map(|m| WORDS.map(|w| (m, w))).enumerate() {
        layer_sized(&mut d, MASK + 1 + n, 0x80000 + n * 0x400, [13, 1], 1);
        d.s.memory[TABLE_AT + m * RECORD + w..][..4].copy_from_slice(&((MASK + 1 + n) as u32).to_le_bytes());
    }
    for n in 0..PEOPLE {
        layer_sized(&mut d, first + n, 0xD2000 + n * 0x400, [13, 1], 1);
    }
    d.s.submit(&[]);
    let mut put = |at: usize, v: usize| d.s.memory[0x5000 + at..][..4].copy_from_slice(&(v as u32).to_le_bytes());
    (0..PLACES).for_each(|n| put(4 * n, n % NUMBERS));
    (0..8 * NUMBERS).for_each(|n| put(4 * (PLACES + n), first + n % PEOPLE));
    let page = d.lists(NAME, DrawCall::Mesh { groups: [1, 1, 1] });
    // The people's buffer, beside the ground's table.
    let address = d.s.address(0x5000) as u64;
    let (mut words, mut view) = ([0; 14], [0; 16]);
    words[0] = 1;
    (view[1], view[6], view[7], view[10], view[11]) = (1, 0x400, 4, address as u32, (address >> 32) as u32);
    crate::descriptor::record(d.s.records[first + PEOPLE].as_ptr() as u64, View::Placed(false, words, view));
    d.roots[0].1 = Root::Table(d.s.heap.clone(), first + PEOPLE);
    let reads = (0..5).flat_map(|c| (0..6).map(move |i| StageHeapElem::Table { slot: 1, offset: c * 40 + i, writes: false }));
    d.b.heap_access.bounded = reads.collect();
    d.b.ps = Some(Rc::new(Binding { texture_words: eight(), ..Binding::default() }));
    let programs: Vec<_> = (0..300).map(|n| Rc::new(Binding { name: format!("mesh {n:016x}").into(), ..d.b.clone() })).collect();
    let suspects = d.s.keys[d.s.keys.len() - 200..].to_vec();
    for draws in [2700usize, 7000] {
        let mut lists: Vec<Rc<NativeList<_>>> = page.iter().flatten().cloned().collect();
        for n in 0..draws {
            d.roots[1].1 = Root::Table(d.s.heap.clone(), n % 200);
            d.roots[2].1 = Root::Constants(vec![0, (n % PLACES * 4) as u32]);
            let mut l = d.lists(NAME, DrawCall::Mesh { groups: [1, 1, 1] });
            let Cmd::Draw { binding, .. } = &mut Rc::get_mut(&mut l[0][0]).unwrap().cmds[0] else { panic!("a draw") };
            *binding = Some(programs[n % programs.len()].clone());
            lists.extend(l.into_iter().flatten());
        }
        for looks in [0usize, 200] {
            for (what, words, records, emptied) in [
                ("none", false, false, false),
                ("words", true, false, false),
                // Not without the words: their switch turns both off.
                ("words and ground", true, true, false),
                ("emptied", false, false, true),
                ("all", true, true, true),
                ("none again", false, false, false),
            ] {
                super::super::HERE.set(Some(words));
                RECORDS_HERE.set(Some(records));
                super::super::super::emptied::HERE.set(Some(emptied));
                let (mut scans, mut syncs) = (Vec::new(), Vec::new());
                for round in 0..240 {
                    for &key in &suspects[..looks] {
                        d.s.t.marks.suspects.insert(key, Suspect::Written);
                        d.s.t.mark_named(key, true);
                    }
                    let start = std::time::Instant::now();
                    d.s.t.keep_heap_draw_sources_in(lists.iter().map(|l| &**l), FastMode::On);
                    let scan = start.elapsed();
                    d.s.submit(&[]);
                    if round >= 40 {
                        scans.push(scan);
                        syncs.push(start.elapsed() - scan);
                    }
                }
                let lately = |keys: &[usize]| keys.iter().filter(|k| d.s.t.heap_read_lately(**k)).count();
                let (layers, people) = d.s.keys[d.s.keys.len() - PEOPLE - MATERIALS * WORDS.len()..].split_at(MATERIALS * WORDS.len());
                // A root constant may be an index too, which names a quarter of them in every case.
                assert_eq!((lately(layers) == layers.len(), lately(people) == people.len()), (records, words), "{what}");
                scans.sort_unstable();
                syncs.sort_unstable();
                println!(
                    "TIME {draws} draws, {looks} suspects, {what}: scan median {:?} 95 % {:?}, sync median {:?} 95 % {:?}",
                    scans[100], scans[190], syncs[100], syncs[190]
                );
            }
        }
    }
    super::super::HERE.set(None);
    RECORDS_HERE.set(None);
    super::super::super::emptied::HERE.set(None);
}
