//! `BAREMETAL_SHADER_OPT` bit 64 (wide loads, `lower/shader_opt.rs`) at offsets the program
//! computes: four dwords a call only where no dword's offset can wrap past 2^32, and not for a
//! load one of whose dwords is the host's frame interval. Hand-assembled programs
//! (`llvm-mc -mcpu=gfx1030` encodings).

use super::container::SigElement;
use super::lower::{self, Lowered, Parts, SHADER_OPT_BITS};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{io, ir, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;
const S_WAITCNT_LGKM: u32 = 0xBF8C_C07F;
const WIDE: u32 = 64;

fn table(user_data: u8) -> RootParam {
    RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data, slot: 0 }
}

fn view(kind: ResourceType, table_offset_dwords: u32) -> UsedResource {
    UsedResource { kind, root: RootType::Table, table_offset_dwords, lower_bound: 0, stride: 0, dwords: 4, user_data: 0, slot: 0 }
}

fn parts_lowered(native: &NativeProgram, outputs: Vec<SigElement>, bits: u32, options: super::Options) -> Lowered {
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track");
    let io = io::raise(&p, native).expect("io::raise");
    let old = SHADER_OPT_BITS.replace(Some(bits));
    let l = lower::lower_graphics_pruned(
        &Parts {
            native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: vec![],
            outputs,
            prims: vec![],
            mesh_stride: 0,
            mesh_fit: Default::default(),
            atomic_locks: false,
            bias_as_gradients: false,
            narrow_waves: false,
            wave32_host: false,
            zero_copy_memory: false,
            volume_uav_range: false,
            rect_list: false,
            copy_params: [0; 32],
            bvh_no_hit: false,
            builder_fenced: false,
            view_marks: false,
        },
        false,
        None,
        options,
    );
    SHADER_OPT_BITS.set(old);
    let l = l.expect("translates");
    #[cfg(windows)]
    if let Ok(mut v) = super::validator::Validator::load(super::validator::Validator::default_path().as_deref()) {
        v.validate(&mut l.dxil.clone()).expect("DXIL validation failed");
    }
    l
}

/// The raw buffer loads of `l`, as (offset constant if it is one, mask).
fn raw_loads(l: &Lowered) -> Vec<(Option<i64>, u32)> {
    l.raw_loads.iter().map(|(_, args)| (args[2], args[4].expect("a constant mask") as u32)).collect()
}

/// `s_buffer_load_dwordx16 s[16:31]` from a raw SRV (table dword 0) at the offset `setup`
/// leaves in s40, each dword stored to a raw UAV (table dword 4) so that all are read; lowered
/// with `BAREMETAL_SHADER_OPT=bits`.
fn computed_scalar_load(setup: &[u32], bits: u32) -> Vec<(Option<i64>, u32)> {
    let mut w = vec![
        0xBE84_0300, // s_mov_b32 s4, s0
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0202,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[4:5], 0
        0xF408_0302,
        0xFA00_0010, // s_load_dwordx4 s[12:15], s[4:5], 0x10
        S_WAITCNT_LGKM,
    ];
    w.extend(setup);
    w.extend([0xF430_0404, 40 << 25, S_WAITCNT_LGKM]); // s_buffer_load_dwordx16 s[16:31], s[8:11], s40
    for k in 0..16 {
        w.extend([
            0x7E02_0210 + k,       // v_mov_b32 v1, s<16 + k>
            0xE070_0000 | (4 * k), // buffer_store_dword v1, off, s[12:15], 0 offset:<4k>
            0x8003_0100,
        ]);
    }
    w.push(S_ENDPGM);
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 8,
        layout: vec![table(0)],
        used: vec![view(ResourceType::Srv, 0), view(ResourceType::Uav, 4)],
        io: StageIo::Cs(ComputeIo { rsrc2: 2 << 1, threads: [1, 1, 1] }),
        code: w.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    raw_loads(&parts_lowered(&native, vec![], bits, super::Options::default()))
}

/// A computed offset whose low four bits are zero, or whose largest value leaves room for all
/// sixteen dwords, is read four dwords a call; one that may lie within 60 bytes of 2^32 and is
/// not 16-byte aligned is read a dword a call, as without the bit.
#[test]
fn a_computed_offset_is_read_four_a_call_only_where_no_dword_can_wrap() {
    let aligned = [0x8F28_8400]; // s_lshl_b32 s40, s0, 4
    let small = [0x8728_FF00, 0x0000_03FC]; // s_and_b32 s40, s0, 0x3fc
    let any = [0x8F28_8200]; // s_lshl_b32 s40, s0, 2
    for setup in [&aligned[..], &small, &any] {
        let narrow = computed_scalar_load(setup, 0);
        assert_eq!(narrow.len(), 16, "a call a dword without the bit");
        assert!(narrow.iter().all(|&(_, mask)| mask == 1));
    }
    for setup in [&aligned[..], &small] {
        let wide = computed_scalar_load(setup, WIDE);
        assert_eq!(wide.iter().map(|l| l.1).collect::<Vec<_>>(), [0xF; 4], "{setup:x?}: {wide:x?}");
    }
    assert_eq!(computed_scalar_load(&any, WIDE), computed_scalar_load(&any, 0), "may wrap: as without the bit");
}

/// SMEM `s_load_dword*` (`op` 2: four dwords, 3: eight) at `s[sbase:sbase+1] + offset`.
const fn s_load(op: u32, sdata: u8, sbase: u8, offset: u32) -> [u32; 2] {
    [0x3D << 26 | op << 18 | (sdata as u32) << 6 | (sbase as u32 >> 1), 125 << 25 | offset]
}

