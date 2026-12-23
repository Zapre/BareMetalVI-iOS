use std::cell::RefCell;

use super::super::PHASES;
use super::super::hold::Holder;
use super::super::table::{DATA, parse};
use super::*;

thread_local! {
    /// The mock memory's blocks, by address and length: what [`mapped`] lets be read.
    static BLOCKS: RefCell<Vec<(usize, usize)>> = const { RefCell::new(Vec::new()) };
}

fn mapped(at: usize, out: &mut [u8]) -> bool {
    let inside = |&(start, len): &(usize, usize)| at >= start && at + out.len() <= start + len;
    if !BLOCKS.with_borrow(|b| b.iter().any(inside)) {
        return false;
    }
    // SAFETY: inside a live block of the test.
    unsafe { std::ptr::copy_nonoverlapping(at as *const u8, out.as_mut_ptr(), out.len()) };
    true
}

const GRAPH: usize = 0x9F1_3F20;
const ROOMS: u32 = 0x9E07_9FC7;
const OTHER: u32 = 0x1234_5678;

/// A title with a world, `people` people of whom number i stands 10 * i metres away, and a graph of three
/// tasks.
struct Title {
    blocks: Vec<Vec<u64>>,
    base: usize,
    components: usize,
    nodes: Vec<usize>,
    frame: u32,
}

impl Title {
    fn block(&mut self, bytes: usize) -> usize {
        self.blocks.push(vec![0; bytes / 8 + 1]);
        let at = self.blocks.last_mut().unwrap().as_mut_ptr() as usize;
        BLOCKS.with_borrow_mut(|b| b.push((at, bytes)));
        at
    }

    fn put<T>(&self, at: usize, value: T) {
        // SAFETY: a place of the mock memory.
        unsafe { (at as *mut T).write_unaligned(value) };
    }

    fn get<T>(&self, at: usize) -> T {
        // SAFETY: a place of the mock memory.
        unsafe { (at as *const T).read_unaligned() }
    }

    fn new(people: usize) -> Title {
        BLOCKS.with_borrow_mut(Vec::clear);
        let mut t = Title {
            blocks: Vec::new(),
            base: 0,
            components: 0,
            nodes: Vec::new(),
            frame: 1000,
        };
        t.base = t.block(DATA.end);
        t.put(t.base + FRAME, t.frame);
        let manager = t.block(0x60);
        t.put(t.base + PHASES, manager as u64);
        // The pool has a free place at its end, with what a person who has gone left there.
        let room = people + 1;
        let (pool, words) = (t.block(0x40), t.block(room * 4));
        t.components = t.block(room * COMPONENT);
        t.put(t.base + COMPONENTS, pool as u64);
        t.put(pool + POOL_BASE, t.components as u64);
        t.put(pool + POOL_STRIDE, COMPONENT as u32);
        t.put(pool + POOL_ROOM, room as u32);
        t.put(pool + POOL_WORDS, words as u64);
        t.put(pool + POOL_MASK, 0x4000_0000u32);
        let list = t.block(people * ENTRY);
        t.put(t.base + LIST, list as u64);
        t.put(t.base + LISTED, people as u16);
        for i in 0..room {
            let person = 0x7000_0000 + i as u64 * 0x1000;
            t.put(t.components + i * COMPONENT + PERSON, person | 1);
            if i == people {
                t.put(t.components + i * COMPONENT + FORCED, SLICED);
                break;
            }
            t.put(words + i * 4, 0x4000_0007u32);
            // The list has another order than the pool.
            let entry = list + (people - 1 - i) * ENTRY;
            t.put(entry, person);
            t.put(entry + 8, (i * 10 * i * 10) as f32);
        }
        let graph = t.block(0x80);
        let nodes = t.block(3 * 8);
        t.put(t.base + GRAPH, graph as u64);
        t.put(graph + TASKS, 3u32);
        t.put(graph + NODES, nodes as u64);
        for (i, hash) in [OTHER, ROOMS, 7].into_iter().enumerate() {
            let node = t.block(0x100);
            t.put(node + HASH, hash);
            t.put(nodes + i * 8, node as u64);
            t.nodes.push(node);
        }
        t
    }

