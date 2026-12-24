//! The trace of what the chip has for a program (`textures/trace_inputs.rs`). The recording backend
//! runs no copies, so the trace's own textures are filled by hand.

use super::*;
use crate::native::host::mirror_tests::Recording;
use crate::native::list::ComputePso;
use crate::native::memory::{PoolInfo, PoolObserver, PoolTable};
use std::sync::Arc;

const PROGRAM: &str = "8e9fa5ede09d77c5";

struct Scene {
    t: Title<Recording>,
    memory: Vec<u8>,
    records: Box<[[u32; 8]; 2]>,
}

impl Scene {
    fn new(programs: &str) -> Self {
        let memory = vec![0x11u8; 1 << 17];
        let pool = PoolInfo { id: 1, base: memory.as_ptr() as usize, len: memory.len(), memory_entry: None };
        let pools = Arc::new(PoolTable::default());
        pools.pool_created(&pool);
        pools.mapped(pool.base, pool.len, &pool, 0);
        let mut t = Title::new(Recording::default(), pools);
        t.inputs = Inputs::new(programs);
        t.host.backend.keep_steps.set(true);
        let records = Box::new([[0u32; 8]; 2]);
        let at = memory.as_ptr() as u64;
        crate::descriptor::create_cbv(std::ptr::null(), &[at as u32, (at >> 32) as u32, 64, 0], records[0].as_ptr() as u64);
        Self { t, memory, records }
    }

    fn list(&self, reads: Reads) -> NativeList<Recording> {
        let heap = self.t.host.heap(HeapKind::Resource, self.records.as_ptr() as u64, 2).unwrap();
        let binding = Binding { name: format!("compute {PROGRAM}").into(), reads, table_entries: vec![(1, 2)], ..Binding::default() };
        let mut list = NativeList::default();
        list.set_compute_pipeline(&Rc::new(ComputePso { pso: (), threads: [8, 8, 1], binding: Some(binding) }));
        list.set_compute_root_constants(0, &[7]);
        list.set_compute_root_table(1, &heap, 0);
        list.dispatch(2, 3, 1).unwrap();
        list
    }
}

fn kinds(list: &NativeList<Recording>) -> Vec<&'static str> {
    let kind = |c: &Cmd<Recording>| match c {
        Cmd::Dispatch { .. } => "dispatch",
        Cmd::CopyBufferToTexture { .. } => "buffer",
        Cmd::CopyTexture { .. } => "texture",
        _ => "other",
    };
    list.cmds.iter().map(kind).collect()
}

#[test]
fn off_nothing_is_added() {
    for programs in ["", "xyz", "947b28df8f05e62f"] {
        let mut s = Scene::new(programs);
        let mut list = s.list(Reads::Often);
        s.t.trace_inputs(std::iter::once(&mut list));
        assert_eq!(kinds(&list), ["dispatch"]);
        assert!(s.t.inputs.looks.is_empty());
    }
}

/// The copy stands before the command, once in 64 pictures (the picture does not move here), and for
/// a tile's copy every time, as many as there is room for.
#[test]
fn a_named_program_gets_its_copies() {
    for (reads, looks) in [(Reads::Often, 1), (Reads::Tile, MOST)] {
        let mut s = Scene::new("947b28df8f05e62f, 8E9FA5EDE09D77C5");
        let mut lists = Vec::new();
        for n in 0..MOST + 3 {
            let mut list = s.list(reads);
            s.t.trace_inputs(std::iter::once(&mut list));
            let copied = n < looks;
            assert_eq!(kinds(&list), if copied { vec!["buffer", "dispatch"] } else { vec!["dispatch"] }, "{n}");
            lists.push(list);
        }
        assert_eq!(s.t.inputs.looks.len(), looks);
        assert!(s.t.inputs.looks[0].what.contains("groups=[2, 3, 1] root0=[7]"), "{}", s.t.inputs.looks[0].what);
    }
}

/// The line comes when the list has run and the chip is done, and says where memory is another.
#[test]
fn the_line_waits_for_the_chip() {
    let mut s = Scene::new(PROGRAM);
    let mut list = s.list(Reads::Often);
    s.t.trace_inputs(std::iter::once(&mut list));
    s.t.host.backend.work.set(Some((5, 4)));
    s.t.say_inputs();
    assert_eq!((s.t.inputs.looks.len(), s.t.inputs.looks[0].mark), (1, None), "not run yet");
    let mut chip = s.memory[..64].to_vec();
    chip[8] = 0;
    let copy = s.t.inputs.looks[0].parts[0].before.clone();
    s.t.host.backend.texels.borrow_mut().insert((*copy, 0, 0), chip);
    drop((copy, list));
    s.memory.fill(0x22);
    s.t.say_inputs();
    assert_eq!(s.t.inputs.looks[0].mark, Some(Some(5)), "in the work of that mark");
    let said = line(&s.t.host.backend, &s.t.inputs.looks[0]);
    assert!(said.contains("zeros=0/16 OTHER 1 from 2: chip 11111100 memory 11111111"), "as of the submission: {said}");
    s.t.host.backend.work.set(Some((9, 6)));
    s.t.say_inputs();
    assert!(s.t.inputs.looks.is_empty());
    assert_eq!(s.t.inputs.lines, 1);
}

#[test]
fn what_differs_is_said_in_units() {
    assert_eq!(compared(&[1, 2, 3, 4], &[1, 2, 3, 4], 2), "equal");
    assert_eq!(compared(&[1, 2, 0, 0, 5, 6], &[1, 2, 3, 4, 5, 7], 2), "OTHER 2 from 1: chip 0000 memory 0403");
}
