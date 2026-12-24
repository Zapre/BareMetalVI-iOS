//! Starting a title as a library call, for an app that owns the process: the iPhone app, whose
//! main thread belongs to UIKit and whose bundle is read-only.
//!
//! It is the sequence of `apps/baremetal/src/native_run.rs` (map the image, attach the recompiled
//! code, bind imports, name the title and its drives, wire the GPU, run the entry point) with what
//! a binary may do and a library may not taken out:
//!
//! * the caller hands over the layer to present into, the data root, the title's folder and the
//!   folder of recompiled code: nothing is taken from the command line or the working directory;
//! * every failure before title code runs comes back from [`start`] as a message; nothing ends the
//!   process, and nothing is forked or executed;
//! * the title runs on threads of its own with explicit stacks (`title-main` takes the image's
//!   stack reserve): [`start`] returns as soon as the launch thread exists, and [`Running`] says
//!   how it went;
//! * a jump to code the lifter has no function for cannot be run and cannot be returned from: the
//!   seed is written to `<data root>/runtime-seeds.txt`, [`Running::finished`] turns into an
//!   error, and that title thread stays parked. The process stays up so the log can be read.
//!
//! Switches are read from the environment, as everywhere: [`read_settings`] puts the settings
//! file of the data root there and must run first thing in `main`, before any other thread.
//!
//! Each stage logs one `boot:` line when it is done, and the memory footprint with it
//! ([`crate::footprint`]): the last `boot:` line of a log is where a failed start stopped.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use anyhow::{Context, Result};
use baremetal_loader::native::dll::{self, TitleDll, WithTitleDlls};
use baremetal_loader::native::{self, NativeImage, teb};
pub use baremetal_loader::UnimplementedPolicy;
use baremetal_loader::{BindReport, ImportResolver, resolution};

use crate::modules::xmem_physical::{Observer, PoolInfo};
use crate::{HleResolver, HostPolicy};

/// The settings file of a data root: `NAME=VALUE` lines (`baremetal_core::sandbox`).
pub const SETTINGS_FILE: &str = baremetal_core::sandbox::ENV_FILE;
/// Where missing lifted functions are noted, in the data root, for the next lift on the PC.
pub const SEEDS_FILE: &str = "runtime-seeds.txt";

/// How the folder of recompiled code is laid out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LiftLayout {
    /// `librt.dylib` and every `lib<stem>.dylib` in one folder (an app bundle's `Frameworks`).
    #[default]
    Flat,
    /// `rt/librt.dylib` and `<stem>/lib<stem>.dylib` (what `lift-all.sh` writes on a Mac).
    Nested,
}

/// What [`start`] needs. `layer`, `data_root`, `title_dir` and `lift_dir` have no default.
pub struct Start {
    /// The `CAMetalLayer` to present into, by address. The caller keeps it alive for the life of
    /// the process.
    pub layer: *mut c_void,
    /// The writable root: settings file, seeds file, and (unless `BAREMETAL_DATA_DIR` or
    /// `BAREMETAL_CACHE_DIR` say otherwise) the title's storage and the caches under it.
    pub data_root: PathBuf,
    /// The folder the title sees as its package (`G:`): the executable, its DLLs and
    /// `MicrosoftGame.config` as files; game data as files or as packs.
    pub title_dir: PathBuf,
    /// The folder of recompiled code, opened by full path.
    pub lift_dir: PathBuf,
    pub layout: LiftLayout,
    /// The executable's file name; `None` takes the only `.exe` of `title_dir`.
    pub exe: Option<String>,
    /// Arguments the title sees after its own name.
    pub args: Vec<String>,
    /// `None` keeps the current profile (Series S on iOS unless something set another).
    pub console: Option<crate::console::Console>,
    /// What an import nobody implements does when the title calls it.
    pub unimplemented: UnimplementedPolicy,
    /// Runs on the launch thread right before the title's entry point (shader warm-up, a
    /// progress screen). The title's timers have not started yet.
    pub before_title: Option<Box<dyn FnOnce() + Send + 'static>>,
}

impl Start {
    pub fn new(layer: *mut c_void, data_root: &Path, title_dir: &Path, lift_dir: &Path) -> Start {
        Start {
            layer,
            data_root: data_root.to_owned(),
            title_dir: title_dir.to_owned(),
            lift_dir: lift_dir.to_owned(),
            layout: LiftLayout::default(),
            exe: None,
            args: Vec::new(),
            console: None,
            unimplemented: UnimplementedPolicy::default(),
            before_title: None,
        }
    }
}

/// How the title's run ended, once it has.
struct Outcome {
    result: Mutex<Option<Result<u32, String>>>,
    changed: Condvar,
}

impl Outcome {
    /// The first report stands: a later one (the exit of a title that already failed) is dropped.
    fn set(&self, result: Result<u32, String>) {
        let mut slot = self.result.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(result);
            self.changed.notify_all();
        }
    }
}

static OUTCOME: OnceLock<Arc<Outcome>> = OnceLock::new();

fn outcome() -> &'static Arc<Outcome> {
    OUTCOME.get_or_init(|| {
        Arc::new(Outcome {
            result: Mutex::new(None),
            changed: Condvar::new(),
        })
    })
}

/// A started title.
pub struct Running(Arc<Outcome>);

