//! A mesh program's own output counts, and first-lane reads that need no exchange
//! ([`Options::mesh_counts`](crate::emit::Options)).
//!
//! The console program sends its counts once, from one lane: `s_sendmsg` with
//! `MSG_GS_ALLOC_REQ` and `m0 = vertices | primitives << 12`. DXIL wants one
//! `SetMeshOutputCounts` call that dominates every output write, and every thread of the group
//! to make it with the same values. So the request's `m0` is made again, as a scalar expression,
//! at the end of the last block before the request that every thread runs once (the site), and
//! only where it can be shown that every thread of the group holds the same value there
//! ([`Same::Group`]). Otherwise the program keeps the declared maxima, as without the option.
//!
//! What is proven, by structural induction over the SSA form: any two threads of the scope that
//! both run a value's definition get the same value. A use is dominated by its definition, so
//! all the threads at a use hold one value. This assumes that nothing writes the memory the
//! program loads while the draw runs (the program itself writes none: see the loads below). The
//! rules ([`Lower::mesh_same`]):
//!
//! * user data, and the group input (`v5`, the host's group id); for a console wave also the
//!   wave's index (`s3`);
//! * a scalar instruction of the pure list, or a scalar load, of such values, reading no lane
//!   mask; loads only in a program that writes no memory;
//! * a vector instruction of the pure list with no guard (every thread that reaches it writes
//!   its register), no DPP, SDWA or half selects, of such sources; a `v_cndmask_b32` whose mask
//!   is a function of uniform conditions alone (all of the lanes or none); a buffer load through
//!   such a descriptor at such an address (the index and offset registers it enables: with
//!   neither, every lane loads from one place);
//! * a first-lane read of such a value (any lane holds it); for a console wave also a read the
//!   translation exchanges between the two host waves, whatever it reads;
//! * a join where one value arrives on every edge; or, outside any loop, a join every thread
//!   enters by the same edge (every branch on every path to it tests such a condition) of such
//!   values.
//!
//! Nothing made in a loop qualifies. A thread whose value is the same as every other thread's
//! holds the first lane's value whatever EXEC is (with no lane on the console reads lane 0, which
//! holds it too), so such a read is the thread's own value and needs no exchange
//! ([`Same::Wave`] is enough: the console reads within one wave). Where the exchange is defined it
//! gives that value too; it is not where no lane is on and the slot it then reads was never
//! written (a group that is not a whole number of console waves).
//!
//! An exchange's two group barriers also order the program's LDS between the two host waves of a
//! console wave, which nothing else does in a mesh program: the console's compiler leaves out
//! `s_barrier` inside one wave, and a mesh program gets no analysis of that, unlike compute. So a
//! program that declares LDS keeps its exchanges (and with them those barriers); its counts can
//! still be its own. Five corpus programs declare LDS, each with its own barrier between its
//! writes and its reads.
//!
//! With the counts set at the site:
//!
//! * the counts are clamped to the declared maxima; a pass of a split
//!   ([`MeshSplit`](crate::emit::MeshSplit)) declares the vertices it stores of those the program
//!   asked for; no vertex means no primitive (a culled primitive names vertex 0);
//! * right after the call each lane below the primitive count culls its primitive (and a
//!   program with clip distances gives its vertex the defaults of
//!   [`Lower::mesh_vertex_defaults`]), so a primitive its lane never exports is defined;
//! * every later output write runs only in a lane below the count it belongs to, and a corner
//!   past the vertex count culls its primitive, with or without `mesh_index_bounds`: nothing
//!   past the counts is written or named.
//!
//! The call must be reached on every path to the end, or a lane that left early (a loop stopped
//! at its limit, [`Lower::stopped_lanes_pass_barriers`]) would leave its primitive unwritten
//! inside the count: such a program is lowered again with the declared maxima
//! ([`DECLARED`]). A request the first thread does not reach still sets the counts it would
//! have carried; the console then allocates nothing, and here nothing past those counts is drawn.

