//! A mesh program's first-lane reads that need no exchange
//! ([`Options::mesh_counts`](crate::emit::Options)).
//!
//! A wave64 mesh program's `v_readfirstlane_b32` reads the first lane of its console wave, which
//! the host's two waves exchange through group-shared memory between two group barriers
//! ([`Lower::mesh_first_lane`]). Where every thread of the wave is shown to hold the same value
//! there is nothing to exchange.
//!
//! What is proven, by structural induction over the SSA form: any two threads of the scope that
//! both run a value's definition get the same value. A use is dominated by its definition, so
//! all the threads at a use hold one value. The rules ([`Lower::mesh_same`]):
//!
//! * user data, the group input (`v5`, the host's group id) and the wave's index (`s3`);
//! * a scalar instruction of the pure list, or a scalar load, of such values, reading no lane
//!   mask; loads only in a program that writes no memory;
//! * a vector instruction of the pure list with no guard (every thread that reaches it writes
//!   its register), no DPP, SDWA or half selects, of such sources; a `v_cndmask_b32` whose mask
//!   is a function of uniform conditions alone (all of the lanes or none); a buffer load through
//!   such a descriptor at such an address (the index and offset registers it enables: with
//!   neither, every lane loads from one place);
//! * a first-lane read of such a value (any lane holds it), or one the translation exchanges
//!   between the two host waves, whatever it reads;
//! * a join where one value arrives on every edge; or, outside any loop, a join every thread
//!   enters by the same edge (every branch on every path to it tests such a condition) of such
//!   values.
//!
//! Nothing made in a loop qualifies. A thread whose value is the same as every other thread's
//! holds the first lane's value whatever EXEC is (with no lane on the console reads lane 0, which
//! holds it too), so such a read is the thread's own value and needs no exchange
//! ([`Same::Wave`] is enough: the console reads within one wave).

use std::cell::{OnceCell, RefCell};

use super::Lower;
use crate::gfx10::{Fields, NULL, Operand};
use crate::io::Input;
use crate::ir::{EXEC, Inst, Reg, VCC, Value};
use crate::structure::{Atom, LaneExit, Map};

/// How far a value is shown to be one value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Same {
    /// In every thread of a console wave (both host halves of it).
    Wave,
}

/// The program's shape, as the proofs read it.
struct Shape {
    reached: Vec<bool>,
    cycle: Vec<bool>,
    /// Whether the program stores to memory, so that two loads of one address may differ.
    writes_memory: bool,
}

/// What a lowering keeps for the option.
#[derive(Default)]
pub(super) struct MeshCounts {
    /// The option.
    pub on: bool,
    /// First-lane reads lowered as the thread's own value.
    pub own_reads: usize,
    same: RefCell<Map<(Value, Same), bool>>,
    flow: RefCell<Map<(usize, Same), bool>>,
    shape: OnceCell<Shape>,
}

/// Scalar instructions that are a function of the registers they read and nothing else.
#[rustfmt::skip]
const SCALAR: &[&str] = &[
    "s_mov_b32", "s_movk_i32", "s_cmov_b32", "s_cmovk_i32", "s_not_b32", "s_and_b32", "s_or_b32", "s_xor_b32",
    "s_nand_b32", "s_nor_b32", "s_xnor_b32", "s_andn2_b32", "s_orn2_b32", "s_add_i32", "s_add_u32", "s_sub_i32",
    "s_sub_u32", "s_addc_u32", "s_subb_u32", "s_lshl_b32", "s_lshr_b32", "s_ashr_i32", "s_bfe_u32", "s_bfe_i32",
    "s_bfm_b32", "s_mul_i32", "s_mul_hi_u32", "s_mul_hi_i32", "s_min_i32", "s_min_u32", "s_max_i32", "s_max_u32",
    "s_abs_i32", "s_sext_i32_i8", "s_sext_i32_i16", "s_cselect_b32", "s_bcnt1_i32_b32", "s_bcnt0_i32_b32",
    "s_ff0_i32_b32", "s_ff1_i32_b32", "s_flbit_i32_b32", "s_flbit_i32", "s_brev_b32", "s_addk_i32", "s_mulk_i32",
    "s_absdiff_i32", "s_lshl1_add_u32", "s_lshl2_add_u32", "s_lshl3_add_u32", "s_lshl4_add_u32",
];