impl Running {
    /// `None` while the title runs; then its exit code, or why it stopped.
    pub fn finished(&self) -> Option<Result<u32, String>> {
        self.0.result.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Blocks until the title has ended. Not for the main thread.
    pub fn wait(&self) -> Result<u32, String> {
        let mut slot = self.0.result.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(result) = slot.clone() {
                return result;
            }
            slot = self.0.changed.wait(slot).unwrap_or_else(|e| e.into_inner());
        }
    }
}

static SETTINGS_READ: AtomicBool = AtomicBool::new(false);

/// Puts the settings file of `data_root` into the environment (a name that is already set keeps
/// its value) and returns what it did as lines for the log: the log may not be open to `tracing`
/// this early.
///
/// # Safety
/// Changes the environment: call it first thing in `main`, before any other thread exists.
pub unsafe fn read_settings(data_root: &Path) -> Vec<String> {
    SETTINGS_READ.store(true, Ordering::SeqCst);
    let path = data_root.join(SETTINGS_FILE);
    // SAFETY: forwarded from the caller.
    match unsafe { baremetal_core::sandbox::apply_env_file(&path) } {
        Ok(None) => vec![format!("settings: no {}", path.display())],
        Ok(Some(report)) => {
            let mut lines = vec![format!(
                "settings: {}: {} set, {} already in the environment, {} lines not understood",
                path.display(),
                report.set.len(),
                report.kept.len(),
                report.bad_lines.len()
            )];
            lines.extend(report.set.iter().map(|name| format!("settings: set {name}")));
            lines.extend(report.kept.iter().map(|name| format!("settings: kept {name}")));
            lines.extend(report.bad_lines.iter().map(|line| format!("settings: not understood: {line}")));
            lines
        }
        Err(e) => vec![format!("settings: cannot read {}: {e}", path.display())],
    }
}

/// One stage of the start is done: a line, and the footprint with it.
fn stage(name: &'static str) {
    crate::footprint::milestone(name);
}

// ---- recompiled code ----

struct Lift {
    dir: PathBuf,
    layout: LiftLayout,
    seeds: PathBuf,
}

static LIFT: OnceLock<Lift> = OnceLock::new();

fn stem_of(file: &str) -> String {
    let lower = file.to_ascii_lowercase();
    lower
        .strip_suffix(".dll")
        .or_else(|| lower.strip_suffix(".exe"))
        .unwrap_or(&lower)
        .to_owned()
}

impl Lift {
    fn runtime(&self) -> PathBuf {
        match self.layout {
            LiftLayout::Flat => self.dir.join("librt.dylib"),
            LiftLayout::Nested => self.dir.join("rt/librt.dylib"),
        }
    }

    fn unit_path(&self, stem: &str) -> PathBuf {
        let file = format!("lib{stem}.dylib");
        match self.layout {
            LiftLayout::Flat => self.dir.join(file),
            LiftLayout::Nested => self.dir.join(stem).join(file),
        }
    }

    /// The recompiled unit of the image file `file`, if the folder has one.
    fn unit_of(&self, file: &str) -> Option<(PathBuf, String)> {
        let stem = stem_of(file);
        let unit = self.unit_path(&stem);
        unit.is_file().then_some((unit, stem))
    }
}

fn has_unit(dll: &str) -> bool {
    LIFT.get().is_some_and(|lift| lift.unit_of(dll).is_some())
}

/// Attached images, `(base, len, stem)`, to name addresses by.
static IMAGES: Mutex<Vec<(u64, u64, String)>> = Mutex::new(Vec::new());

/// `image+rva` for an address in an attached image, else the address.
fn place(images: &[(u64, u64, String)], address: u64) -> (String, Option<(String, u64)>) {
    match images.iter().find(|(base, len, _)| address.wrapping_sub(*base) < *len) {
        Some((base, _, stem)) => (format!("{stem}+{:#x}", address - base), Some((stem.clone(), address - base))),
        None => (format!("{address:#x}"), None),
    }
}

