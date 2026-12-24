//! The native host: baremetal-gpu's work for a host GPU API reached through `baremetal_backend`'s
//! traits instead of `windows::Win32::Graphics::Direct3D12`. Platform neutral and generic over the
//! backend, so it builds (and is linted) on the Windows target too; on macOS it is instantiated with
//! `baremetal_metal::metal::Metal` ([`Host`]). The D3D12 host (`host.rs`, `draw.rs`, ...) is untouched.
//!
//! Module selection is by `cfg`, not at run time: `crate::host` and everything under it exist only
//! with `cfg(windows)`, and this module is what a macOS build links the title-facing objects
//! (`list.rs`, `queue.rs`, `fence.rs`) to.
//!
//! [`memory`] title memory as zero-copy pools (no shadow, watch or copy-back), [`descriptors`]
//! the title's views for the backend, [`list`] a command list, [`host`] queues, pipelines, heaps and
//! submission, [`title`] the title's queues, fences and lists on top of them; `glue` (macOS) is
//! the one instance the title-facing objects call, and its [`pool_observer`] is what the runtime's
//! physical-memory observer forwards to.

/// Whether environment variable `$name` is set, read once per call site (draws ask per draw).
/// For an on/off switch use `baremetal_core::env_on!` instead: it reads `1` (any non-zero number)
/// as on, `0`, empty and unset as off, and warns once on any other value (#276).
macro_rules! env_set {
    ($name:literal) => {{
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os($name).is_some())
    }};
}