/// Vector instructions that are, in each lane, a function of their source operands alone.
#[rustfmt::skip]
const VECTOR: &[&str] = &[
    "v_mov_b32", "v_cndmask_b32", "v_and_b32", "v_or_b32", "v_xor_b32", "v_not_b32", "v_lshlrev_b32", "v_lshrrev_b32",
    "v_ashrrev_i32", "v_add_nc_u32", "v_sub_nc_u32", "v_subrev_nc_u32", "v_lshl_add_u32", "v_add3_u32", "v_or3_b32",
    "v_and_or_b32", "v_lshl_or_b32", "v_bfe_u32", "v_bfe_i32", "v_mul_lo_u32", "v_mul_hi_u32", "v_mul_u32_u24",
    "v_mad_u32_u24", "v_min_u32", "v_max_u32", "v_min_i32", "v_max_i32", "v_xor3_b32", "v_cvt_f32_u32",
    "v_cvt_f32_i32", "v_cvt_u32_f32", "v_cvt_i32_f32", "v_cvt_f32_ubyte0", "v_cvt_f32_ubyte1", "v_cvt_f32_ubyte2",
    "v_cvt_f32_ubyte3", "v_rcp_f32", "v_rcp_iflag_f32", "v_mul_f32", "v_mul_legacy_f32", "v_add_f32", "v_sub_f32",
    "v_subrev_f32", "v_min_f32", "v_max_f32", "v_floor_f32", "v_trunc_f32", "v_ceil_f32", "v_rndne_f32",
];

fn lane_mask(reg: Reg) -> bool {
    matches!(reg, Reg::S(c) if c == EXEC || c == EXEC + 1 || c == VCC || c == VCC + 1)
}