/// A dispatch target the lifter has no function for. There is no interpreter, so the code cannot
/// run: log it with the lifted function that dispatched, note `<stem> <rva> caller <place>` in
/// the seeds file (the next lift on the PC takes it as an extra seed), report the title as
/// failed, and keep this thread here for good. Other threads that arrive get their own line.
unsafe extern "C" fn unresolved(cpu: *mut baremetal_rt::Cpu, target: u64) {
    use std::io::Write;
    static WRITING: Mutex<()> = Mutex::new(());
    let (message, from) = {
        let _one_at_a_time = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        let images = IMAGES.lock().unwrap_or_else(|e| e.into_inner());
        // Not guest [rsp]: after a jump (a switch case) that is a local, not a return address.
        let (from, _) = place(&images, baremetal_rt::unresolved_caller());
        let (at, seed) = place(&images, target);
        let message = format!("no lifted function at {at} (dispatched from lifted function {from})");
        tracing::error!("boot: {message}");
        tracing::error!("boot: the calls the thread is in, innermost first: {}", crate::modules::command_pages::callers());
        // What held the address, and the memory around it: what was written over the pointer.
        if !cpu.is_null() {
            // SAFETY: the runtime passes the dispatching thread's own Cpu, in use only by this thread.
            let regs = unsafe { (*cpu).r };
            crate::bad_target::report(&regs, target, &from);
            // Which registers point into a guest stack, and whose; rsp first (CONTEXT order: rax rcx rdx
            // rbx rsp rbp rsi rdi r8..r15). A heap object (a job) in another thread's stack is the overlap.
            const NAMES: [&str; 16] = [
                "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12", "r13", "r14",
                "r15",
            ];
            let mut held: Vec<String> = Vec::new();
            for (name, &value) in NAMES.iter().zip(regs.iter()) {
                if let Some(stack) = baremetal_loader::native::teb::stack_holding(value as usize) {
                    held.push(format!("{name}={value:#x} in {stack}"));
                }
            }
            if held.iter().all(|h| !h.starts_with("rsp=")) {
                held.insert(0, format!("rsp={:#x} in no guest stack", regs[4]));
            }
            tracing::error!("boot: registers in guest stacks: {}", held.join("; "));
        }
        if let (Some((stem, rva)), Some(lift)) = (seed, LIFT.get()) {
            let line = format!("{stem} {rva:#x} caller {from}\n");
            let written = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&lift.seeds)
                .and_then(|mut f| f.write_all(line.as_bytes()));
            match written {
                Ok(()) => tracing::error!(file = %lift.seeds.display(), "boot: seed noted for the next lift"),
                Err(e) => tracing::error!(file = %lift.seeds.display(), error = %e, "boot: cannot note the seed"),
            }
        }
        (message, from)
    };
    // `BAREMETAL_WATCH_BAD_JOB`: the job runner calling a job whose function reads 0x100000000 skips the job;
    // the run goes on.
    // SAFETY: as above.
    if !cpu.is_null() && crate::bad_job::skip(unsafe { &mut *cpu }, target, &from) {
        return;
    }
    crate::footprint::milestone("missing lifted function");
    outcome().set(Err(message));
    loop {
        std::thread::park();
    }
}

/// Attaches the recompiled code of the mapped image `file`. The first image attached is the main
/// one. Fails if the folder has no unit for it, or one lifted from another build of the file.
fn attach(file: &str, image: &NativeImage) -> Result<()> {
    let lift = LIFT.get().context("the recompiled code's folder is not set")?;
    let (unit, stem) = lift
        .unit_of(file)
        .with_context(|| format!("no recompiled unit for {file} ({})", lift.unit_path(&stem_of(file)).display()))?;
    // SAFETY: the image is mapped (headers at its base) and stays mapped for the life of the
    // process; `attach_unit` checks that the unit was lifted from it.
    unsafe { baremetal_rt::attach_unit(&unit, image.base() as *mut u8, image.len()) }
        .with_context(|| format!("attaching {}", unit.display()))?;
    IMAGES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((image.base() as u64, image.len() as u64, stem));
    tracing::info!(image = file, base = format_args!("{:#x}", image.base()), "boot: recompiled unit attached");
    Ok(())
}

// ---- imports ----

/// DLLs our runtime serves are never taken from the title's folder; any other the title ships
/// and the lift has a unit for is.
fn title_dll(dll: &str) -> bool {
    !crate::registry().iter().any(|m| m.serves(dll)) && has_unit(dll)
}

/// Binds and finalizes `image`, and logs how its imports were served.
fn bind(
    name: &str,
    image: &NativeImage,
    resolver: &dyn ImportResolver,
    policy: UnimplementedPolicy,
) -> Result<BindReport> {
    let report = crate::arm64::bind_imports(image, resolver, policy).with_context(|| format!("binding {name}"))?;
    tracing::info!(
        image = name,
        hle = report.hle,
        host = report.host,
        title = report.title,
        stubbed = report.missing.len(),
        "boot: imports bound"
    );
    let mut by_dll: std::collections::BTreeMap<&str, Vec<&str>> = std::collections::BTreeMap::new();
    for m in &report.missing {
        by_dll.entry(&m.dll).or_default().push(&m.symbol);
    }
    for (from, symbols) in &by_dll {
        tracing::warn!(image = name, dll = from, count = symbols.len(), names = %symbols.join(" "), "boot: imports stubbed");
    }
    Ok(report)
}

/// The Windows loader lock's shape: one thread at a time, re-entered by the thread that holds it
/// (a `DllMain` that loads another DLL).
#[derive(Default)]
struct LoaderLock {
    owner: Mutex<(Option<std::thread::ThreadId>, usize)>,
    free: Condvar,
}

impl LoaderLock {
    fn hold<T>(&self, f: impl FnOnce() -> T) -> T {
        let me = std::thread::current().id();
        let lock = || self.owner.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut owner = lock();
            while owner.0.is_some_and(|o| o != me) {
                owner = self.free.wait(owner).unwrap_or_else(|e| e.into_inner());
            }
            *owner = (Some(me), owner.1 + 1);
        }
        let result = f();
        let mut owner = lock();
        owner.1 -= 1;
        if owner.1 == 0 {
            owner.0 = None;
            self.free.notify_one();
        }
        result
    }
}

/// Records where a title DLL came from, for `GetModuleFileName` and `LoadLibrary` by name.
fn note(dll: &TitleDll) {
    tracing::info!(dll = dll.name, base = format_args!("{:#x}", dll.image.base()), "boot: title dll mapped");
    crate::runtime::set_image_path(dll.image.base(), &dll.path);
}

