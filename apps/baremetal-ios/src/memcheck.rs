//! Memory checks: the calls the system layer relies on, made through its own functions
//! (`baremetal_platform::mem`), at the sizes a boot needs. Each step is one `RESULT mem` line.
//!
//! What is asked of the phone (docs/history/port-start.md, "What could stop a boot"): a mapping placed at a fixed
//! address over part of our own reservation, a pool of pages mapped at several addresses at once
//! (the title's physical memory is one pool, seen whole and through views), the pool at the size
//! the title asks for, how much address space can still be reserved beside it, and a sparse file
//! from the temporary folder as backing (the older port's way), mapped twice.

use std::time::Instant;

use baremetal_platform::mem::{self, PagePool, Protect};

use crate::logln;

const MIB: usize = 1 << 20;
const GIB: usize = 1 << 30;

struct Tally {
    failed: u32,
}

impl Tally {
    fn step(&mut self, name: &str, result: Result<String, String>) {
        match result {
            Ok(detail) => logln!(
                "RESULT mem {name}: ok{}{detail}",
                if detail.is_empty() { "" } else { ": " }
            ),
            Err(e) => {
                self.failed += 1;
                logln!("RESULT mem {name}: FAILED: {e}");
            }
        }
    }
}

fn mb(bytes: usize) -> usize {
    bytes >> 20
}

fn fill(at: *mut u8, len: usize, seed: u64) {
    let mut s = seed | 1;
    let words = len / 8;
    for i in 0..words {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        // SAFETY: the caller's range is writable for `len` bytes.
        unsafe { at.cast::<u64>().add(i).write_unaligned(s) };
    }
}

fn status(label: &str) {
    logln!(
        "mem {label}: footprint {} MB, available {} MB",
        mb(mem::footprint()),
        mem::available().map_or(0, mb)
    );
}

