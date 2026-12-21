//! D3D12.X on host D3D12.
//!
//! D3D12.X records commands from code inlined into the title, which writes
//! packets into the command list while its put pointer is below a limit and
//! calls the list's method otherwise. Our lists keep the limits at zero, so
//! every command arrives here as a call, to be run on host D3D12. The
//! title's GPU addresses are CPU addresses (console memory is unified).
//!
//! [`device`] is the device object titles create, [`dxgi`] its adapter side,
//! [`resource`] heaps and resources, [`fence`] fences, [`queue`] command
//! queues, [`list`] command allocators and lists, [`descriptor`]
//! descriptor heaps, [`root`] root signatures, [`query`] query heaps,
//! [`signature`] command signatures, [`pipeline`] pipeline states,
//! [`frame`] frame pacing, [`object`] what all console graphics objects
//! share, [`console`] which console model the title sees, `external` host
//! libraries recording into title lists. Planned:
//! `present` (swap chain).

pub mod clock;
pub mod console;
mod created;
pub mod descriptor;
pub mod device;
pub mod dxgi;
pub mod fence;
pub mod fence_lag;
pub mod frame;
mod hold;
pub mod kit;
mod linked_cache;
pub mod list;
pub mod object;
pub mod pipeline;
pub mod query;
pub mod queue;
// Plain std, so its tests run everywhere.
#[cfg(test)]
mod ranges;
pub mod resource;
pub mod root;
pub mod root_trace;
mod rootser;
mod sampler;
#[cfg(any(target_vendor = "apple", test))]
pub mod shader_cache;
#[cfg(any(target_vendor = "apple", test))]
pub mod native_entry;
#[cfg(target_vendor = "apple")]
mod prewarm;
pub mod signature;
mod switch;
#[cfg(target_vendor = "apple")]
mod variant;
pub mod native;

/// Wakes and drains the GPU's queued work before the process exits (`baremetal_metal::gfx::stop_gpu`).
#[cfg(target_vendor = "apple")]
pub use baremetal_metal::gfx::stop_gpu;
/// Writes the pipelines still queued for the archives before the process exits
/// (`baremetal_metal::save_pipeline_archives`, #217).
#[cfg(target_vendor = "apple")]
pub use baremetal_metal::save_pipeline_archives;

/// The host runs low on memory before the system has warned (`baremetal_metal::pressure::running_low`; `hle`'s
/// relief): only the pool set's relief acts on it.
#[cfg(target_vendor = "apple")]
pub use baremetal_metal::pressure::running_low;

/// Window presentation signals shared with the native AppKit host.
#[cfg(target_vendor = "apple")]
pub use baremetal_metal::present::{
    first_window_drawable_presented, set_window_hidden, watch_first_window_drawable,
};