/// `LoadLibrary` of a title DLL nothing imported: maps it and the title DLLs it needs, binds
/// them, runs their `DllMain` on the calling thread, and returns its base; `None` if the title
/// ships no such DLL (or the lift has no unit for it).
fn load_late(
    file: &str,
    title_dir: &Path,
    policy: UnimplementedPolicy,
    hle: &HleResolver,
    lock: &LoaderLock,
) -> Result<Option<usize>> {
    lock.hold(|| {
        if let Some(base) = crate::runtime::image_named(file) {
            return Ok(Some(base));
        }
        let new = dll::map_title_dll(file, title_dir, &title_dll)?;
        let resolver = WithTitleDlls { inner: hle };
        // Every unit first: a refused one must leave no name behind, or the next `LoadLibrary`
        // would find a DLL that was never bound or started.
        for d in &new {
            attach(&d.name, &d.image)?;
        }
        for d in &new {
            note(d);
            bind(&d.name, &d.image, &resolver, policy)?;
        }
        for d in &new {
            // SAFETY: bound and finalized above, dependencies first.
            let started = unsafe { native::attach_dll(&d.image, 1, 0) };
            anyhow::ensure!(started, "DllMain of {} returned FALSE", d.name);
            native::register_dll_thread_notices(&d.image);
        }
        Ok(new.last().map(|d| d.image.base()))
    })
}

// ---- the GPU ----

/// `baremetal_gpu`'s pool observer behind the runtime's (baremetal-gpu does not know this crate).
struct PoolFeed(Arc<dyn baremetal_gpu::native::memory::PoolObserver>);

fn pool_info(pool: &PoolInfo) -> baremetal_gpu::native::memory::PoolInfo {
    baremetal_gpu::native::memory::PoolInfo {
        id: pool.id,
        base: pool.base,
        len: pool.len,
        memory_entry: pool.memory_entry,
    }
}

impl Observer for PoolFeed {
    fn pool_created(&self, pool: &PoolInfo) {
        self.0.pool_created(&pool_info(pool));
    }
    fn pool_released(&self, pool: &PoolInfo) {
        self.0.pool_released(&pool_info(pool));
    }
    fn mapped(&self, at: usize, len: usize, pool: &PoolInfo, offset: usize) {
        self.0.mapped(at, len, &pool_info(pool), offset);
    }
    fn unmapped(&self, at: usize, len: usize) {
        self.0.unmapped(at, len);
    }
    fn pager_view(&self, _pool: &PoolInfo, at: usize, len: usize) {
        // The GPU side makes no buffer over a page only this view shows.
        baremetal_gpu::native::give_back::pager_view(at as u64, len as u64);
    }
    fn holds_released_pools(&self) -> bool {
        true
    }
}

/// Wires the title-facing graphics objects to the native host: their method tables become
/// bridged ones (the title is Windows x64), the runtime's physical-memory pools feed the GPU's
/// pool table, and fence events signal the title's event handles.
fn connect_gpu() {
    baremetal_gpu::object::set_bridge(crate::arm64::gpu_bridge());
    crate::modules::xmem_physical::set_observer(Some(Arc::new(PoolFeed(
        baremetal_gpu::native::pool_observer(),
    ))));
    baremetal_gpu::native::set_event_hook(crate::posix::set_event);
    // No hole under pages a buffer of the GPU's still covers (`BAREMETAL_STREAM_GIVE_BACK`).
    crate::modules::xmem_physical::set_give_back_veto(baremetal_gpu::native::give_back::in_use_by_gpu);
    // And a buffer made over a page while its hole is being made waits for the hole.
    crate::modules::xmem_physical::set_give_back_hole(
        baremetal_gpu::native::give_back::start_hole,
        baremetal_gpu::native::give_back::hole_done,
    );
    // A released pool's mapping stays until the GPU work submitted before has finished.
    baremetal_gpu::native::set_pool_release_hook(crate::modules::xmem_physical::let_go_of_pool);
    baremetal_gpu::native::smooth::set_camera(crate::modules::camera::drawing);
}

/// The system told the app that memory is short: gives back what this layer can do without (the packed-data
/// reader's cache, the allocator's free memory, file-backed pool pages in physical memory) and logs the amounts
/// in one `memory warning:` line. Returns at once; the work is done on a thread of its own, and warnings within
/// ten seconds of one that was acted on are only counted. Call it from the application's memory-warning
/// callback, on any thread.
pub fn memory_warning() {
    crate::relief::memory_warning();
}

/// Tells the host whether the app is in front. A phone ends an app that draws from the
/// background: call with `false` when the scene resigns active, `true` when it is active again.
pub fn set_foreground(active: bool) {
    baremetal_gpu::set_window_hidden(!active);
    // Held buttons and keys are let go when the app leaves the front, as upstream's window does.
    crate::modules::gameinput::set_live_input(active);
    if active {
        crate::modules::sound_calls::told(crate::modules::sound_calls::Told::Front);
    }
    tracing::info!(active, "boot: app foreground state");
}

/// The app went to the background (`true`) or is coming back: the title's
/// suspend or resume routines (`modules::app_state`), so it can save before
/// the phone freezes it. Not on leaving the front: the control centre and the
/// notification centre do that too.
pub fn set_background(background: bool) {
    if background {
        crate::modules::sound_calls::told(crate::modules::sound_calls::Told::Aside);
    }
    crate::modules::app_state::changed(background);
}

// ---- the start ----

/// The executable's bytes: a read-only mapping of the file where the system
/// gives one (its pages are the file's and cost no memory of ours), else
/// read into memory.
enum ExeBytes {
    Mapped(*const u8, usize),
    Read(Vec<u8>),
}

