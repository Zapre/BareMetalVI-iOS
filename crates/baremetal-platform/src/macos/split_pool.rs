//! Optional independent temporary files under a single continuous pager view.
//! Build in private. No existing pool, title mapping or game archive is changed.
use super::*;
use crate::file_ranges::{FILE, POOL, pieces};
use std::sync::{Mutex, OnceLock};

type Check = fn(&PagePool, usize) -> Result<(), String>;
static VERIFY: OnceLock<Check> = OnceLock::new();
static STATUS: Mutex<Option<String>> = Mutex::new(None);

/// Opt-in only. The normal one-file path does not depend on Metal.
pub fn split_pool_requested() -> bool {
    baremetal_core::switches::SPLIT_STREAM_FILE.on()
}

/// Installed by the Metal host before any of the title's stream files are made.
pub fn set_split_pool_check(check: Check) {
    let _ = VERIFY.set(check);
}

/// Outcome for the page pool creation log.
pub fn split_pool_status(size: usize) -> Option<String> {
    if size != POOL || !split_pool_requested() {
        return None;
    }
    STATUS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub(super) fn try_pool(len: usize) -> Option<PagePool> {
    if len != POOL || !split_pool_requested() {
        return None;
    }
    let result = (|| -> io::Result<PagePool> {
        let verify = VERIFY
            .get()
            .ok_or_else(|| io::Error::other("no Metal checker registered"))?;
        let pool = assemble(&std::env::temp_dir(), |_| Ok(()))?;
        check_aliases(&pool)?;
        verify(&pool, FILE).map_err(io::Error::other)?;
        Ok(pool)
    })();
    let status = match &result {
        Ok(_) => {
            "16 temporary files of up to 256 MiB, CPU aliases and Metal readback passed".to_owned()
        }
        Err(e) => format!("split rejected, retrying original backing: {e}"),
    };
    *STATUS.lock().unwrap_or_else(|e| e.into_inner()) = Some(status);
    result.ok()
}

/// The whole reservation is owned even if setup failed after mapping a prefix.
struct Area(usize, usize);
impl Area {
    fn new(len: usize) -> io::Result<Self> {
        // SAFETY: fresh address space, above 4 GiB if available.
        let ptr = match free_gap(1 << 32, 1 << 46, len, KERNEL_PAGE)
            .map(|at| unsafe { reserve(Some(at), len) })
        {
            Some(Ok(p)) => p,
            // SAFETY: no caller-supplied address.
            _ => unsafe { reserve(None, len)? },
        };
        Ok(Self(ptr as usize, len))
    }
    fn take(self) -> *mut u8 {
        std::mem::ManuallyDrop::new(self).0 as *mut u8
    }
}
impl Drop for Area {
    fn drop(&mut self) {
        MachCleanup.unmap(self.0, self.1);
    }
}

/// Each PARTIAL mapping uses the file's own ordinary memory entry.
/// The multi-object entry is only for aliases of the WHOLE pool.
#[derive(Debug)]
struct Part {
    entry: MachPort,
    file: std::fs::File,
}
impl Drop for Part {
    fn drop(&mut self) {
        MachCleanup.release_entry(self.entry);
    }
}
#[derive(Debug)]
pub(super) struct Parts(Vec<Part>);

fn assemble(
    dir: &std::path::Path,
    mut before: impl FnMut(usize) -> io::Result<()>,
) -> io::Result<PagePool> {
    let area = Area::new(POOL)?;
    let mut parts = Vec::new();
    for p in pieces(0, POOL)? {
        before(p.index)?;
        let pool = PagePool::file_with_entry(p.len, dir, false)?;
        // SAFETY: replace only this file's portion of our unpublished reservation.
        unsafe {
            pool.map_over(0, p.len, area.0 + p.into, Protect::READ_WRITE)?;
        }
        let file = pool
            .file
            .ok_or_else(|| io::Error::other("expected a file"))?;
        // Transfer the right and release the temporary single-file alias now.
        let mapping = std::mem::ManuallyDrop::new(pool.mapping);
        mapping.cleanup.unmap(mapping.base, mapping.len);
        parts.push(Part {
            entry: mapping.entry,
            file,
        });
    }
    let (mut got, mut entry) = (POOL as u64, 0);
    // SAFETY: precisely the fully assembled, unpublished mapping, with local outputs.
    check("stream memory entry", unsafe {
        mach_make_memory_entry_64(
            task(),
            &mut got,
            area.0 as u64,
            MAP_MEM_VM_SHARE | VM_PROT_READ | VM_PROT_WRITE,
            &mut entry,
            0,
        )
    })?;
    if got != POOL as u64 || entry == 0 {
        if entry != 0 {
            MachCleanup.release_entry(entry);
        }
        return Err(io::Error::other("incomplete stream memory entry"));
    }
    Ok(PagePool {
        mapping: PoolMapping {
            entry,
            len: POOL,
            base: area.take() as usize,
            cleanup: MachCleanup,
        },
        backing: PoolBacking::File,
        file: None,
        split: Some(Box::new(Parts(parts))),
    })
}

unsafe extern "C" {
    fn mach_vm_remap(
        target: MachPort,
        addr: *mut u64,
        size: u64,
        mask: u64,
        flags: i32,
        source: MachPort,
        from: u64,
        copy: i32,
        cur: *mut i32,
        max: *mut i32,
        inherit: u32,
    ) -> KernReturn;
}

impl Parts {
    pub(super) fn give_back(&self, offset: usize, len: usize) -> io::Result<()> {
        for p in pieces(offset, len)? {
            PagePool::punch(&self.0[p.index].file, p.offset, p.len)?;
        }
        Ok(())
    }

    /// Same safety contract as PagePool::map. Split mappings are built away from
    /// the caller. Never replace a live destination one file at a time.
    pub(super) unsafe fn map(
        &self,
        offset: usize,
        len: usize,
        at: Option<usize>,
        prot: Protect,
    ) -> io::Result<*mut u8> {
        if at.is_some_and(|a| !a.is_multiple_of(KERNEL_PAGE) || a.checked_add(len).is_none()) {
            return Err(io::Error::other("invalid stream file destination"));
        }
        let mut plan = pieces(offset, len)?;
        let first = plan
            .next()
            .ok_or_else(|| io::Error::other("missing file"))?;
        if first.len == len {
            // SAFETY: a checked subrange of just this entry. Caller owns any destination.
            return unsafe {
                PagePool::map_entry(self.0[first.index].entry, first.offset, len, at, prot)
            };
        }
        // Fixed destinations only need scratch space for this syscall. Do not
        // scan the title's address map looking for a permanent high address.
        let stage = if at.is_some() {
            // SAFETY: new temporary reservation with no fixed address.
            Area(unsafe { reserve(None, len)? } as usize, len)
        } else {
            Area::new(len)?
        };
        for p in std::iter::once(first).chain(plan) {
            // SAFETY: complete, disjoint portions of our own temporary reservation.
            unsafe {
                PagePool::map_entry(
                    self.0[p.index].entry,
                    p.offset,
                    p.len,
                    Some(stage.0 + p.into),
                    prot,
                )?;
            }
        }
        let Some(dst) = at else {
            return Ok(stage.take());
        };
        refuse_foreign("a stream mapping over", dst, len)?;
        let (mut addr, mut cur, mut max) = (dst as u64, 0, 0);
        // SAFETY: the caller owns the destination. One shared remap replaces it
        // with the staged range, using that range's existing protections.
        check("mach_vm_remap stream", unsafe {
            mach_vm_remap(
                task(),
                &mut addr,
                len as u64,
                0,
                VM_FLAGS_FIXED | VM_FLAGS_OVERWRITE,
                task(),
                stage.0 as u64,
                0,
                &mut cur,
                &mut max,
                VM_INHERIT_NONE,
            )
        })?;
        Ok(dst as *mut u8)
    }
}

/// Check the last page of each file and the first after each seam. No title
/// code sees the pool until both CPU and GPU tests have returned successfully.
fn check_aliases(pool: &PagePool) -> io::Result<()> {
    const PAGE: usize = 64 << 10;
    // SAFETY: the whole entry, owned here for longer than the alias.
    let view = Area(
        unsafe { map_entry_read_only(pool.memory_entry(), POOL)? } as usize,
        POOL,
    );
    // Use the exact fixed whole-range path taken by the title pager.
    let pager = Area::new(POOL)?;
    // SAFETY: this private reservation is ours to overwrite.
    unsafe {
        pool.map_over(0, POOL, pager.0, Protect::READ_WRITE)?;
    }
    for p in pieces(0, POOL)? {
        for pos in [p.into, p.into + p.len - PAGE] {
            for (addr, bits) in [
                (pager.0 + pos, 3),
                (view.0 + pos, 1),
                (pool.mapping.base + pos, 3),
            ] {
                if query(addr).is_none_or(|r| r.protect.0 & bits != bits) {
                    return Err(io::Error::other("incomplete stream pool alias"));
                }
            }
        }
    }
    let fixed = Area::new(2 * PAGE)?;
    let base = pool.mapping.base;
    for p in pieces(0, POOL)? {
        let start = p.into + p.len - PAGE;
        let len = if start + PAGE == POOL { PAGE } else { 2 * PAGE };
        // SAFETY: fixed is a private reservation of two title pages.
        unsafe {
            pool.map_over(start, len, fixed.0, Protect::READ_WRITE)?;
        }
        // SAFETY: a nonzero single-file offset, a fresh alias.
        let slice = Area(
            unsafe { pool.map(start, PAGE, None, Protect::READ_WRITE)? } as usize,
            PAGE,
        );
        for delta in (0..len).step_by(PAGE) {
            let pos = start + delta;
            if query(fixed.0 + delta).is_none_or(|r| r.protect.0 & 3 != 3) {
                return Err(io::Error::other("incomplete fixed stream alias"));
            }
            // SAFETY: all addresses are inside checked aliases of the same byte.
            // This is the only user of the unpublished pool.
            unsafe {
                let here = (base + pos) as *mut u8;
                let there = (fixed.0 + delta) as *mut u8;
                let other = (pager.0 + pos) as *mut u8;
                let whole = (view.0 + pos) as *const u8;
                if here.read_volatile() != 0 {
                    return Err(io::Error::other("stream file not zero"));
                }
                here.write_volatile(0x41);
                if there.read_volatile() != 0x41
                    || whole.read_volatile() != 0x41
                    || other.read_volatile() != 0x41
                    || (delta == 0 && (slice.0 as *const u8).read_volatile() != 0x41)
                {
                    return Err(io::Error::other("stream alias did not see primary write"));
                }
                there.write_volatile(0x83);
                if here.read_volatile() != 0x83 || whole.read_volatile() != 0x83 {
                    return Err(io::Error::other("stream alias did not share writes"));
                }
                other.write_volatile(0);
                if here.read_volatile() != 0 {
                    return Err(io::Error::other("pager alias did not share writes"));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a large Apple address space"]
    fn partial_setup_and_full_aliases() {
        let dir = std::env::temp_dir();
        let failed = assemble(&dir, |i| {
            if i == 2 {
                Err(io::Error::other("injected"))
            } else {
                Ok(())
            }
        });
        assert_eq!(failed.unwrap_err().to_string(), "injected");
        let pool = assemble(&dir, |_| Ok(())).unwrap();
        check_aliases(&pool).unwrap();
        for (at, len) in [(0, 0), (1, KERNEL_PAGE), (0, 1), (POOL, KERNEL_PAGE)] {
            // SAFETY: only private aliases are requested.
            assert!(unsafe { pool.map(at, len, None, Protect::READ_WRITE) }.is_err());
        }
    }
}