/// Runs the checks. Returns the number of failed steps.
pub fn run() -> u32 {
    let mut t = Tally { failed: 0 };
    logln!("--- memory ---");
    logln!(
        "page size {} bytes, granularity {} bytes",
        mem::page_size(),
        mem::granularity()
    );
    status("at start");
    let page = mem::page_size();

    // 1. One large reservation, as the host makes for title memory.
    // SAFETY (whole function): every address used below is inside a reservation made here and
    // released here; nothing else knows these ranges.
    let reserved = unsafe { mem::reserve(None, 24 * GIB) };
    let base = match reserved {
        Ok(p) => {
            t.step("reserve 24 GiB", Ok(format!("at {p:p}")));
            p as usize
        }
        Err(e) => {
            t.step("reserve 24 GiB", Err(e.to_string()));
            return t.failed;
        }
    };

    // 2. Commit, protect and decommit inside it.
    t.step("commit 64 MiB inside the reservation", unsafe {
        mem::commit(base as *mut u8, 64 * MIB, Protect::READ_WRITE)
            .map(|()| {
                fill(base as *mut u8, 64 * MIB, 1);
                String::new()
            })
            .map_err(|e| e.to_string())
    });
    t.step("protect read-only, then query", unsafe {
        mem::protect(base as *mut u8, 16 * MIB, Protect::READ)
            .map_err(|e| e.to_string())
            .and_then(|_| match mem::query(base) {
                Some(r) if r.protect == Protect::READ => Ok(format!("{} MiB read-only", mb(r.len))),
                other => Err(format!("query says {other:?}")),
            })
    });
    // A 4 KiB range that is not a multiple of the 16 KiB page: what does the kernel do with it?
    t.step("protect one 4 KiB range inside a 16 KiB page", unsafe {
        let at = base + 32 * MIB + 4096;
        match mem::protect(at as *mut u8, 4096, Protect::READ) {
            Ok(_) => Ok(format!(
                "accepted; the page at {:#x} is now {:?} for {} KiB (the whole 16 KiB page follows the request)",
                at & !(page - 1),
                mem::query(at).map(|r| r.protect),
                mem::query(at).map_or(0, |r| r.len >> 10)
            )),
            Err(e) => Ok(format!("refused ({e}): the host must round to 16 KiB itself")),
        }
    });
    t.step("decommit", unsafe {
        mem::decommit(base as *mut u8, 64 * MIB)
            .map(|()| String::new())
            .map_err(|e| e.to_string())
    });

    // 3. A page pool mapped over the reservation at two addresses (FIXED|OVERWRITE over our own
    // mapping), besides its own whole mapping: three views of the same pages.
    match PagePool::new_lazy(512 * MIB) {
        Err(e) => t.step("page pool 512 MiB", Err(e.to_string())),
        Ok(pool) => {
            let whole = pool.base().map_or(0, |p| p as usize);
            t.step(
                "page pool 512 MiB",
                Ok(format!("mapped whole at {whole:#x}")),
            );
            let (offset, len) = (64 * MIB, 4 * MIB);
            let (view1, view2) = (base + GIB, base + 2 * GIB);
            let mapped = unsafe {
                pool.map_over(offset, len, view1, Protect::READ_WRITE)
                    .and_then(|()| pool.map_over(offset, len, view2, Protect::READ_WRITE))
            };
            t.step(
                "map the pool twice over the reservation (fixed, overwrite)",
                mapped
                    .map(|()| format!("views at {view1:#x} and {view2:#x}"))
                    .map_err(|e| e.to_string()),
            );
            if whole != 0 && mem::query(view1).is_some_and(|r| r.protect == Protect::READ_WRITE) {
                // Write through the whole mapping, read through both views; then the other way.
                let same = unsafe {
                    fill((whole + offset) as *mut u8, len, 7);
                    let a = std::slice::from_raw_parts((whole + offset) as *const u8, len);
                    let b = std::slice::from_raw_parts(view1 as *const u8, len);
                    let c = std::slice::from_raw_parts(view2 as *const u8, len);
                    let forward = a == b && a == c;
                    (view2 as *mut u64).write(0x1122_3344_5566_7788);
                    forward
                        && (view1 as *const u64).read() == 0x1122_3344_5566_7788
                        && ((whole + offset) as *const u64).read() == 0x1122_3344_5566_7788
                };
                t.step(
                    "the three views show the same bytes",
                    if same {
                        Ok(String::new())
                    } else {
                        Err("contents differ".into())
                    },
                );
            }
            t.step("return a view to the reservation", unsafe {
                mem::unmap_over(view1 as *mut u8, len)
                    .map_err(|e| e.to_string())
                    .and_then(|()| match mem::query(view1) {
                        Some(r) if r.protect == Protect::NO_ACCESS => Ok(String::new()),
                        other => Err(format!("query says {other:?}")),
                    })
            });
            // mmap's own MAP_FIXED over the reservation, for hosts code that uses it.
            t.step("mmap MAP_FIXED over the reservation", unsafe {
                let at = (base + 3 * GIB) as *mut libc::c_void;
                let p = libc::mmap(
                    at,
                    16 * MIB,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED,
                    -1,
                    0,
                );
                if p == at {
                    (p as *mut u64).write(1);
                    Ok(String::new())
                } else {
                    Err(format!(
                        "returned {p:p}: {}",
                        std::io::Error::last_os_error()
                    ))
                }
            });
        }
    }

    // 4. A fixed address in a free gap the region walk finds, from 4 GiB upward (how the host
    // places title memory).
    t.step("reserve at a walked free address above 4 GiB", unsafe {
        mem::reserve_in(4 * GIB, 1 << 40, 256 * MIB, 64 * 1024)
            .map(|p| {
                let _ = mem::release(p, 256 * MIB);
                format!("granted at {p:p}")
            })
            .map_err(|e| e.to_string())
    });

    // 5. The title's physical pool at its real size (6.1 GiB asked at once), touched only a little.
    let before = mem::footprint();
    let big = PagePool::new_lazy(6272 * MIB);
    match &big {
        Ok(pool) => {
            if let Some(p) = pool.base() {
                fill(p, 64 * MIB, 3);
            }
            t.step(
                "page pool 6,272 MiB (the title's physical memory)",
                Ok(format!(
                    "mapped at {:?}; 64 MiB touched costs {} MB of footprint",
                    pool.base(),
                    mb(mem::footprint().saturating_sub(before))
                )),
            );
        }
        Err(e) => t.step(
            "page pool 6,272 MiB (the title's physical memory)",
            Err(e.to_string()),
        ),
    }

    // 6. Address space left beside the 24 GiB reservation and the pool.
    let mut largest = 0usize;
    for gib in [48usize, 32, 24, 16, 12, 8, 4, 2, 1] {
        // SAFETY: a fresh reservation, released at once.
        if let Ok(p) = unsafe { mem::reserve(None, gib * GIB) } {
            largest = gib;
            // SAFETY: just reserved.
            let _ = unsafe { mem::release(p, gib * GIB) };
            break;
        }
    }
    let mut held = Vec::new();
    let mut total = 0usize;
    let mut size = largest.max(1) * GIB;
    while size >= GIB && held.len() < 64 {
        // SAFETY: fresh reservations, all released below.
        match unsafe { mem::reserve(None, size) } {
            Ok(p) => {
                held.push((p, size));
                total += size;
            }
            Err(_) => size /= 2,
        }
    }
    for (p, len) in held {
        // SAFETY: reserved in the loop above.
        let _ = unsafe { mem::release(p, len) };
    }
    t.step(
        "address space left beside the reservation and the pool",
        Ok(format!(
            "largest single block {largest} GiB, {} GiB in all (blocks of 1 GiB or more)",
            total >> 30
        )),
    );
    drop(big);

    // 7. A sparse file in the temporary folder as backing, mapped twice inside the reservation.
    sparse_file(&mut t, base + 4 * GIB);

    // SAFETY: the reservation made at the top; every view inside it goes with it.
    t.step("release the reservation", unsafe {
        mem::release(base as *mut u8, 24 * GIB)
            .map(|()| String::new())
            .map_err(|e| e.to_string())
    });
    status("at end");
    logln!("RESULT memory checks: {} failed", t.failed);
    t.failed
}

