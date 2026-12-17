//! The native host's translation settings, from the switches the run has (`native_options`). In a
//! file of its own that uses nothing of this crate: the PC's translation map tool
//! (`baremetal-metal/examples/translation_map.rs`) builds it too, so the options it keys its entries
//! by are the phone's, not a copy of them.

use baremetal_shader::emit::Options;

/// One policy for dispatch and translation, fixed for the process before prewarm workers run.
/// Opting in restores the existing builder path; it does not make refused stages supported.
pub fn builder_runs() -> bool {
    static RUNS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *RUNS.get_or_init(|| {
        let runs = baremetal_core::switches::BVH_BUILDER.on();
        if !runs {
            tracing::info!("ray-tracing structure builder off (BAREMETAL_BVH_BUILDER=1 runs it)");
        }
        runs
    })
}

/// `BAREMETAL_SHADER_HEAP_KIND_GUARD`: translated shaders sample a texture at a resource-heap
/// slot they compute only where the slot holds a texture view, zeros elsewhere (`emit`, "Heap
/// kind guard"), and the host keeps the view-kind words they read for that. Off by default.
pub fn heap_kind_guard() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| baremetal_core::switches::SHADER_HEAP_KIND_GUARD.on())
}

/// Whether translations mark the pages their lookups reach (`Options::memory_uses`): whenever
/// `BAREMETAL_POOL_RUNS_IDLE` asks for marks (`measure` or a frame count).
pub fn memory_uses() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| baremetal_core::pool_runs::asked().is_ok_and(|r| r.marks()))
}

pub fn sample_mask_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| baremetal_core::switches::SAMPLE_MASK.on())
}

/// The translation settings of the native host, with 64-bit image atomics under locks or not
/// (`atomic_locks`: what the GPU has, `BAREMETAL_ATOMIC_LOCKS` over it).
pub fn native_options(atomic_locks: bool) -> Options {
    Options {
        wave32_host: true,
        volume_uav_range: baremetal_core::switch_on!(baremetal_core::switches::VOLUME_UAV_RANGE),
        zero_copy_memory: true,
        bvh_no_hit: !builder_runs(),
        shadow_occlusion: baremetal_core::switches::SHADER_SHADOW_OCCLUSION.on(),
        particle_local_waves: baremetal_core::switches::SHADER_PARTICLE_LOCAL_WAVES.on(),
        mesh_index_bounds: baremetal_core::switches::SHADER_MESH_INDEX_BOUNDS.on(),
        no_if_convert: baremetal_core::env_on("BAREMETAL_NO_IF_CONVERT"),
        no_sync_loops: baremetal_core::env_on("BAREMETAL_NO_SYNC_LOOPS"),
        no_comm_waves: baremetal_core::env_on("BAREMETAL_NO_COMM_WAVES"),
        // Lockstep in the paired form as the retry for compute groups of several console waves
        // that the other forms refuse (#376, #2); BAREMETAL_PAIRED_WAVES=0 turns it off. Part of
        // the options, so of the shader cache key.
        paired_waves: paired_waves(std::env::var("BAREMETAL_PAIRED_WAVES").ok().as_deref()),
        atomic_locks,
        barrier_fence: barrier_fence(),
        lds_bounds: baremetal_core::switches::LDS_BOUNDS.on(),
        lds_first_init: baremetal_core::switches::LDS_FIRST_INIT.on(),
        wide_loop_exits: baremetal_core::switches::SHADER_WIDE_LOOP_EXITS.on(),
        water_tile_lighting: baremetal_core::switches::SHADER_WATER_TILE_LIGHTING.on(),
        quad_sample_mask: sample_mask_on(),
        // `BAREMETAL_NATIVE_F16=1`: 16-bit multiply-adds as native halves (#708). Part of the
        // options, so of the shader cache key.
        native_f16: baremetal_core::switches::NATIVE_F16.on(),
        // `BAREMETAL_SHADER_HEAP_KIND_GUARD=1`: textures at heap slots a shader computes are read
        // only where the slot holds one (the view-kind table, [`heap_kind_guard`]). Part of the
        // options, so of the shader cache key.
        heap_kind_guard: heap_kind_guard(),
        // `BAREMETAL_SHADER_MESH_COUNTS=1`: a mesh program sets the output counts its allocation
        // request carries and reads uniform first lanes with no exchange between host waves
        // (`emit`, "Mesh output counts"). Part of the options, so of the shader cache key, for
        // mesh programs alone ([`for_container`]).
        mesh_counts: baremetal_core::switches::SHADER_MESH_COUNTS.on(),
        // `BAREMETAL_POOL_RUNS_IDLE` (`measure` or a frame count): page-table lookups mark the
        // pages they reach (`u0`), for the runs used lately. Part of the options, so of the key.
        memory_uses: memory_uses(),
        ..Options::default()
    }
}

