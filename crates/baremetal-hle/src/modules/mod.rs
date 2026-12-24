//! Implementations, one module per area of the console API.
//!
//! Adding an API: write an `extern "system"` function named exactly like
//! the import, then list it with `hle_export!` in the module's `module()`.
//! Run `baremetal census` over your titles to see what is still missing.
//!
//! Planned areas (driven by census results, not by completeness):
//! `file` (package paths), `thread` (TLS callbacks for title threads),
//! `xaudio2`, `xstore` stubs.

pub mod app_state;
#[cfg(any(test, target_vendor = "apple"))]
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub mod apu;
pub mod audio;
#[cfg(any(all(target_vendor = "apple", target_arch = "aarch64"), test))]
pub(crate) mod camera;
pub mod d3d12x;
pub mod display;
pub mod dsp;
#[cfg(target_vendor = "apple")]
pub mod dstorage;
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub(crate) mod films;
pub mod gpk;
#[cfg(target_vendor = "apple")]
mod read_cache;
pub mod gameinput;
pub mod kernel;
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub(crate) mod movie_reads;
pub(crate) mod load_steps;
/// Where the time of the title's reads goes, for DirectStorage's line (`BAREMETAL_TRACE_PLACE`).
#[cfg(any(test, target_vendor = "apple"))]
pub(crate) mod load_waits;
#[cfg(any(test, target_vendor = "apple"))]
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub(crate) mod sound_watch;
/// Decoded sound packets kept for the next time (`BAREMETAL_SOUND_STORE_MB`).
#[cfg(any(test, target_vendor = "apple"))]
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub(crate) mod sound_store;
/// The device's queue of sound after the app was held up (`BAREMETAL_SOUND_HALTS`).
#[cfg(any(test, target_vendor = "apple"))]
pub(crate) mod sound_halts;
/// The device's queue of sound after iOS took it away (`BAREMETAL_SOUND_CALLS`).
#[cfg(any(test, target_vendor = "apple"))]
pub mod sound_calls;
pub(crate) mod offline_objects;
pub mod rpcrt4;
pub mod speech;
pub mod storage;
#[cfg(target_vendor = "apple")]
#[cfg(target_vendor = "apple")]
pub mod command_page_trap;
pub mod image_pointers;
pub mod command_pages;
#[cfg(any(test, target_vendor = "apple"))]
pub mod face_turns;
#[cfg(any(test, target_vendor = "apple"))]
#[cfg_attr(not(all(target_vendor = "apple", target_arch = "aarch64")), allow(dead_code))]
pub(crate) mod render_scale;
pub mod stream_budget;
#[cfg(target_vendor = "apple")]
pub mod stream_give_back;
#[cfg(target_vendor = "apple")]
pub(crate) mod fault_scan;
#[cfg(target_vendor = "apple")]
pub mod stripe_watch;
#[cfg(any(test, all(target_vendor = "apple", target_arch = "aarch64")))]
pub(crate) mod sun_hold;
pub mod title_clock;
#[cfg(any(test, all(target_vendor = "apple", target_arch = "aarch64")))]
pub(crate) mod title_values;
#[cfg(target_vendor = "apple")]
pub mod ui_size;
pub mod xasync;
pub mod xg;
pub mod xgame;
pub mod xgameruntime;
pub mod xgamesave;
pub mod xgameui;
#[cfg(target_vendor = "apple")]
pub mod xmem;
#[cfg(target_vendor = "apple")]
pub mod xmem_blocks;
#[cfg(target_vendor = "apple")]
pub mod xmem_physical;
#[cfg(target_vendor = "apple")]
mod xmem_moves;
#[cfg(target_vendor = "apple")]
mod xmem_posix;
#[cfg(target_vendor = "apple")]
pub(crate) mod xmem_released;
pub mod xnetworking;
pub mod xpackage;
pub mod xstore;
pub mod xsystem;
pub mod xuser;

use crate::HleModule;

/// Method-table slots that take a float by value: the arm64 host calls a slot as eight integers unless told.
#[cfg(target_vendor = "apple")]
pub(crate) fn note_methods() {
    gameinput::note_methods();
}

pub(crate) fn all() -> Vec<HleModule> {
    let mut all = vec![
        kernel::module(),
        xgameruntime::module(),
        gameinput::module(),
        d3d12x::module(),
        audio::module(),
        dsp::module(),
        xg::module(),
    ];
    #[cfg(target_vendor = "apple")]
    all.push(apu::module());
    #[cfg(target_vendor = "apple")]
    all.push(dstorage::module());
    all.push(rpcrt4::module());
    #[cfg(target_vendor = "apple")]
    all.push(xmem::module());
    all
}
