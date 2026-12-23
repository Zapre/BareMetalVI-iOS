//! Random submissions with the buffers of those before, and with none.
use super::*;
use crate::native::list::{Binding, ComputePso, NativeList, StageHeapAccess, StageHeapElem, View};
use crate::native::vertex_tests::{Capture, aliased_pool};
use baremetal_backend::resources::Topology;
use baremetal_shader::RootType;
use baremetal_shader::emit::UserData;

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) % n as u64) as usize
    }
}

/// A stage that reads `dwords` constants of root parameter 0 and the first `views` of root views 1
/// to 3, and title memory if asked. With 4, 12 or 20 constants it reads two entries of the resource
/// heap, else maybe all.
fn stage(dwords: usize, views: u8, memory: bool, ps: Option<Rc<Binding>>) -> Rc<Binding> {
    Rc::new(Binding {
        dwords,
        user_data: (0..dwords as u32).map(|i| UserData { index: i, slot: 0, root: RootType::Constants, dword: i }).collect(),
        views: (0..views).map(|v| (1 + v, View::Cbv)).collect(),
        memory,
        ps,
        heap_access: if dwords % 8 == 4 {
            let bounded = [1, 5].map(|index| StageHeapElem::Fixed { index, writes: false }).to_vec();
            StageHeapAccess { unbounded: false, unbounded_writes: false, bounded }
        } else {
            StageHeapAccess::default()
        },
        ..Binding::default()
    })
}

/// The addresses of the kept allocations, by kind.
fn kept(room: &Room<Capture>) -> [Vec<usize>; 5] {
    let mut kept = [
        room.args.iter().map(|v| v.as_ptr() as usize).collect::<Vec<_>>(),
        room.bufs.iter().map(|v| v.as_ptr() as usize).collect(),
        room.vertex.iter().map(|v| v.as_ptr() as usize).collect(),
        room.resources.iter().map(|v| v.as_ptr() as usize).collect(),
        room.streams.iter().map(|v| v.as_ptr() as usize).collect(),
    ];
    kept.iter_mut().for_each(|k| k.sort_unstable());
    kept
}

/// The backend is given the same whatever the submissions before left, and the same submission
/// again takes no new allocation for any of it.
#[test]
fn a_submission_takes_the_buffers_of_the_one_before_and_nothing_of_what_they_held() {
    let h = NativeHost::new(Capture::default());
    let memory = vec![0u8; 0x10_0000];
    let title = aliased_pool(&h, &memory);
    let heap = h.heap(HeapKind::Resource, 0x5000, 8).unwrap();
    let target = Rc::new(TextureDesc::d2(Format::Rgba8Unorm, 4, 4));
    let mut r = Random(0x9e37_79b9_7f4a_7c15);
    let bindings: Vec<_> = (0..24usize)
        .map(|i| {
            let ps = (i % 3 == 0).then(|| stage(4 * (i % 5), (i % 2) as u8, i % 4 == 0, None));
            stage(4 * (i % 7), (i % 4) as u8, i % 5 == 0, ps)
        })
        .collect();
    let compute: Vec<_> = (bindings.iter())
        .map(|b| Rc::new(ComputePso { pso: (), threads: [1; 3], binding: Some((**b).clone()) }))
        .collect();
    let (mut draws, mut dispatches, mut refused) = (0, 0, 0);
    for step in 0..400 {
        let mut l = NativeList::default();
        l.set_heaps(Some(&heap), None);
        l.set_render_targets(std::slice::from_ref(&target), None);
        l.set_graphics_pipeline(&Rc::default(), Topology::Triangles);
        for _ in 0..r.below(30) {
            let words: Vec<u32> = (0..r.below(30)).map(|_| r.below(1 << 30) as u32).collect();
            let at = |r: &mut Random| title + r.below(0xf_0000) as u64 / 16 * 16;
            let of = r.below(bindings.len());
            if r.below(3) > 0 {
                l.set_graphics_binding((r.below(8) > 0).then(|| bindings[of].clone()));
                l.set_graphics_root_constants(0, &words);
                (1..4).for_each(|slot| l.set_graphics_root_view(slot, at(&mut r)));
                (0..r.below(4)).for_each(|slot| l.set_vertex_buffer(slot, at(&mut r)));
                l.draw_instanced(3, 1, 0, 0).unwrap();
                draws += 1;
            } else {
                l.set_compute_pipeline(&compute[of]);
                l.set_compute_root_constants(0, &words);
                (1..4).for_each(|slot| l.set_compute_root_view(slot, at(&mut r)));
                l.dispatch(1, 1, 1).unwrap();
                dispatches += 1;
            }
            if r.below(9) == 0 {
                l.fill(at(&mut r), 16, 1);
            }
        }
        let refuse = r.below(10) == 0;
        refused += usize::from(refuse);
        *h.backend.refuse.borrow_mut() = refuse.then(|| (false, Vec::new()));
        assert_eq!(h.execute(&(), &[&l], &[], &[]).is_err(), refuse);
        *h.backend.refuse.borrow_mut() = None;
        h.backend.work.take();
        h.execute(&(), &[&l], &[], &[]).unwrap();
        let with = h.backend.work.take();
        let before = kept(&h.room.borrow());
        let nothing_left = |room: &Room<Capture>| room.preps.is_empty() && room.heap_ranges.is_empty();
        assert!(nothing_left(&h.room.borrow()), "step {step}: the next submission starts with none of these");
        h.execute(&(), &[&l], &[], &[]).unwrap();
        assert_eq!(h.backend.work.take(), with, "step {step}, again");
        assert_eq!(kept(&h.room.borrow()), before, "step {step}: every allocation came from the one before");
        let room = h.room.take();
        h.execute(&(), &[&l], &[], &[]).unwrap();
        assert_eq!(h.backend.work.take(), with, "step {step}, with nothing kept");
        h.room.replace(room);
    }
    assert!(kept(&h.room.borrow()).iter().all(|k| k.len() > 10), "something is kept of each kind");
    assert!(h.room.borrow().heap_ranges.capacity() > 10, "stages with heap ranges ran");
    assert!(h.unmapped() == 0 && draws > 3000 && dispatches > 1500 && refused > 20, "{} {draws} {dispatches} {refused}", h.unmapped());
}