/// `o` as `container` is keyed and translated by it. The mesh counts option
/// ([`Options::mesh_counts`]) changes only mesh translations, so it stays only for a container
/// that holds a mesh program: a run with the option on then finds every other shader's entry
/// where a run without it left it, in its own cache and in the PC's translation map, and a phone
/// that tries the option fetches or translates nothing but mesh programs again. A container that
/// does not parse keeps the option: nothing says it holds no mesh program, and its entry is a
/// refusal either way. With the option off nothing is parsed.
pub fn for_container(container: &[u8], o: Options) -> Options {
    Options { mesh_counts: o.mesh_counts && holds_mesh(container), ..o }
}

/// Whether `container` holds a mesh program, or cannot be read.
fn holds_mesh(container: &[u8]) -> bool {
    use baremetal_shader::{Container, FourCC, HwStage};
    let Ok(c) = Container::parse(container) else { return true };
    let Some(part) = c.part(FourCC::DXIL).or(c.part(FourCC::ACCC)) else { return true };
    baremetal_shader::native_programs(part.data).map_or(true, |programs| programs.iter().any(|p| p.stage == HwStage::Ms))
}

/// `BAREMETAL_BARRIER_FENCE`: the form of group barriers that fence both LDS and UAVs (`emit`'s
/// `BarrierFence`, #323): `combined`, `lds` or `split`; unset, the translator's own. An A/B for the
/// converter's lowering of the combined barrier; another value warns once and is ignored. Part of
/// the options, so of the shader cache key.
fn barrier_fence() -> baremetal_shader::emit::BarrierFence {
    static FORM: std::sync::OnceLock<baremetal_shader::emit::BarrierFence> = std::sync::OnceLock::new();
    *FORM.get_or_init(|| {
        let value = std::env::var("BAREMETAL_BARRIER_FENCE").ok();
        baremetal_shader::emit::BarrierFence::from_switch(value.as_deref()).unwrap_or_else(|e| {
            tracing::warn!("BAREMETAL_BARRIER_FENCE: {e}; the translator's own barriers are kept");
            Default::default()
        })
    })
}

/// Whether the paired retry is on for `BAREMETAL_PAIRED_WAVES` set to `value`: unless it is `0`.
pub fn paired_waves(value: Option<&str>) -> bool {
    value.is_none_or(|v| v.trim() != "0")
}

/// Whether atomics run under locks for `BAREMETAL_ATOMIC_LOCKS` and whether the GPU has the atomics.
pub fn locks_wanted(switch: Option<&str>, gpu_has_them: bool) -> bool {
    match switch.map(str::trim) {
        Some("0") => false,
        Some("1") => true,
        _ => !gpu_has_them,
    }
}

#[cfg(test)]
mod tests {
    use super::{Options, for_container};
    use baremetal_shader::native::synthetic;

    /// The mesh counts option changes only mesh translations, so only a mesh container is keyed
    /// and translated by it: every other shader of a run with the option on has the entry a run
    /// without it made.
    #[test]
    fn only_a_mesh_container_is_keyed_by_the_mesh_counts_option() {
        let (mesh, pixel) = synthetic::counted_pair(Some((17, 1)));
        let on = Options { mesh_counts: true, wave32_host: true, ..Options::default() };
        let off = Options { mesh_counts: false, ..on };
        assert_eq!(for_container(&mesh, on), on);
        assert_eq!(for_container(&pixel, on), off);
        assert_eq!((for_container(&mesh, off), for_container(&pixel, off)), (off, off));
        // What cannot be read keeps the option: nothing says it holds no mesh program.
        assert_eq!(for_container(b"not a container", on), on);
        // The premise: the pixel program translates the same with the option, the mesh program
        // does not.
        let dxil = |c: &[u8], o| baremetal_shader::emit::translate_with(c, o).map(|s| s.dxil).map_err(|e| e.to_string());
        assert_eq!(dxil(&pixel, on), dxil(&pixel, off));
        assert!(dxil(&pixel, on).is_ok());
        assert_ne!(dxil(&mesh, on), dxil(&mesh, off));
    }
}
