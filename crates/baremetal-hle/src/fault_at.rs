//! What a thread the kernel holds is doing at its PC, for the stall report.
//!
//! The world-entry freezes (launches 1797640295, 1797645070) stood with Metal's submission thread
//! in the kernel and title and DirectStorage threads in uninterruptible waits, and nothing said on
//! which pages. The suspect is the kernel wiring file-backed pool pages for the GPU while those
//! threads fault on the same pages.
//!
//! A thread blocked on a page fault stands at the load or store that faulted, with the registers
//! it had, so the instruction there names the address. A thread blocked in a system call stands
//! just past its `svc`, with the call in x16 and its arguments in x0 and on.
//!
//! Pure: the caller reads the instruction words, through the kernel, off the stuck threads.

/// A thread's registers as `thread_get_state(ARM_THREAD_STATE64)` gives them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Regs {
    /// x0 to x30 (x29 the frame pointer, x30 the link register).
    pub x: [u64; 31],
    pub sp: u64,
    pub pc: u64,
}

impl Regs {
    /// From the words of `ARM_THREAD_STATE64`: x0 to x28, fp, lr, sp, pc (then cpsr).
    pub(crate) fn of_state(words: &[u64]) -> Option<Self> {
        let mut x = [0u64; 31];
        x.copy_from_slice(words.get(..31)?);
        Some(Self { x, sp: *words.get(31)?, pc: *words.get(32)? })
    }

    /// Register `n` as a base address: 31 is the stack pointer.
    fn base(&self, n: u32) -> u64 {
        if n == 31 { self.sp } else { self.x[n as usize] }
    }

    /// Register `n` as an offset: 31 is the zero register.
    fn offset(&self, n: u32) -> u64 {
        if n == 31 { 0 } else { self.x[n as usize] }
    }
}

/// The memory one load or store reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Access {
    /// Its first byte, before any write-back to the base register.
    pub address: u64,
    /// Bytes from there: both registers of a pair; for vector structures, all their registers.
    pub bytes: u32,
    /// It writes (stores, atomics, compare-and-swap).
    pub store: bool,
}

/// What a stopped thread is doing at its PC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum At {
    Access(Access),
    /// The instruction before the PC is `svc`: x16 (the call, negative for a Mach trap), x0 to x2.
    Call { number: u64, args: [u64; 3] },
    /// Neither: the word at the PC, if it could be read.
    Other(Option<u32>),
}

/// What the thread at `r.pc` is doing, from the words at `pc - 4` and `pc` (`None`: not readable).
pub(crate) fn at(before: Option<u32>, word: Option<u32>, r: &Regs) -> At {
    if before.is_some_and(is_svc) {
        return At::Call { number: r.x[16], args: [r.x[0], r.x[1], r.x[2]] };
    }
    match word.and_then(|w| access(w, r)) {
        Some(a) => At::Access(a),
        None => At::Other(word),
    }
}

/// `svc #imm`.
fn is_svc(w: u32) -> bool {
    w & 0xFFE0_001F == 0xD400_0001
}

/// The low `bits` bits of `value`, sign-extended.
fn sext(value: u32, bits: u32) -> i64 {
    (i64::from(value) << (64 - bits)) >> (64 - bits)
}

/// The size of a single-register load or store, log2 of bytes: `size` alone, except the 128-bit
/// vector forms; `None` for prefetches (they do not fault) and unallocated forms.
fn one_scale(size: u32, v: u32, opc: u32) -> Option<u32> {
    match (v, size, opc) {
        (1, 0, 2 | 3) => Some(4),
        (1, _, 2 | 3) => None,
        (0, 3, 2 | 3) => None,
        _ => Some(size),
    }
}

/// Whether a single-register form stores: opc 0 for the integer forms, an even opc for vectors.
fn one_store(v: u32, opc: u32) -> bool {
    if v == 0 { opc == 0 } else { opc & 1 == 0 }
}

