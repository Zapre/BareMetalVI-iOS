//! Kernel-style synchronisation objects: events, semaphores and
//! wait-on-address, the three things title threads block on.

#[cfg(target_vendor = "apple")]
#[path = "macos/sync.rs"]
mod imp;

pub use imp::*;
