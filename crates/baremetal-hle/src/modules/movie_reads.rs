//! Which loose reads are the movie library's own.
//!
//! The title's movie library (`Bink2Scarlett.dll`) reads its clips through four functions of the
//! title, which the title gives it once, when it starts its movies:
//! `BinkSetOSFileCallbacks(open, read, seek, close)`. That is an import of the title's executable,
//! and all the library does is keep the four pointers. To `ReadFile` the reads that come of it look
//! like any other loose read of an archive.
//!
//! Here the host takes the place of that one import, found by its name, and gives the library a
//! `read` that calls the title's: a `ReadFile` made meanwhile, on that thread, is the library's
//! ([`by_the_library`]). Nothing else changes for the title or the library.
//!
//! It is good for one thing, and done only where that is wanted ([`super::gpk::movies_go_on`])
//! and `BAREMETAL_OFFLINE_GAPS_ASKER` asks for it: offline, a clip of which nothing is there, not
//! even its first page, is known for a clip by who asks for it. In the archive that holds nothing
//! but clips that is known without this.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

const LIBRARY: &str = "bink2scarlett.dll";
const SETTER: &str = "BinkSetOSFileCallbacks";

thread_local! {
    static READING: Cell<bool> = const { Cell::new(false) };
}

/// Runs `read`, a read of the movie library's.
pub(crate) fn reading<T>(read: impl FnOnce() -> T) -> T {
    let before = READING.replace(true);
    let done = read();
    READING.set(before);
    done
}

/// Whether the calling thread is in a read of the movie library's.
pub(crate) fn by_the_library() -> bool {
    READING.get()
}

/// The title's own `read`, which the host's calls.
static READ: AtomicU64 = AtomicU64::new(0);

/// What the library gets for the title's `[open, read, seek, close]`: the same, with `ours` for
/// `read`. With one of them missing the library uses functions of its own, so then nothing is
/// changed.
fn with_ours(theirs: [u64; 4], ours: u64) -> [u64; 4] {
    if ours == 0 || theirs.contains(&0) {
        return theirs;
    }
    READ.store(theirs[1], Ordering::Release);
    [theirs[0], ours, theirs[2], theirs[3]]
}

/// The RVA of an image's import slot for the library's function, if it has one.
fn slot<'a>(modules: impl IntoIterator<Item = &'a baremetal_pe::ImportModule>) -> Option<u32> {
    modules
        .into_iter()
        .filter(|m| m.dll.eq_ignore_ascii_case(LIBRARY))
        .flat_map(|m| &m.entries)
        .find(|e| {
            matches!(&e.symbol, baremetal_pe::ImportSymbol::Name { name, .. } if name == SETTER)
        })
        .map(|e| e.iat_slot_rva)
}

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub(crate) use host::watch;

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
mod host {
    use super::*;
    use crate::title::{call_win64, is_title_code};
    use baremetal_rt::reg::{R8, R9, RAX, RCX, RDX};
    use baremetal_rt::{Binding, Cpu, import_thunk};

    /// The library's own function behind the import, and the host's `read` as lifted code calls it.
    static SET: AtomicU64 = AtomicU64::new(0);
    static OURS: AtomicU64 = AtomicU64::new(0);

    /// `BinkSetOSFileCallbacks` as the executable calls it.
    unsafe extern "C" fn set(cpu: *mut Cpu) {
        // SAFETY: the Cpu of the call, handed to us by the runtime.
        let cpu = unsafe { &mut *cpu };
        let theirs = [cpu.r[RCX], cpu.r[RDX], cpu.r[R8], cpu.r[R9]];
        let given = with_ours(theirs, OURS.load(Ordering::Acquire));
        // SAFETY: the library's function, with the four pointers it takes.
        cpu.r[RAX] = unsafe { call_win64(SET.load(Ordering::Acquire) as usize, &given) };
        tracing::info!(
            watched = given != theirs,
            "movie reads: the title has given its movie library its file functions"
        );
    }

    /// The `read` the library calls: `rcx` the title's file, `rdx` the buffer, `r8` how many bytes;
    /// `rax` how many were read.
    unsafe extern "C" fn read(cpu: *mut Cpu) {
        // SAFETY: as above.
        let cpu = unsafe { &mut *cpu };
        let args = [cpu.r[RCX], cpu.r[RDX], cpu.r[R8]];
        let theirs = READ.load(Ordering::Acquire) as usize;
        // SAFETY: the title's `read`, with the arguments the library calls it with.
        cpu.r[RAX] = reading(|| unsafe { call_win64(theirs, &args) });
    }