/// MUBUF `buffer_store_dword vdata, off, s[srsrc:srsrc+3], 0 offset:byte_off`.
const fn buffer_store_dword(vdata: u8, srsrc: u8, byte_off: u32) -> [u32; 2] {
    [0x38 << 26 | 0x1C << 18 | (byte_off & 0xFFF), 0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8]
}

/// Title memory at an address from root constants (s[0:1]): `global_load_dwordx4` and
/// `s_load_dwordx8` through the page table, every dword stored so that all are read; lowered
/// with `BAREMETAL_SHADER_OPT=bits`.
fn title_memory_loads(bits: u32) -> Lowered {
    let mut w = vec![0xBE85_0380]; // s_mov_b32 s5, 0 (s[4:5]: the table at s4)
    w.extend(s_load(2, 8, 4, 0)); // s_load_dwordx4 s[8:11], s[4:5], 0: the result UAV
    w.push(0x7E02_0280); // v_mov_b32 v1, 0
    // global_load_dwordx4 v[2:5], v1, s[0:1]
    w.extend([0x37 << 26 | 14 << 18 | 2 << 14, 1 | 2 << 24]);
    w.extend(s_load(3, 12, 0, 0x20)); // s_load_dwordx8 s[12:19], s[0:1], 0x20
    w.push(0xBF8C_0000); // s_waitcnt
    for k in 0..4 {
        w.extend(buffer_store_dword(2 + k as u8, 8, 4 * k));
    }
    for k in 0..8 {
        w.push(0x7E0C_0200 | (12 + k)); // v_mov_b32 v6, s<12 + k>
        w.extend(buffer_store_dword(6, 8, 16 + 4 * k));
    }
    w.push(S_ENDPGM);
    let constants = RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 };
    let uav = UsedResource { user_data: 4, slot: 1, ..view(ResourceType::Uav, 0) };
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 8,
        layout: vec![constants, RootParam { slot: 1, ..table(4) }],
        used: vec![uav],
        io: StageIo::Cs(ComputeIo { rsrc2: 8 << 1, threads: [1, 1, 1] }),
        code: w.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    parts_lowered(&native, vec![], bits, super::Options::default())
}

/// Title memory's loads at computed addresses are read four dwords a call with the bit: the
/// offset is that of the first page in a view that holds the page whole, and each dword on the
/// next page is still taken from that page's own lookup (`tail_pick`).
#[test]
fn title_memory_loads_are_read_four_a_call_with_the_bit() {
    let narrow = title_memory_loads(0);
    let wide = title_memory_loads(WIDE);
    assert!(narrow.memory && wide.memory, "title memory through the page table");
    let (n, w) = (raw_loads(&narrow), raw_loads(&wide));
    // The four dwords of the global load in one call, the eight of the scalar load in two.
    assert_eq!(n.len() - w.len(), 3 + 6, "{n:x?}\n{w:x?}");
    assert_eq!(w.iter().filter(|l| l.1 == 0xF).count(), 3);
    assert!(n.iter().all(|l| l.1 == 1));
}

/// The auto-exposure program's frame interval (`Options::frame_seconds_at`) replaces one dword
/// of a table constant buffer's load with the host's user data; with bit 64 that load is read a
/// dword a call as before, so the interval still replaces it.
#[test]
fn a_load_holding_the_frame_interval_keeps_it_with_wide_loads() {
    let w = [
        0xBE84_0300, // s_mov_b32 s4, s0
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0202,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[4:5], 0
        S_WAITCNT_LGKM,
        0xF428_0404,
        0xFA00_03A0, // s_buffer_load_dwordx4 s[16:19], s[8:11], 0x3a0
        S_WAITCNT_LGKM,
        0x7E00_0210, // v_mov_b32 v0, s16
        0x7E02_0211, // v_mov_b32 v1, s17
        0x7E04_0212, // v_mov_b32 v2, s18
        0x7E06_0213, // v_mov_b32 v3, s19
        0xF800_180F,
        0x0302_0100, // exp mrt0 v0, v1, v2, v3 done vm
        S_ENDPGM,
    ];
    let native = NativeProgram {
        stage: HwStage::Ps,
        wave64: false,
        vgprs: 8,
        layout: vec![table(0)],
        used: vec![view(ResourceType::Cbv, 0)],
        io: StageIo::Ps { inputs: vec![], input_addr: 0, db_shader_control: 0, patches: vec![] },
        code: w.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let target = SigElement {
        name: "SV_Target".into(),
        index: 0,
        kind: 16,
        comp: 9,
        interp: 0,
        row: Some(0),
        col: 0,
        cols: 4,
        usage: 0,
        half: false,
    };
    let options = super::Options { frame_seconds_at: Some(0x3A4), ..Default::default() };
    let interval = |l: &Lowered| l.user_data.iter().any(|u| u.slot == super::FRAME_SECONDS);
    let narrow = parts_lowered(&native, vec![target.clone()], 0, options);
    assert!(interval(&narrow), "dword 1 is the frame interval");
    assert_eq!(raw_loads(&narrow).len(), 3, "the other three, a call each");
    let wide = parts_lowered(&native, vec![target], WIDE, options);
    assert!(interval(&wide), "and with wide loads");
    assert_eq!(wide.dxil, narrow.dxil);
}