    fn at(&self, person: usize, field: usize) -> usize {
        self.components + person * COMPONENT + field
    }

    /// Who is in turns, and who gets a new pose in the next frame because of us.
    fn turns(&self) -> (Vec<usize>, Vec<usize>) {
        let people = 0..self.get::<u16>(self.base + LISTED) as usize;
        let sliced = |&i: &usize| self.get::<u32>(self.at(i, FORCED)) & SLICED != 0;
        let asked = |&i: &usize| self.get::<u8>(self.at(i, UPDATES)) & ONCE != 0;
        (
            people.clone().filter(sliced).collect(),
            people.filter(asked).collect(),
        )
    }

    /// The title's next frame, in which everyone is drawn: whose pose was worked out. Those in turns get one
    /// with the bit that asks for one only, as if the title's own few went to others.
    fn next_frame(&mut self) -> Vec<usize> {
        self.frame += 1;
        self.put(self.base + FRAME, self.frame);
        let mut done = Vec::new();
        let (sliced, asked) = self.turns();
        for i in 0..self.get::<u16>(self.base + LISTED) as usize {
            if !sliced.contains(&i) || asked.contains(&i) {
                done.push(i);
                self.put(self.at(i, WAITS_SINCE), 0u32);
                let bits: u8 = self.get(self.at(i, UPDATES));
                self.put(self.at(i, UPDATES), bits & !ONCE);
            } else if self.get::<u32>(self.at(i, WAITS_SINCE)) == 0 {
                self.put(self.at(i, WAITS_SINCE), self.frame);
            }
        }
        done
    }

    fn values(&self) -> [u8; 3] {
        [0, 1, 2].map(|i| self.get(self.nodes[i] + VALUE))
    }

    fn holder(&self) -> Holder {
        Holder::new(self.base, mapped)
    }
}

fn frame(holder: &mut Holder, next: Option<&str>) -> Option<String> {
    let items = |text: &str| {
        let asked = parse(text);
        assert_eq!(asked.bad, Vec::<String>::new());
        asked.items
    };
    // SAFETY: the mock image and what it points at.
    unsafe { holder.frame(|| next.map(items)) }
}

#[test]
fn nothing_is_touched_without_an_item() {
    let mut title = Title::new(8);
    let mut h = title.holder();
    for next in [
        None,
        Some(""),
        Some("people_from=10"),
        Some("people_every=1"),
    ] {
        frame(&mut h, next);
        assert_eq!(title.turns(), (vec![], vec![]), "{next:?}");
        assert_eq!(title.values(), [0; 3]);
        assert_eq!(title.next_frame().len(), 8);
    }
}

#[test]
fn far_people_get_a_pose_in_one_of_so_many_frames_at_least() {
    let mut title = Title::new(8);
    let mut h = title.holder();
    let line = frame(&mut h, Some("people_every=3 people_from=40")).unwrap();
    assert!(
        line.contains("people_every=3 (4 of 8 people in turns)"),
        "{line}"
    );
    let mut last = [0u32; 8];
    for turn in 1..=30 {
        for i in title.next_frame() {
            last[i] = turn;
        }
        assert!(
            last[..4].iter().all(|&l| l == turn),
            "near ones in every frame"
        );
        assert!(last[4..].iter().all(|&l| turn - l < 3), "{turn}: {last:?}");
        frame(&mut h, None);
    }
    assert_eq!(title.turns().0, [4, 5, 6, 7]);
}