impl ExeBytes {
    fn open(path: &Path) -> std::io::Result<ExeBytes> {
        use std::os::fd::AsRawFd;
        let file = std::fs::File::open(path)?;
        let len = usize::try_from(file.metadata()?.len()).map_err(std::io::Error::other)?;
        if len > 0 {
            // SAFETY: a fresh read-only private mapping of the whole file, unmapped on drop.
            let at = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_PRIVATE, file.as_raw_fd(), 0) };
            if at != libc::MAP_FAILED {
                return Ok(ExeBytes::Mapped(at.cast(), len));
            }
        }
        std::fs::read(path).map(ExeBytes::Read)
    }

    fn mapped(&self) -> bool {
        matches!(self, ExeBytes::Mapped(..))
    }
}

impl std::ops::Deref for ExeBytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            // SAFETY: the mapping lives until drop.
            ExeBytes::Mapped(at, len) => unsafe { std::slice::from_raw_parts(*at, *len) },
            ExeBytes::Read(bytes) => bytes,
        }
    }
}

impl Drop for ExeBytes {
    fn drop(&mut self) {
        if let ExeBytes::Mapped(at, len) = *self {
            // SAFETY: mapped in `open` with this length; nothing borrows it past this.
            unsafe { libc::munmap(at.cast_mut().cast(), len) };
        }
    }
}

/// Maps the executable's image from its laid-out copy under the data folder
/// (`images/`, written on the first boot of each executable), so its pages
/// cost memory only once written: the copy `NativeImage::map` makes is all
/// written, 131 to 260 MB of footprint at "image mapped" on the phone. A copy
/// that cannot be written or mapped falls back to the copy in memory.
fn map_image(exe: &Path, bytes: &[u8], data_root: &Path) -> Result<NativeImage> {
    use baremetal_loader::image_file;
    let laid_out = || -> Result<NativeImage> {
        let info = baremetal_pe::ImageInfo::parse(bytes)?;
        let len = image_file::mapped_len(&info, baremetal_platform::mem::page_size());
        let path = image_file::path_for(&data_root.join("images"), exe)?;
        if !path.exists() {
            let started = std::time::Instant::now();
            image_file::write(bytes, &info, len, &path)?;
            tracing::info!(path = %path.display(), len, ms = started.elapsed().as_millis() as u64, "boot: the image was laid out in a file");
        }
        let file = std::fs::File::open(&path)?;
        NativeImage::map_file(bytes, &file, None)
    };
    laid_out().or_else(|e| {
        tracing::warn!(error = %format!("{e:#}"), "boot: the image is copied, not mapped from its file");
        NativeImage::map(bytes, None)
    })
}

/// The executable in `dir`: the one named, or the only `.exe` there.
fn find_exe(dir: &Path, named: Option<&str>) -> Result<PathBuf> {
    if let Some(name) = named {
        return dll::find_file(dir, name).with_context(|| format!("{name} is not in {}", dir.display()));
    }
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("listing {}", dir.display()))?
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) && p.is_file())
        .collect();
    found.sort();
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => anyhow::bail!("no .exe in {}", dir.display()),
        n => anyhow::bail!("{n} .exe files in {}: name one", dir.display()),
    }
}

/// The configuration, with the storage under `data_root` unless a switch names another place.
fn config(data_root: &Path) -> Result<baremetal_core::Config> {
    let mut cfg = baremetal_core::Config::load()?;
    if !baremetal_core::switches::DATA_DIR.is_set() {
        cfg.data_dir = data_root.join("baremetal").join("data");
    }
    if !baremetal_core::switches::CACHE_DIR.is_set() && !cfg!(target_os = "ios") {
        cfg.cache_dir = data_root.join("baremetal").join("cache");
    }
    Ok(cfg)
}

/// What the launch thread takes along: images that live for the process.
struct Launch(&'static NativeImage, Vec<&'static TitleDll>);
// SAFETY: the images are mapped memory that is never freed; the title runs on whichever thread
// starts it.
unsafe impl Send for Launch {}

static STARTED: AtomicBool = AtomicBool::new(false);

/// Starts the title and returns once its launch thread exists; the title then runs on its own
/// threads. Once per process: a start that failed has left images mapped and cannot be tried
/// again without restarting the app.
///
/// Call it off the main thread if a slow start should not hold the UI (it reads the executable
/// and loads the recompiled code: seconds).
pub fn start(start: Start) -> Result<Running, String> {
    if STARTED.swap(true, Ordering::SeqCst) {
        return Err("a title was already started in this process (restart the app to start again)".into());
    }
    // The app set the switches before this (between its stages) and does not after: they are kept from here on.
    baremetal_core::switches::freeze();
    #[cfg(target_vendor = "apple")]
    {
        use baremetal_platform::mem;
        let word = mem::map_fast_word();
        if baremetal_core::switches::MAP_FAST.on() {
            match mem::start_map_fast() {
                Ok(times) => tracing::info!("BAREMETAL_MAP_FAST: on, {times}; its word (0 or 1) is at {word:#x}"),
                Err(e) => tracing::error!("BAREMETAL_MAP_FAST: stays off, the check failed: {e}"),
            }
        } else {
            tracing::info!("BAREMETAL_MAP_FAST: off; its word (0 or 1) is at {word:#x}");
        }
    }
    // Gives back before the system's warnings, and when an allocation is refused (`relief`).
    crate::relief::start();
    let result = prepare(start);
    if let Err(e) = &result {
        tracing::error!("boot: start failed: {e:#}");
        crate::footprint::milestone("start failed");
    }
    result.map_err(|e| format!("{e:#}"))
}

