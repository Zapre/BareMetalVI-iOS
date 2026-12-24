//! Our implementation of the Xbox system API surface.
//!
//! A title imports from three kinds of DLLs, and each gets its own policy:
//!
//! | kind | examples | handled by |
//! |------|----------|------------|
//! | Windows API sets the console shares with PC | `api-ms-win-core-synch-*`, `ws2_32.dll` | host pass-through, overridden here where console behaviour differs (paths, memory) |
//! | console-only system APIs | `xgameruntime.dll`, `xmem.dll`, `d3d12_xs.dll` | implemented here, in [`modules`] |
//! | anything else | | an unimplemented-import stub from the loader |
//!
//! Resolution order for every import: an implementation in [`modules`],
//! then the host if [`HostPolicy`] allows that DLL, then `Missing`.

pub mod abi;
pub mod footprint;
/// Where the title's camera is, when it drops, and what its loading does (`BAREMETAL_TRACE_PLACE`).
#[cfg(any(test, all(target_vendor = "apple", target_arch = "aarch64")))]
mod place;
/// Pipelines earlier runs made, made again at boot (`baremetal_core::warm`).
mod pipeline_warm;
/// Which cores each thread asks for on the phone (`BAREMETAL_THREAD_CLASSES`).
mod thread_class;
/// What a thread the kernel holds is doing at its PC, for the stall report.
mod fault_at;
/// Where the busiest title threads spend their time (`BAREMETAL_THREAD_LOAD=<s>,profile`).
mod title_profile;
/// The system's allocator with large blocks counted by size and by where they were asked for.
#[cfg(target_vendor = "apple")]
pub mod heap_watch;
/// Every block of the host heap counted by size and by class, now and then (`BAREMETAL_HEAP_OWNERS_KIB`).
#[cfg(any(all(target_vendor = "apple", target_arch = "aarch64"), test))]
mod heap_kinds;
/// On the phone, Rust code allocates through [`heap_watch`] (the system's allocator, counting). An application
/// that sets a global allocator of its own cannot be linked with this crate for iOS.
#[cfg(target_os = "ios")]
#[global_allocator]
static HEAP: heap_watch::Counting = heap_watch::Counting;
/// What the host can give back when the system says memory is short.
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub mod relief;
/// The guest call stack of a thread that ends the process, written at that moment.
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub mod guest_stack;
mod host;
/// Starting a title as a library call (an app that owns the process: the iPhone app).
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub mod launch;
/// A job the job runner calls through 0x100000000: skipped, the run goes on.
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub mod bad_job;
/// Stores into chosen title memory logged with the code that made them, and chosen words logged.
pub mod write_watch;
/// Changes to chosen title memory, by reads only, with the threads that ran; new records in chosen spans.
pub mod change_watch;
/// What the guest held when it dispatched to an address that is no code.
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub mod bad_target;
mod minidump;
/// Where every thread is when the title stops getting anywhere.
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub mod stall;
#[cfg(target_vendor = "apple")]
mod host_posix;
pub mod modules;
pub(crate) mod title;
/// The arm64 host's side: threads, imports, objects and callbacks for recompiled title code.
#[cfg(target_vendor = "apple")]
pub use title::arm64;
/// What the native macOS run path needs of the POSIX host: the drive table.
#[cfg(target_vendor = "apple")]
pub mod posix {
    pub use crate::host_posix::files::{mount, mount_at};
    pub use crate::host_posix::set_windowed_mute;
    pub use crate::host_posix::ucrt::set_command_line;

    /// Signals a title event handle (what a fence completion does for `SetEventOnCompletion`).
    pub fn set_event(handle: usize) {
        crate::host_posix::SetEvent(handle as *mut std::ffi::c_void);
    }
}
mod registry;
pub mod runtime;
// shortcut: macOS x86_64 only while `host_posix` is its one user; dstorage's own table (#130)
// can call it once both land, with the gate widened to `not(windows)`.
#[cfg(target_vendor = "apple")]
mod win32_errors;

pub use host::HostPolicy;
pub use registry::{HleExport, HleModule, registry};
pub use baremetal_gpu::console;

use baremetal_loader::{ImportResolver, Provenance, Resolution};
use baremetal_pe::ImportSymbol;

/// Resolves a title's imports against our runtime and the host.
#[derive(Debug, Default)]
pub struct HleResolver {
    pub host: HostPolicy,
}

impl HleResolver {
    pub fn new(host: HostPolicy) -> Self {
        HleResolver { host }
    }

    /// Where an import would come from, without binding anything.
    pub fn classify(&self, dll: &str, symbol: &ImportSymbol) -> Option<Provenance> {
        match self.resolve(dll, symbol) {
            Resolution::Found { provenance, .. } => Some(provenance),
            Resolution::Missing => None,
        }
    }
}

impl ImportResolver for HleResolver {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        // Ordinal imports look up `#n`.
        if let Some(address) = registry::lookup(dll, &symbol.to_string()) {
            return Resolution::Found {
                address,
                provenance: Provenance::Hle,
            };
        }
        match self.host.resolve(dll, symbol) {
            Some(address) => Resolution::Found {
                address,
                provenance: Provenance::Host,
            },
            None => Resolution::Missing,
        }
    }
}

// The registry is code-only, so the "Missing" outcome can be checked on any
// host; host pass-through itself needs Windows.
#[cfg(test)]
mod tests {
    use super::*;

    fn name(n: &str) -> ImportSymbol {
        ImportSymbol::Name {
            hint: 0,
            name: n.into(),
        }
    }

    #[test]
    fn console_api_resolves_to_hle() {
        let r = HleResolver::new(HostPolicy::none());
        assert_eq!(
            r.classify("XGameRuntime.dll", &name("XGameRuntimeInitialize")),
            Some(Provenance::Hle)
        );
    }

    #[test]
    fn strict_policy_reports_missing() {
        let r = HleResolver::new(HostPolicy::none());
        assert_eq!(
            r.classify("api-ms-win-core-synch-l1-1-0.dll", &name("Sleep")),
            None
        );
    }

    // #510: the RPC runtime's GUID calls are ours, so the DLL itself stays
    // outside the host policy (its own `ws2_32` imports would be a network
    // path `modules::net` never sees).
    #[test]
    fn the_rpc_runtime_is_implemented_here() {
        let r = HleResolver::new(HostPolicy::none());
        for call in [
            "UuidCreate",
            "UuidCreateSequential",
            "UuidFromStringA",
            "UuidFromStringW",
            "UuidToStringA",
            "UuidToStringW",
            "RpcStringFreeA",
            "RpcStringFreeW",
        ] {
            assert_eq!(
                r.classify("rpcrt4.dll", &name(call)),
                Some(Provenance::Hle),
                "{call}"
            );
        }
        // A call we do not implement is not passed to the host either.
        assert_eq!(r.classify("rpcrt4.dll", &name("RpcServerRegisterIf")), None);
    }
}

#[cfg(test)]
mod switch_rules_tests;