/// Whether the pass trace's window is open (`BAREMETAL_TRACE_PASSES`, see `glue::pass_present`):
/// false unless that variable is set, so every pass-trace line costs one relaxed load otherwise.
static PASS_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn pass_on() -> bool {
    PASS_ON.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether the kernel holds one of the GPU's submissions now
/// (`baremetal_metal::gfx::kernel_holds_submissions`): the streamed-memory relief
/// (`baremetal_hle`'s `stream_budget`) must not raise the title's budget then, as the frame stands
/// for the kernel, not for streaming. Never without Metal.
pub fn kernel_holds_submissions() -> bool {
    #[cfg(target_vendor = "apple")]
    return baremetal_metal::gfx::kernel_holds_submissions();
    #[cfg(not(target_vendor = "apple"))]
    false
}

/// The draws the title has recorded since its start (the frame log's `recorded`); none without Metal.
/// The budget of streamed memory that grows (`baremetal_hle`'s `stream_budget::grow`) tells a world
/// from a loading screen by them.
pub fn draws_recorded() -> u64 {
    #[cfg(target_vendor = "apple")]
    return glue::draw_counts().0;
    #[cfg(not(target_vendor = "apple"))]
    0
}

/// What the phone's wired memory means for us, for the readers of it in `baremetal_hle`.
pub use baremetal_metal::wired_room;

#[cfg(target_vendor = "apple")]
mod ab;
pub mod addr;
pub(crate) mod live;
pub(crate) mod regions;
pub(crate) mod table_patch;
pub(crate) mod pool_hit;
pub(crate) mod gpu_stop;
pub(crate) mod texture_pages;
pub(crate) mod waiting_views;
pub mod give_back;
pub mod console_state;
mod command_verify;
pub(crate) mod content_hash;
pub mod cpu_kind;
pub mod cpu_watch;
pub(crate) mod descriptor_trace;
mod gpu_write_span;
mod held_trace;
mod stale_views;
pub(crate) mod table_ahead;
pub(crate) mod table_reach;
pub(crate) mod typed_entries;
pub(crate) mod compute_warm;
#[cfg(any(test, target_vendor = "apple"))]
pub mod boot_warm;
pub mod compile_list;
#[cfg(windows)]
pub mod render_list;
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub mod compile_once;
pub(crate) mod follow;
pub(crate) mod release_views;
pub(crate) mod runs_idle;
pub(crate) mod view_pages;
// The pool trace's format and its replay; tools/pool-replay builds them on any host. The
// recorder (`BAREMETAL_POOL_TRACE`): what it writes, and the host's side.
pub(crate) mod pool_trace;
#[cfg(test)]
mod pool_replay;
#[cfg(test)]
mod present_tests;
pub(crate) mod pool_trace_rec;
pub(crate) mod pool_trace_sink;
pub(crate) mod use_marks;
pub(crate) mod write_guard;
pub(crate) mod write_check;
mod fast_trace;
pub mod descriptors;
pub(crate) mod dropped_work;
pub mod freed;
mod entries;
pub(super) mod exposure;
#[cfg(target_vendor = "apple")]
pub(crate) mod ambient;
#[cfg(target_vendor = "apple")]
pub(crate) mod bvh_copy_trace;
#[cfg(any(test, target_vendor = "apple"))]
mod copies;
#[cfg(target_vendor = "apple")]
mod dispatch_how;
pub(crate) mod compute_hold;
pub(crate) mod draw_wait;
pub(crate) mod split_draws;
pub(crate) mod dispatch_input;
#[cfg(target_vendor = "apple")]
mod dispatch_note;
#[cfg(target_vendor = "apple")]
pub(crate) mod glue;
#[cfg(target_vendor = "apple")]
pub(crate) mod rec_trace;
#[cfg(target_vendor = "apple")]
mod present_dump;
#[cfg(target_vendor = "apple")]
mod present_planes;
#[cfg(target_vendor = "apple")]
mod metalfx;
#[cfg(target_vendor = "apple")]
pub mod smooth;
pub(crate) mod own_light;
pub mod prep_error;
#[cfg(target_vendor = "apple")]
mod root_words;
pub mod host;
#[cfg(target_vendor = "apple")]
pub(crate) use command_verify::PrepMode as GuestMode;
#[cfg(target_vendor = "apple")]
pub(crate) mod ic_trace;
#[cfg(any(test, target_vendor = "apple"))]
pub(crate) mod later;
pub mod list;
#[cfg(target_vendor = "apple")]
pub(crate) mod list_local;
#[cfg(target_vendor = "apple")]
pub(crate) mod live_names;
#[cfg(any(test, target_vendor = "apple"))]
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub mod runaway;
#[cfg(any(test, target_vendor = "apple"))]
pub(crate) mod skips;
mod value_writes;
pub mod memory;
pub use memory::{set_pool_release_hook, watch_value_writes, what_covers};
/// The title's camera, for `smooth::set_camera`.
pub use baremetal_backend::smooth::view::View;

/// The right stick as the controller gives it, for the late turn of the pictures shown
/// (`BAREMETAL_SMOOTH=<rate>:<behind>:turn`). Off, one load of a pointer that is not set. Here and not
/// in `smooth`, which is not built without Metal: the pad's side is.
pub use baremetal_backend::smooth::turn::stick as turn_stick;
#[cfg(any(test, target_vendor = "apple"))]
pub(crate) mod off_lock;
#[cfg(target_vendor = "apple")]
pub mod offline;
#[cfg(target_vendor = "apple")]
mod pipeline_trace;
mod prep_slot;
pub mod shaders;
pub(crate) mod options;
pub mod silent;
pub mod state;
#[cfg(any(test, target_vendor = "apple"))]
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
mod submit_ahead;
#[cfg(any(test, target_vendor = "apple"))]
mod submit_queue;
pub mod textures;
#[cfg(target_vendor = "apple")]
mod timer_wake;
#[cfg(target_vendor = "apple")]
mod title_reads;
#[cfg(target_vendor = "apple")] // textures.rs only builds the write watch on macOS
pub use textures::{note_texture_copy, note_texture_write, texture_marks_on};
pub mod title;
pub(crate) mod twin;
#[cfg(target_vendor = "apple")]
pub(crate) mod uav_clear;
#[cfg(target_vendor = "apple")]
mod uav_clear_regions;

#[cfg(target_vendor = "apple")]
pub type Host = host::NativeHost<baremetal_metal::metal::Metal>;

#[cfg(target_vendor = "apple")]
pub use glue::{
    PreparedCompute, create_layer, frame_stats, frames_presented, last_frame, pass_key,
    pool_observer, pools, prepare_compute, set_event_hook, set_layer, set_present_hook, shader_stats,
};

/// Whether reads of pool-backed title memory skip the kernel call (`BAREMETAL_PLAIN_READS`, on
/// on iOS, else off; [`memory::PoolTable::read_plain`], [`memory::PoolTable::read_mapped_plain`]).
#[cfg(target_vendor = "apple")]
fn plain_reads() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    ab::Switch::PlainReads.enabled(*ON.get_or_init(title_reads::plain_reads_at_launch))
}

