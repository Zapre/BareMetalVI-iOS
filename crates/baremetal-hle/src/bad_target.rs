//! What the guest held when it called or jumped to an address that is no code: the registers, which word
//! of which object held the address, and the memory around that word.
//!
//! Why. A phone run ended in the title's job runner (image +0x63cd0) calling 0x100000000; two earlier runs
//! faulted reading through 0x100000000 and 0x100000008 in other functions. The same value over three kinds
//! of pointer says something writes it over memory the title still uses. The report says where the value
//! lies (a register, `[reg+off]`, or `[[reg+off]+off2]`), in which of the host's regions, and the words
//! around it: what was written over the pointer says who wrote it.
//!
//! The registers are the guest's as the lifted code left them at the dispatch: every register is in the
//! `Cpu` at a call or a jump through a register or memory, since the callee reads it from there.

/// Register names in `Cpu::r` order (Windows CONTEXT order).
pub const NAMES: [&str; 16] = [
    "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12", "r13", "r14", "r15",
];

/// Where a value was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Holder {
    pub reg: usize,
    /// `[reg + first]`, or with `second`, `[[reg + first] + second]`.
    pub first: i64,
    pub second: Option<u64>,
    /// The address of the word that holds the value.
    pub at: u64,
}

impl Holder {
    pub fn path(&self) -> String {
        let first = if self.first < 0 {
            format!("[{}-{:#x}]", NAMES[self.reg], -self.first)
        } else {
            format!("[{}+{:#x}]", NAMES[self.reg], self.first)
        };
        match self.second {
            Some(second) => format!("[{first}+{second:#x}]"),
            None => first,
        }
    }
}

/// Whether `v` can be a pointer into the process's memory.
fn pointer(v: u64) -> bool {
    (0x10000..0x7fff_ffff_0000).contains(&v) && v.is_multiple_of(8)
}

/// Words looked at around each register, and in each object a word near a register points to.
pub const BEFORE: i64 = 0x40;
pub const AFTER: i64 = 0x200;
pub const NEAR: i64 = 0x100;
pub const INSIDE: u64 = 0x80;

/// Where `value` lies in what the registers point to: `[reg + off]` for `off` in `-BEFORE..AFTER`, and
/// `[[reg + off] + off2]` for `off` in `0..NEAR` and `off2` in `0..INSIDE`. `read` gives the eight bytes at
/// an address, if they can be read. At most `most` holders, registers in order.
pub fn holders(regs: &[u64; 16], value: u64, read: &dyn Fn(u64) -> Option<u64>, most: usize) -> Vec<Holder> {
    let mut found = Vec::new();
    let mut seen: Vec<u64> = Vec::new();
    for (reg, &base) in regs.iter().enumerate() {
        let base = base & !7;
        if !pointer(base) || seen.contains(&base) {
            continue;
        }
        seen.push(base);
        for first in (-BEFORE..AFTER).step_by(8) {
            let at = base.wrapping_add_signed(first);
            let Some(word) = read(at) else { continue };
            if word == value {
                found.push(Holder { reg, first, second: None, at });
            } else if (0..NEAR).contains(&first) && pointer(word) {
                for second in (0..INSIDE).step_by(8) {
                    if read(word + second) == Some(value) {
                        found.push(Holder { reg, first, second: Some(second), at: word + second });
                    }
                }
            }
            if found.len() >= most {
                return found;
            }
        }
    }
    found
}

/// The words around `at`: `before` words before it, then it and `after - 1` words after; `-` where they
/// cannot be read.
pub fn around(at: u64, before: u64, after: u64, read: &dyn Fn(u64) -> Option<u64>) -> Vec<String> {
    (0..before + after)
        .map(|k| at.wrapping_sub(8 * before).wrapping_add(8 * k))
        .map(|w| read(w).map_or_else(|| "-".to_string(), |v| format!("{v:x}")))
        .collect()
}