fn prepare(start: Start) -> Result<Running> {
    let Start {
        layer,
        data_root,
        title_dir,
        lift_dir,
        layout,
        exe,
        args,
        console,
        unimplemented: policy,
        before_title,
    } = start;
    anyhow::ensure!(!layer.is_null(), "no layer to present into");
    if !SETTINGS_READ.load(Ordering::SeqCst) {
        // Late: other threads exist. Better than a run without the user's switches.
        tracing::warn!("boot: read_settings was not called first thing in main; reading the settings file now");
        // SAFETY: not upheld (see above); the switches are read once, at first use, which for
        // the title's switches is after this point.
        for line in unsafe { read_settings(&data_root) } {
            tracing::info!("{line}");
        }
    }
    tracing::info!(
        data_root = %data_root.display(),
        title_dir = %title_dir.display(),
        lift_dir = %lift_dir.display(),
        ?layout,
        page = baremetal_platform::mem::page_size(),
        "boot: start"
    );
    stage("start");

    // The executable, as a file of the title's folder.
    let exe = find_exe(&title_dir, exe.as_deref())?;
    let exe_name = exe.file_name().unwrap_or_default().to_string_lossy().into_owned();
    baremetal_gpu::clock::initialize();
    let bytes = ExeBytes::open(&exe).with_context(|| format!("reading {}", exe.display()))?;
    tracing::info!(exe = %exe.display(), bytes = bytes.len(), mapped = bytes.mapped(), "boot: executable read");
    stage("executable read");

    // The runtime of the recompiled code, then the image and its unit.
    let lift = LIFT.get_or_init(|| Lift {
        dir: lift_dir,
        layout,
        seeds: data_root.join(SEEDS_FILE),
    });
    let runtime = lift.runtime();
    baremetal_rt::open(&runtime).with_context(|| format!("loading {}", runtime.display()))?;
    baremetal_rt::set_fallback(unresolved)?;
    // Before the runtime's fault handlers, so that a fault they pass on reaches it: a trap, an abort or a host
    // fault under a title call then leaves the thread's guest call stack in the log.
    crate::guest_stack::install();
    // Every guest stack made from now on is checked against the title's memory (logged at once if it overlaps).
    baremetal_loader::native::teb::set_stack_overlap_check(crate::host_posix::title_memory_in);
    crate::arm64::install();
    tracing::info!(runtime = %runtime.display(), "boot: runtime loaded");
    stage("runtime loaded");

    let image = map_image(&exe, &bytes, &data_root).with_context(|| format!("mapping {exe_name}"))?;
    drop(bytes);
    tracing::info!(
        base = format_args!("{:#x}", image.base()),
        preferred = format_args!("{:#x}", image.info().image_base),
        len = image.len(),
        "boot: image mapped"
    );
    // The first image attached is the main one.
    attach(&exe_name, &image)?;
    stage("image mapped");

    // Output size and scale, as the switches ask. Written into the mapped image, which lifted
    // code reads its data from; code patches reach it only through a lift of the patched file.
    // SAFETY: before bind and finalize, TLS callbacks, DllMain and the entry point.
    unsafe {
        resolution::apply_requested(
            image.base(),
            image.info().size_of_image as usize,
            resolution::Requested::from_switches(),
        );
    }
    // A render scale under the one in the lift (`BAREMETAL_RENDER_SCALE_LOW`).
    // SAFETY: mapped, relocated and attached; nothing of the title has run.
    unsafe { crate::modules::render_scale::start(image.base(), image.info().size_of_image as usize) };
    if let Some(tls) = image.tls() {
        teb::register_tls(tls);
    }
    crate::runtime::set_main_image(image.base());
    crate::runtime::set_image_path(image.base(), &exe);

    // The title's own DLLs: mapped (dependencies first) before anything is bound, as they bind
    // against each other.
    let resolver = crate::runtime::NATIVE_TITLE_RESOLVER.get_or_init(|| HleResolver::new(HostPolicy::default()));
    let dlls = dll::map_title_dlls(image.info(), &title_dir, &title_dll)?;
    for d in &dlls {
        note(d);
        attach(&d.name, &d.image)?;
    }
    stage("title dlls mapped");
    let chain = WithTitleDlls { inner: resolver };
    let mut stubbed_from = Vec::new();
    for d in &dlls {
        let report = bind(&d.name, &d.image, &chain, policy)?;
        stubbed_from.extend(report.missing.into_iter().map(|m| m.dll.to_ascii_lowercase()));
    }
    let report = bind(&exe_name, &image, &chain, policy)?;
    // `BAREMETAL_UI_SIZE`: the graphics init's copy of its configuration goes through the executable's
    // `memcpy`, which the title's own vcruntime140.dll serves here.
    crate::modules::ui_size::watch_config_copy(&image);
    // `BAREMETAL_WORLD_STEP_MS`, `BAREMETAL_SOUND_ROUND_MS`: the executable's reading of the time and its
    // rests are answered by who asks.
    #[cfg(target_arch = "aarch64")]
    crate::modules::title_clock::watch(&image);
    // `BAREMETAL_OFFLINE_OBJECTS`: objects whose bytes are not on the device are not loaded.
    #[cfg(target_arch = "aarch64")]
    crate::modules::offline_objects::watch(&image);
    // `BAREMETAL_LOAD_STEPS`: more steps of the title's object loader in a long frame.
    #[cfg(target_arch = "aarch64")]
    crate::modules::load_steps::watch(&image);
    stubbed_from.extend(report.missing.iter().map(|m| m.dll.to_ascii_lowercase()));
    stubbed_from.sort();
    stubbed_from.dedup();
    // A title DLL whose imports were stubbed because it is not in the folder, or has no unit.
    for name in stubbed_from.iter().filter(|d| !crate::registry().iter().any(|m| m.serves(d)) && dll::find(d).is_none()) {
        tracing::warn!(
            dll = name,
            in_folder = dll::find_file(&title_dir, name).is_some(),
            has_unit = has_unit(name),
            "boot: imports of this DLL are stubbed: it needs its file in the title folder and a recompiled unit"
        );
    }
    // Offline, a movie of which nothing is there is known by who reads it (`BAREMETAL_OFFLINE_GAPS_ASKER`).
    #[cfg(target_arch = "aarch64")]
    crate::modules::movie_reads::watch(&image);
    // Packs without the texture levels the host never shows: no setting may ask for them.
    if let Some(dir) = std::env::var_os("BAREMETAL_GPK_DIR") {
        let levels = crate::modules::gpk::levels_left_out(std::path::Path::new(&dir));
        if levels != 0 {
            tracing::info!(levels, "gpk: the packs leave out the texture levels that are never shown");
            baremetal_gpu::native::textures::levels_are_left_out(baremetal_gpu::native::textures::Shown::Large);
        }
        let levels = crate::modules::gpk::data_maps_left_out(std::path::Path::new(&dir));
        if levels != 0 {
            tracing::info!(levels, "gpk: the packs leave out the finer levels of bump and mask maps");
            baremetal_gpu::native::textures::levels_are_left_out(baremetal_gpu::native::textures::Shown::DataMapsSmall);
        }
    }
    // The clips that were converted for it are played by the video hardware (`BAREMETAL_FILMS`).
    #[cfg(target_arch = "aarch64")]
    crate::modules::films::watch(&image);
    stage("imports bound");

    // The manifest names the title and its storage; the console's fixed drives are the package
    // as `G:` and temporary files as `T:`.
    let cfg = config(&data_root)?;
    baremetal_gpu::shader_cache::use_native_cache(cfg.cache_subdir("native-shaders")?);
    // Pipelines earlier runs made, made again once the GPU side can (`BAREMETAL_PIPELINE_WARM`).
    crate::pipeline_warm::start(crate::pipeline_warm::store_path(&cfg.cache_dir));
    // A frame that stands while the title refuses its own streaming (`BAREMETAL_STREAM_RELIEF`).
    crate::modules::stream_budget::start_relief();
    // Numbers held in the title's own data (`BAREMETAL_TITLE_VALUES`), and the file they are tuned with.
    crate::modules::title_values::start(&data_root);
    // Where the camera is, its drops, the distance factors and the loading, in the log (`BAREMETAL_TRACE_PLACE`).
    crate::place::start();
    // The sun's shadow maps are drawn in one of every few frames (`BAREMETAL_SUN_HOLD`).
    #[cfg(target_arch = "aarch64")]
    crate::modules::sun_hold::start();
    let manifest = match dll::find_file(&title_dir, "MicrosoftGame.config") {
        Some(path) => std::fs::read_to_string(path).unwrap_or_default(),
        None => {
            tracing::warn!(dir = %title_dir.display(), "boot: MicrosoftGame.config is not in the title folder, so the title ID is 00000000");
            String::new()
        }
    };
    let title = crate::runtime::Title::from_manifest(&manifest);
    let storage = cfg.data_subdir(&format!("{:08X}/storage", title.id))?;
    let temp = cfg.data_subdir(&format!("{:08X}/temp", title.id))?;
    crate::posix::mount_at('G', &title_dir);
    crate::posix::mount_at('T', &temp);
    // The title sees its executable on the package drive, then its arguments.
    let argv: Vec<String> = std::iter::once(format!("G:\\{exe_name}")).chain(args).collect();
    crate::posix::set_command_line(&argv);
    tracing::info!(
        id = format_args!("{:08X}", title.id),
        storage = %storage.display(),
        temp = %temp.display(),
        cache = %cfg.cache_dir.display(),
        "boot: title named"
    );
    let title = crate::runtime::Title { storage, ..title };
    // `BAREMETAL_SAVES_KEPT`: a copy of the saves, before the title can touch them.
    crate::modules::xgamesave::kept::start(&title.saves());
    crate::runtime::set_title(title);
    if let Some(console) = console {
        crate::console::set(console);
    }
    tracing::info!(console = crate::console::current().name(), "boot: console profile");

    // DLLs the title loads itself (the FidelityFX loader's upscaler, ...).
    let (late_dir, lock) = (title_dir.clone(), LoaderLock::default());
    crate::runtime::set_title_dll_loader(Box::new(move |file| {
        load_late(file, &late_dir, policy, resolver, &lock).map_err(|e| format!("{e:#}"))
    }));

    // The image lives as long as the process: title threads outlive this call.
    let image: &'static NativeImage = Box::leak(Box::new(image));
    connect_gpu();
    baremetal_gpu::native::set_layer(layer).map_err(|e| anyhow::anyhow!("no layer to present into: {e}"))?;
    stage("gpu connected");

    let running = outcome().clone();
    let launch = Launch(image, dlls);
    std::thread::Builder::new()
        .name("title-launch".into())
        // Its own work is small; `title-main` gets the image's stack reserve from the loader.
        .stack_size(1 << 20)
        .spawn(move || {
            let launch = launch;
            baremetal_gpu::native::cpu_watch::start();
            // From here on a title that stops getting anywhere is reported, thread by thread.
            crate::stall::start();
            // `BAREMETAL_FACE_TURNS`: the title's face networks run in some frames only.
            crate::modules::face_turns::start();
            // `BAREMETAL_TRACE_COMMAND_PAGES`: a watch on the title's GPU command pages.
            crate::modules::command_pages::start();
            // `BAREMETAL_STRIPE_WATCH`: memory written over with {x,1,1} words, with its history.
            crate::modules::stripe_watch::start();
            // At the first access violations: where in title memory the pointer they read through lives.
            crate::modules::fault_scan::install();
            // `BAREMETAL_WATCH_IMAGE_POINTERS`: pointers into the image whose low half is zeroed.
            crate::modules::image_pointers::start();
            // `BAREMETAL_WATCH_WRITES`, `BAREMETAL_WATCH_WORDS`: stores into chosen title memory, chosen words.
            crate::write_watch::start();
            // `BAREMETAL_WATCH_CHANGES`, `BAREMETAL_WATCH_RECORDS`: changes to chosen title memory, by reads only.
            crate::change_watch::start();
            if let Some(before) = before_title {
                before();
                stage("before-title work done");
            }
            tracing::info!("boot: title starting");
            stage("title starting");
            // SAFETY: imports are bound and the images finalized; from here on title code runs.
            let result = unsafe { native::run_entry_with(launch.0, &launch.1) };
            match &result {
                Ok(code) => tracing::info!(code, "boot: title exited"),
                Err(e) => tracing::error!("boot: title failed: {e:#}"),
            }
            crate::footprint::milestone("title ended");
            outcome().set(result.map_err(|e| format!("{e:#}")));
        })
        .context("starting the title's launch thread")?;
    Ok(Running(running))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_are_found_by_stem_in_either_layout() {
        let dir = tempfile::tempdir().unwrap();
        let flat = Lift {
            dir: dir.path().to_owned(),
            layout: LiftLayout::Flat,
            seeds: dir.path().join(SEEDS_FILE),
        };
        std::fs::write(dir.path().join("libbink2scarlett.dylib"), b"").unwrap();
        assert_eq!(flat.runtime(), dir.path().join("librt.dylib"));
        let (unit, stem) = flat.unit_of("Bink2Scarlett.dll").unwrap();
        assert_eq!((unit, stem.as_str()), (dir.path().join("libbink2scarlett.dylib"), "bink2scarlett"));
        assert!(flat.unit_of("other.dll").is_none());

        let nested = Lift {
            dir: dir.path().to_owned(),
            layout: LiftLayout::Nested,
            seeds: dir.path().join(SEEDS_FILE),
        };
        assert_eq!(nested.runtime(), dir.path().join("rt/librt.dylib"));
        assert!(nested.unit_of("Game.exe").is_none());
        std::fs::create_dir(dir.path().join("game")).unwrap();
        std::fs::write(dir.path().join("game/libgame.dylib"), b"").unwrap();
        assert_eq!(nested.unit_of("Game.exe").unwrap().1, "game");
    }

    #[test]
    fn an_address_is_named_by_the_image_that_holds_it() {
        let images = vec![(0x1000u64, 0x100u64, "game".to_owned()), (0x4000, 0x80, "bink".to_owned())];
        assert_eq!(place(&images, 0x1010), ("game+0x10".to_owned(), Some(("game".to_owned(), 0x10))));
        assert_eq!(place(&images, 0x407f).0, "bink+0x7f");
        assert_eq!(place(&images, 0x4080), ("0x4080".to_owned(), None));
        assert_eq!(place(&images, 0x10).0, "0x10");
    }

    #[test]
    fn the_only_exe_of_a_folder_is_the_title() {
        let dir = tempfile::tempdir().unwrap();
        assert!(find_exe(dir.path(), None).is_err());
        std::fs::write(dir.path().join("Game_Master.EXE"), b"").unwrap();
        std::fs::write(dir.path().join("other.dll"), b"").unwrap();
        assert_eq!(find_exe(dir.path(), None).unwrap(), dir.path().join("Game_Master.EXE"));
        std::fs::write(dir.path().join("second.exe"), b"").unwrap();
        assert!(find_exe(dir.path(), None).is_err());
        assert!(find_exe(dir.path(), Some("missing.exe")).is_err());
    }

    #[test]
    fn the_first_outcome_stands() {
        let outcome = Outcome {
            result: Mutex::new(None),
            changed: Condvar::new(),
        };
        outcome.set(Err("no lifted function".into()));
        outcome.set(Ok(0));
        assert_eq!(*outcome.result.lock().unwrap(), Some(Err("no lifted function".to_owned())));
    }
}
