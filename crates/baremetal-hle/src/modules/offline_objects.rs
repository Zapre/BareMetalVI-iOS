//! Objects whose bytes are not on the device are not loaded (`BAREMETAL_OFFLINE_OBJECTS`).
//!
//! The packs of a phone hold a part of the title's archives. A read of the rest fails, but the title looks only at
//! whether a read is over: it makes the object of memory nothing was written to, and stops in one of its own
//! checks, or worse. Without a source for the missing bytes the only safe answer is not to load the object at all.
//!
//! # Where the title decides
//!
//! The title's loader (offsets of its executable, version 1.0.2.1) walks its entries once a round (+0x9d9030, the
//! steps of one entry at +0x258be00). An entry counts what it needs (state 1), waits for it (2), and is ready (3):
//! now the walk asks its kind whether the object is there already (+0x258c664, method +0x68) and, if not, puts it
//! on the list of objects to read. Here that question gets a yes for an object whose bytes are not all here, and
//! its entry the state the title itself has for objects it holds without loading them (6): nothing is read, no
//! memory is taken, no wait counts it. The object's kind still says it is not there, which every user of a
//! streamed object has to ask for. What needs such an object is not loaded either: it would be made with a hole.
//!
//! The entry keeps counting what it needs. When nobody wants the object any more, the host puts its state back to
//! ready once ([`Loader::frame`]), and the title's next walk drops it by its own path. When the title removes the
//! entry itself (+0xe9520, which takes state 6 for one that never counted anything), the host gives the counts back.
//!
//! # Where the bytes are
//!
//! The ranges are worked out with the title's own functions for them, from the archive's directory in its memory
//! ([`Loader`]). They decide nothing until enough of the title's own reads have been just where they said.
//!
//! # A read that fails all the same
//!
//! If a read of a started load fails (before that, or a record that is damaged), the object is not made: the
//! methods that make it (+0x2593e8e and on) are not run, its item goes back to its list and its entry to state 6
//! for as long as the title runs. That one keeps its memory and its item.
//!
//! Some objects are read as they are stored and decoded by a worker of the title's before that, which stops the
//! title when the decoder fails (+0x19b5024). Such a job is queued with nothing to decode ([`Loader::on_size`]).
// Ported from nothing: the offsets were read in the title's executable.

// Outside the phone and the Mac only the tests and the check program use what follows.
#![cfg_attr(not(all(target_vendor = "apple", target_arch = "aarch64")), allow(dead_code))]

#[path = "offline_objects/loader.rs"]
pub(crate) mod loader;

/// What the switch asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Off,
    /// Objects that would not be loaded are listed, and loaded as ever.
    Log,
    On,
}

/// The switch: on if this run has local data alone, unless it says otherwise.
fn mode(raw: Option<&str>, offline: bool) -> Result<Mode, String> {
    match raw.map(str::trim).unwrap_or("") {
        // With a source a missing range is fetched: there is nothing to leave out.
        _ if !offline => Ok(Mode::Off),
        "" | "auto" | "1" | "on" => Ok(Mode::On),
        "0" | "off" => Ok(Mode::Off),
        "log" => Ok(Mode::Log),
        other => Err(format!("BAREMETAL_OFFLINE_OBJECTS={other}: expected on, off or log; on, as this run is offline")),
    }
}

