//! `Options::mesh_counts` (`lower/mesh_counts.rs`): a mesh program sets the output counts its
//! allocation request carries, and reads a first lane every lane of the wave agrees on without
//! an exchange between host waves. Our own program (`native::synthetic::counted_mesh_code`), run
//! on integers by the test executor (`bitcode/execute.rs`) with the option off and on: the two
//! must leave the same triangles with the same vertices.

use std::cell::RefCell;
use std::collections::BTreeMap;

use super::bitcode::{MeshCall, TestProgram};
use super::lower::{Lowered, MESH_COUNTS_DECLARED};
use super::{MESH_SPLIT_PASSES, MeshFit, MeshSplit, Options};
use crate::native::HwStage;
use crate::native::synthetic::{
    self, COUNTED_MOST, Element, counted_mesh_code, counted_triangle, row_elements,
};

/// What the last mesh program lowered on this thread says of itself.
pub(super) struct Made {
    barriers: usize,
    counts: Vec<(String, Vec<Option<i64>>)>,
    kept: Option<&'static str>,
    own_reads: usize,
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
            kept: l.mesh_counts_kept,
            own_reads: l.mesh_own_reads,
            program,
        };
        MADE.with(|m| *m.borrow_mut() = Some(made));
    }
    l
}

const NOT_SHOWN: &str = "counts not shown to be the same in every thread of the group";