/// The memory instruction `w` reaches with the registers in `r` (the ARM ARM's "Loads and
/// Stores" group); `None` for any other instruction.
pub(crate) fn access(w: u32, r: &Regs) -> Option<Access> {
    let rn = (w >> 5) & 31;
    let size = w >> 30;
    let v = (w >> 26) & 1;
    let opc = (w >> 22) & 3;
    let plus = |base: u64, off: i64| base.wrapping_add(off as u64);
    let one = |address: u64, scale: u32, store: bool| Some(Access { address, bytes: 1 << scale, store });

    // LDR/STR (immediate, unsigned offset).
    if w & 0x3B00_0000 == 0x3900_0000 {
        let scale = one_scale(size, v, opc)?;
        let imm = i64::from((w >> 10) & 0xFFF) << scale;
        return one(plus(r.base(rn), imm), scale, one_store(v, opc));
    }
    // LDUR/STUR, post- and pre-indexed, LDTR/STTR; register offset; atomic memory operations.
    if w & 0x3B00_0000 == 0x3800_0000 {
        let kind = (w >> 10) & 3;
        if (w >> 21) & 1 == 0 {
            let scale = one_scale(size, v, opc)?;
            // Post-indexed: the access is at the base; the offset is added after.
            let address = if kind == 1 { r.base(rn) } else { plus(r.base(rn), sext((w >> 12) & 0x1FF, 9)) };
            return one(address, scale, one_store(v, opc));
        }
        return match kind {
            2 => {
                let scale = one_scale(size, v, opc)?;
                let m = r.offset((w >> 16) & 31);
                let extended = match (w >> 13) & 7 {
                    0b010 => u64::from(m as u32),
                    0b011 | 0b111 => m,
                    0b110 => i64::from(m as u32 as i32) as u64,
                    _ => return None,
                };
                let shift = if (w >> 12) & 1 == 1 { scale } else { 0 };
                one(r.base(rn).wrapping_add(extended << shift), scale, one_store(v, opc))
            }
            // LDADD, SWP and the like: read and write at the base.
            0 if v == 0 => one(r.base(rn), size, true),
            _ => None,
        };
    }
    // LDP/STP, LDNP/STNP, LDPSW: offset, post- and pre-indexed.
    if w & 0x3A00_0000 == 0x2800_0000 {
        let scale = match (v, size) {
            (0, 0 | 1) | (1, 0) => 2,
            (0, 2) | (1, 1) => 3,
            (1, 2) => 4,
            _ => return None,
        };
        let address = if (w >> 23) & 3 == 1 {
            r.base(rn)
        } else {
            plus(r.base(rn), sext((w >> 15) & 0x7F, 7) << scale)
        };
        return Some(Access { address, bytes: 2 << scale, store: (w >> 22) & 1 == 0 });
    }
    // LDR (literal): PC-relative.
    if w & 0x3B00_0000 == 0x1800_0000 {
        let bytes = match (v, size) {
            (0, 0 | 2) | (1, 0) => 4,
            (0, 1) | (1, 1) => 8,
            (1, 2) => 16,
            _ => return None,
        };
        let address = plus(r.pc, sext((w >> 5) & 0x7_FFFF, 19) << 2);
        return Some(Access { address, bytes, store: false });
    }
    // LDXR/STXR, LDAR/STLR, LDXP/STXP, CAS: at the base.
    if w & 0x3F00_0000 == 0x0800_0000 {
        let (o2, l, o1) = ((w >> 23) & 1, (w >> 22) & 1, (w >> 21) & 1);
        let pair = o2 == 0 && o1 == 1;
        let cas = o2 == 1 && o1 == 1;
        let bytes = (1u32 << size) * if pair { 2 } else { 1 };
        return Some(Access { address: r.base(rn), bytes, store: l == 0 || cas });
    }
    // LDAPUR/STLUR (unscaled, release-consistent).
    if w & 0x3F20_0C00 == 0x1900_0000 {
        let address = plus(r.base(rn), sext((w >> 12) & 0x1FF, 9));
        return one(address, size, opc == 0);
    }
    // LD1-LD4/ST1-ST4, multiple structures: at the base (post-indexed too).
    if w & 0xBFBF_0000 == 0x0C00_0000 || w & 0xBFA0_0000 == 0x0C80_0000 {
        let registers = match (w >> 12) & 0xF {
            0b0000 | 0b0010 => 4,
            0b0100 | 0b0110 => 3,
            0b0111 => 1,
            0b1000 | 0b1010 => 2,
            _ => return None,
        };
        let each = if (w >> 30) & 1 == 1 { 16 } else { 8 };
        return Some(Access { address: r.base(rn), bytes: registers * each, store: (w >> 22) & 1 == 0 });
    }
    // LD1-LD4/ST1-ST4 (single structure) and LD1R-LD4R: at the base.
    if w & 0xBF9F_0000 == 0x0D00_0000 || w & 0xBF80_0000 == 0x0D80_0000 {
        let element = match (w >> 13) & 7 {
            0b000 | 0b001 => 1,
            0b010 | 0b011 => 2,
            0b100 | 0b101 => if (w >> 10) & 1 == 1 { 8 } else { 4 },
            0b110 | 0b111 => 1 << ((w >> 10) & 3),
            _ => return None,
        };
        let structures = (((w >> 13) & 1) << 1 | ((w >> 21) & 1)) + 1;
        return Some(Access { address: r.base(rn), bytes: element * structures, store: (w >> 22) & 1 == 0 });
    }
    None
}

