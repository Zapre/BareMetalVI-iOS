//! Stopping a title thread: `SuspendThread` on a Mach thread port. The registers of
//! the title are the lifted code's `Cpu`, not the thread's: stopping works, reading
//! the title's registers does not.

use super::seh::context::Context;

unsafe extern "C" {
    fn mach_thread_self() -> u32;
    fn thread_suspend(thread: u32) -> i32;
    fn thread_resume(thread: u32) -> i32;
    #[cfg(target_arch = "aarch64")]
    fn thread_get_state(thread: u32, flavor: i32, state: *mut u32, count: *mut u32) -> i32;
}

/// The Mach port of a thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadPort(u32);

impl ThreadPort {
    /// The calling thread's port (a send right; kept for the process's life).
    pub fn current() -> ThreadPort {
        // SAFETY: no arguments.
        ThreadPort(unsafe { mach_thread_self() })
    }

    pub fn suspend(&self) -> bool {
        // SAFETY: a thread port of this process.
        unsafe { thread_suspend(self.0) == 0 }
    }

    pub fn resume(&self) -> bool {
        // SAFETY: as above.
        unsafe { thread_resume(self.0) == 0 }
    }

    /// There is no guest `rip` to read from the host thread.
    pub fn rip(&self) -> Option<u64> {
        None
    }

    /// The host pc of the thread, which must be suspended: where Mach stopped it. For a log of whether that was
    /// in lifted code (the thread then holds no host lock) or in host code (it may hold one).
    pub fn host_pc(&self) -> Option<u64> {
        #[cfg(target_arch = "aarch64")]
        {
            /// `ARM_THREAD_STATE64`: x0-x28, fp, lr, sp, pc (33 qwords), cpsr and a pad (2 dwords).
            const FLAVOR: i32 = 6;
            let mut state = [0u64; 34];
            let mut count = (std::mem::size_of_val(&state) / 4) as u32;
            // SAFETY: a thread port of this process and a buffer of `count` dwords.
            let ok = unsafe { thread_get_state(self.0, FLAVOR, state.as_mut_ptr().cast(), &mut count) } == 0;
            (ok && count >= 66).then_some(state[32])
        }
        #[cfg(not(target_arch = "aarch64"))]
        None
    }

    /// The registers of a suspended thread, as a `CONTEXT`: not available (see the module comment).
    pub fn context(&self, _ctx: &mut Context) -> bool {
        false
    }
}
