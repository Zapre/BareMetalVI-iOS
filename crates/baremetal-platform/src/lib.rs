//! The platform seam: what `baremetal-loader` and `baremetal-hle` need from the
//! host OS, behind one API. `macos/` uses Mach VM, pthreads and `os_sync`.
//!
//! `docs/native-host.md` lists the Win32 APIs the title's calls still reach
//! directly and the order in which they move here. Memory, threads and
//! synchronisation have landed, plus macOS-only `cpu` and `watch` helpers.
//! On any other OS the crate is empty.

#[cfg(target_vendor = "apple")]
pub mod cpu;
#[cfg(any(target_vendor = "apple", test))]
mod file_ranges;
#[cfg(any(target_vendor = "apple", test))]
mod map_plan;
#[cfg(target_vendor = "apple")]
pub mod mem;
/// Memory checks to run on a device before any title code (an app's "Run checks" stage).
#[cfg(target_vendor = "apple")]
#[path = "macos/selftest.rs"]
pub mod selftest;
#[cfg(target_vendor = "apple")]
pub mod sync;
#[cfg(target_vendor = "apple")]
pub mod thread;
#[cfg(target_vendor = "apple")]
pub mod watch;