/// Reads `out.len()` bytes at `at` from this process, false if they cannot be read (unmapped
/// memory: the kernel checks, nothing faults).
///
/// With `BAREMETAL_PLAIN_READS` (on on iOS) a read that title pools show whole is copied from the
/// pools' own mappings instead (no kernel call; a `mach_vm_read_overwrite` of 256 bytes cost about
/// 0.8 us against 0.08 us for the copy when measured, and a long one builds a VM copy of the
/// range): up to [`memory::PLAIN_READ_MAX`] bytes from one pool under the table's lock, longer
/// ones piece by piece without it. Texture probes and descriptor record loads make tens of
/// thousands of these reads a frame. The frame-time line counts both kinds (`plain_reads`,
/// `kernel_reads`).
pub fn safe_read(at: *const u8, out: &mut [u8]) -> bool {
    #[cfg(target_vendor = "apple")]
    {
        use baremetal_metal::frame_time::{Metric, count};
        if plain_reads() {
            let pools = glue::pools();
            let read = if out.len() <= memory::PLAIN_READ_MAX {
                pools.read_plain(at as usize, out)
            } else {
                pools.read_mapped_plain(at as usize, out, |_, _| false) == Some(true)
            };
            if read {
                count(Metric::PlainReads, 1);
                return true;
            }
        }
        count(Metric::KernelReads, 1);
        kernel_read(at, out)
    }
    #[cfg(windows)]
    {
        windows_read(at, out)
    }
    #[cfg(not(any(target_vendor = "apple", windows)))]
    {
        let _ = (at, out);
        false
    }
}

/// [`safe_read`] on Windows, where the host's tests run over a recording backend: the kernel checks
/// the source range (`ReadProcessMemory` of this process), nothing faults.
#[cfg(windows)]
fn windows_read(at: *const u8, out: &mut [u8]) -> bool {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut core::ffi::c_void;
        fn ReadProcessMemory(process: *mut core::ffi::c_void, base: *const core::ffi::c_void, buffer: *mut core::ffi::c_void, size: usize, read: *mut usize) -> i32;
    }
    let mut read = 0usize;
    // SAFETY: `out` is writable for its length; the kernel validates the source range.
    unsafe { ReadProcessMemory(GetCurrentProcess(), at.cast(), out.as_mut_ptr().cast(), out.len(), &mut read) != 0 && read == out.len() }
}

/// [`safe_read`] by the kernel: `mach_vm_read_overwrite` checks the source range, nothing faults.
#[cfg(target_vendor = "apple")]
fn kernel_read(at: *const u8, out: &mut [u8]) -> bool {
    {
        unsafe extern "C" {
            static mach_task_self_: u32;
            fn mach_vm_read_overwrite(
                task: u32,
                address: u64,
                size: u64,
                data: u64,
                out_size: *mut u64,
            ) -> i32;
        }
        let mut got = 0u64;
        // SAFETY: `out` is writable for its length; the kernel validates the source range.
        let r = unsafe {
            mach_vm_read_overwrite(
                mach_task_self_,
                at as u64,
                out.len() as u64,
                out.as_mut_ptr() as u64,
                &mut got,
            )
        };
        r == 0 && got == out.len() as u64
    }
}

/// Whether all of `[at, at + len)` is mapped readable in this process now (one kernel query a
/// region; nothing is read). `false` where the host cannot ask.
pub fn readable(at: u64, len: u64) -> bool {
    #[cfg(target_vendor = "apple")]
    {
        unsafe extern "C" {
            static mach_task_self_: u32;
            fn mach_vm_region(
                task: u32,
                address: *mut u64,
                size: *mut u64,
                flavor: i32,
                info: *mut i32,
                count: *mut u32,
                object_name: *mut u32,
            ) -> i32;
        }
        /// `VM_REGION_BASIC_INFO_64` and its count of 32-bit words; `VM_PROT_READ`.
        const BASIC_INFO_64: i32 = 9;
        const BASIC_INFO_COUNT_64: u32 = 9;
        const PROT_READ: i32 = 1;
        let Some(end) = at.checked_add(len) else { return false };
        let mut next = at;
        while next < end {
            let (mut address, mut size, mut info, mut count, mut name) = (next, 0u64, [0i32; 16], BASIC_INFO_COUNT_64, 0u32);
            // SAFETY: out-parameters of the sizes the call writes; the kernel validates the address.
            let r = unsafe {
                mach_vm_region(mach_task_self_, &mut address, &mut size, BASIC_INFO_64, info.as_mut_ptr(), &mut count, &mut name)
            };
            // The region at or after `next`: a later start is a hole. `info[0]` is `protection`.
            if r != 0 || address > next || info[0] & PROT_READ == 0 || size == 0 {
                return false;
            }
            let Some(region_end) = address.checked_add(size) else { return true };
            next = region_end;
        }
        true
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        let _ = (at, len);
        false
    }
}

#[cfg(all(test, target_vendor = "apple"))]
mod tests;

#[cfg(test)]
mod vertex_tests;

#[cfg(test)]
mod typed_entries_tests;

#[cfg(all(test, target_vendor = "apple"))]
mod refusal_tests;