fn sparse_file(t: &mut Tally, at: usize) {
    const FILE_LEN: usize = 16 * GIB;
    let path = std::env::temp_dir().join("guest-memory-check.bin");
    let Ok(cpath) = std::ffi::CString::new(path.to_string_lossy().as_bytes()) else {
        return;
    };
    // SAFETY: plain file and mapping calls on a file this function creates; the mappings are
    // inside the caller's reservation at `at` and are replaced or removed with it.
    unsafe {
        let fd = libc::open(
            cpath.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_TRUNC,
            0o600,
        );
        if fd < 0 {
            t.step(
                "sparse file in tmp",
                Err(std::io::Error::last_os_error().to_string()),
            );
            return;
        }
        libc::unlink(cpath.as_ptr());
        if libc::ftruncate(fd, FILE_LEN as libc::off_t) != 0 {
            t.step(
                "sparse file of 16 GiB in tmp",
                Err(std::io::Error::last_os_error().to_string()),
            );
            libc::close(fd);
            return;
        }
        let whole = libc::mmap(
            at as *mut libc::c_void,
            FILE_LEN,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED | libc::MAP_FIXED,
            fd,
            0,
        );
        if whole as usize != at {
            t.step(
                "sparse file of 16 GiB mapped at a fixed address",
                Err(std::io::Error::last_os_error().to_string()),
            );
            libc::close(fd);
            return;
        }
        t.step(
            "sparse file of 16 GiB mapped at a fixed address",
            Ok(format!("at {at:#x}")),
        );
        // Dirty 256 MiB near the end of the file: does file-backed memory count against the limit?
        let (before_fp, before_av) = (mem::footprint(), mem::available().unwrap_or(0));
        let started = Instant::now();
        let far = at + FILE_LEN - GIB;
        fill(far as *mut u8, 256 * MIB, 11);
        let seconds = started.elapsed().as_secs_f64();
        t.step(
            "write 256 MiB through the file mapping",
            Ok(format!(
                "{:.2} s; footprint +{} MB, available -{} MB (0 means file-backed pages are not charged)",
                seconds,
                mb(mem::footprint().saturating_sub(before_fp)),
                mb(before_av.saturating_sub(mem::available().unwrap_or(0)))
            )),
        );
        // The same file range at a second address.
        let alias_at = at + FILE_LEN + GIB;
        let alias = libc::mmap(
            alias_at as *mut libc::c_void,
            16 * MIB,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED | libc::MAP_FIXED,
            fd,
            (FILE_LEN - GIB) as libc::off_t,
        );
        if alias as usize == alias_at {
            let same = std::slice::from_raw_parts(far as *const u8, 16 * MIB)
                == std::slice::from_raw_parts(alias_at as *const u8, 16 * MIB);
            (alias_at as *mut u64).write(0xA5A5_5A5A_0123_4567);
            let back = (far as *const u64).read() == 0xA5A5_5A5A_0123_4567;
            t.step(
                "the same file range at a second address",
                if same && back {
                    Ok(String::new())
                } else {
                    Err("contents differ".into())
                },
            );
        } else {
            t.step(
                "the same file range at a second address",
                Err(std::io::Error::last_os_error().to_string()),
            );
        }
        // A file offset that is a multiple of 4 KiB but not of the 16 KiB page.
        let odd = libc::mmap(
            (alias_at + 64 * MIB) as *mut libc::c_void,
            16 * MIB,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED | libc::MAP_FIXED,
            fd,
            4096,
        );
        t.step(
            "a view at a 4 KiB file offset",
            Ok(if odd == libc::MAP_FAILED {
                format!(
                    "refused ({}): views of title memory must start on 16 KiB",
                    std::io::Error::last_os_error()
                )
            } else {
                "accepted".to_owned()
            }),
        );
        // Back to a plain reservation, and the file's pages go with the descriptor.
        let _ = mem::unmap_over(at as *mut u8, FILE_LEN + GIB + 128 * MIB);
        libc::close(fd);
    }
}