/// `BAREMETAL_OBJECTS_WAITING`: how long an object is waited for before it is listed. Off without a number.
fn waiting_after(raw: Option<&str>) -> Option<std::time::Duration> {
    raw?.trim().parse().ok().filter(|&n| n > 0).map(std::time::Duration::from_secs)
}

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
mod host {
    use super::loader::{Host, Loader, METHODS, Method, Missing, Range, Waits, Why, known_code};
    use super::{Mode, mode, waiting_after};
    use crate::modules::gpk;
    use baremetal_rt::Cpu;
    use baremetal_rt::reg::{R8, R9, RAX, RCX, RDX, RSP};
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError, RwLock, Weak};
    use std::time::{Duration, Instant};

    type Pack = gpk::Pack<std::fs::File>;

    static LOADER: OnceLock<(Loader, [u64; METHODS.len()])> = OnceLock::new();
    /// The packs behind the title's file objects, by the object's address.
    static FILES: RwLock<BTreeMap<u64, Weak<Pack>>> = RwLock::new(BTreeMap::new());

    struct Title;

    fn pack(file: u64) -> Option<Arc<Pack>> {
        FILES.read().unwrap_or_else(PoisonError::into_inner).get(&file)?.upgrade()
    }

    impl Host for Title {
        fn call(&self, at: u64, args: &[u64]) -> u64 {
            baremetal_rt::call_guest(at, args, 0).0
        }
        fn held(&self, r: Range) -> Option<bool> {
            pack(r.file)?.held(r.offset, r.len)
        }
        fn missing(&self, m: &Missing) {
            let (id, kind) = (format!("{:#x}", m.id), m.kind);
            match &m.why {
                Why::Bytes(ranges) => {
                    let bytes: u64 = ranges.iter().map(|r| u64::from(r.len)).sum();
                    let pack = pack(ranges[0].file);
                    if let Some(p) = &pack {
                        p.note_object(&ranges.iter().map(|r| (r.offset, r.len)).collect::<Vec<_>>(), kind, m.id);
                    }
                    let archive = pack.as_ref().and_then(|p| p.archive()).unwrap_or("?");
                    if m.late {
                        tracing::error!(archive, offset = ranges[0].offset, bytes, ranges = ranges.len(), kind, id,
                            "offline objects: a read of this object failed: it is not made, and keeps its memory");
                    } else {
                        tracing::warn!(archive, offset = ranges[0].offset, bytes, ranges = ranges.len(), kind, id,
                            "offline objects: not loaded, its bytes are not on this device");
                    }
                }
                Why::Needs(need) => tracing::warn!(kind, id, needs = format!("{need:#x}"), late = m.late,
                    "offline objects: not loaded, what it needs is not"),
            }
        }
    }

    /// # Safety
    /// Called by the runtime with the Cpu of a call of a watched method.
    unsafe fn answer(cpu: *mut Cpu, m: Method) {
        // SAFETY: the caller's.
        let cpu = unsafe { &mut *cpu };
        let args = [cpu.r[RCX], cpu.r[RDX], cpu.r[R8], cpu.r[R9]];
        if let Some((l, _)) = LOADER.get() {
            cpu.r[RAX] = l.on_call(&Title, m, cpu.r[RSP], args);
        }
    }

    macro_rules! methods {
        ($($name:ident $m:ident),*) => {
            $(unsafe extern "C" fn $name(cpu: *mut Cpu) {
                // SAFETY: handed on.
                unsafe { answer(cpu, Method::$m) }
            })*
            const OURS: [(Method, unsafe extern "C" fn(*mut Cpu)); METHODS.len()] = [$((Method::$m, $name)),*];
        };
    }
    methods!(place Place, pointer Pointer, finish Finish, give_back Drop, loaded Loaded, depends Depends, remade Remade);

    /// # Safety
    /// Called by the runtime with the Cpu of the title's call of the method.
    unsafe extern "C" fn stored_size(cpu: *mut Cpu) {
        // SAFETY: the caller's.
        let cpu = unsafe { &mut *cpu };
        if let Some((l, _)) = LOADER.get() {
            cpu.r[RAX] = l.on_size(&Title, cpu.r[RSP], [cpu.r[RCX], cpu.r[RDX], cpu.r[R8], cpu.r[R9]]);
        }
    }

    /// Once the main image's imports are bound, before the title starts.
    pub(crate) fn watch(image: &baremetal_loader::native::NativeImage) {
        let raw = baremetal_core::switches::OFFLINE_OBJECTS.var().ok();
        let mode = mode(raw.as_deref(), gpk::offline()).unwrap_or_else(|why| {
            tracing::warn!("{why}");
            Mode::On
        });
        if mode == Mode::Off {
            return;
        }
        // SAFETY: the mapped image, readable for its length.
        if !unsafe { known_code(image.base(), image.len()) } {
            tracing::warn!("offline objects: objects whose bytes are missing are loaded as ever: the title's code is not the one expected (another build?)");
            return;
        }
        let mut ours = [0; METHODS.len()];
        for (slot, (m, f)) in ours.iter_mut().zip(OURS) {
            match baremetal_rt::import_thunk(&format!("object {m:?} (offline objects)"), baremetal_rt::Binding::Raw(f)) {
                Ok(thunk) => *slot = thunk,
                Err(e) => return tracing::warn!("offline objects: no thunk for {m:?}: {e:#}"),
            }
        }
        let loader = Loader::new(image.base() as u64, mode == Mode::On);
        match baremetal_rt::import_thunk("object stored size (offline objects)", baremetal_rt::Binding::Raw(stored_size)) {
            // SAFETY: the known build's image, writable; the thunk is the runtime's for `on_size`.
            Ok(thunk) if unsafe { loader.guard_decoding(thunk) } => {}
            Ok(_) => tracing::warn!("offline objects: the archive's method table is not as expected: objects are decoded even if a read failed"),
            Err(e) => tracing::warn!("offline objects: no thunk for the stored size: {e:#}"),
        }
        let _ = LOADER.set((loader, ours));
        tracing::info!(?mode, "offline objects: objects whose bytes are not on this device are {} (BAREMETAL_OFFLINE_OBJECTS)",
            if mode == Mode::On { "not loaded" } else { "listed, and loaded as ever" });
    }

    /// Takes in the kinds of objects the title has registered since.
    fn kinds() {
        static KINDS: Mutex<u32> = Mutex::new(0);
        let Some((l, ours)) = LOADER.get() else { return };
        let mut known = KINDS.lock().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: the known build's image, writable (images are not made read-only); the functions are the runtime's
        // thunks for `answer`, which outlive the title.
        if let Some(n) = unsafe { l.watch(ours) }.filter(|&n| n != *known) {
            *known = n;
            tracing::info!(tables = n, "offline objects: kinds of objects watched");
        }
    }

    /// The title opened a storage file: its host object, and its pack if it has one.
    pub(crate) fn opened(file: u64, pack: Option<&Arc<Pack>>) {
        if LOADER.get().is_none() {
            return;
        }
        FILES.write().unwrap_or_else(PoisonError::into_inner).insert(file, pack.map_or_else(Weak::new, Arc::downgrade));
        kinds();
    }

    /// A read of a storage file is about to run.
    pub(crate) fn read(file: u64, offset: u64, len: u32) {
        if let Some((l, _)) = LOADER.get() {
            l.read(file, offset, len);
        }
    }

    /// A read of a storage file failed; called before the title can see that it is over.
    pub(crate) fn read_failed(file: u64, offset: u64, len: u32) {
        if let Some((l, _)) = LOADER.get() {
            l.read_failed(file, offset, len);
        }
    }

    /// Every five seconds or so: the objects the title asked for and has not got (`BAREMETAL_OBJECTS_WAITING`).
    fn waiting(l: &Loader) {
        static AFTER: LazyLock<Option<Duration>> = LazyLock::new(|| waiting_after(baremetal_core::switches::OBJECTS_WAITING.var().ok().as_deref()));
        static WAITS: Mutex<Option<(Instant, Duration, Waits)>> = Mutex::new(None);
        let Some(after) = *AFTER else { return };
        let mut waits = WAITS.lock().unwrap_or_else(PoisonError::into_inner);
        let (start, next, waits) = waits.get_or_insert_with(|| (Instant::now(), Duration::ZERO, Waits::default()));
        let now = start.elapsed();
        if now < *next {
            return;
        }
        let Some(look) = l.look(&Title, waits, now, after) else {
            if let Some(skipped) = waits.silent(now) {
                tracing::info!(skipped, "objects waiting: no look, the title goes through its entries each time");
            }
            return;
        };
        *next = now + Duration::from_secs(5);
        for o in &look.new {
            let pack = o.place.and_then(|(r, _)| pack(r.file));
            tracing::warn!(id = format!("{:#x}", o.id), kind = o.kind, state = o.state, asked = o.asks, seconds = o.waited.as_secs(), archive = pack.as_ref().and_then(|p| p.archive()).unwrap_or("?"),
                offset = o.place.map_or(0, |(r, _)| r.offset), bytes = o.place.map_or(0, |(_, n)| n), "objects waiting: asked for and not there");
        }
        for (id, took) in &look.came {
            tracing::info!(id = format!("{id:#x}"), seconds = took.as_secs(), "objects waiting: there now");
        }
        let s = look.by_state();
        tracing::info!(entries = look.entries, late = look.late, dropped = look.dropped, skipped = look.skipped, asked = s[0], counting = s[1], needing = s[2],
            ready = s[3], reading = s[4], loaded = s[5], held = s[6], other = s[7], "objects waiting");
    }

    /// Once a frame, on the title's main thread.
    pub(crate) fn frame() {
        static FRAMES: AtomicU32 = AtomicU32::new(0);
        let Some((l, _)) = LOADER.get() else { return };
        let n = FRAMES.fetch_add(1, Ordering::Relaxed);
        if n.is_multiple_of(64) {
            kinds();
        }
        if n.is_multiple_of(16) {
            l.frame(&Title);
        }
        if n % 16 == 8 {
            waiting(l);
        }
        if n % 1024 == 1023 {
            static LAST: Mutex<Option<super::loader::Counts>> = Mutex::new(None);
            let now = l.counts();
            let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
            if *last != Some(now) {
                *last = Some(now);
                tracing::info!(not_loaded = now.held, given_up = now.freed, failed = now.late, reads_as_expected = now.proof,
                    unexpected = now.odd, relied_on = l.proven(), "offline objects");
            }
        }
    }
}

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub(crate) use host::{frame, opened, read, read_failed, watch};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_on_only_for_local_data_alone() {
        assert_eq!(mode(None, false), Ok(Mode::Off));
        assert_eq!(mode(Some("on"), false), Ok(Mode::Off));
        assert_eq!(mode(None, true), Ok(Mode::On));
        assert_eq!(mode(Some(" 0 "), true), Ok(Mode::Off));
        assert_eq!(mode(Some("log"), true), Ok(Mode::Log));
        assert!(mode(Some("maybe"), true).is_err());
    }

    #[test]
    fn waiting_objects_are_listed_only_when_asked_for() {
        assert_eq!([None, Some("0"), Some("off")].map(waiting_after), [None; 3]);
        assert_eq!(waiting_after(Some(" 20 ")), Some(std::time::Duration::from_secs(20)));
    }
}