use std::cell::{OnceCell, RefCell};

use super::{Lower, Why};
use crate::emit::bitcode::{Attr, Bin, V, pred};
use crate::gfx10::{Fields, NULL, Operand};
use crate::io::Input;
use crate::ir::{EXEC, Inst, M0, Reg, VCC, Value};
use crate::native::StageIo;
use crate::structure::{Atom, LaneExit, Map};

/// The refusal that lowers a program again with the declared maxima: its counts were planned
/// and then not set on every path to the end, or not made where they were planned.
pub(crate) const DECLARED: Why = "mesh output counts not set on every path to the end";

/// How far a value is shown to be one value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Same {
    /// In every thread of a console wave (both host halves of it).
    Wave,
    /// In every thread of the group.
    Group,
}

/// The request's `m0` over values the site holds.
#[derive(Debug)]
enum Term {
    Value(Value),
    Const(u32),
    Op(Bin, Box<Term>, Box<Term>),
}

/// Where a program's counts are set: before instruction `index` of IR block `block` (its end
/// when `index` is its instruction count).
#[derive(Debug)]
struct CountSite {
    block: usize,
    index: usize,
    m0: Term,
}

/// The counts set at the site.
#[derive(Clone, Copy)]
struct Live {
    /// The program's vertex count: lane n stores vertex n below it.
    vertices: V,
    primitives: V,
}

/// The program's shape, as the proofs read it.
struct Shape {
    reached: Vec<bool>,
    cycle: Vec<bool>,
    once: Vec<bool>,
    idom: Vec<usize>,
    /// Whether the program stores to memory, so that two loads of one address may differ.
    writes_memory: bool,
}