#[test]
fn far_people_skip_the_frames_in_between() {
    let mut title = Title::new(8);
    let mut h = title.holder();
    frame(&mut h, Some("people_every=4 people_from=40"));
    let mut poses = 0;
    for _ in 0..40 {
        poses += title.next_frame().iter().filter(|&&i| i >= 4).count();
        frame(&mut h, None);
    }
    assert_eq!(poses, 4 * 40 / 4);
}

#[test]
fn who_comes_near_or_is_blocked_is_the_titles_again() {
    let title = Title::new(8);
    let mut h = title.holder();
    frame(&mut h, Some("people_every=4 people_from=40"));
    assert_eq!(title.turns().0, [4, 5, 6, 7]);
    // 4 walks up to the camera, a story takes 5, 6 falls to the lowest detail, 7 leaves the list.
    let list = title.get::<u64>(title.base + LIST) as usize;
    title.put(list + 3 * ENTRY + 8, 4.0f32);
    title.put(title.at(5, BLOCKED[0]), SLICED);
    title.put(title.at(6, FLAGS), LOWEST);
    title.put(list, 0u64);
    for i in 4..8 {
        title.put(title.at(i, UPDATES), 0xFEu8 | ONCE);
    }
    frame(&mut h, None);
    assert_eq!(title.turns(), (vec![], vec![]));
    // Nothing but the two bits was changed.
    for i in 4..8 {
        assert_eq!(title.get::<u8>(title.at(i, UPDATES)), 0xFE);
        assert_eq!(title.get::<u64>(title.at(i, PERSON)) & 0xF, 1);
    }
}

#[test]
fn a_bit_the_title_set_itself_and_a_free_place_are_left_alone() {
    let title = Title::new(8);
    title.put(title.at(7, UPDATES), ONCE);
    let mut h = title.holder();
    frame(&mut h, Some("people_every=4 people_from=40"));
    assert_eq!(title.turns(), (vec![4, 5, 6], vec![7]));
    frame(&mut h, Some(""));
    assert_eq!(title.turns(), (vec![], vec![7]));
    assert_eq!(
        title.get::<u32>(title.at(8, FORCED)),
        SLICED,
        "the free place"
    );
}

#[test]
fn everything_is_given_back() {
    let on = "people_every=4 people_from=40 task:9F13F20/9E079FC7=0";
    // By an item that goes, by a world that goes, by a loading screen or reset, and it comes back after.
    let title = Title::new(8);
    let mut h = title.holder();
    let taken = |t: &Title| (t.turns().0.len(), t.values());
    frame(&mut h, Some(on));
    assert_eq!(taken(&title), (4, [0, 1, 0]));
    let line = frame(&mut h, Some("lod0=0.5")).unwrap();
    assert_eq!(taken(&title), (0, [0; 3]));
    assert!(
        line.contains("people_every") && line.contains("task:9F13F20/9E079FC7"),
        "{line}"
    );

    frame(&mut h, Some(on));
    let manager: u64 = title.get(title.base + PHASES);
    title.put(title.base + PHASES, 0u64);
    frame(&mut h, None);
    assert_eq!(taken(&title), (0, [0; 3]));
    title.put(title.base + PHASES, manager);
    frame(&mut h, None);
    assert_eq!(taken(&title), (4, [0, 1, 0]));

    // SAFETY: the mock image.
    unsafe { h.rest() };
    assert_eq!(taken(&title), (0, [0; 3]));
    frame(&mut h, None);
    assert_eq!(taken(&title), (4, [0, 1, 0]));
    // SAFETY: as above.
    unsafe { h.before_reset() };
    assert_eq!(taken(&title), (0, [0; 3]));
}

#[test]
fn a_task_runs_in_one_of_so_many_frames() {
    let title = Title::new(1);
    let mut h = title.holder();
    frame(&mut h, Some("task:9F13F20/9E079FC7=3"));
    let mut runs = 0;
    for _ in 0..30 {
        let [a, rooms, b] = title.values();
        assert_eq!((a, b), (0, 0));
        runs += usize::from(rooms == 0);
        frame(&mut h, None);
    }
    assert_eq!(runs, 10);
}

