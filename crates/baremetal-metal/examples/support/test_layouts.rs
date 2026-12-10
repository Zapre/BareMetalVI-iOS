//! The conversions the GPU tests ask for with root layouts of their own, for `prebake --dxil`:
//! a host with no converter (`selftest::run` on a phone) finds them in the cache like the rest.
//! Each is a copy of what its test does, so it follows the test by hand: a test that changes its
//! shader or layout shows as a miss in the self-test's log, with the key to look for.

use baremetal_metal::backend::{RootLayout, RootParam};
use std::path::Path;

/// `(what, DXIL, layout)` of every such conversion; `fixtures` is `tests/fixtures`.
pub fn conversions(fixtures: &Path) -> Vec<(String, Vec<u8>, RootLayout)> {
    let mut v = Vec::new();
    // tests/render.rs, `heap_sampled`: the pixel shader with one static sampler, point then
    // anisotropic (`a_static_sampler_samples_a_heap_texture`).
    let point = [0, 3, 3, 3, 0, 1, 1, 0, 0, f32::MAX.to_bits()];
    let aniso = [0x55, 1, 1, 1, 0, 4, 1, 0, 0, 12.0f32.to_bits()];
    let heap_ps = std::fs::read(fixtures.join("heap_ps.dxil")).expect("heap_ps.dxil");
    for (name, sampler) in [("point", point), ("anisotropic", aniso)] {
        v.push((
            format!("heap_ps, {name} static sampler"),
            heap_ps.clone(),
            RootLayout {
                params: vec![RootParam::Constants { register: 0, space: 0, dwords: 4 }],
                bounds_checked: true,
                static_samplers: vec![sampler],
            },
        ));
    }
    // tests/resources.rs, `barrier_free_indirect_compute_dispatches_batch_into_one_gate_and_
    // barriers_split_producers`: the slow producer, translated from machine words.
    v.push((
        "the slow producer of the barrier test".to_owned(),
        slow_producer(),
        RootLayout {
            params: vec![
                RootParam::Constants { register: 0, space: baremetal_shader::emit::USER_DATA_SPACE, dwords: 4 },
                RootParam::Srv { register: 1, space: baremetal_shader::emit::MEMORY_SPACE },
            ],
            bounds_checked: true,
            static_samplers: vec![],
        },
    ));
    v
}

/// The DXIL of the test's slow producer: its block, line for line, up to the translation.
#[allow(unused_imports)]
fn slow_producer() -> Vec<u8> {
    use baremetal_shader::emit::{Options, USER_DATA_SPACE, emit_with};
    use baremetal_shader::native::{
        ComputeIo, HwStage, NativeProgram, ResourceType, RootParam as NRootParam, RootType,
        StageIo, UsedResource,
    };
    use baremetal_shader::{Container, io, ir, resource, structure};
    let words: &[u32] = &[
        0xBE84_0302, // s_mov_b32 s4, s2
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0202,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[4:5], 0x0
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0xBE86_0300, // s_mov_b32 s6, s0
        0xBE87_0381, // s_mov_b32 s7, 1
        0x8007_8107, // loop: s_add_u32 s7, s7, 1
        0x8086_8106, // s_sub_u32 s6, s6, 1
        0xBF01_8006, // s_cmp_lg_i32 s6, 0
        0xBF85_FFFC, // s_cbranch_scc1 loop (-4)
        0x7E02_0207, // v_mov_b32 v1, s7
        0xE070_0000,
        0x8002_0100, // buffer_store_dword v1, off, s[8:11], 0
        0xBF81_0000, // s_endpgm
    ];
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 4,
        layout: vec![
            NRootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 2,
                base_register: 0,
                user_data: 0,
                slot: 0,
            },
            NRootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 2,
                slot: 1,
            },
        ],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 2,
            slot: 1,
        }],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 3 << 1,
            threads: [1, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let p_ir = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p_ir).expect("structure");
    let res = resource::track(&p_ir, &native.layout, native.stage, Some(&st)).expect("track");
    let io_ir = io::raise(&p_ir, &native).expect("io::raise");
    let mut empty = b"DXBC".to_vec();
    empty.extend([0; 16]);
    empty.extend([1, 0, 0, 0]);
    empty.extend(32u32.to_le_bytes());
    empty.extend(0u32.to_le_bytes());
    let c = Container::parse(&empty).expect("container");
    let cs = emit_with(&c, &native, &p_ir, &st, &io_ir, &res, Options::default()).expect("emit");
    cs.dxil
}