/// What a lowering keeps for the option.
#[derive(Default)]
pub(super) struct MeshCounts {
    /// The option.
    pub on: bool,
    /// The retry after [`DECLARED`]: the counts stay the declared maxima.
    pub declared: bool,
    site: Option<CountSite>,
    live: Option<Live>,
    /// Why the counts stay the declared maxima, where the option is on and they do.
    pub kept: Option<Why>,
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
            let cycle = super::cycle_blocks(p);
            Shape {
                reached: index.iter().map(|&k| k != usize::MAX).collect(),
                once: super::once_blocks_after(p, &cycle),
                cycle,
                idom: crate::ir::idoms(&p.blocks, &order, &index),
                writes_memory: p.blocks.iter().flat_map(|b| &b.insts).any(|i| {
                    let name = i.name();
                    (name.contains("store") || name.contains("atomic")) && !name.starts_with("ds_")
                }),
            }
        })
    }

    /// Whether block `a` dominates block `b`.
    fn mesh_dominates(&self, a: usize, mut b: usize) -> bool {
        let idom = &self.mesh_shape().idom;
        loop {
            if a == b {
                return true;
            }
            if idom[b] == b || idom[b] == usize::MAX {
                return false;
            }
            b = idom[b];
        }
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

    /// Whether the group is one console wave, so that the wave's value is the group's.
    fn mesh_one_wave(&self) -> bool {
        self.s
            .threads
            .is_some_and(|t| t.iter().product::<u32>() <= self.wave())
    }

    /// Whether `v`, a value of `reg`, is shown to be one value in every thread of `same` that
    /// runs its definition (the module's text has the rules). What is not shown is not so.
    pub(super) fn mesh_same(&self, same: Same, reg: Reg, v: Value) -> bool {
        let same = if self.mesh_one_wave() {
            Same::Wave
        } else {
            same
        };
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
        // A program with LDS keeps its exchanges: their barriers order its LDS (module notes).
        let own = self.mesh_counts_apply()
            && self.s.lds_dwords == 0
            && self.mesh_same_operand(Same::Wave, inst, f.src.first());
        self.mesh_counts.own_reads += usize::from(own);
        own
    }

    /// Whether `v` holds its value where the site's code runs.
    fn mesh_site_holds(&self, site: (usize, usize), v: Value) -> bool {
        match self.def_block.get(&v) {
            None => true,
            Some(&b) if b != site.0 => self.mesh_dominates(b, site.0),
            Some(_) => {
                self.phi_at.contains_key(&v) || self.def_site(v).is_some_and(|(_, i)| i < site.1)
            }
        }
    }

    /// `v` of scalar register `reg`, on the way to the request's `m0`, over values the site
    /// holds, each the group's; through the scalar instructions between the site and the request.
    fn mesh_count_term(
        &self,
        site: (usize, usize),
        reg: Reg,
        v: Value,
        depth: u32,
    ) -> Result<Term, Why> {
        const MOVED: Why = "an allocation request the count site cannot compute";
        if self.mesh_site_holds(site, v) {
            if !self.mesh_same(Same::Group, reg, v) {
                return Err("counts not shown to be the same in every thread of the group");
            }
            return Ok(Term::Value(v));
        }
        let (b, i) = self.def_site(v).ok_or(MOVED)?;
        let inst = &self.x.p.blocks[b].insts[i];
        let Fields::Sop {
            dst: Some(Operand::Scalar { code, .. }),
            src,
            ..
        } = &inst.fields
        else {
            return Err(MOVED);
        };
        if depth > 16 || Reg::S(*code) != reg || lane_mask(reg) {
            return Err(MOVED);
        }
        let operand = |k: usize| -> Result<Term, Why> {
            match src.get(k) {
                Some(&Operand::Scalar { code, .. }) if code != NULL && !lane_mask(Reg::S(code)) => {
                    let x = inst.read(Reg::S(code)).ok_or(MOVED)?;
                    self.mesh_count_term(site, Reg::S(code), x, depth + 1)
                }
                Some(&Operand::Const(k)) => {
                    crate::resource::inline(k).map(Term::Const).ok_or(MOVED)
                }
                Some(&Operand::Literal(x)) => Ok(Term::Const(x)),
                _ => Err(MOVED),
            }
        };
        let op = match inst.name() {
            "s_mov_b32" => return operand(0),
            "s_or_b32" => Bin::Or,
            "s_and_b32" => Bin::And,
            "s_xor_b32" => Bin::Xor,
            "s_add_i32" | "s_add_u32" => Bin::Add,
            "s_sub_i32" | "s_sub_u32" => Bin::Sub,
            "s_lshl_b32" => Bin::Shl,
            "s_lshr_b32" => Bin::LShr,
            _ => return Err(MOVED),
        };
        Ok(Term::Op(op, Box::new(operand(0)?), Box::new(operand(1)?)))
    }

    /// Where the program's counts can be set, and its request's `m0` there.
    fn mesh_count_site(&self) -> Result<CountSite, Why> {
        let (p, shape) = (self.x.p, self.mesh_shape());
        let requests: Vec<(usize, usize)> = (0..p.blocks.len())
            .filter(|&b| shape.reached[b])
            .flat_map(|b| {
                p.blocks[b].insts.iter().enumerate().filter_map(move |(i, inst)| {
                    let request = inst.name() == "s_sendmsg"
                        && matches!(inst.fields, Fields::Sopp { imm } if imm & 0xF == super::GS_ALLOC_REQ);
                    request.then_some((b, i))
                })
            })
            .collect();
        let &[(at, i)] = &requests[..] else {
            return Err(if requests.is_empty() {
                "no allocation request"
            } else {
                "several allocation requests"
            });
        };
        // The last block before the request that every thread runs, once.
        let mut block = at;
        while !shape.once[block] {
            let up = shape.idom[block];
            if up == block || up == usize::MAX {
                return Err("an allocation request no block every thread runs comes before");
            }
            block = up;
        }
        let index = if block == at {
            i
        } else {
            p.blocks[block].insts.len()
        };
        let before = |&(b, e): &(usize, usize)| {
            shape.reached[b]
                && if b == block {
                    e < index
                } else {
                    !self.mesh_dominates(block, b)
                }
        };
        if self.exports.keys().any(before) {
            return Err("an export the allocation request does not come before");
        }
        let m0 = p.blocks[at].insts[i]
            .read(Reg::S(M0))
            .ok_or("an allocation request without m0")?;
        Ok(CountSite {
            block,
            index,
            m0: self.mesh_count_term((block, index), Reg::S(M0), m0, 0)?,
        })
    }

    /// Plans the counts before anything is lowered: [`Self::mesh_counts_planned`] says whether
    /// the program sets its own.
    pub(super) fn mesh_counts_plan(&mut self) {
        if !self.mesh_counts_apply() {
            return;
        }
        if self.mesh_counts.declared {
            self.mesh_counts.kept = Some(DECLARED);
            return;
        }
        match self.mesh_count_site() {
            Ok(site) => self.mesh_counts.site = Some(site),
            Err(why) => self.mesh_counts.kept = Some(why),
        }
    }

    pub(super) fn mesh_counts_planned(&self) -> bool {
        self.mesh_counts.site.is_some()
    }

    fn mesh_term(&mut self, term: &Term) -> Result<V, Why> {
        Ok(match term {
            Term::Value(v) => self.i32_of(*v)?,
            Term::Const(k) => self.s.m.i32(*k),
            Term::Op(op, a, b) => {
                let (a, b) = (self.mesh_term(a)?, self.mesh_term(b)?);
                let c = self.cur;
                let b = if matches!(op, Bin::Shl | Bin::LShr) {
                    // A scalar shift takes five bits of its count.
                    let k31 = self.s.m.i32(31);
                    self.s.m.bin(c, Bin::And, b, k31)
                } else {
                    b
                };
                self.s.m.bin(c, *op, a, b)
            }
        })
    }

    /// The smaller of `x` and the constant `most`.
    fn mesh_at_most(&mut self, x: V, most: u32) -> V {
        let c = self.cur;
        let k = self.s.m.i32(most);
        let over = self.s.m.cmp(c, pred::IUGT, x, k);
        self.s.m.select(c, over, k, x)
    }

    /// Sets the counts where instruction `i` of block `b` is about to be lowered, if that is
    /// the site: the call, then each lane's culled primitive and default vertex inside them.
    pub(super) fn mesh_counts_at(&mut self, b: usize, i: usize) -> Result<(), Why> {
        let Some(site) = self
            .mesh_counts
            .site
            .take_if(|s| s.block == b && s.index == i)
        else {
            return Ok(());
        };
        let StageIo::Ms(ms) = &self.x.native.io else {
            return Err("mesh counts outside a mesh program");
        };
        let (most_vertices, most_primitives) = (ms.max_vertices, ms.max_primitives);
        // A term the lowering cannot make keeps the declared maxima, as without the option.
        let m0 = self.mesh_term(&site.m0).map_err(|_| DECLARED)?;
        let c = self.cur;
        let (k12, bits, z) = (self.s.m.i32(12), self.s.m.i32(0xFFF), self.s.m.i32(0));
        let vertices = self.s.m.bin(c, Bin::And, m0, bits);
        let primitives = self.s.m.bin(c, Bin::LShr, m0, k12);
        let primitives = self.s.m.bin(c, Bin::And, primitives, bits);
        let vertices = self.mesh_at_most(vertices, most_vertices);
        let primitives = self.mesh_at_most(primitives, most_primitives);
        // A pass of a split stores the program's vertices that are outside its block.
        let stored = match self.mesh_split() {
            Some(split) => {
                let first = self
                    .s
                    .m
                    .i32(u32::from(split.pass) * u32::from(split.excluded));
                let past = self.s.m.bin(c, Bin::Sub, vertices, first);
                let some = self.s.m.cmp(c, pred::IUGT, vertices, first);
                let past = self.s.m.select(c, some, past, z);
                let left_out = self.mesh_at_most(past, u32::from(split.excluded));
                self.s.m.bin(c, Bin::Sub, vertices, left_out)
            }
            None => vertices,
        };
        // A culled primitive names vertex 0: without a vertex there is no primitive.
        let none = self.s.m.cmp(c, pred::EQ, stored, z);
        let primitives = self.s.m.select(c, none, z, primitives);
        let void = self.s.t.void;
        self.s.op(
            c,
            "setMeshOutputCounts",
            Attr::NoUnwind,
            void,
            168,
            &[stored, primitives],
        );
        self.mesh_counts.live = Some(Live {
            vertices,
            primitives,
        });
        let flat = self.mesh_thread();
        let inside = self.s.m.cmp(c, pred::IULT, flat, primitives);
        let at = self.begin_guarded(Some(inside));
        self.s.op(
            self.cur,
            "emitIndices",
            Attr::NoUnwind,
            void,
            169,
            &[flat, z, z, z],
        );
        self.end_guarded(at, &[]);
        self.mesh_live_vertex_defaults(vertices);
        Ok(())
    }

    /// [`Lower::mesh_vertex_defaults`] with the counts set here: for the lanes below the
    /// program's vertex count.
    fn mesh_live_vertex_defaults(&mut self, vertices: V) {
        let stores = self.mesh_default_stores();
        if stores.is_empty() {
            return;
        }
        let c = self.cur;
        let flat = self.mesh_thread();
        let inside = self.s.m.cmp(c, pred::IULT, flat, vertices);
        let (guard, slot) = match self.split_vertex() {
            Some((own, slot)) => (self.s.m.bin(c, Bin::And, own, inside), slot),
            None => (inside, flat),
        };
        let values: Vec<V> = stores
            .iter()
            .map(|&(_, _, bits)| self.s.m.f32(bits))
            .collect();
        let at = self.begin_guarded(Some(guard));
        let void = self.s.t.void;
        for (&(id, col, _), x) in stores.iter().zip(values) {
            let args = [
                self.s.m.i32(id as u32),
                self.s.m.i32(0),
                self.s.m.i8(col),
                x,
                slot,
            ];
            self.s.op(
                self.cur,
                "storeVertexOutput.f32",
                Attr::NoUnwind,
                void,
                171,
                &args,
            );
            self.s.outputs[id].usage |= 1 << col;
        }
        self.end_guarded(at, &[]);
    }

    /// `guard` of an output write, with the lane inside the count it belongs to (the
    /// primitives', or the vertices'), where the program sets its own counts.
    pub(super) fn mesh_live_guard(&mut self, guard: Option<V>, primitive: bool) -> Option<V> {
        let Some(live) = self.mesh_counts.live else {
            return guard;
        };
        let c = self.cur;
        let flat = self.mesh_thread();
        let inside = self.s.m.cmp(
            c,
            pred::IULT,
            flat,
            if primitive {
                live.primitives
            } else {
                live.vertices
            },
        );
        Some(match guard {
            Some(g) => self.s.m.bin(c, Bin::And, g, inside),
            None => inside,
        })
    }

    /// The program's vertex count, where it sets its own counts: a corner at or past it is no
    /// vertex.
    pub(super) fn mesh_live_vertices(&self) -> Option<V> {
        self.mesh_counts.live.map(|live| live.vertices)
    }

    /// After the lowering: the planned counts were set, by a call on every path to the end.
    pub(super) fn mesh_counts_placed(&self) -> Result<(), Why> {
        let planned = self.mesh_counts.site.is_some() || self.mesh_counts.live.is_some();
        if planned
            && !(self.mesh_counts.live.is_some()
                && self
                    .s
                    .m
                    .called_before_every_return("dx.op.setMeshOutputCounts"))
        {
            return Err(DECLARED);
        }
        Ok(())
    }
}
