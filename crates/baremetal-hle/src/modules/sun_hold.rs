//! The title's sun shadow maps, drawn in one of every few frames (`BAREMETAL_SUN_HOLD`).
//!
//! What the title does (its executable, version 1.0.2.1, image offsets). The sun's shadows are one of its
//! render phases, the object at +0x8012a48 with the methods at +0x63dd9c0. Once a frame:
//!
//! 1. The phase's update (+0x97db10) fits the cascades to the camera and writes what drawing and shading
//!    need into one of two blocks of 0x3360 bytes at +0x84df910, the one the index at +0x8527a90 names. It
//!    sets the phase's byte +0x752, without which the scene is not searched for what the phase draws.
//! 2. The index changes (+0x3999b0). From here on everything reads the other block: the one just written.
//! 3. Each phase says whether it is active (method +0x60). One that is not gets no draw list and none of
//!    its passes (+0xc630b0, +0x804a30); this one always says yes (+0x4870).
//!
//! The lighting pass, which is not the phase's, looks the map up through the block. So in a frame in between, the block gets the cascades the map was drawn
//! with, the byte is cleared again and the phase says no: the scene is not searched for the sun, nothing is
//! drawn, and the map and the matrices it is read with still belong together. The block's part that belongs
//! to the camera of the frame stays as the update wrote it ([`MAP`] lists the rest), and the cascades'
//! places relative to the camera are worked out by the lighting pass itself, from the camera of the moment
//! and the places in the block (+0x53393b0). Shadows therefore stay where they are in the world when the
//! camera moves. What moves itself has its shadow of the last drawn frame.
//!
//! This needs the map to outlive its frame. The title does not promise that: as a Series S it asks for the
//! map's memory for the passes from 0x36 to 0x82 of a frame only (+0xcc392b), and other targets may lie in
//! it outside those. Here each target has a host texture of its own, and one that holds what memory does not
//! is never given up for another placed over it (`give_up_overlapped` in `baremetal-gpu`), so what was drawn
//! into it stays. A host that puts such targets in shared memory must not keep the map.
//!
//! A map is drawn anew before its turn when the camera has moved or turned so far that the cascades would
//! not cover the picture, when the light has turned, and when the title has another map or other cascades.
//! It is drawn whole, with every cascade that is on. So at a car's speed, more than [`MOVED`] a frame, all of
//! them are drawn in every frame and nothing is saved: the hold does not make up for bringing back cascades
//! that were off (`docs/switches/BAREMETAL_SUN_HOLD.md` has what that costs).

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

/// Where the title keeps the phase, and the phase's methods: the one before the first is data that belongs
/// to the table too.
const PHASE: usize = 0x801_2A48;
const METHODS: usize = 0x63D_D9C0;
const METHOD_COUNT: usize = 24;
/// The update and the question whether the phase is active: their place among the methods, their code, and
/// how that starts (compared before anything is changed: another build of the title is left alone).
const UPDATE: usize = 0x58 / 8;
const UPDATE_CODE: usize = 0x97_DB10;
const UPDATE_BYTES: [u8; 21] = [
    0x56, 0x48, 0x83, 0xec, 0x20, 0xf6, 0x05, 0xe4, 0xfe, 0xb5, 0x07, 0x01, 0x74, 0x34, 0xc6, 0x81, 0x52, 0x07, 0x00,
    0x00, 0x01,
];
const ACTIVE: usize = 0x60 / 8;
const ACTIVE_CODE: usize = 0x4870;
const ACTIVE_BYTES: [u8; 3] = [0xb0, 0x01, 0xc3];
/// The fit's way to its block: the index and the place of the title's data, then the size of a block and the
/// first one's place in the data.
const FIT_CODE: usize = 0x97_DBD3;
const FIT_BYTES: [u8; 14] = [0x48, 0x63, 0x05, 0xb6, 0x9e, 0xba, 0x07, 0x4c, 0x8d, 0x3d, 0xdf, 0xed, 0xb5, 0x07];
const SIZE_CODE: usize = 0x97_DBEC;
const SIZE_BYTES: [u8; 15] = [0x4c, 0x69, 0xe0, 0x60, 0x33, 0x00, 0x00, 0x4b, 0x8d, 0xb4, 0x3c, 0x50, 0x2f, 0x00, 0x00];