/// The native host's options, with the option `on` or off.
fn options(on: bool, index_bounds: bool) -> Options {
    Options {
        wave32_host: true,
        zero_copy_memory: true,
        mesh_counts: on,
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
/// and its own idea of `PSV0` differs from the translator's for a mesh program with parameters,
/// with the option or without: that mismatch alone means the module passed.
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

/// A container of `code`, a variant of the counted program with its counts in the code: no root
/// constants, the counted program's outputs and then `more`.
fn container(code: &[u32], more: &[Element]) -> Vec<u8> {
    let most = COUNTED_MOST as u16;
    let mut outputs = row_elements(1, false, true);
    outputs.extend_from_slice(more);
    synthetic::mesh(code, 1, most, most, most, &outputs)
}

/// `code` with `words` put in right after its first run of `after`.
fn inserted(code: &[u32], after: &[u32], words: &[u32]) -> Vec<u32> {
    let at = code
        .windows(after.len())
        .position(|w| w == after)
        .expect("the instruction to insert after")
        + after.len();
    [&code[..at], words, &code[at..]].concat()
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

/// What [`counted_mesh_code`] says it draws for these counts, as [`drawn`] gives it: the integer
/// program stores parameter 0 (output 0) as (n + 1, column, row, n) and the position (output 1)
/// as (column, row, n, n).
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

/// The counts the program asks for: its own, or one vertex and one primitive when either is 0 or
/// past the most a group has.
fn asked(vertices: u32, primitives: u32) -> (u32, u32) {
    let inside = |n: u32| (1..=COUNTED_MOST).contains(&n);
    if inside(vertices) && inside(primitives) {
        (vertices, primitives)
    } else {
        (1, 1)
    }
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

/// With the option the program sets the counts its request carries, in one call, and none of its
/// three first-lane reads (the flag and the two counts) is exchanged between host waves: no group
/// barrier is left. Without it, the declared maxima and two barriers a read.
#[test]
fn a_mesh_program_sets_the_counts_its_request_carries_and_exchanges_nothing() {
    let container = synthetic::counted_mesh(None, false);
    let off = translated(&container, options(false, true), MeshFit::default());
    assert_eq!(off.counts.len(), 1);
    assert_eq!(
        off.counts[0].1[1..],
        [Some(128), Some(128)],
        "the declared maxima"
    );
    assert_eq!((off.barriers, off.own_reads, off.kept), (6, 0, None));
    let on = translated(&container, options(true, true), MeshFit::default());
    assert_eq!(on.counts.len(), 1, "one call");
    assert_eq!(
        on.counts[0].1[1..],
        [None, None],
        "the counts are the program's values, not constants"
    );
    assert_eq!((on.barriers, on.own_reads, on.kept), (0, 3, None));
    // The float program (the one drawn on a GPU) is the same program to the option.
    let floats = translated(
        &synthetic::counted_mesh(Some((77, 50)), true),
        options(true, true),
        MeshFit::default(),
    );
    assert_eq!(
        (
            floats.counts[0].1[1..].to_vec(),
            floats.barriers,
            floats.own_reads,
            floats.kept
        ),
        (vec![None, None], 0, 3, None)
    );
}

/// An exchange's group barriers also order a program's LDS between the two host waves of a
/// console wave, and nothing else does in a mesh program: a program that declares LDS keeps its
/// exchanges with the option, and with them its barriers. Its counts are still its own, and it
/// draws what it draws without the option.
#[test]
fn a_mesh_program_with_lds_keeps_its_exchanges() {
    let container = synthetic::counted_mesh_lds(None, false, 256);
    let off = translated(&container, options(false, true), MeshFit::default());
    let on = translated(&container, options(true, true), MeshFit::default());
    assert_eq!((off.barriers, off.own_reads, off.kept), (6, 0, None));
    assert_eq!((on.barriers, on.own_reads, on.kept), (6, 0, None));
    assert_eq!(on.counts.len(), 1, "one call");
    assert_eq!(on.counts[0].1[1..], [None, None], "the program's own counts");
    for (vertices, primitives) in COUNTS {
        for reverse in [false, true] {
            let was = mesh_of(&off, &[vertices, primitives], reverse);
            let now = mesh_of(&on, &[vertices, primitives], reverse);
            assert_eq!((now.vertices, now.primitives), asked(vertices, primitives));
            assert_eq!(drawn(&now, 8), drawn(&was, 8), "{vertices} {primitives} {reverse}");
        }
    }
}

/// The picture is the same with the option off and on, for every count, with and without the
/// corner check, whichever host wave arrives first: the triangles and their vertices' values.
/// And it is what the program says it draws.
#[test]
fn a_mesh_program_draws_the_same_triangles_with_its_own_counts() {
    let container = synthetic::counted_mesh(None, false);
    for index_bounds in [false, true] {
        let off = translated(&container, options(false, index_bounds), MeshFit::default());
        let on = translated(&container, options(true, index_bounds), MeshFit::default());
        for (vertices, primitives) in COUNTS {
            for reverse in [false, true] {
                let was = mesh_of(&off, &[vertices, primitives], reverse);
                let now = mesh_of(&on, &[vertices, primitives], reverse);
                assert_eq!((was.vertices, was.primitives), (128, 128));
                assert_eq!(
                    (now.vertices, now.primitives),
                    asked(vertices, primitives),
                    "{vertices} {primitives}"
                );
                let picture = drawn(&now, 8);
                assert_eq!(
                    picture,
                    drawn(&was, 8),
                    "{vertices} {primitives} {index_bounds} {reverse}"
                );
                assert_eq!(
                    picture,
                    expected(vertices, primitives),
                    "{vertices} {primitives}"
                );
                // Every primitive inside the count is its lane's, culled or not; none past it is.
                assert_eq!(
                    now.corners.len() as u32,
                    now.primitives,
                    "{vertices} {primitives}"
                );
            }
        }
    }
}

/// A pass of a split (`MeshSplit`) declares the vertices it stores of those the program asked
/// for: all of them before its block, none of its block, and those after it moved down. Each
/// pass draws the same triangles with the option as without, and the four passes together draw
/// the program's triangles, each once.
#[test]
fn a_pass_of_a_split_counts_the_vertices_it_stores() {
    let container = synthetic::counted_mesh(None, false);
    let excluded = 8u16;
    let passes: Vec<(Made, Made)> = (0..MESH_SPLIT_PASSES)
        .map(|pass| {
            let fit = MeshFit {
                reorder: false,
                split: Some(MeshSplit { pass, excluded }),
            };
            (
                translated(&container, options(false, true), fit),
                translated(&container, options(true, true), fit),
            )
        })
        .collect();
    for (vertices, primitives) in COUNTS {
        let mut all = Vec::new();
        for (pass, (off, on)) in passes.iter().enumerate() {
            let was = mesh_of(off, &[vertices, primitives], false);
            let now = mesh_of(on, &[vertices, primitives], true);
            assert_eq!(
                (was.vertices, was.primitives),
                (128 - u32::from(excluded), 128)
            );
            let (asked_vertices, asked_primitives) = asked(vertices, primitives);
            let first = pass as u32 * u32::from(excluded);
            let stored = asked_vertices - asked_vertices.saturating_sub(first).min(excluded.into());
            let counts = (stored, if stored == 0 { 0 } else { asked_primitives });
            assert_eq!(
                (now.vertices, now.primitives),
                counts,
                "{vertices} {primitives} pass {pass}"
            );
            let picture = drawn(&now, 8);
            assert_eq!(
                picture,
                drawn(&was, 8),
                "{vertices} {primitives} pass {pass}"
            );
            all.extend(picture);
        }
        let mut whole = expected(vertices, primitives);
        all.sort();
        whole.sort();
        assert_eq!(all, whole, "{vertices} {primitives}");
    }
}

/// A program that exports clip distances gives each vertex below its count the default position
/// and distances right after the counts are set, and no vertex past it anything.
#[test]
fn a_mesh_program_with_clip_distances_defines_the_vertices_inside_its_count() {
    let clip = Element {
        name: "SV_ClipDistance",
        index: 0,
        kind: 6,
        row: 2,
        col: 0,
        cols: 2,
    };
    for (vertices, primitives) in [(1u16, 1u16), (40, 30), (128, 128), (0, 7)] {
        let container = container(
            &counted_mesh_code(Some((vertices, primitives)), false),
            std::slice::from_ref(&clip),
        );
        let off = translated(&container, options(false, true), MeshFit::default());
        let on = translated(&container, options(true, true), MeshFit::default());
        assert_eq!((on.kept, on.barriers, on.own_reads), (None, 0, 3));
        let (was, now) = (mesh_of(&off, &[], false), mesh_of(&on, &[], false));
        let (asked_vertices, asked_primitives) = asked(vertices.into(), primitives.into());
        assert_eq!(
            (now.vertices, now.primitives),
            (asked_vertices, asked_primitives)
        );
        // The position (output 1) and both distances (output 2) of every vertex inside the count.
        for vertex in 0..asked_vertices {
            for (output, channels) in [(1, 4), (2, 2)] {
                for channel in 0..channels {
                    assert!(
                        now.stored.contains_key(&(vertex, output, channel)),
                        "vertex {vertex}: {output}.{channel}"
                    );
                }
            }
            assert_eq!(now.stored[&(vertex, 2, 0)], 0, "a distance of 0");
        }
        assert_eq!(
            was.stored.keys().filter(|k| k.1 == 2).count(),
            2 * 128,
            "every lane's, without the option"
        );
        assert_eq!(
            now.stored.keys().filter(|k| k.1 == 2).count() as u32,
            2 * asked_vertices
        );
        assert_eq!(drawn(&now, 10), drawn(&was, 10), "{vertices} {primitives}");
        assert_eq!(
            drawn(&now, 10).len(),
            expected(vertices.into(), primitives.into()).len()
        );
    }
}

/// A count that is the first lane of a value each lane makes for itself (the column, here) is a
/// wave's, not shown to be the group's: that read keeps its exchange and the program its declared
/// maxima. The flag and the counts selected from it are then the same in every lane of a wave,
/// so their reads still need no exchange.
#[test]
fn a_count_read_from_a_lane_of_its_own_keeps_its_exchange_and_the_declared_maxima() {
    let code = counted_mesh_code(Some((77, 50)), false);
    // v_lshrrev_b32 v2, 4, v0; then v_readfirstlane_b32 s0, v1
    let code = inserted(&code, &[0x2C04_0084], &[0x7E00_0501]);
    let container = container(&code, &[]);
    let off = translated(&container, options(false, true), MeshFit::default());
    let on = translated(&container, options(true, true), MeshFit::default());
    assert_eq!((off.barriers, off.own_reads, off.kept), (8, 0, None));
    assert_eq!(
        (on.barriers, on.own_reads, on.kept),
        (2, 3, Some(NOT_SHOWN))
    );
    assert_eq!(on.counts[0].1[1..], [Some(128), Some(128)]);
    assert_eq!(
        drawn(&mesh_of(&on, &[], false), 8),
        drawn(&mesh_of(&off, &[], true), 8)
    );
}

/// The wave's index is one value in a console wave and another in the next: a count made of it
/// needs no exchange to read, and is not the group's.
#[test]
fn a_count_made_of_the_wave_index_is_a_waves_and_not_the_groups() {
    let code = counted_mesh_code(Some((77, 50)), false);
    // s_bfe_u32 s2, s3, 0x40018; then s_mov_b32 s0, s2
    let code = inserted(&code, &[0x9382_FF03, 0x0004_0018], &[0xBE80_0302]);
    let container = container(&code, &[]);
    let on = translated(&container, options(true, true), MeshFit::default());
    assert_eq!(
        (on.barriers, on.own_reads, on.kept),
        (0, 3, Some(NOT_SHOWN))
    );
    assert_eq!(on.counts[0].1[1..], [Some(128), Some(128)]);
    let off = translated(&container, options(false, true), MeshFit::default());
    assert_eq!(
        drawn(&mesh_of(&on, &[], false), 8),
        drawn(&mesh_of(&off, &[], true), 8)
    );
}

/// A program without a request, or whose counts the lanes select under a mask of their own, keeps
/// the declared maxima, and says why.
#[test]
fn a_program_whose_counts_cannot_be_had_keeps_the_declared_maxima() {
    let code = counted_mesh_code(Some((77, 50)), false);
    // The request made a no-op: s_sendmsg of another message (MSG_INTERRUPT, 1).
    let silent: Vec<u32> = code
        .iter()
        .map(|&w| if w == 0xBF90_0009 { 0xBF90_0001 } else { w })
        .collect();
    let on = translated(
        &container(&silent, &[]),
        options(true, true),
        MeshFit::default(),
    );
    assert_eq!(
        (on.kept, on.counts[0].1[1..].to_vec()),
        (Some("no allocation request"), vec![Some(128), Some(128)])
    );
    assert_eq!(on.own_reads, 3, "the reads are still the lanes' own");
    // The vertex count selected under a compare of the lane: v_cndmask_b32 v21, s0, 1, vcc after
    // v_cmp_gt_u32 vcc, 5, v0 (in place of the select under the all-or-nothing mask).
    let select = [0xD501_0015, 0x0011_0200];
    let own = [0x7D88_0085, 0xD501_0015, 0x01A9_0200];
    let at = code
        .windows(2)
        .position(|w| w == select)
        .expect("the vertex count's select");
    let per_lane = [&code[..at], &own[..], &code[at + 2..]].concat();
    let on = translated(
        &container(&per_lane, &[]),
        options(true, true),
        MeshFit::default(),
    );
    assert_eq!(
        (on.kept, on.own_reads, on.barriers),
        (Some(NOT_SHOWN), 2, 2),
        "that count's read is exchanged"
    );
}

/// A loop before the request whose stopped lanes return (its exit test is on a branch of its
/// body, so the loop limit's stop has no exit of the loop to take) would leave the call out of
/// their path, and their primitives unwritten inside the count: the program keeps the declared
/// maxima. A loop that ends in its own test sends a stopped lane on through the call.
#[test]
fn a_loop_whose_stopped_lanes_return_keeps_the_declared_maxima() {
    let code = counted_mesh_code(Some((77, 50)), false);
    let branchy = [
        0xB01C_0000, // s_movk_i32 s28, 0
        0x811C_811C, // loop: s_add_i32 s28, s28, 1
        0xBF0A_821C, // s_cmp_lt_u32 s28, 2
        0xBF85_0002, // s_cbranch_scc1 skip
        0xBF06_841C, // s_cmp_eq_u32 s28, 4
        0xBF85_0001, // s_cbranch_scc1 out
        0xBF82_FFFA, // skip: s_branch loop
    ];
    let tested = [
        0xB01C_0000, // s_movk_i32 s28, 0
        0x811C_811C, // loop: s_add_i32 s28, s28, 1
        0xBF0A_841C, // s_cmp_lt_u32 s28, 4
        0xBF85_FFFD, // s_cbranch_scc1 loop
    ];
    let with = |head: &[u32]| container(&[head, &code[..]].concat(), &[]);
    let on = translated(&with(&branchy), options(true, true), MeshFit::default());
    assert_eq!(
        (on.kept, on.counts[0].1[1..].to_vec()),
        (Some(MESH_COUNTS_DECLARED), vec![Some(128), Some(128)])
    );
    assert_eq!(
        (on.own_reads, on.barriers),
        (3, 0),
        "the reads need no exchange either way"
    );
    let off = translated(&with(&branchy), options(false, true), MeshFit::default());
    assert_eq!(
        drawn(&mesh_of(&on, &[], false), 8),
        drawn(&mesh_of(&off, &[], false), 8)
    );
    let on = translated(&with(&tested), options(true, true), MeshFit::default());
    assert_eq!(
        (on.kept, on.counts[0].1[1..].to_vec()),
        (None, vec![None, None])
    );
    let off = translated(&with(&tested), options(false, true), MeshFit::default());
    let picture = drawn(&mesh_of(&on, &[], false), 8);
    assert_eq!(picture, drawn(&mesh_of(&off, &[], false), 8));
    assert_eq!(picture, expected(77, 50));
}

/// The counted program with its vertex count loaded from a buffer of the table in its first
/// user SGPR (`s8`), by every lane, then read from the first: `load` is the load's first word.
fn lowered_with_a_loaded_count(load: u32, on: bool) -> Lowered {
    use super::container::SigElement;
    use crate::native::{
        MeshIo, NativeProgram, ResourceType, RootParam, RootType, StageIo, Usage, UsedResource,
        VsOutput,
    };
    use crate::{io, ir, resource, structure};
    let fetch = [
        0xBE84_0308, // s_mov_b32 s4, s8
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0302,
        0xFA00_0000, // s_load_dwordx4 s[12:15], s[4:5], null
        load,
        0x8003_0900, // buffer_load_dword v9, v0, s[12:15], 0 offset:20
        0x7E00_0509, // v_readfirstlane_b32 s0, v9
    ];
    // After v_lshrrev_b32 v2, 4, v0: the lane is in v0.
    let code = inserted(
        &counted_mesh_code(Some((77, 50)), false),
        &[0x2C04_0084],
        &fetch,
    );
    let most = COUNTED_MOST;
    let native = NativeProgram {
        stage: HwStage::Ms,
        wave64: true,
        vgprs: 32,
        layout: vec![RootParam {
            root: RootType::Table,
            table_offset_dwords: 0,
            sgprs: 1,
            base_register: 0,
            user_data: 0,
            slot: 0,
        }],
        used: vec![UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 4,
            dwords: 4,
            user_data: 0,
            slot: 0,
        }],
        io: StageIo::Ms(MeshIo {
            outputs: vec![VsOutput {
                usage: Usage::Generic,
                row: 0,
                param: 0,
                fp16: false,
                pack2: false,
            }],
            clip_cntl: 0,
            threads: most,
            max_vertices: most,
            max_primitives: most,
            topology: 2,
            lds_bytes: 0,
        }),
        code: code.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let element = |name: &str, kind: u8, row: u32| SigElement {
        name: name.into(),
        index: 0,
        kind,
        comp: 9,
        interp: 0,
        row: Some(row),
        col: 0,
        cols: 4,
        usage: 0,
        half: false,
    };
    let p = ir::build(&native.code, native.wave64, native.vgprs).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, &native).unwrap();
    let parts = super::lower::Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: vec![],
        outputs: vec![element("TEXCOORD", 0, 0), element("SV_Position", 3, 1)],
        prims: vec![],
        mesh_stride: most,
        mesh_fit: Default::default(),
        atomic_locks: false,
        bvh_no_hit: false,
        builder_fenced: false,
        bias_as_gradients: false,
        narrow_waves: false,
        wave32_host: true,
        zero_copy_memory: true,
        volume_uav_range: false,
        view_marks: false,
        rect_list: false,
        copy_params: [0; 32],
    };
    super::lower::lower_graphics_pruned(&parts, false, None, options(on, true)).unwrap()
}

/// A count every lane loads from one place in a buffer is the group's: a buffer load that
/// enables neither its index nor its offset register reads the same address in every lane,
/// whatever the register it names holds (the lane, here). With the offset register enabled
/// each lane loads at its own address, and the read of the first keeps its exchange.
#[test]
fn a_count_every_lane_loads_from_one_address_is_the_groups() {
    // buffer_load_dword v9, v0, s[12:15], 0 offset:20, then the same with `offen`.
    let (fixed, own_offset) = (0xE030_0014, 0xE030_1014);
    let off = lowered_with_a_loaded_count(fixed, false);
    assert_eq!(
        (off.barriers, off.mesh_own_reads),
        (8, 0),
        "four reads, each exchanged"
    );
    let on = lowered_with_a_loaded_count(fixed, true);
    assert_eq!(
        (on.barriers, on.mesh_own_reads, on.mesh_counts_kept),
        (0, 4, None)
    );
    assert_eq!(on.mesh_count_calls[0].1[1..], [None, None]);
    let on = lowered_with_a_loaded_count(own_offset, true);
    assert_eq!(
        (on.barriers, on.mesh_own_reads, on.mesh_counts_kept),
        (2, 3, Some(NOT_SHOWN))
    );
    assert_eq!(on.mesh_count_calls[0].1[1..], [Some(128), Some(128)]);
}