/// A Darwin system call or Mach trap by its x16, for the report's line.
pub(crate) fn call_name(number: u64) -> Option<&'static str> {
    Some(match number as i64 {
        3 => "read",
        4 => "write",
        5 => "open",
        6 => "close",
        65 => "msync",
        73 => "munmap",
        74 => "mprotect",
        75 => "madvise",
        153 => "pread",
        154 => "pwrite",
        197 => "mmap",
        -31 => "mach_msg",
        -47 => "mach_msg2",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Registers where xN holds 0x1000 * (N + 1), sp 0x7000_0000 and pc 0x10_0000.
    fn regs() -> Regs {
        let mut x = [0u64; 31];
        for (n, r) in x.iter_mut().enumerate() {
            *r = 0x1000 * (n as u64 + 1);
        }
        Regs { x, sp: 0x7000_0000, pc: 0x10_0000 }
    }

    fn a(address: u64, bytes: u32, store: bool) -> Option<Access> {
        Some(Access { address, bytes, store })
    }

    /// Encodings from LLVM's assembler (aarch64-apple-ios), with what each reaches given [`regs`].
    #[test]
    fn loads_and_stores_name_the_address_they_reach() {
        let r = regs();
        let (x1, x2, x3, x4, x5) = (0x2000u64, 0x3000u64, 0x4000u64, 0x5000u64, 0x6000u64);
        let cases: &[(u32, &str, Option<Access>)] = &[
            (0xf940_0820, "ldr x0, [x1, #16]", a(x1 + 16, 8, false)),
            (0xb900_0862, "str w2, [x3, #8]", a(x3 + 8, 4, true)),
            (0x3943_fca4, "ldrb w4, [x5, #255]", a(0x6000 + 255, 1, false)),
            (0x3dc0_0820, "ldr q0, [x1, #32]", a(x1 + 32, 16, false)),
            (0xfd00_0fe1, "str d1, [sp, #24]", a(0x7000_0000 + 24, 8, true)),
            (0xf85f_8c20, "ldr x0, [x1, #-8]!", a(x1 - 8, 8, false)),
            (0xf841_0420, "ldr x0, [x1], #16", a(x1, 8, false)),
            (0xf85f_d020, "ldur x0, [x1, #-3]", a(x1 - 3, 8, false)),
            (0xf862_7820, "ldr x0, [x1, x2, lsl #3]", a(x1 + (x2 << 3), 8, false)),
            (0x3862_c820, "ldrb w0, [x1, w2, sxtw]", a(x1 + x2, 1, false)),
            (0x3ca5_6883, "str q3, [x4, x5]", a(x4 + x5, 16, true)),
            (0xa941_0440, "ldp x0, x1, [x2, #16]", a(x2 + 16, 16, false)),
            (0xadbf_0440, "stp q0, q1, [x2, #-32]!", a(x2 - 32, 32, true)),
            (0xacc2_0c82, "ldp q2, q3, [x4], #64", a(x4, 32, false)),
            (0xac41_0440, "ldnp q0, q1, [x2, #32]", a(x2 + 32, 32, false)),
            (0x6941_0440, "ldpsw x0, x1, [x2, #8]", a(x2 + 8, 8, false)),
            (0xc85f_7c20, "ldxr x0, [x1]", a(x1, 8, false)),
            (0x889f_fc62, "stlr w2, [x3]", a(x3, 4, true)),
            (0xc8e0_fc41, "casal x0, x1, [x2]", a(x2, 8, true)),
            (0xb820_0041, "ldadd w0, w1, [x2]", a(x2, 4, true)),
            (0x4c40_a020, "ld1 {v0.16b, v1.16b}, [x1]", a(x1, 32, false)),
            (0x4c9f_7840, "st1 {v0.4s}, [x2], #16", a(x2, 16, true)),
            (0x0d40_9060, "ld1 {v0.s}[1], [x3]", a(x3, 4, false)),
            (0x7940_0c20, "ldrh w0, [x1, #6]", a(x1 + 6, 2, false)),
            (0x381f_f420, "strb w0, [x1], #-1", a(x1, 1, true)),
            (0xbc62_7820, "ldr s0, [x1, x2, lsl #2]", a(x1 + (x2 << 2), 4, false)),
            (0xf840_8820, "ldtr x0, [x1, #8]", a(x1 + 8, 8, false)),
            (0xb980_0420, "ldrsw x0, [x1, #4]", a(x1 + 4, 4, false)),
            (0x29be_07e0, "stp w0, w1, [sp, #-16]!", a(0x7000_0000 - 16, 8, true)),
            (0xf862_5820, "ldr x0, [x1, w2, uxtw #3]", a(x1 + (x2 << 3), 8, false)),
            // ldr x0, #8 (literal): from the PC.
            (0x5800_0040, "ldr x0, pc+8", a(0x10_0000 + 8, 8, false)),
            // Not loads or stores, or ones that cannot fault.
            (0xf980_0000, "prfm pldl1keep, [x0]", None),
            (0x8b02_0020, "add x0, x1, x2", None),
            (0xd400_1001, "svc #0x80", None),
        ];
        for &(w, text, want) in cases {
            assert_eq!(access(w, &r), want, "{text} ({w:#010x})");
        }
    }

    #[test]
    fn an_index_register_is_extended_as_the_instruction_says() {
        let mut r = regs();
        r.x[2] = 0xffff_ffff_ffff_fff0;
        // ldrb w0, [x1, w2, sxtw]: w2 is -16.
        assert_eq!(access(0x3862_c820, &r), a(0x2000 - 16, 1, false));
        // ldr x0, [x1, w2, uxtw #3]: w2 is 0xfffffff0, zero-extended, times 8.
        assert_eq!(access(0xf862_5820, &r), a(0x2000 + (0xffff_fff0u64 << 3), 8, false));
    }

    #[test]
    fn a_thread_past_an_svc_is_in_a_call_and_one_at_a_load_is_at_its_address() {
        let mut r = regs();
        r.x[16] = 153;
        assert_eq!(
            at(Some(0xd400_1001), Some(0xf940_0820), &r),
            At::Call { number: 153, args: [0x1000, 0x2000, 0x3000] }
        );
        assert_eq!(call_name(153), Some("pread"));
        assert_eq!(call_name(-31i64 as u64), Some("mach_msg"));
        assert_eq!(at(Some(0x8b02_0020), Some(0xf940_0820), &r), At::Access(Access { address: 0x2010, bytes: 8, store: false }));
        assert_eq!(at(None, Some(0x8b02_0020), &r), At::Other(Some(0x8b02_0020)));
        assert_eq!(at(None, None, &r), At::Other(None));
    }

    #[test]
    fn the_registers_come_in_the_kernels_order() {
        let words: Vec<u64> = (0..34).collect();
        let r = Regs::of_state(&words).unwrap();
        assert_eq!((r.x[0], r.x[29], r.x[30], r.sp, r.pc), (0, 29, 30, 31, 32));
        assert_eq!(Regs::of_state(&words[..32]), None);
    }
}
