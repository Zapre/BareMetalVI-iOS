//! The iPhone app. Everything but the network link (`sync`, `miss`: plain Rust, tested on the PC) is behind
//! `target_os = "ios"`, so the workspace's macOS and Windows builds are unaffected.
//!
//! No binding crate for UIKit is used: the shell is a handful of messages, sent through the
//! Objective-C runtime as `apps/baremetal/src/window.rs` does for AppKit. Nothing here needs Apple's
//! headers or SDK; the frameworks are named only in the link stubs that `tools/ios` generates.
//!
//! - `app`: `main`, the UIKit shell, the buttons and what they start.
//! - `log`: the log in `Documents/logs`, and the record of how the last run ended.
//! - `data`: folders on the phone, data shipped in the bundle, switch defaults, the report zip.
//! - `metal`, `memcheck`, `lift`: the checks that need no title.
//! - `sync`: the network link to the PC: data in, logs and shader misses out.
//! - `miss`: reads the sparse pack lacks, fetched from the PC over the same link while the title runs.
//! - `offline`: Documents/offline disables the entire PC link for one process, including uploads.
//! - `crash`: last words on a fatal signal or an exit.
//! - `storage`: what is kept on the phone by kind, and what of it 'Clean' removes (plain Rust, tested on the PC).
//! - `room`: what the app decides by the room that is really empty on the phone (plain Rust, tested on the PC);
//!   `room_watch` reads it and logs it, `room_ask` is the question on the start page.
//! - `lastrun`, `verdict`: what became of the previous run (the verdict is plain Rust, tested on the PC).
//! - `standing`: whether the game still makes frames of its own (plain Rust, tested on the PC).
//! - `pad`, `vpad`: a game controller drives the title's pad; `vpad` is the on-screen one.
//! - `mark`: when a hold of both sticks is the owner's mark in the log (plain Rust, tested on the PC).
//! - `thermal`: the phone's thermal state and Low Power Mode in the log.
//! - `boot`: starting the title (the iOS counterpart of `apps/baremetal/src/native_run.rs`).
pub mod miss;
#[cfg(any(target_os = "ios", test))]
mod display_rate;
#[cfg(any(target_os = "ios", test))]
mod offline;
pub mod storage;
pub mod sync;
pub mod standing;
pub mod mark;
pub mod room;
pub mod verdict;

#[cfg(target_os = "ios")]
mod app;
#[cfg(target_os = "ios")]
mod boot;
#[cfg(target_os = "ios")]
mod crash;
#[cfg(target_os = "ios")]
mod data;
#[cfg(target_os = "ios")]
mod lastrun;
#[cfg(target_os = "ios")]
mod lift;
#[cfg(target_os = "ios")]
mod log;
#[cfg(target_os = "ios")]
mod memcheck;
#[cfg(target_os = "ios")]
mod memwarn;
#[cfg(target_os = "ios")]
mod metal;
#[cfg(target_os = "ios")]
mod pad;
#[cfg(all(target_os = "ios", feature = "pgo-record"))]
mod pgo;
#[cfg(target_os = "ios")]
mod sound_session;
#[cfg(target_os = "ios")]
mod status;
#[cfg(target_os = "ios")]
mod room_ask;
#[cfg(target_os = "ios")]
mod room_watch;
#[cfg(target_os = "ios")]
mod thermal;
#[cfg(target_os = "ios")]
mod vpad;

#[cfg(target_os = "ios")]
pub use log::line as log_line;
