//! The translator's own counted mesh program (`native::synthetic::counted_mesh_code`), run on
//! integers by the test executor (`bitcode/execute.rs`): the triangles it leaves, with their
//! vertices' values, are the ones it says it draws.

use std::cell::RefCell;
use std::collections::BTreeMap;

use super::bitcode::{MeshCall, TestProgram};
use super::lower::Lowered;
use super::{MeshFit, Options};
use crate::native::HwStage;
use crate::native::synthetic::{self, COUNTED_MOST, counted_triangle};

/// What the last mesh program lowered on this thread says of itself.
pub(super) struct Made {
    barriers: usize,
    counts: Vec<(String, Vec<Option<i64>>)>,
    program: TestProgram,
}

thread_local! {
    static MADE: RefCell<Option<Made>> = const { RefCell::new(None) };
}

/// `emit_fast`'s hook, in test builds: keeps what a mesh program's lowering says of itself.
pub(super) fn made(stage: HwStage, mut l: Lowered) -> Lowered {
    if stage == HwStage::Ms
        && let Some(program) = l.values.take()
    {
        let made = Made {
            barriers: l.barriers,
            counts: l.mesh_count_calls.clone(),
            program,
        };
        MADE.with(|m| *m.borrow_mut() = Some(made));
    }
    l
}

/// The native host's options.
fn options(index_bounds: bool) -> Options {
    Options {
        wave32_host: true,
        zero_copy_memory: true,
        mesh_index_bounds: index_bounds,
        ..Default::default()
    }
}

/// `container`'s mesh program translated (as `fit`'s pass, if a pass of a split), validated
/// where there is a validator.
fn translated(container: &[u8], options: Options, fit: MeshFit) -> Made {
    let shader = super::translate_kept(container, options, None, Some(HwStage::Ms), fit).unwrap();
    validate(&shader.dxil);
    MADE.with(|m| m.borrow_mut().take())
        .expect("a mesh program was lowered")
}

/// `dxil.dll`'s verdict on the module, where there is one: the rules of mesh programs (one
/// `SetMeshOutputCounts`, dominating every output write) are the module's. The validator checks
/// the module first and the container's parts only once the module has passed (a call put after
/// a write is refused as "Non-Dominating SetMeshOutputCounts call", and nothing else is said),
/// and its own idea of `PSV0` differs from the translator's for a mesh program with parameters:
/// that mismatch alone means the module passed.
fn validate(dxil: &[u8]) {
    #[cfg(windows)]
    match super::validator::Validator::load(super::validator::Validator::default_path().as_deref())
    {
        Ok(mut v) => {
            if let Err(e) = v.validate(&mut dxil.to_vec()) {
                let parts = |l: &&str| {
                    l.contains("PSVRuntimeInfo") || l.contains("Pipeline State Validation")
                };
                let errors: Vec<&str> = e.lines().filter(|l| l.contains("error:")).collect();
                assert!(
                    !errors.is_empty() && errors.iter().all(parts),
                    "DXIL validation failed: {e}"
                );
            }
        }
        Err(_) => eprintln!("no dxil.dll; validation skipped"),
    }
    let _ = dxil;
}

/// The mesh a run leaves behind.
#[derive(Debug, Default, PartialEq)]
struct Mesh {
    vertices: u32,
    primitives: u32,
    /// The last corners each primitive was given.
    corners: BTreeMap<u32, [u32; 3]>,
    /// The last value of each channel stored: (vertex, output, channel).
    stored: BTreeMap<(u32, u32, u32), u32>,
}

/// A vertex as [`drawn`] gives it: the (output, channel, value) of everything stored for it.
type Vertex = Vec<(u32, u32, u32)>;

/// Runs `made` with root constants `user` in a group of 128 threads and gathers its mesh. Checks
/// what DXIL asks: every thread sets the counts, all the same, each before it writes anything,
/// and nothing is written or named at or past them.
fn mesh_of(made: &Made, user: &[u32], reverse: bool) -> Mesh {
    let threads = COUNTED_MOST as usize;
    let run = made.program.run_with_user_data(threads, &[], reverse, user);
    let mut mesh = Mesh::default();
    let mut set = vec![None; threads];
    for &(thread, call) in &run.mesh {
        match call {
            MeshCall::Counts {
                vertices,
                primitives,
            } => {
                assert!(
                    set[thread].replace((vertices, primitives)).is_none(),
                    "thread {thread} sets the counts twice"
                );
            }
            MeshCall::Indices { primitive, corners } => {
                let (vertices, primitives) =
                    set[thread].expect("a primitive written before the counts are set");
                assert!(
                    primitive < primitives,
                    "primitive {primitive} of {primitives} written"
                );
                assert!(
                    corners.iter().all(|&c| c < vertices),
                    "primitive {primitive}: {corners:?} of {vertices} vertices"
                );
                assert_eq!(
                    primitive as usize, thread,
                    "a lane writes its own primitive"
                );
                mesh.corners.insert(primitive, corners);
            }
            MeshCall::Store {
                primitive,
                element,
                col,
                bits,
                at,
            } => {
                let (vertices, _) =
                    set[thread].expect("an output stored before the counts are set");
                assert!(!primitive, "the program has no per-primitive output");
                assert!(at < vertices, "vertex {at} of {vertices} stored");
                mesh.stored.insert((at, element, col), bits);
            }
        }
    }
    let counts: Vec<(u32, u32)> = set.iter().flatten().copied().collect();
    assert_eq!(counts.len(), threads, "every thread sets the counts");
    assert!(
        counts.iter().all(|&c| c == counts[0]),
        "every thread sets the same counts: {counts:?}"
    );
    (mesh.vertices, mesh.primitives) = counts[0];
    mesh
}