/// What a lifted function the report knows does with its registers, for the line that names them.
pub fn known(from: &str) -> Option<&'static str> {
    from.ends_with("+0x63cd0").then_some(
        "the title's job runner: rbx is the job (+0x50 its function, called with the job; +0xe8 a condition \
         object whose function is at its +0x50; +0x80 the job's scheduler, whose methods 4 and 5 it calls; \
         +0xf0 the job's state), r12 the scheduler",
    )
}

/// Logs the report. `regs` are the guest registers at the dispatch, `target` the address dispatched to.
pub fn report(regs: &[u64; 16], target: u64, from: &str) {
    let read = |at: u64| baremetal_loader::native::read_word(at as usize).map(|v| v as u64);
    let registers: Vec<String> = NAMES.iter().zip(regs).map(|(n, v)| format!("{n}={v:#x}")).collect();
    tracing::error!(
        "boot: the guest registers at the dispatch to {target:#x} from {from}: {}{}",
        registers.join(" "),
        known(from).map_or_else(String::new, |k| format!("; {k}"))
    );
    let found = holders(regs, target, &read, 8);
    if found.is_empty() {
        tracing::error!(
            "boot: {target:#x} lies in no word near what the registers point to (within -{BEFORE:#x}..{AFTER:#x} of each, or {INSIDE:#x} bytes into an object a word within {NEAR:#x} points to)"
        );
    }
    for holder in found {
        let region = crate::modules::xmem_released::describe(holder.at as usize);
        tracing::error!(
            "boot: {} at {:#x} holds {target:#x}; the memory there: {region}; 16 words before it {:?}, it and 15 words after {:?}",
            holder.path(),
            holder.at,
            around(holder.at, 16, 0, &read),
            around(holder.at, 0, 16, &read),
        );
    }
    // The object the job runner was given, whole, whether the value was found in it or not.
    if known(from).is_some() && pointer(regs[3]) {
        tracing::error!(
            "boot: the job (rbx {:#x}), 0x100 bytes: {:?}; its condition object [rbx+0xe8] and its scheduler [rbx+0x80], 0x60 bytes each: {:?} {:?}",
            regs[3],
            around(regs[3], 0, 32, &read),
            read(regs[3] + 0xe8).filter(|&p| pointer(p)).map(|p| around(p, 0, 12, &read)),
            read(regs[3] + 0x80).filter(|&p| pointer(p)).map(|p| around(p, 0, 12, &read)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn memory(words: &[(u64, u64)]) -> HashMap<u64, u64> {
        words.iter().copied().collect()
    }

    #[test]
    fn a_word_next_to_a_register_and_one_behind_a_pointer_are_found() {
        let job = 0x7000_0000u64;
        let condition = 0x7100_0000u64;
        let words = memory(&[(job + 0x50, 0x1_0000_0000), (job + 0xe8, condition), (condition + 0x50, 0x1_0000_0000)]);
        let read = |at: u64| words.get(&at).copied().or(Some(0));
        let mut regs = [0u64; 16];
        regs[3] = job;
        let found = holders(&regs, 0x1_0000_0000, &read, 8);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].path(), "[rbx+0x50]");
        assert_eq!(found[0].at, job + 0x50);
        assert_eq!(found[1].path(), "[[rbx+0xe8]+0x50]");
        assert_eq!(found[1].at, condition + 0x50);
    }

    #[test]
    fn a_register_seen_twice_is_searched_once_and_nothing_unreadable_is_found() {
        let words = memory(&[(0x7000_0010, 5)]);
        let read = |at: u64| words.get(&at).copied();
        let mut regs = [0u64; 16];
        regs[3] = 0x7000_0000;
        regs[12] = 0x7000_0000;
        regs[0] = 0x1_0000_0000; // not looked into: the value itself, unmapped
        let found = holders(&regs, 5, &read, 8);
        assert_eq!(found, vec![Holder { reg: 3, first: 0x10, second: None, at: 0x7000_0010 }]);
    }

    #[test]
    fn words_around_say_what_cannot_be_read() {
        let words = memory(&[(0x1000, 1), (0x1008, 2)]);
        let read = |at: u64| words.get(&at).copied();
        assert_eq!(around(0x1008, 1, 2, &read), vec!["1", "2", "-"]);
    }
}