/// The title's sun shadow data, the blocks in it, and the index of the block being written.
const SUN: usize = 0x84D_C9C0;
const FIRST: usize = 0x2F50;
const BLOCK: usize = 0x3360;
const INDEX: usize = 0x852_7A90;
/// Bit 0: there are sun shadows.
const FLAGS: usize = 0x84D_DA00;
/// The cascades that are drawn, a bit each.
const CASCADES: usize = 0x84D_E7DA;

/// In the phase: whether its part of the scene is to be found, and its viewport of this frame.
const WANTED: usize = 0x752;
const VIEWPORT: usize = 0x7A8;
/// In the phase: 1 while it takes part in frames, what must be 0 for that too, and whether there was a sun when it
/// last did. The step that gives the phases their draw lists (+0xc630b0) goes by the first two and has the third
/// written (+0x7b509b). So a frame that draws no world, a loading screen or a menu over a still picture, leaves all
/// three as they are, while bit 0 of [`FLAGS`] is decided apart from it and may change. A new phase has in the third
/// what the memory held (69 was seen).
const TAKES_PART: usize = 0x753;
const LEFT_OUT: usize = 0x751;
const HAD_SUN: usize = 0x4A05;
/// In a viewport: right, up, back and place of the camera, four floats each, and what half its width and
/// height are at a distance of one.
const AXES: usize = 0xC0;
const TANGENTS: usize = 0x6F0;

/// What of a block belongs to the map, as the update writes it: the light's axes, the cascades' places,
/// sizes, viewports and limits. Not in it: up to 0x90 the camera's matrix, its jitter and the clouds'
/// shadow; +0x2eb8 the time of day; from +0x2f20 the planes the scene is searched with, the number of
/// cascades (+0x31f0) and the camera's near and far; +0x3230 the exposure; and from +0x3260 on flags, the
/// map and the title's notes on its state, which have to be the same or are its own business.
const MAP: [std::ops::Range<usize>; 4] = [0x90..0x2EB8, 0x2EC0..0x2F20, 0x3200..0x3230, 0x3234..0x3260];
/// What must not have changed: the number of cascades, the features asked for with the sun's bit among them
/// (the other bits are written after the update), and the map.
const COUNTS: usize = 0x31F0;
const FEATURES: usize = 0x3260;
const FEATURES_ASKED: u8 = 0x27;
const MAPS: usize = 0x3268;
/// The light's axes, two of four floats, and the cascades' ends.
const LIGHT: usize = 0x2EC0;
const ENDS: usize = 0x3200;

/// How far the camera may be from where the map was drawn for, in metres; the cosines of how far it and
/// the light may have turned (6 and 0.25 degrees); and the part by which its angle of view and the
/// cascades' ends may differ.
const MOVED: f32 = 0.75;
const TURNED: f32 = 0.994_52;
const LIGHT_TURNED: f32 = 0.999_990_5;
const ZOOMED: f32 = 0.05;

/// The most frames from one map to the next.
const LONGEST: u32 = 8;

/// The turn `BAREMETAL_SUN_HOLD` asks for: a map in one of every so many frames. 1 draws them all and
/// leaves the turn to be changed later (`LIVE`).
fn parse(raw: Option<&str>) -> Result<Option<u32>, String> {
    let Some(raw) = raw.map(str::trim).filter(|r| !matches!(*r, "" | "0" | "off")) else {
        return Ok(None);
    };
    raw.parse().ok().filter(|n| (1..=LONGEST).contains(n)).map(Some).ok_or_else(|| {
        format!("BAREMETAL_SUN_HOLD={raw}: expected 1 to {LONGEST}, or 0; the sun's shadows are drawn in every frame")
    })
}