impl Lower<'_> {
    /// Whether the option applies: a mesh program in the per-lane lowering.
    fn mesh_counts_apply(&self) -> bool {
        self.mesh_counts.on
            && self.s.mesh.is_some()
            && !self.console_cf
            && !self.synchronized
            && !self.paired
            && self.predication.is_none()
            && !self.x.st.lockstep
            && self.rect_pass.is_none()
    }

    fn mesh_shape(&self) -> &Shape {
        self.mesh_counts.shape.get_or_init(|| {
            let p = self.x.p;
            let n = p.blocks.len();
            let order = crate::ir::reverse_postorder(&p.blocks);
            let mut index = vec![usize::MAX; n];
            for (k, &b) in order.iter().enumerate() {
                index[b] = k;
            }
            Shape {
                reached: index.iter().map(|&k| k != usize::MAX).collect(),
                cycle: super::cycle_blocks(p),
                writes_memory: p.blocks.iter().flat_map(|b| &b.insts).any(|i| {
                    let name = i.name();
                    (name.contains("store") || name.contains("atomic")) && !name.starts_with("ds_")
                }),
            }
        })
    }

    /// Whether the translation reads `inst`, a `v_readfirstlane_b32` of block `b`, across the two
    /// host waves of its console wave ([`Lower::mesh_first_lane`]): its result is the wave's.
    fn mesh_exchanged(&self, b: usize, inst: &Inst) -> bool {
        self.s.mesh.is_some()
            && self.s.xchg_dwords > 0
            && self.once.get(b).copied().unwrap_or(false)
            && !inst
                .writes
                .iter()
                .any(|w| self.waterfall_reads.contains(&w.1))
    }

    /// Whether `v`, a value of `reg`, is shown to be one value in every thread of `same` that
    /// runs its definition (the module's text has the rules). What is not shown is not so.
    pub(super) fn mesh_same(&self, same: Same, reg: Reg, v: Value) -> bool {
        if let Some(&known) = self.mesh_counts.same.borrow().get(&(v, same)) {
            return known;
        }
        // Met again while it is judged (a join of a loop): not shown.
        self.mesh_counts.same.borrow_mut().insert((v, same), false);
        let shown = self.mesh_same_made(same, reg, v);
        self.mesh_counts.same.borrow_mut().insert((v, same), shown);
        shown
    }

    fn mesh_same_made(&self, same: Same, reg: Reg, v: Value) -> bool {
        let (p, st, shape) = (self.x.p, self.x.st, self.mesh_shape());
        // A lane mask's dword is each lane's own bit here, not a number.
        if lane_mask(reg) || st.masks.contains_key(&v) || st.highs.contains_key(&v) {
            return false;
        }
        if self.params.contains_key(&v) {
            return true;
        }
        let Some(&b) = self.def_block.get(&v) else {
            return self.x.io.inputs.iter().any(|&(x, input)| {
                x == v
                    && (input == Input::MeshGroup
                        || (input == Input::MergedWaveInfo && same == Same::Wave))
            });
        };
        if shape.cycle[b] {
            return false;
        }
        if let Some(&(pb, k)) = self.phi_at.get(&v) {
            let phi = &p.blocks[pb].phis[k];
            let mut args: Vec<Value> = phi.args.iter().copied().filter(|&x| x != v).collect();
            args.sort_unstable();
            args.dedup();
            return match args[..] {
                [] => false,
                [one] => self.mesh_same(same, phi.reg, one),
                _ => {
                    self.mesh_flow(same, pb)
                        && args.iter().all(|&x| self.mesh_same(same, phi.reg, x))
                }
            };
        }
        let Some((_, i)) = self.def_site(v) else {
            return false;
        };
        let inst = &p.blocks[b].insts[i];
        let name = inst.name();
        let guarded = st.guards[b].get(i).copied().flatten().is_some();
        let reads = |l: &Self| inst.reads.iter().all(|&(r, x)| l.mesh_same(same, r, x));
        match &inst.fields {
            Fields::Sop { .. } => {
                (SCALAR.contains(&name)
                    || name.starts_with("s_cmp_")
                    || name.starts_with("s_cmpk_"))
                    && reads(self)
            }
            Fields::Smem { .. } => {
                (name.starts_with("s_load_dword") || name.starts_with("s_buffer_load_dword"))
                    && !shape.writes_memory
                    && reads(self)
            }
            Fields::Valu(f) if name == "v_readfirstlane_b32" => {
                self.mesh_same_operand(same, inst, f.src.first())
                    || (same == Same::Wave && self.mesh_exchanged(b, inst))
            }
            Fields::Valu(f) => {
                if !VECTOR.contains(&name)
                    || guarded
                    || f.dpp.is_some()
                    || f.sdwa.is_some()
                    || f.opsel != 0
                    || f.carry.is_some()
                {
                    return false;
                }
                let select = name == "v_cndmask_b32";
                let sources = if select {
                    f.src.get(..2)
                } else {
                    Some(&f.src[..])
                };
                sources.is_some_and(|s| {
                    s.iter()
                        .all(|o| self.mesh_same_operand(same, inst, Some(o)))
                }) && (!select || self.mesh_same_mask(same, inst, f.src.get(2)))
            }
            Fields::Buffer {
                addr: Operand::Vector { reg, .. },
                rsrc,
                soffset,
                offen,
                idxen,
                lds,
                ..
            } => {
                // The address registers the load uses: the index (`idxen`), then the offset
                // (`offen`). With neither, the address register named is not read.
                let address = |l: &Self| {
                    (0..u8::from(*idxen) + u8::from(*offen)).all(|k| {
                        let read = reg
                            .checked_add(k)
                            .and_then(|r| Some((r, inst.read(Reg::V(r))?)));
                        read.is_some_and(|(r, x)| l.mesh_same(same, Reg::V(r), x))
                    })
                };
                (name.starts_with("buffer_load") || name.starts_with("tbuffer_load"))
                    && !*lds
                    && !guarded
                    && !shape.writes_memory
                    && address(self)
                    && [rsrc, soffset]
                        .into_iter()
                        .all(|o| self.mesh_same_operand(same, inst, Some(o)))
            }
            _ => false,
        }
    }

    /// [`Self::mesh_same`] of every dword of `operand`, a source of `inst`.
    fn mesh_same_operand(&self, same: Same, inst: &Inst, operand: Option<&Operand>) -> bool {
        let dwords = |reg: fn(u8) -> Reg, first: u8, n: u8| {
            (0..n.max(1)).all(|d| {
                first.checked_add(d).is_some_and(|r| {
                    inst.read(reg(r))
                        .is_some_and(|x| self.mesh_same(same, reg(r), x))
                })
            })
        };
        match operand {
            Some(&Operand::Vector { reg, dwords: n }) => dwords(Reg::V, reg, n),
            Some(&Operand::Scalar { code, .. }) if code == NULL => true,
            Some(&Operand::Scalar { code, dwords: n }) => dwords(Reg::S, code, n),
            // Inline constants; the codes past them read VCC, EXEC, SCC or LDS.
            Some(&Operand::Const(k)) => crate::resource::inline(k).is_some(),
            Some(Operand::Literal(_)) => true,
            _ => false,
        }
    }

    /// Whether the mask a `v_cndmask_b32` selects by is, in every lane, one function of
    /// conditions that are the same in `same`: all of the lanes or none.
    fn mesh_same_mask(&self, same: Same, inst: &Inst, mask: Option<&Operand>) -> bool {
        match mask {
            Some(&Operand::Scalar { code, .. }) => {
                let lo = inst.read(Reg::S(code));
                let hi = self
                    .x
                    .native
                    .wave64
                    .then(|| code.checked_add(1).and_then(|h| inst.read(Reg::S(h))))
                    .flatten();
                lo.and_then(|lo| self.x.st.mask_or_other(lo, hi))
                    .is_some_and(|m| {
                        self.x.st.bools.support(m).iter().all(
                            |a| matches!(a, Atom::Uniform(u) if self.mesh_same(same, Reg::Scc, *u)),
                        )
                    })
            }
            // No lane, or every lane.
            Some(&Operand::Const(k)) => matches!(crate::resource::inline(k), Some(0 | u32::MAX)),
            _ => false,
        }
    }

    /// Whether every thread of `same` that enters block `b` came the same way: `b` is outside
    /// any loop, and every branch on every path to it tests a condition the same in `same`.
    fn mesh_flow(&self, same: Same, b: usize) -> bool {
        if let Some(&known) = self.mesh_counts.flow.borrow().get(&(b, same)) {
            return known;
        }
        let (p, st, shape) = (self.x.p, self.x.st, self.mesh_shape());
        // Whether every thread that leaves block `q` leaves it by the same edge.
        let together = |q: usize| match st.exits[q] {
            LaneExit::Jump(_) => true,
            LaneExit::Branch {
                taken, not_taken, ..
            } if taken == not_taken => true,
            LaneExit::Branch { when, .. } => {
                let same_test =
                    |a: &Atom| matches!(a, Atom::Uniform(u) if self.mesh_same(same, Reg::Scc, *u));
                st.bools.support(when).iter().all(same_test)
            }
            LaneExit::End | LaneExit::Indirect => false,
        };
        let mut preds = p.blocks[b]
            .preds
            .iter()
            .copied()
            .filter(|&q| shape.reached[q]);
        let outside = !shape.cycle[b];
        let shown = b == 0 || (outside && preds.all(|q| self.mesh_flow(same, q) && together(q)));
        self.mesh_counts.flow.borrow_mut().insert((b, same), shown);
        shown
    }

    /// Whether `inst`, a `v_readfirstlane_b32` the translation would exchange between host waves,
    /// reads a value every thread of the console wave holds: the thread's own is the result.
    pub(super) fn mesh_reads_own(&mut self, inst: &Inst) -> bool {
        let Fields::Valu(f) = &inst.fields else {
            return false;
        };
        let own =
            self.mesh_counts_apply() && self.mesh_same_operand(Same::Wave, inst, f.src.first());
        self.mesh_counts.own_reads += usize::from(own);
        own
    }
}