#[test]
fn a_task_that_is_not_as_expected_stays_the_titles() {
    // The title itself decides about it.
    let title = Title::new(1);
    title.put(title.nodes[1] + MASK, 2u8);
    title.put(title.nodes[1] + VALUE, 2u8);
    let mut h = title.holder();
    let line = frame(&mut h, Some("task:9F13F20/9E079FC7=0")).unwrap();
    assert!(line.contains("waits for its task"), "{line}");
    assert_eq!(title.values(), [0, 2, 0]);
    // Two of one hash, and none.
    title.put(title.nodes[1] + MASK, 0u16);
    title.put(title.nodes[0] + HASH, ROOMS);
    for text in [
        "task:9F13F20/9E079FC7=0",
        "task:9F13F20/00000009=0",
        "task:98F6A00/9E079FC7=0",
    ] {
        let mut h = title.holder();
        frame(&mut h, Some(text));
        assert_eq!(title.values(), [0; 3], "{text}");
    }
}

#[test]
fn a_graph_made_anew_is_looked_for_again() {
    let mut title = Title::new(1);
    let mut h = title.holder();
    frame(&mut h, Some("task:9F13F20/9E079FC7=0"));
    assert_eq!(title.values(), [0, 1, 0]);
    // Another node of the same hash in its place; the old one is not written any more.
    let node = title.block(0x100);
    title.put(node + HASH, ROOMS);
    let nodes = title.get::<u64>(title.get::<u64>(title.base + GRAPH) as usize + NODES) as usize;
    title.put(nodes + 8, node as u64);
    title.put(title.nodes[1] + VALUE, 9u8);
    // SAFETY: the mock image.
    unsafe { h.rest() };
    for _ in 0..3 {
        frame(&mut h, None);
    }
    assert_eq!(title.get::<u8>(title.nodes[1] + VALUE), 9);
    assert_eq!(title.get::<u8>(node + VALUE), 1);
}

#[test]
fn memory_that_is_not_there_is_no_harm() {
    let title = Title::new(8);
    for (at, value) in [
        (COMPONENTS, 0x10u64),
        (LIST, 0x10),
        (GRAPH, 0x10),
        (COMPONENTS, 0),
        (GRAPH, 0),
    ] {
        let before: u64 = title.get(title.base + at);
        title.put(title.base + at, value);
        let mut h = title.holder();
        for next in [
            Some("people_every=4 people_from=40 task:9F13F20/9E079FC7=0"),
            None,
            Some(""),
        ] {
            frame(&mut h, next);
        }
        title.put(title.base + at, before);
        assert_eq!((title.turns().0.len(), title.values()), (0, [0; 3]));
    }
}

#[test]
fn the_items_are_read() {
    let good = parse("task:0x9F13F20/0x9e079fc7=2 people_every=16 people_from=5");
    assert_eq!(good.bad, Vec::<String>::new());
    assert_eq!(
        good.items[0].place,
        Place::Task {
            graph: GRAPH,
            hash: ROOMS
        }
    );
    assert_eq!(good.items[0].name, "task:9F13F20/9E079FC7");
    // The later of two for one task counts.
    assert_eq!(
        parse("task:9F13F20/1=2 task:9F13F20/1=3 task:9F13F20/2=3")
            .items
            .len(),
        2
    );
    for bad in [
        "task:9F13F20=1",
        "task:9F13F20/9E079FC7=17",
        "task:9F13F20/9E079FC7=-1",
        "task:9F13F21/9E079FC7=1",
        "task:10/9E079FC7=1",
        "task:9F13F20/19E079FC7=1",
        "task:=1",
        "people_every=0",
        "people_every=17",
        "people_from=1",
    ] {
        assert_eq!(
            (parse(bad).items.len(), parse(bad).bad.len()),
            (0, 1),
            "{bad}"
        );
    }
}
