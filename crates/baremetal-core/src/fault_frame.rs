//! Which guest frame a fault in lifted code is reported in.
//!
//! Lifted code keeps the title's registers in host registers between calls, so at a fault the runtime only has
//! the last spill. The stack pointer of that spill says which of four states it is:
//!
//! | The last spill was | `[rsp]` | `[rsp - 8]` | The context |
//! |---|---|---|---|
//! | an instruction that could fault, in a function with landing pads (it records its `rip`) | | | that `rip`, `rsp` |
//! | a call the function made, still running (the callee inlined into it) | its return address | | the return address, `rsp + 8` |
//! | the return of a call (lifted `ret` and an import's return pop the return address, then spill) | a frame slot | the return address | the return address, `rsp` |
//! | the caller's, before the function spilled anything | the caller's return address | | the function's entry, `rsp` |
//!
//! Until 17 Dec 2026 the third row was missing: a fault after a function's first call was reported as at the
//! function's entry with a stack pointer in the middle of its frame. An unwinder then takes a frame slot for the
//! return address: the fault's call chain was garbage, the title's crash reporter walked garbage, and no handler
//! in a calling frame could be found.
//!
//! A callee the C compiler inlined is reported under its caller: the host pc is the caller's. If `[rsp]` is no
//! return address and `[rsp - 8]` is one in another function, the fault is in such a callee after one of its own
//! calls returned, and the context is that return address.

/// The last spill, as the runtime has it at a fault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spill {
    /// The `rip` a function with landing pads recorded (anything else otherwise).
    pub rip: u64,
    pub rsp: u64,
    /// The qword at `rsp`.
    pub at_rsp: u64,
    /// The qword at `rsp - 8`, if it can be read.
    pub below_rsp: Option<u64>,
}

/// Which row of the table a context came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The function recorded the instruction.
    Recorded,
    /// At a call the function made.
    AtCall,
    /// After a call of the function returned.
    AfterCall,
    /// After a call of a callee inlined into the function returned.
    AfterInlinedCall,
    /// As at the function's entry: `[rsp]` is a return address.
    Entry,
    /// As at the function's entry, with nothing that says so: neither `[rsp]` nor `[rsp - 8]` is a return address.
    EntryUnsure,
}

/// The context's `rip` and `rsp` for a fault in the lifted function `[begin, end)`, and how it was chosen.
/// `follows_call(address)`: whether `address` is title code and the bytes before it are a call instruction (the
/// loader's `fault_stack::ends_in_call` over the title's code).
pub fn frame(begin: u64, end: u64, spill: Spill, follows_call: &dyn Fn(u64) -> bool) -> (u64, u64, Kind) {
    let inside = |a: u64| (begin..end).contains(&a);
    if inside(spill.rip) {
        return (spill.rip, spill.rsp, Kind::Recorded);
    }
    if inside(spill.at_rsp) {
        return (spill.at_rsp, spill.rsp.wrapping_add(8), Kind::AtCall);
    }
    let below = spill.below_rsp.filter(|&b| follows_call(b));
    if let Some(b) = below.filter(|&b| inside(b)) {
        return (b, spill.rsp, Kind::AfterCall);
    }
    if follows_call(spill.at_rsp) {
        return (begin, spill.rsp, Kind::Entry);
    }
    match below {
        Some(b) => (b, spill.rsp, Kind::AfterInlinedCall),
        None => (begin, spill.rsp, Kind::EntryUnsure),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const F: (u64, u64) = (0x1_4000_1000, 0x1_4000_1800);
    /// Return addresses that follow a call: two in F, one in its caller, one in a callee inlined into F.
    const IN_F: u64 = 0x1_4000_1234;
    const IN_F_LATER: u64 = 0x1_4000_1456;
    const IN_CALLER: u64 = 0x1_4000_5678;
    const IN_INLINED: u64 = 0x1_4000_9abc;

    fn calls(a: u64) -> bool {
        [IN_F, IN_F_LATER, IN_CALLER, IN_INLINED].contains(&a)
    }

    fn at(spill: Spill) -> (u64, u64, Kind) {
        frame(F.0, F.1, spill, &calls)
    }

    #[test]
    fn a_fault_after_a_returned_call_is_at_its_return_address_not_at_entry() {
        // The callee popped its return address and spilled: rsp is back in the middle of F's frame, the return
        // address is the word below it and [rsp] is a frame slot.
        let rsp = 0x13dc4_ead0;
        let spill = Spill { rip: 0, rsp, at_rsp: 0x7845_c90e_c0, below_rsp: Some(IN_F) };
        assert_eq!(at(spill), (IN_F, rsp, Kind::AfterCall));
        // What it was before: F's entry with that rsp, whose "return address" was the frame slot.
        assert_ne!(at(spill).0, F.0);
    }

    #[test]
    fn the_other_states_stay_as_they_were() {
        let rsp = 0x13dc4_ead0;
        // A function with landing pads recorded its instruction.
        assert_eq!(at(Spill { rip: F.0 + 0x40, rsp, at_rsp: IN_F, below_rsp: Some(IN_F) }), (F.0 + 0x40, rsp, Kind::Recorded));
        // At a call F made (an inlined callee faulted): as if the call had returned.
        assert_eq!(at(Spill { rip: 0, rsp, at_rsp: IN_F_LATER, below_rsp: Some(IN_F) }), (IN_F_LATER, rsp + 8, Kind::AtCall));
        // Before F spilled anything: its entry, with its caller's return address at rsp. A stale return address
        // of another function below rsp does not change that.
        assert_eq!(at(Spill { rip: 0, rsp, at_rsp: IN_CALLER, below_rsp: Some(0x1234) }), (F.0, rsp, Kind::Entry));
        assert_eq!(at(Spill { rip: 0, rsp, at_rsp: IN_CALLER, below_rsp: Some(IN_INLINED) }), (F.0, rsp, Kind::Entry));
        assert_eq!(at(Spill { rip: 0, rsp, at_rsp: IN_CALLER, below_rsp: None }), (F.0, rsp, Kind::Entry));
    }

    #[test]
    fn a_callee_inlined_into_the_function_is_found_by_its_own_return_address() {
        let rsp = 0x13dc4_ead0;
        // [rsp] is no return address, so this is no entry state; the word below is one of another function.
        assert_eq!(at(Spill { rip: 0, rsp, at_rsp: 0x55, below_rsp: Some(IN_INLINED) }), (IN_INLINED, rsp, Kind::AfterInlinedCall));
        // Nothing says anything: as before, and marked.
        assert_eq!(at(Spill { rip: 0, rsp, at_rsp: 0x55, below_rsp: Some(0x66) }), (F.0, rsp, Kind::EntryUnsure));
        // An address inside F that follows no call (a jump target left on the stack) is no return address.
        assert_eq!(at(Spill { rip: 0, rsp, at_rsp: 0x55, below_rsp: Some(F.0 + 0x10) }), (F.0, rsp, Kind::EntryUnsure));
    }
}