/// The triangles a mesh draws, in primitive order: for each, what is stored for its three
/// corners, which is the picture whatever the corners' numbers are. A primitive inside the count
/// must have been given corners (all 0 is a culled one), and a corner of a drawn one must be a
/// vertex with `channels` channels stored.
fn drawn(mesh: &Mesh, channels: usize) -> Vec<[Vertex; 3]> {
    (0..mesh.primitives)
        .filter_map(|primitive| {
            let corners = *mesh
                .corners
                .get(&primitive)
                .unwrap_or_else(|| panic!("primitive {primitive} was never written"));
            (corners != [0; 3]).then(|| {
                corners.map(|vertex| {
                    let values: Vertex = mesh
                        .stored
                        .range((vertex, 0, 0)..(vertex + 1, 0, 0))
                        .map(|(&(_, e, c), &x)| (e, c, x))
                        .collect();
                    assert_eq!(
                        values.len(),
                        channels,
                        "vertex {vertex} of primitive {primitive}: {values:?}"
                    );
                    values
                })
            })
        })
        .collect()
}

/// What [`synthetic::counted_mesh_code`] says it draws for these counts, as [`drawn`] gives it:
/// the integer program stores parameter 0 (output 0) as (n + 1, column, row, n) and the position
/// (output 1) as (column, row, n, n).
fn expected(vertices: u32, primitives: u32) -> Vec<[Vertex; 3]> {
    let most = COUNTED_MOST;
    if vertices == 0 || primitives == 0 || vertices > most || primitives > most {
        return Vec::new();
    }
    let vertex = |n: u32| {
        let (column, row) = (n & 15, n >> 4);
        vec![
            (0, 0, n + 1),
            (0, 1, column),
            (0, 2, row),
            (0, 3, n),
            (1, 0, column),
            (1, 1, row),
            (1, 2, n),
            (1, 3, n),
        ]
    };
    (0..primitives)
        .filter_map(|n| counted_triangle(n, vertices))
        .map(|corners| corners.map(vertex))
        .collect()
}

/// Counts at and around every edge: none, one, a row, a middle, the most, and past it.
const COUNTS: [(u32, u32); 14] = [
    (0, 0),
    (0, 9),
    (9, 0),
    (1, 1),
    (1, 128),
    (128, 1),
    (17, 1),
    (18, 2),
    (33, 17),
    (77, 50),
    (128, 128),
    (129, 5),
    (5, 129),
    (4000, 70000),
];

/// The program declares the maxima and reads three first lanes across the host's two waves (the
/// flag and the two counts): two group barriers a read. For every count, with and without the
/// corner check, whichever host wave arrives first, it leaves the triangles it says it draws.
#[test]
fn the_counted_program_draws_what_it_says() {
    let container = synthetic::counted_mesh(None, false);
    for index_bounds in [false, true] {
        let made = translated(&container, options(index_bounds), MeshFit::default());
        assert_eq!(made.counts.len(), 1);
        assert_eq!(
            made.counts[0].1[1..],
            [Some(128), Some(128)],
            "the declared maxima"
        );
        assert_eq!(made.barriers, 6);
        for (vertices, primitives) in COUNTS {
            for reverse in [false, true] {
                let mesh = mesh_of(&made, &[vertices, primitives], reverse);
                assert_eq!((mesh.vertices, mesh.primitives), (128, 128));
                assert_eq!(
                    drawn(&mesh, 8),
                    expected(vertices, primitives),
                    "{vertices} {primitives} {index_bounds} {reverse}"
                );
            }
        }
    }
    // The float program (the one a GPU draws) is the same program to the translator.
    let floats = translated(
        &synthetic::counted_mesh(Some((77, 50)), true),
        options(true),
        MeshFit::default(),
    );
    assert_eq!(floats.barriers, 6);
}
