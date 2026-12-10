//! The iPhone app. Everything is behind `target_os = "ios"`; on other targets this crate is empty,
//! so the workspace's macOS and Windows builds are unaffected.
//!
//! No binding crate for UIKit is used: the shell is a handful of messages, sent through the
//! Objective-C runtime as `apps/baremetal/src/window.rs` does for AppKit. Nothing here needs Apple's
//! headers or SDK; the frameworks are named only in the link stubs that `tools/ios` generates.
#![cfg(target_os = "ios")]

mod app;
mod log;
mod metal;

pub use log::line as log_line;
