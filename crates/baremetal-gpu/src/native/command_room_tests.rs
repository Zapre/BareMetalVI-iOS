//! Random commands made in the memory of those that ran, and plainly.
use super::*;
use crate::native::host::mirror_tests::Recording;
use crate::native::list::ComputePso;
use crate::native::title::Title;
use crate::native::vertex_tests::Capture;

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) % n as u64) as usize
    }
}

type Streams = Vec<(usize, u64, u32)>;

fn draw(root: Vec<Option<Root<Capture>>>, vertex: Streams, targets: Targets<Capture>) -> Cmd<Capture> {
    let mut list = NativeList::<Capture>::default();
    list.set_render_targets(&[Rc::new(TextureDesc::d2(Format::Rgba8Unorm, 1, 1))], None);
    list.set_graphics_pipeline(&Rc::default(), Topology::Triangles);
    list.draw_instanced(3, 1, 0, 0).unwrap();
    let Some(Cmd::Draw { pso, binding, topology, heaps, index, state, call, indirect, count, records, .. }) = list.cmds.pop() else {
        unreachable!()
    };
    Cmd::Draw { pso, binding, topology, root, heaps, targets, vertex, index, state, call, indirect, count, records }
}

fn dispatch(root: Vec<Option<Root<Capture>>>) -> Cmd<Capture> {
    let mut list = NativeList::<Capture>::default();
    list.set_compute_pipeline(&Rc::new(ComputePso { pso: (), threads: [1; 3], binding: None }));
    list.dispatch(1, 1, 1).unwrap();
    let Some(Cmd::Dispatch { pso, heaps, groups, threads, indirect, count, records, .. }) = list.cmds.pop() else {
        unreachable!()
    };
    Cmd::Dispatch { pso, root, heaps, groups, threads, indirect, count, records }
}

/// What the lists of each command hold.
fn told(list: &NativeList<Capture>) -> Vec<String> {
    let root = |root: &Vec<Option<Root<Capture>>>| -> Vec<Option<String>> {
        (root.iter())
            .map(|root| {
                root.as_ref().map(|root| match root {
                    Root::Constants(words) => format!("{words:?}"),
                    Root::View(address) => format!("view {address:x}"),
                    Root::Table(heap, at) => format!("table {:x} {at}", heap.start),
                })
            })
            .collect()
    };
    (list.cmds.iter())
        .map(|cmd| match cmd {
            Cmd::Dispatch { root: r, .. } => format!("{:?}", root(r)),
            Cmd::Draw { root: r, vertex, targets, .. } => {
                let color: Vec<usize> = targets.color.iter().map(|t| Rc::as_ptr(t) as usize).collect();
                format!("{:?} {vertex:?} {color:?} {:?}", root(r), targets.depth.as_ref().map(Rc::as_ptr))
            }
            _ => unreachable!(),
        })
        .collect()
}

fn kept<B: DescriptorBackend>(host: &NativeHost<B>) -> [usize; 4] {
    let room = host.command_room.borrow();
    [room.roots.len(), room.words.len(), room.vertex.len(), room.color.len()]
}

#[test]
fn commands_made_in_the_memory_of_those_that_ran_hold_only_their_own() {
    let host = NativeHost::new(Capture::default());
    let heaps = [1, 2, 3].map(|i| host.heap(HeapKind::Resource, i * 0x10_0000, 8).unwrap());
    let textures = [1, 2, 3, 4, 5, 6].map(|i| Rc::new(TextureDesc::d2(Format::Rgba8Unorm, i, 4)));
    let mut r = Random(0x9e37_79b9_7f4a_7c15);
    // Lists that did not run yet, or that something else holds, and what they were made to hold.
    let mut lists: Vec<(Rc<NativeList<Capture>>, Vec<String>)> = Vec::new();
    let mut again = 0;
    for step in 0..1500 {
        let (mut made, mut plain) = (NativeList::default(), NativeList::default());
        let before = kept(&host);
        for _ in 0..r.below(12) {
            let roots: Vec<Option<Root<Capture>>> = (0..r.below(6))
                .map(|_| match r.below(5) {
                    0 => None,
                    1 => Some(Root::View(r.below(1 << 30) as u64)),
                    2 => Some(Root::Table(heaps[r.below(3)].clone(), r.below(8))),
                    _ => Some(Root::Constants((0..r.below(20)).map(|_| r.below(1 << 20) as u32).collect())),
                })
                .collect();
            let root = host.command_roots(roots.iter().map(|root| root.as_ref().map(RootRef::from_root)));
            if r.below(3) == 0 {
                made.cmds.push(dispatch(root));
                plain.cmds.push(dispatch(roots));
                continue;
            }
            let vertex: Streams = (0..r.below(4)).map(|slot| (slot, r.below(1 << 30) as u64, r.below(900) as u32)).collect();
            let targets = Targets {
                color: (0..r.below(5)).map(|_| textures[r.below(6)].clone()).collect(),
                depth: (r.below(2) == 0).then(|| textures[r.below(6)].clone()),
            };
            made.cmds.push(draw(root, host.command_vertex(&vertex), host.command_targets(&targets)));
            plain.cmds.push(draw(roots, vertex, targets));
        }
        again += (0..4).filter(|&kind| kept(&host)[kind] < before[kind]).count();
        lists.push((Rc::new(made), told(&plain)));
        for (list, said) in &lists {
            assert_eq!(&told(list), said, "step {step}");
        }
        while lists.len() > r.below(9) {
            let (list, said) = lists.swap_remove(r.below(lists.len()));
            // Run again later, as something else holds it.
            if r.below(4) == 0 {
                lists.push((list.clone(), said));
            }
            host.keep_commands(vec![list]);
        }
    }
    assert!(again > 3000 && kept(&host).iter().all(|&n| n > 20), "{again} {:?}", kept(&host));
}

#[test]
fn a_submission_that_ran_leaves_its_lists_for_the_next() {
    let mut title = Title::new(Recording::default(), Arc::default());
    let mut list = NativeList::default();
    list.set_compute_pipeline(&Rc::new(ComputePso { pso: (), threads: [1; 3], binding: None }));
    list.set_compute_root_constants(0, &[7; 4]);
    list.dispatch(1, 1, 1).unwrap();
    title.submit_synced(1, vec![(list, Vec::new())]);
    assert_eq!(kept(&title.host), [1, 1, 0, 0]);
}
