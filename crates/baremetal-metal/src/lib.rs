//! Native Metal backend for baremetal-gpu (macOS only; empty on other targets).
//!
//! `backend` is the platform-neutral seam, `metal` its Metal implementation, `msc` the Metal Shader
//! Converter loaded at run time, `mem` page-aligned host reservations for tests and probes.

pub use baremetal_backend::{backend, resources};
#[cfg(target_vendor = "apple")]
mod archive;
#[cfg(any(target_vendor = "apple", test))]
mod archive_due;
#[cfg(any(target_vendor = "apple", test))]
mod ready_compute;
#[cfg(target_vendor = "apple")]
pub use archive::{archive_counts, compile_cpu_time, is_compiler_crash, once_loaded, save_pipeline_archives, write_compile_once};
/// The compile-once stage's archive files: its limits, and which of them the archive loads.
pub mod once;
#[cfg(any(target_vendor = "apple", test))]
mod residency;
#[cfg(any(target_vendor = "apple", test))]
mod heap_commit;
/// Textures resident before the entries that show them (`BAREMETAL_TEXTURE_SWAP_WAIT`).
#[cfg(any(target_vendor = "apple", test))]
mod ahead;
#[cfg(any(target_vendor = "apple", test))]
mod texture_usage;
/// A lower graphics clock asked of the driver (`BAREMETAL_GPU_CLOCK`).
#[cfg(any(target_vendor = "apple", test))]
mod gpu_clock;
#[cfg(any(target_vendor = "apple", test))]
mod dense;
#[cfg(any(target_vendor = "apple", test))]
mod guest_planes;
#[cfg(any(target_os = "ios", test))]
pub mod display_stats;
pub mod disk;
pub mod packed_cache;
#[cfg(target_vendor = "apple")]
pub mod device_report;
#[cfg(target_vendor = "apple")]
mod ro_alias_probe;
#[cfg(target_vendor = "apple")]
mod split_pool;
/// The pool set's relief under memory pressure (`BAREMETAL_METAL_RESIDENCY_SETS=pool-relief`).
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub(crate) mod pool_relief;
/// Pages of title memory brought in before the driver wires them (`BAREMETAL_WIRE_READY`).
pub mod wire_ready;
#[cfg(target_vendor = "apple")]
pub mod frame_time;
#[cfg(target_vendor = "apple")]
pub mod gfx;
#[cfg(any(target_vendor = "apple", test))]
mod encoder_label;
#[cfg(any(target_vendor = "apple", test))]
mod gate_trace;
#[cfg(target_vendor = "apple")]
pub mod mem;
#[cfg(target_vendor = "apple")]
pub mod metal;
#[cfg(target_vendor = "apple")]
pub mod metalfx_temporal;
#[cfg(target_vendor = "apple")]
mod buffer_views;
#[cfg(target_vendor = "apple")]
pub mod memory_trace;
#[cfg(target_vendor = "apple")]
pub mod smooth;
#[cfg(any(target_vendor = "apple", test))]
mod region_walk;
pub mod pressure;
pub mod wired_room;
/// Loading the converter library (Apple hosts and Windows).
#[cfg(any(target_vendor = "apple", windows))]
mod dl;
#[cfg(any(target_vendor = "apple", windows))]
// A Windows host only converts for a phone: what reads this Mac's GPU and OS is unused there.
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub mod msc;
pub mod prebuilt;
pub mod live_source;
pub mod value_trace;
pub mod flight_watch;
pub mod revoked;
#[cfg(target_vendor = "apple")]
pub mod late_work;
#[cfg(target_vendor = "apple")]
mod fill_order;
#[cfg(target_vendor = "apple")]
mod stalled;
#[cfg(any(target_vendor = "apple", test))]
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
mod unaccepted;
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub mod render_record;
pub mod title_wait;
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
mod depth_export;
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
mod render_used;
#[cfg(target_vendor = "apple")]
mod render_warm;
#[cfg(target_vendor = "apple")]
pub use render_warm::held as render_warm_held;
mod split_trace;
// The test files name this crate as cargo's test executables do.
#[cfg(all(target_vendor = "apple", feature = "selftest"))]
extern crate self as baremetal_metal;
#[cfg(all(target_vendor = "apple", feature = "selftest"))]
pub mod selftest;
#[cfg(target_vendor = "apple")]
mod pass_timing;
#[cfg(target_vendor = "apple")]
pub mod present;
