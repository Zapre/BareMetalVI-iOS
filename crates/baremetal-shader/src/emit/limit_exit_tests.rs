//! A compute lane stopped at the loop limit leaves the loop by its own exit when the group meets
//! at barriers (`Lower::stopped_lanes_pass_barriers`): one that returned left the rest of its
//! group at the next barrier for good, and the GPU silently stopped (build 0210).

use super::console_tests::lower_body;

const S_BARRIER: u32 = 0xBF8A_0000;

/// One console wave of 64 run as two host halves. Each lane counts `v1` up until it equals its
/// lane id (lane 0 never does: only the loop limit stops it), then, with `barrier`, the group
/// meets at a barrier: a lane loop that only some lanes run to the limit, as the title's
/// exposure analysis runs one in its first wave.
fn body(barrier: bool) -> Vec<u32> {
    let mut w: Vec<u32> = vec![
        0x7E02_0280, // v_mov_b32 v1, 0
        // loop:
        0x4A02_0281, // v_add_nc_u32 v1, 1, v1
        0x7D8A_0101, // v_cmp_ne_u32 vcc, v1, v0
        0x87FE_6A7E, // s_and_b64 exec, exec, vcc
        0xBF88_0002, // s_cbranch_execz exit (the loop's exit test, mid-loop)
        0x4A06_0681, // v_add_nc_u32 v3, 1, v3
        0xBF82_FFFA, // s_branch loop
        // exit:
        0xBEFE_04C1, // s_mov_b64 exec, -1
        0xD760_000C,
        0x0001_5101, // v_readlane_b32 s12, v1, 40 (a whole-wave read: console flow)
        0x7E04_020C, // v_mov_b32 v2, s12
    ];
    if barrier {
        w.push(S_BARRIER);
    } else {
        // No whole-wave read either: no barrier of any kind, not even the halves' exchanges.
        w.truncate(w.len() - 3);
    }
    w
}

/// Each lane for itself (no whole-wave read: not console flow): a loop that tests at its head,
/// as [`body`]'s, whose body ends in the join of a branch of its own (lanes under 20 count `v3`),
/// so the latch has two predecessors and neither is the test; then the group meets at a barrier.
fn joined_body() -> Vec<u32> {
    vec![
        0x7E02_0280, // v_mov_b32 v1, 0
        // loop:
        0x4A02_0281, // v_add_nc_u32 v1, 1, v1
        0x7D8A_0101, // v_cmp_ne_u32 vcc, v1, v0
        0x87FE_6A7E, // s_and_b64 exec, exec, vcc
        0xBF88_0006, // s_cbranch_execz exit (the loop's exit test, at its head)
        0x7D88_0094, // v_cmp_gt_u32 vcc, 20, v0
        0xBE8A_246A, // s_and_saveexec_b64 s[10:11], vcc
        0xBF88_0001, // s_cbranch_execz join
        0x4A06_0681, // v_add_nc_u32 v3, 1, v3
        // join:
        0x88FE_0A7E, // s_or_b64 exec, exec, s[10:11]
        0xBF82_FFF6, // s_branch loop
        // exit:
        0xBEFE_04C1, // s_mov_b64 exec, -1
        S_BARRIER,
    ]
}

/// Where the latch's one predecessor is no exit test (the loop tests at its head, and its body
/// ends in a join), a lane stopped at the limit leaves by the exit of the test every path to the
/// latch passed, the head's: returning, it left its group at the barrier after the loop.
#[test]
fn a_compute_lane_stopped_at_the_limit_of_a_loop_that_tests_at_its_head_leaves_by_that_exit() {
    let l = lower_body(&joined_body(), 64, false).expect("translates");
    assert!(!l.console_flow, "each lane branches for itself");
    assert!(l.barriers > 0, "the group meets after the loop");
    assert_eq!(l.stopped_exits, 1, "the limit edge goes to the exit of the loop's head");
    assert!(l.stopped_passes.is_empty());
    // The validator is dxil.dll: where there is one, the retargeted edge leaves valid DXIL.
    #[cfg(windows)]
    if let Ok(mut v) = super::validator::Validator::load(super::validator::Validator::default_path().as_deref()) {
        v.validate(&mut l.dxil.clone()).expect("DXIL validation failed");
    }
}

#[test]
fn a_compute_lane_stopped_at_the_limit_before_a_barrier_leaves_by_the_loops_exit() {
    let with = lower_body(&body(true), 64, false).expect("translates");
    assert!(with.console_flow, "one console wave of 64 run as two halves");
    assert_eq!(with.stopped_exits, 1, "the limit edge goes to the loop's own exit, past which the barrier is");
    assert!(with.stopped_passes.is_empty(), "no barrier block of a mesh program's kind");
    // A program with no barrier of any kind, where nothing can wait for a lane that returned:
    // as before. (The halves' own exchanges in console flow are group barriers too.)
    let without = lower_body(&body(false), 64, false).expect("translates");
    assert_eq!(without.stopped_exits, 0);
}
