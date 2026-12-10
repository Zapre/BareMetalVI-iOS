//! The iPhone app. Everything is behind `target_os = "ios"`; on other targets this crate is empty,
//! so the workspace's macOS and Windows builds are unaffected.
//!
//! No binding crate for UIKit is used: the shell is a handful of messages, sent through the
//! Objective-C runtime as `apps/baremetal/src/window.rs` does for AppKit. Nothing here needs Apple's
//! headers or SDK; the frameworks are named only in the link stubs that `tools/ios` generates.
//!
//! - `app`: `main`, the UIKit shell, the buttons and what they start.
//! - `log`: the log in `Documents/logs`, and the record of how the last run ended.
//! - `data`: folders on the phone, data shipped in the bundle, switch defaults, the report zip.
//! - `metal`, `memcheck`, `lift`: the checks that need no title.
//! - `boot`: starting the title (the iOS counterpart of `apps/baremetal/src/native_run.rs`).
#![cfg(target_os = "ios")]

mod app;
mod boot;
mod data;
mod lift;
mod log;
mod memcheck;
mod metal;

pub use log::line as log_line;