/// The turn as it is now, read at each update: a word a tool can change while the title runs, whose
/// address the start line gives.
#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
static LIVE: AtomicU32 = AtomicU32::new(0);

/// Why a map was drawn, or that it was kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Did {
    Kept,
    /// Its turn, or there is none to keep.
    Turn,
    /// The camera moved, turned or zoomed too far.
    Camera,
    /// The light, the map or the cascades are not the same.
    Sun,
    /// There are no sun shadows in this frame.
    NoSun,
}

/// The camera and the light a map is drawn for.
#[derive(Clone, Copy)]
struct Seen {
    back: [f32; 3],
    up: [f32; 3],
    place: [f32; 3],
    tangents: [f32; 2],
    cascades: u8,
}

/// The last map that was drawn: its block as the update left it.
struct Drawn {
    seen: Seen,
    block: Box<[u8; BLOCK]>,
    /// Frames since then.
    age: u32,
}

fn floats<const N: usize>(bytes: &[u8], at: usize) -> [f32; N] {
    std::array::from_fn(|i| f32::from_le_bytes(bytes[at + i * 4..at + i * 4 + 4].try_into().unwrap()))
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

/// Whether each pair differs by no more than the part `most`; never with a number that is none.
fn alike<const N: usize>(a: [f32; N], b: [f32; N], most: f32) -> bool {
    a.iter().zip(b).all(|(a, b)| (a - b).abs() <= most * a.abs())
}

impl Drawn {
    /// What becomes of the frame whose update wrote `block` for `seen`. Every comparison is so that a
    /// number that is none has the map drawn.
    fn judge(&self, seen: &Seen, block: &[u8; BLOCK], every: u32) -> Did {
        let same = |at: usize, len: usize| self.block[at..at + len] == block[at..at + len];
        let light = |at| dot(floats(&self.block[..], at), floats(&block[..], at)) >= LIGHT_TURNED;
        let steady = self.seen.cascades == seen.cascades
            && same(COUNTS, 8)
            && same(MAPS, 16)
            && (self.block[FEATURES] ^ block[FEATURES]) & FEATURES_ASKED == 0
            && light(LIGHT)
            && light(LIGHT + 16)
            && alike::<4>(floats(&self.block[..], ENDS), floats(&block[..], ENDS), ZOOMED);
        let way: [f32; 3] = std::array::from_fn(|i| seen.place[i] - self.seen.place[i]);
        let still = dot(way, way) <= MOVED * MOVED
            && dot(self.seen.back, seen.back) >= TURNED
            && dot(self.seen.up, seen.up) >= TURNED
            && alike(self.seen.tangents, seen.tangents, ZOOMED);
        match () {
            () if self.age + 1 >= every => Did::Turn,
            () if !steady => Did::Sun,
            () if !still => Did::Camera,
            () => Did::Kept,
        }
    }
}

/// The phase in the title's image at `base`.
struct Sun {
    base: usize,
    drawn: Mutex<Option<Drawn>>,
    /// For each block, whether it is for a frame that keeps the map. As with the blocks, a frame's passes
    /// may still ask while the next frame's update runs.
    keeps: [AtomicBool; 2],
    /// Frames by what became of them, as [`Did`] counts.
    counts: [AtomicU64; 5],
}

impl Sun {
    fn new(base: usize) -> Sun {
        Sun { base, drawn: Mutex::new(None), keeps: Default::default(), counts: Default::default() }
    }

    /// The index of the block being written; `None` if it is neither.
    ///
    /// # Safety
    /// `base` is the mapped image of the known build.
    unsafe fn index(&self) -> Option<usize> {
        // SAFETY: an aligned word of the image. The title changes its lowest byte only.
        let index = unsafe { AtomicU32::from_ptr((self.base + INDEX) as *mut u32) }.load(Ordering::Acquire);
        (index < 2).then_some(index as usize)
    }

    /// # Safety
    /// `base` is the mapped image of the known build, and `phase` its phase, right after its update ran.
    unsafe fn seen(&self, phase: usize) -> Option<Seen> {
        // SAFETY: the update has just stored the viewport it used, and read these places itself.
        let camera: [u8; 0x40] = unsafe {
            let viewport = ((phase + VIEWPORT) as *const usize).read();
            if viewport == 0 {
                return None;
            }
            let mut tangents = [0u8; 8];
            tangents.copy_from_slice(std::slice::from_raw_parts((viewport + TANGENTS) as *const u8, 8));
            let axes: [u8; 0x40] = ((viewport + AXES) as *const [u8; 0x40]).read();
            // The fourth floats are not used: the tangents go where two of them are.
            let mut camera = axes;
            camera[0x0C..0x10].copy_from_slice(&tangents[..4]);
            camera[0x1C..0x20].copy_from_slice(&tangents[4..]);
            camera
        };
        let [x] = floats(&camera, 0x0C);
        let [y] = floats(&camera, 0x1C);
        Some(Seen {
            back: floats(&camera, 0x20),
            up: floats(&camera, 0x10),
            place: floats(&camera, 0x30),
            tangents: [x, y],
            // SAFETY: a byte of the image.
            cascades: unsafe { ((self.base + CASCADES) as *const u8).read() },
        })
    }

    /// The phase's update: the title's own, and after it either the block it wrote is noted as the map's
    /// that is drawn now, or the block gets the cascades of the map there is.
    ///
    /// # Safety
    /// `base` is the mapped image of the known build and `phase` its phase, on the thread that updates it;
    /// `own` is the title's update of it.
    unsafe fn update(&self, phase: usize, every: u32, own: impl FnOnce()) -> Did {
        // SAFETY: the known build.
        let index = unsafe { self.index() };
        if let Some(index) = index {
            self.keeps[index].store(false, Ordering::Release);
        }
        own();
        // SAFETY: a byte of the phase, written by the update's caller and the update.
        let wanted = unsafe { AtomicU8::from_ptr((phase + WANTED) as *mut u8) };
        // SAFETY: a byte of the image.
        let sun = unsafe { ((self.base + FLAGS) as *const u8).read() } & 1 != 0;
        let mut drawn = self.drawn.lock().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: the phase, whose update has just run.
        let seen = unsafe { self.seen(phase) }.filter(|_| sun && every > 1 && wanted.load(Ordering::Relaxed) == 1);
        let (Some(index), Some(seen)) = (index, seen) else {
            *drawn = None;
            return self.count(if sun { Did::Turn } else { Did::NoSun });
        };
        // SAFETY: the block being written, which is the update's until the index changes.
        let block = unsafe { &mut *((self.base + SUN + FIRST + index * BLOCK) as *mut [u8; BLOCK]) };
        let did = drawn.as_ref().map_or(Did::Turn, |drawn| drawn.judge(&seen, block, every));
        match &mut *drawn {
            Some(drawn) if did == Did::Kept => {
                for part in MAP {
                    block[part.clone()].copy_from_slice(&drawn.block[part]);
                }
                drawn.age += 1;
                wanted.store(0, Ordering::Relaxed);
                self.keeps[index].store(true, Ordering::Release);
            }
            Some(drawn) => {
                drawn.block.copy_from_slice(block);
                (drawn.seen, drawn.age) = (seen, 0);
            }
            none => *none = Some(Drawn { seen, block: Box::new(*block), age: 0 }),
        }
        self.count(did)
    }

    /// Whether the phase is active in the frame being drawn, whose block is the one not being written.
    ///
    /// # Safety
    /// `base` is the mapped image of the known build.
    unsafe fn active(&self) -> bool {
        // SAFETY: the caller's promise.
        unsafe { self.index() }.is_none_or(|index| !self.keeps[index ^ 1].load(Ordering::Acquire))
    }

    fn count(&self, did: Did) -> Did {
        self.counts[did as usize].fetch_add(1, Ordering::Relaxed);
        did
    }

    fn line(&self) -> String {
        let [kept, turn, camera, sun, none] = std::array::from_fn(|i| self.counts[i].load(Ordering::Relaxed));
        format!(
            "kept in {kept} frames, drawn in {turn} at their turn, {camera} as the camera moved, {sun} as the sun or its map changed; {none} without sun shadows"
        )
    }
}

/// The shadow map of the title's last frame, by the address of its object (0: the frame drew none), and whether
/// the title cleared it whole in that frame, as it does without a sun (+0xd29a00). It is the map the frame's block
/// names, which only an update with a sun writes. With `take` the phase's note of it is taken back: a frame after
/// this one that draws no world does not pass for one that cleared a map.
///
/// # Safety
/// `base` is the mapped image of the known build and `phase` its phase, on the title's render thread between two
/// frames.
pub(super) unsafe fn last_map(base: usize, phase: usize, take: bool) -> (usize, bool) {
    // SAFETY: bytes of the phase, and aligned words of the image.
    unsafe {
        let byte = |at: usize| ((phase + at) as *const u8).read();
        let index = AtomicU32::from_ptr((base + INDEX) as *mut u32).load(Ordering::Acquire) as usize;
        if byte(TAKES_PART) != 1 || byte(LEFT_OUT) != 0 || index > 1 {
            return (0, false);
        }
        let map = (base + SUN + FIRST + (index ^ 1) * BLOCK + MAPS) as *const usize;
        let cleared = byte(HAD_SUN) == 0;
        if cleared && take {
            // Nobody misses it: a frame that draws has it written before its cascades look at it (+0x111c5ce).
            ((phase + HAD_SUN) as *mut u8).write(1);
        }
        (map.read(), cleared)
    }
}

/// Whether `base` is the image of the build these offsets are of, as far as this module uses it.
///
/// # Safety
/// `base` is a mapped image that reaches past every place named here.
#[cfg(any(test, all(target_vendor = "apple", target_arch = "aarch64")))]
unsafe fn known_code(base: usize) -> bool {
    // SAFETY: the caller's promise; code and constants are only read.
    unsafe {
        let same = |at: usize, bytes: &[u8]| std::slice::from_raw_parts((base + at) as *const u8, bytes.len()) == bytes;
        let method = |at: usize| ((base + METHODS + at * 8) as *const u64).read() as usize;
        same(UPDATE_CODE, &UPDATE_BYTES)
            && same(ACTIVE_CODE, &ACTIVE_BYTES)
            && same(FIT_CODE, &FIT_BYTES)
            && same(SIZE_CODE, &SIZE_BYTES)
            && method(UPDATE) == base + UPDATE_CODE
            && method(ACTIVE) == base + ACTIVE_CODE
    }
}

/// The phase's methods with ours in two places. Never freed: the title may be on its way through it.
///
/// # Safety
/// `base` is the mapped image of the known build.
#[cfg(any(test, all(target_vendor = "apple", target_arch = "aarch64")))]
unsafe fn methods(base: usize, update: u64, active: u64) -> u64 {
    let table = Box::leak(Box::new([0u64; 1 + METHOD_COUNT]));
    // SAFETY: the known build's table, which has that many.
    unsafe { std::ptr::copy_nonoverlapping((base + METHODS - 8) as *const u64, table.as_mut_ptr(), table.len()) };
    table[1 + UPDATE] = update;
    table[1 + ACTIVE] = active;
    &raw const table[1] as u64
}

/// Has the phase use `methods` if there is one with the title's own. The title makes it when its renderer
/// starts, and may make it again.
///
/// # Safety
/// `base` is the mapped image of the known build, and `methods` the address [`methods`] gave.
#[cfg(any(test, all(target_vendor = "apple", target_arch = "aarch64")))]
unsafe fn route(base: usize, methods: u64) -> bool {
    // SAFETY: an aligned word of the image; while it names a phase, that is an object whose first word is
    // its methods, read whole by the title.
    unsafe {
        let phase = AtomicU64::from_ptr((base + PHASE) as *mut u64).load(Ordering::Acquire);
        phase != 0
            && AtomicU64::from_ptr(phase as *mut u64)
                .compare_exchange((base + METHODS) as u64, methods, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
    }
}

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
mod host {
    use super::*;
    use baremetal_rt::reg::{RAX, RCX};
    use baremetal_rt::{Binding, Cpu, import_thunk};
    use std::sync::OnceLock;
    use std::time::Duration;

    static TITLE: OnceLock<Sun> = OnceLock::new();

    /// How often the phase is looked for, and after how many of those looks the frames are counted in the log.
    const LOOK: Duration = Duration::from_secs(2);
    const LOOKS: u32 = 30;

    unsafe extern "C" fn update(cpu: *mut Cpu) {
        let Some(sun) = TITLE.get() else { return };
        // SAFETY: the Cpu of the call, handed to us by the runtime.
        let phase = unsafe { (*cpu).r[RCX] };
        let own = || {
            baremetal_rt::call_guest((sun.base + UPDATE_CODE) as u64, &[phase], 0);
        };
        // SAFETY: the title calls this in place of its own update of the phase in `rcx`.
        unsafe { sun.update(phase as usize, LIVE.load(Ordering::Relaxed), own) };
    }

    unsafe extern "C" fn active(cpu: *mut Cpu) {
        // SAFETY: made for the title's image before the title could call this.
        let active = TITLE.get().is_none_or(|sun| unsafe { sun.active() });
        // SAFETY: the Cpu of the call, handed to us by the runtime.
        let rax = unsafe { &mut (*cpu).r[RAX] };
        *rax = (*rax & !0xff) | u64::from(active);
    }

    /// Has the sun's shadow maps kept if `BAREMETAL_SUN_HOLD` asks for it. Call it once, when the title's
    /// image is mapped.
    pub(crate) fn start() {
        let raw = baremetal_core::switches::SUN_HOLD.var().ok();
        let every = match parse(raw.as_deref()) {
            Ok(None) => return,
            Ok(Some(every)) => every,
            Err(why) => return tracing::warn!("{why}"),
        };
        // SAFETY: the main image, mapped with its headers and never unmapped; the headers are compared
        // first, and they give its size.
        let known = |&base: &usize| unsafe { crate::modules::title_values::known_build(base) && known_code(base) };
        let Some(base) = crate::modules::stream_budget::image().flatten().filter(known) else {
            tracing::warn!("sun shadows: drawn in every frame, the title is not the build whose code is known");
            return;
        };
        let thunks = import_thunk("the sun shadow phase's update (sun hold)", Binding::Raw(update))
            .and_then(|update| Ok((update, import_thunk("the sun shadow phase +0x60 (sun hold)", Binding::Raw(active))?)));
        let (update, active) = match thunks {
            Ok(thunks) => thunks,
            Err(e) => {
                tracing::warn!("sun shadows: drawn in every frame, no thunk for the title to call: {e:#}");
                return;
            }
        };
        LIVE.store(every, Ordering::Relaxed);
        let sun = TITLE.get_or_init(|| Sun::new(base));
        // SAFETY: the known build.
        let methods = unsafe { methods(base, update, active) };
        let spawned = std::thread::Builder::new().name("sun hold".into()).spawn(move || {
            crate::thread_class::bookkeeping();
            for look in 1u32.. {
                // SAFETY: the known build and the table made for it.
                if unsafe { route(base, methods) } {
                    tracing::info!("sun shadows: the title's phase is found");
                }
                if look % LOOKS == 0 {
                    tracing::info!("sun shadows: {}", sun.line());
                }
                std::thread::sleep(LOOK);
            }
        });
        if let Err(e) = spawned {
            tracing::warn!("sun shadows: drawn in every frame, no thread to look for the phase: {e}");
            return;
        }
        tracing::info!(
            live = format_args!("{:#x}", LIVE.as_ptr() as usize),
            "sun shadows: a map is drawn in one of {every} frames while the camera is nearly still, and in every frame, with all the cascades that are on, when it moves more than {MOVED} m a frame (BAREMETAL_SUN_HOLD; live: that number, read at each frame)"
        );
    }
}

#[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
pub(crate) use host::start;

#[cfg(test)]
mod tests;
