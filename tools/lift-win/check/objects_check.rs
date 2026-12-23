//! The host's code for the title's object loader as the check program calls it.
#![allow(clippy::missing_safety_doc)]

#[path = "../../../crates/baremetal-hle/src/modules/offline_objects/loader.rs"]
mod loader;

use loader::{Host, Loader, METHODS, Missing, Range, Why};

unsafe extern "C" {
    fn host_call(at: u64, args: *const u64, count: u32) -> u64;
    /// 0 or 1, and 2 for nothing known.
    fn host_held(file: u64, offset: u64, len: u32) -> u32;
    fn host_missing(id: u32, kind: u32, ranges: u32, bytes: u64, need: u32, late: u32);
}

struct C;
impl Host for C {
    fn call(&self, at: u64, args: &[u64]) -> u64 {
        unsafe { host_call(at, args.as_ptr(), args.len() as u32) }
    }
    fn held(&self, r: Range) -> Option<bool> {
        match unsafe { host_held(r.file, r.offset, r.len) } {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }
    fn missing(&self, m: &Missing) {
        let (ranges, bytes, need) = match &m.why {
            Why::Bytes(r) => (r.len() as u32, r.iter().map(|r| u64::from(r.len)).sum(), 0),
            Why::Needs(n) => (0, 0, *n),
        };
        unsafe { host_missing(m.id, u32::from(m.kind), ranges, bytes, need, u32::from(m.late)) }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn loader_known(base: u64, len: u64) -> u32 {
    u32::from(unsafe { loader::known_code(base as usize, len as usize) })
}
#[unsafe(no_mangle)]
pub extern "C" fn loader_new(base: u64, hold: u32) -> *mut Loader {
    Box::into_raw(Box::new(Loader::new(base, hold != 0)))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn loader_free(l: *mut Loader) {
    drop(unsafe { Box::from_raw(l) });
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn loader_watch(l: &Loader, ours: &[u64; METHODS.len()]) -> u32 {
    unsafe { l.watch(ours) }.unwrap_or(0)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn loader_call(l: &Loader, method: u32, sp: u64, args: &[u64; 4]) -> u64 {
    l.on_call(&C, METHODS[method as usize], sp, *args)
}
/// Whether the archive's table is as expected; `ours` answers with `loader_size`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn loader_guard(l: &Loader, ours: u64) -> u32 {
    u32::from(unsafe { l.guard_decoding(ours) })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn loader_size(l: &Loader, sp: u64, args: &[u64; 4]) -> u64 {
    l.on_size(&C, sp, *args)
}
#[unsafe(no_mangle)]
pub extern "C" fn loader_frame(l: &Loader) {
    l.frame(&C);
}
#[unsafe(no_mangle)]
pub extern "C" fn loader_read(l: &Loader, file: u64, offset: u64, len: u32) {
    l.read(file, offset, len);
}
#[unsafe(no_mangle)]
pub extern "C" fn loader_read_failed(l: &Loader, file: u64, offset: u64, len: u32) {
    l.read_failed(file, offset, len);
}
#[unsafe(no_mangle)]
pub extern "C" fn loader_proven(l: &Loader) -> u32 {
    u32::from(l.proven())
}
#[unsafe(no_mangle)]
pub extern "C" fn loader_counts(l: &Loader, out: &mut [u32; 5]) {
    let c = l.counts();
    *out = [c.held, c.freed, c.late, c.proof, c.odd];
}
/// The stored size of a stream and its space, 0 and 0 for a descriptor that is not known.
#[unsafe(no_mangle)]
pub extern "C" fn loader_stream(d: u64, form: u32, out: &mut [u32; 2]) {
    let (len, space) = loader::stream(d, form as u8).unwrap_or_default();
    *out = [len, space];
}