    /// Takes the place of the import. Call once, when the executable's imports are bound and before
    /// the title starts.
    pub(crate) fn watch(image: &baremetal_loader::native::NativeImage) {
        let asked = baremetal_core::switches::OFFLINE_GAPS_ASKER.on();
        if !asked || !super::super::gpk::movies_go_on() {
            return;
        }
        let Some(rva) = slot(&image.info().imports) else {
            tracing::warn!("movie reads: the executable has no import of {LIBRARY}!{SETTER}");
            return;
        };
        let place = (image.base() + rva as usize) as *mut u64;
        // SAFETY: an IAT slot of the mapped image, 8-byte aligned, filled by the bind just done.
        let theirs = unsafe { AtomicU64::from_ptr(place) };
        let own = theirs.load(Ordering::Acquire);
        if !is_title_code(own as usize) {
            tracing::warn!(
                "movie reads: {LIBRARY} is not the title's own here, its reads are not watched"
            );
            return;
        }
        let thunk = |name, f| import_thunk(name, Binding::Raw(f));
        let (ours, setter) = match (
            thunk("movie library's read", read),
            thunk(
                "bink2scarlett.dll!BinkSetOSFileCallbacks (movie reads)",
                set,
            ),
        ) {
            (Ok(ours), Ok(setter)) => (ours, setter),
            (Err(e), _) | (_, Err(e)) => {
                tracing::warn!("movie reads: not watched, no thunk: {e:#}");
                return;
            }
        };
        SET.store(own, Ordering::Release);
        OURS.store(ours, Ordering::Release);
        // Lifted code reads the slot whole, and the title has not started.
        theirs.store(setter, Ordering::Release);
        tracing::info!(
            "movie reads: the host tells the movie library's reads apart (slot +{rva:#x})"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use baremetal_pe::{ImportEntry, ImportModule, ImportSymbol};

    #[test]
    fn a_read_is_the_librarys_while_it_runs_and_on_its_thread_only() {
        assert!(!by_the_library());
        let inside = reading(|| {
            let elsewhere = std::thread::spawn(by_the_library).join().unwrap();
            // (a clip opened from within a read: the outer read goes on)
            (
                by_the_library(),
                reading(by_the_library),
                by_the_library(),
                elsewhere,
            )
        });
        assert_eq!(inside, (true, true, true, false));
        assert!(!by_the_library());
    }

    #[test]
    fn the_library_gets_the_titles_functions_and_our_read() {
        assert_eq!(with_ours([1, 2, 3, 4], 9), [1, 9, 3, 4]);
        assert_eq!(READ.load(Ordering::Acquire), 2);
        // one is missing (the library then uses its own four), or there is none of ours
        assert_eq!(with_ours([1, 5, 0, 4], 9), [1, 5, 0, 4]);
        assert_eq!(with_ours([1, 0, 3, 4], 9), [1, 0, 3, 4]);
        assert_eq!(with_ours([1, 5, 3, 4], 0), [1, 5, 3, 4]);
        assert_eq!(READ.load(Ordering::Acquire), 2);
    }

    #[test]
    fn the_import_is_found_by_its_name() {
        let module = |dll: &str, names: &[(&str, u32)]| ImportModule {
            dll: dll.into(),
            entries: names
                .iter()
                .map(|&(name, iat_slot_rva)| ImportEntry {
                    symbol: ImportSymbol::Name {
                        hint: 0,
                        name: name.into(),
                    },
                    iat_slot_rva,
                })
                .collect(),
        };
        let imports = [
            module("other.dll", &[(SETTER, 0x10)]),
            module("Bink2Scarlett.dll", &[("BinkClose", 0x20), (SETTER, 0x28)]),
        ];
        assert_eq!(slot(&imports), Some(0x28));
        assert_eq!(slot(&imports[..1]), None);
        let mut by_ordinal = module("bink2scarlett.dll", &[]);
        by_ordinal.entries.push(ImportEntry {
            symbol: ImportSymbol::Ordinal(7),
            iat_slot_rva: 0x30,
        });
        assert_eq!(slot([&by_ordinal]), None);
    }
}
