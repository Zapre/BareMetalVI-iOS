//! Where the mixer's frames go: an audio output behind a trait, with
//! CoreAudio (an AudioToolbox `AudioQueue`, called through a small FFI of
//! our own: no crate is added) and a silent one that keeps time when there is
//! no device.
//!
//! All [`CoreAudio`] streams of the same `(rate, channels)` (XAudio2, WASAPI
//! and Spatial Audio all open 48 kHz stereo float) share one hardware
//! `AudioQueue` and mix in userspace (`#336`). Re-activating a spatial or
//! WASAPI stream under world-load memory pressure attaches to the running
//! queue without calling `AudioQueueNewOutput` / `AudioQueueStart` again, so a
//! transient `'what'` (`2003329396`) from `coreaudiod` cannot strand the new
//! stream on [`Silent`] while the earlier queue keeps running.
//!
//! An [`Output`] asks for frames: the render function is called on the
//! device's thread with a buffer of interleaved 32-bit floats to fill, and
//! stops being called when the output is dropped.
//!
//! After the app was held up the queue is given the time it missed as silence (`BAREMETAL_SOUND_HALTS`,
//! [`crate::modules::sound_halts`]); `render` is not called for it.
//!
//! On the phone a thread looks after each queue (`BAREMETAL_SOUND_CALLS`, [`crate::modules::sound_calls`]): while iOS
//! has taken the device away `render` is called by the clock and its sound thrown away, and the streams stay on the
//! [`MixerQueue`] while its [`Device`] is made anew.

use std::cell::{Cell, UnsafeCell};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, Weak};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use crate::modules::sound_calls::{self, Desk, Keeper, PASS, Told};
use crate::modules::sound_halts::{self, Fill, Halts};

/// Fills a buffer of interleaved float frames or handles an output failure.
pub type Render = Box<dyn FnMut(io::Result<&mut [f32]>) + Send>;

/// An open output: it plays until it is dropped.
pub trait Output: Send {
    #[cfg(test)]
    fn uses_silent_clock(&self) -> bool {
        false
    }
}

/// Opens an output of `channels` at `rate` that pulls frames from `render`.
pub type Opener = fn(rate: u32, channels: u32, render: Render) -> io::Result<Box<dyn Output>>;

static WINDOW_MUTE: AtomicBool = AtomicBool::new(false);

/// Set the windowed game's output mute before the title starts, or change it during playback.
/// Keep the hardware queue open so the menu can restore audio without reopening streams.
pub fn set_windowed_mute(muted: bool) {
    WINDOW_MUTE.store(muted, Ordering::Relaxed);
}

/// The app rests (`true`: it left the front, a phone call came, its menu is up): every queue pauses and no
/// callback asks the title for sound. `false`: they go on. How many queues did not start: after a call the
/// system gives the sound back a moment late, and the caller asks again. Any thread, any number of times.
pub fn set_resting(on: bool) -> usize {
    DEFAULT_HUB.rest(on)
}

/// CoreAudio, or the silent clock if it cannot open or `BAREMETAL_MUTE` is on.
pub fn open_default(rate: u32, channels: u32, render: Render) -> io::Result<Box<dyn Output>> {
    open_with_coreaudio(rate, channels, render, CoreAudio::open)
}

fn open_with_coreaudio(
    rate: u32,
    channels: u32,
    render: Render,
    open: impl FnOnce(u32, u32, Render) -> Result<CoreAudio, (io::Error, Render)>,
) -> io::Result<Box<dyn Output>> {
    if baremetal_core::switches::MUTE.on() {
        return Ok(Box::new(Silent::open(rate, channels, render)));
    }
    match open(rate, channels, render) {
        Ok(output) => Ok(Box::new(output)),
        Err((e, render)) => {
            tracing::warn!(error = %e, "no audio device: sound is mixed and dropped");
            Ok(Box::new(Silent::open(rate, channels, render)))
        }
    }
}

fn quantum_frames(rate: u32) -> u32 {
    (rate / 100).max(1) // 10 ms
}

// AudioToolbox's AudioQueue.

type OSStatus = i32;
type AudioQueueRef = *mut c_void;

#[repr(C)]
struct AudioStreamBasicDescription {
    sample_rate: f64,
    format_id: u32,
    format_flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels_per_frame: u32,
    bits_per_channel: u32,
    reserved: u32,
}

#[repr(C)]
struct AudioQueueBuffer {
    capacity: u32,
    data: *mut c_void,
    byte_size: u32,
    user_data: *mut c_void,
    packet_description_capacity: u32,
    packet_descriptions: *mut c_void,
    packet_description_count: u32,
}

type OutputCallback = extern "C" fn(*mut c_void, AudioQueueRef, *mut AudioQueueBuffer);

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioQueueNewOutput(
        format: *const AudioStreamBasicDescription,
        callback: OutputCallback,
        user: *mut c_void,
        run_loop: *mut c_void,
        run_loop_mode: *const c_void,
        flags: u32,
        queue: *mut AudioQueueRef,
    ) -> OSStatus;
    fn AudioQueueAllocateBuffer(
        queue: AudioQueueRef,
        bytes: u32,
        buffer: *mut *mut AudioQueueBuffer,
    ) -> OSStatus;
    fn AudioQueueEnqueueBuffer(
        queue: AudioQueueRef,
        buffer: *mut AudioQueueBuffer,
        packets: u32,
        descriptions: *const c_void,
    ) -> OSStatus;
    fn AudioQueueStart(queue: AudioQueueRef, start_time: *const c_void) -> OSStatus;
    fn AudioQueuePause(queue: AudioQueueRef) -> OSStatus;
    fn AudioQueueStop(queue: AudioQueueRef, immediate: u8) -> OSStatus;
    fn AudioQueueDispose(queue: AudioQueueRef, immediate: u8) -> OSStatus;
}

/// `'lpcm'`, linear PCM; float, packed.
const FORMAT_LINEAR_PCM: u32 = 0x6C70_636D;
const FLAGS_FLOAT_PACKED: u32 = 1 | 8;

/// `BAREMETAL_AUDIO_DEVICE_BUFFERS` read: how many 10 ms buffers the queue keeps enqueued, 2 to 16.
/// Unset: 6 on iOS, else 3. The queue's callback runs on a thread of AudioToolbox's at no
/// real-time priority; on a phone a frame that holds every core for seconds made it late by
/// more than three buffers, and each buffer it could not refill in time played as a gap. Each
/// buffer more is 10 ms more delay.
fn device_buffers(raw: Option<&str>, ios: bool) -> usize {
    raw.and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(if ios { 6 } else { 3 })
        .clamp(2, 16)
}

fn buffers() -> usize {
    static N: LazyLock<usize> = LazyLock::new(|| {
        device_buffers(
            baremetal_core::switches::AUDIO_DEVICE_BUFFERS.var().ok().as_deref(),
            cfg!(target_os = "ios"),
        )
    });
    *N
}
/// How many times `AudioQueueStart` is tried, and how long between tries.
const RETRIES: usize = 3;
const START_RETRY_MS: u64 = 250;

/// AudioQueue entry points, injectable in tests so retry and failure paths run deterministically.
#[derive(Clone, Copy)]
struct QueueApi {
    new_output: unsafe extern "C" fn(
        *const AudioStreamBasicDescription,
        OutputCallback,
        *mut c_void,
        *mut c_void,
        *const c_void,
        u32,
        *mut AudioQueueRef,
    ) -> OSStatus,
    allocate_buffer:
        unsafe extern "C" fn(AudioQueueRef, u32, *mut *mut AudioQueueBuffer) -> OSStatus,
    enqueue_buffer:
        unsafe extern "C" fn(AudioQueueRef, *mut AudioQueueBuffer, u32, *const c_void) -> OSStatus,
    start: unsafe extern "C" fn(AudioQueueRef, *const c_void) -> OSStatus,
    pause: unsafe extern "C" fn(AudioQueueRef) -> OSStatus,
    stop: unsafe extern "C" fn(AudioQueueRef, u8) -> OSStatus,
    dispose: unsafe extern "C" fn(AudioQueueRef, u8) -> OSStatus,
    retry_delay: Duration,
}

const REAL_API: QueueApi = QueueApi {
    new_output: AudioQueueNewOutput,
    allocate_buffer: AudioQueueAllocateBuffer,
    enqueue_buffer: AudioQueueEnqueueBuffer,
    start: AudioQueueStart,
    pause: AudioQueuePause,
    stop: AudioQueueStop,
    dispose: AudioQueueDispose,
    retry_delay: Duration::from_millis(START_RETRY_MS),
};

struct SlotState {
    render: Option<Render>,
    closed: bool,
    in_call: Option<ThreadId>,
}

struct Slot {
    id: u64,
    state: Mutex<SlotState>,
    done: Condvar,
}

#[derive(Default)]
struct MixerSlots {
    next_id: u64,
    active: Vec<Arc<Slot>>,
}

struct MixerState {
    slots: Mutex<MixerSlots>,
    failed: AtomicBool,
    /// For the keeper, if there is one: the device's callbacks, how long a silence of ours is with it (milliseconds),
    /// and that it took no more buffers.
    kept: bool,
    calls: AtomicU64,
    silence_ms: AtomicU64,
    refused: AtomicBool,
    /// The device was paused by the app and goes on: its next callback is no end of a halt.
    rested: AtomicBool,
}

/// Owned 1-to-1 by one `AudioQueueRef`: mutated only by its serial `refill` callback, then freed
/// after synchronous `AudioQueueDispose`.
struct QueueCtx {
    state: Arc<MixerState>,
    scratch: UnsafeCell<Vec<f32>>,
    snapshot: UnsafeCell<Vec<Arc<Slot>>>,
    /// What the device missed while the app was held up, and the buffer that carries it as silence.
    halts: UnsafeCell<Halts>,
    silence: Cell<*mut AudioQueueBuffer>,
    bytes: u32,
    frame_bytes: u32,
    rate: u32,
    started: AtomicBool,
    closing: AtomicBool,
    enqueue:
        unsafe extern "C" fn(AudioQueueRef, *mut AudioQueueBuffer, u32, *const c_void) -> OSStatus,
}

/// A started `AudioQueue`.
struct Device {
    queue: AudioQueueRef,
    ctx: *mut QueueCtx,
    api: QueueApi,
}

/// The streams of one format, and the device they play on: none while it could not be opened (with a keeper only).
struct MixerQueue {
    device: Mutex<Option<Device>>,
    state: Arc<MixerState>,
    api: QueueApi,
    rate: u32,
    channels: u32,
    desk: Arc<Desk>,
}

// SAFETY: `AudioQueueRef` is thread-safe and `ctx` is touched only by the serial callback and
// by `Drop` after `AudioQueueDispose(..., 1)` has stopped all callbacks.
unsafe impl Send for Device {}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: our queue and context; after synchronous dispose no callback runs.
        unsafe {
            (*self.ctx).closing.store(true, Ordering::Release);
            (self.api.stop)(self.queue, 1);
            (self.api.dispose)(self.queue, 1);
            drop(Box::from_raw(self.ctx));
        }
    }
}

struct Hub {
    api: QueueApi,
    /// Whether each queue gets a keeper.
    kept: bool,
    queues: Mutex<BTreeMap<(u32, u32), Arc<MixerQueue>>>,
    /// The app rests ([`set_resting`]): changed only with `queues` locked.
    resting: AtomicBool,
}

static DEFAULT_HUB: LazyLock<Hub> = LazyLock::new(|| {
    // On the Mac nothing takes the device away.
    Hub::new(REAL_API, cfg!(target_os = "ios") && baremetal_core::switches::SOUND_CALLS.on())
});

fn lock_unpoisoned<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Gives the device the long silence, `length` of it.
///
/// # Safety
/// In the queue's callback, and the silence is not with the device.
unsafe fn send_silence(ctx: &QueueCtx, queue: AudioQueueRef, halts: &mut Halts, length: Duration) {
    // SAFETY: the queue's own buffer, all zeros since it was made, and not with the device.
    let status = unsafe {
        let frames = (length.as_micros() * u128::from(ctx.rate)).div_ceil(1_000_000) as u32;
        let buffer = ctx.silence.get();
        (*buffer).byte_size = (frames * ctx.frame_bytes).min((*buffer).capacity);
        (ctx.enqueue)(queue, buffer, 0, std::ptr::null())
    };
    if status != 0 {
        halts.refused();
    }
    let ms = if status == 0 { length.as_millis() as u64 } else { 0 };
    ctx.state.silence_ms.store(ms, Ordering::Relaxed);
}

/// The first frames of a buffer rise from silence.
fn rise(samples: &mut [f32], channels: usize) {
    const FRAMES: usize = 64;
    for (i, frame) in samples.chunks_exact_mut(channels.max(1)).take(FRAMES).enumerate() {
        let gain = (i + 1) as f32 / (FRAMES + 1) as f32;
        frame.iter_mut().for_each(|s| *s *= gain);
    }
}

/// Adds what the streams of `snap` have to `samples`. Called by the device, and by the clock while there is none: a
/// stream that the other one is asking just now is left out.
fn mix(snap: &[Arc<Slot>], scratch: &mut [f32], samples: &mut [f32]) {
    let tid = std::thread::current().id();
    let scratch = &mut scratch[..samples.len()];
    for slot in snap {
        let mut render = {
            let mut st = lock_unpoisoned(&slot.state);
            if st.closed {
                continue;
            }
            let Some(r) = st.render.take() else {
                continue;
            };
            st.in_call = Some(tid);
            r
        };
        scratch.fill(0.0);
        render(Ok(&mut *scratch));
        for (dst, &src) in samples.iter_mut().zip(scratch.iter()) {
            *dst += src;
        }
        let drop_after = {
            let mut st = lock_unpoisoned(&slot.state);
            st.in_call = None;
            let discard = if st.closed {
                Some(render)
            } else {
                st.render = Some(render);
                None
            };
            slot.done.notify_all();
            discard
        };
        drop(drop_after);
    }
}

extern "C" fn refill(user: *mut c_void, queue: AudioQueueRef, buffer: *mut AudioQueueBuffer) {
    // SAFETY: `user` is our `QueueCtx`, alive until the queue is disposed;
    // `buffer` is one of ours, and AudioToolbox serialises callbacks per queue.
    unsafe {
        let ctx = &*user.cast::<QueueCtx>();
        if ctx.closing.load(Ordering::Acquire) {
            return;
        }
        let started = ctx.started.load(Ordering::Acquire);
        if started {
            ctx.state.calls.fetch_add(1, Ordering::Relaxed);
        }
        let halts = &mut *ctx.halts.get();
        if started && ctx.state.rested.swap(false, Ordering::AcqRel) {
            halts.paused();
        }
        if std::ptr::eq(buffer, ctx.silence.get()) {
            ctx.state.silence_ms.store(0, Ordering::Relaxed);
            let back = halts.silence_back(Instant::now());
            tracing::info!(
                silence_ms = back.length.as_millis() as u64,
                back_after_ms = back.after.as_millis() as u64,
                next_ms = back.again.map_or(0, |d| d.as_millis() as u64),
                "sound: the silence for a halt came back from the device"
            );
            if let Some(length) = back.again {
                send_silence(ctx, queue, halts, length);
            }
            return;
        }
        let mut fill = Fill::Sound;
        if started {
            let (silence, now_with, held) = halts.back(Instant::now());
            fill = now_with;
            if let Some(length) = silence {
                send_silence(ctx, queue, halts, length);
            }
            if let Some(held) = held {
                tracing::info!(
                    held_ms = held.as_millis() as u64,
                    silence_ms = silence.map_or(0, |d| d.as_millis() as u64),
                    "sound: the device had nothing while the app was held up; the time it missed goes out as silence (BAREMETAL_SOUND_HALTS)"
                );
            }
        }
        let buffer = &mut *buffer;
        let sample_count = ctx.bytes as usize / size_of::<f32>();
        let samples = std::slice::from_raw_parts_mut(buffer.data.cast::<f32>(), sample_count);
        samples.fill(0.0);

        let snap = &mut *ctx.snapshot.get();
        snap.clear();
        if started && fill != Fill::Silence {
            let slots = lock_unpoisoned(&ctx.state.slots);
            snap.extend(slots.active.iter().cloned());
        }

        let tid = std::thread::current().id();
        mix(snap, &mut *ctx.scratch.get(), samples);

        if fill == Fill::Rising {
            rise(samples, (ctx.frame_bytes / 4) as usize);
        }
        if WINDOW_MUTE.load(Ordering::Relaxed) {
            samples.fill(0.0);
        }
        buffer.byte_size = ctx.bytes;
        let status = (ctx.enqueue)(queue, buffer, 0, std::ptr::null());
        // shortcut: runtime output failure is detected on enqueue, monitor queue state if a device can stop without another refill.
        if status != 0 && started && ctx.state.kept {
            // The streams stay, and the keeper opens the device again.
            if !ctx.closing.swap(true, Ordering::AcqRel) {
                ctx.state.refused.store(true, Ordering::Release);
            }
        } else if status != 0 && started && !ctx.closing.swap(true, Ordering::AcqRel) {
            ctx.state.failed.store(true, Ordering::Release);
            for slot in snap.iter() {
                let mut render = {
                    let mut st = lock_unpoisoned(&slot.state);
                    if st.closed {
                        continue;
                    }
                    let Some(r) = st.render.take() else {
                        continue;
                    };
                    st.in_call = Some(tid);
                    r
                };
                render(Err(io::Error::other(format!(
                    "AudioQueueEnqueueBuffer failed with OSStatus {status}"
                ))));
                let drop_after = {
                    let mut st = lock_unpoisoned(&slot.state);
                    st.in_call = None;
                    let discard = if st.closed {
                        Some(render)
                    } else {
                        st.render = Some(render);
                        None
                    };
                    slot.done.notify_all();
                    discard
                };
                drop(drop_after);
            }
        }
        snap.clear();
    }
}

impl Device {
    fn rest(&self, on: bool) -> OSStatus {
        // SAFETY: our queue, disposed only when this is dropped. Pausing a paused queue and starting a running one do
        // nothing.
        unsafe {
            if on {
                (self.api.pause)(self.queue)
            } else {
                (self.api.start)(self.queue, std::ptr::null())
            }
        }
    }

    fn open_once(
        api: QueueApi,
        format: &AudioStreamBasicDescription,
        bytes: u32,
        state: Arc<MixerState>,
        rising: bool,
        resting: bool,
    ) -> Result<Device, (&'static str, OSStatus)> {
        let sample_count = bytes as usize / size_of::<f32>();
        let each = Duration::from_micros(u64::from(bytes / format.bytes_per_frame) * 1_000_000 / format.sample_rate as u64);
        let ctx = Box::into_raw(Box::new(QueueCtx {
            state: state.clone(),
            scratch: UnsafeCell::new(vec![0.0; sample_count]),
            snapshot: UnsafeCell::new(Vec::with_capacity(8)),
            halts: UnsafeCell::new(Halts::new(false, buffers(), each)),
            silence: Cell::new(std::ptr::null_mut()),
            bytes,
            frame_bytes: format.bytes_per_frame,
            rate: format.sample_rate as u32,
            started: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            enqueue: api.enqueue_buffer,
        }));
        let mut queue: AudioQueueRef = std::ptr::null_mut();
        // SAFETY: a valid format, our callback and its 1-to-1 `QueueCtx`.
        let status = unsafe {
            (api.new_output)(
                format,
                refill,
                ctx.cast(),
                std::ptr::null_mut(),
                std::ptr::null(),
                0,
                &mut queue,
            )
        };
        let cleanup = |queue: AudioQueueRef| {
            // SAFETY: `ctx` belongs to this attempt alone; dispose stops callbacks before free.
            unsafe {
                (*ctx).closing.store(true, Ordering::Release);
                if !queue.is_null() {
                    (api.dispose)(queue, 1);
                }
                drop(Box::from_raw(ctx));
            }
        };
        if status != 0 {
            cleanup(std::ptr::null_mut());
            return Err(("AudioQueueNewOutput", status));
        }
        // The long silence for after a halt; without it there is nothing to repair with.
        if baremetal_core::switches::SOUND_HALTS.on() {
            let bytes = format.sample_rate as u32 * sound_halts::MOST.as_secs() as u32 * format.bytes_per_frame;
            let mut buffer: *mut AudioQueueBuffer = std::ptr::null_mut();
            // SAFETY: the queue just made; no callback runs before it is started.
            unsafe {
                if (api.allocate_buffer)(queue, bytes, &mut buffer) == 0 && !buffer.is_null() {
                    (*buffer).data.cast::<u8>().write_bytes(0, bytes as usize);
                    (*ctx).silence.set(buffer);
                    *(*ctx).halts.get() = Halts::new(true, buffers(), each);
                }
            }
        }
        if rising {
            // SAFETY: as above.
            unsafe { (*(*ctx).halts.get()).rise() };
        }
        for _ in 0..buffers() {
            let mut buffer: *mut AudioQueueBuffer = std::ptr::null_mut();
            // SAFETY: the queue just made.
            let status = unsafe { (api.allocate_buffer)(queue, bytes, &mut buffer) };
            if status != 0 {
                cleanup(queue);
                return Err(("AudioQueueAllocateBuffer", status));
            }
            // Prime with silence. Title callbacks begin once `started` is set.
            let status = unsafe {
                (*buffer).data.cast::<u8>().write_bytes(0, bytes as usize);
                (*buffer).byte_size = bytes;
                (api.enqueue_buffer)(queue, buffer, 0, std::ptr::null())
            };
            if status != 0 {
                cleanup(queue);
                return Err(("AudioQueueEnqueueBuffer", status));
            }
        }
        // Opened while the app rests: it starts with the others. The system refuses a start during a phone
        // call, and the stream would be left on the silent clock for good.
        if !resting {
            // SAFETY: the queue just primed.
            let status = unsafe { (api.start)(queue, std::ptr::null()) };
            if status != 0 {
                cleanup(queue);
                return Err(("AudioQueueStart", status));
            }
        }
        // SAFETY: `ctx` stays alive until `Device::drop` disposes `queue`.
        unsafe { (*ctx).started.store(true, Ordering::Release) };
        Ok(Device { queue, ctx, api })
    }

    /// `rising`: in place of one that is gone, so that the sound comes back softly.
    fn open(api: QueueApi, rate: u32, channels: u32, state: &Arc<MixerState>, rising: bool, resting: bool) -> io::Result<Device> {
        if rate == 0 || channels == 0 {
            return Err(io::Error::other(format!(
                "invalid CoreAudio stream format: {rate} Hz, {channels} channels"
            )));
        }
        let bytes = quantum_frames(rate) * channels * 4;
        let format = AudioStreamBasicDescription {
            sample_rate: f64::from(rate),
            format_id: FORMAT_LINEAR_PCM,
            format_flags: FLAGS_FLOAT_PACKED,
            bytes_per_packet: channels * 4,
            frames_per_packet: 1,
            bytes_per_frame: channels * 4,
            channels_per_frame: channels,
            bits_per_channel: 32,
            reserved: 0,
        };
        // `AudioQueueStart` can fail transiently with OSStatus 'what' (0x77686174, #140 / #336)
        // when the output HAL is reconfiguring. Dispose the failed queue handle and open a fresh
        // one on each retry instead of calling `AudioQueueStart` again on the broken handle.
        let mut last = ("AudioQueueStart", 0);
        for attempt in 0..RETRIES {
            match Self::open_once(api, &format, bytes, state.clone(), rising, resting) {
                Ok(d) => return Ok(d),
                Err((what, status)) => {
                    last = (what, status);
                    if what != "AudioQueueStart" || attempt + 1 == RETRIES {
                        break;
                    }
                    tracing::warn!(
                        attempt,
                        status,
                        "AudioQueueStart failed; disposing queue and retrying"
                    );
                    if !api.retry_delay.is_zero() {
                        std::thread::sleep(api.retry_delay);
                    }
                }
            }
        }
        Err(io::Error::other(format!(
            "{} failed with OSStatus {}",
            last.0, last.1
        )))
    }
}

impl MixerQueue {
    fn open(api: QueueApi, rate: u32, channels: u32, kept: bool, resting: bool) -> io::Result<Arc<MixerQueue>> {
        let state = Arc::new(MixerState {
            slots: Mutex::new(MixerSlots::default()),
            failed: AtomicBool::new(false),
            kept,
            calls: AtomicU64::new(0),
            silence_ms: AtomicU64::new(0),
            refused: AtomicBool::new(false),
            rested: AtomicBool::new(false),
        });
        let device = match Device::open(api, rate, channels, &state, false, resting) {
            Ok(device) => Some(device),
            Err(e) if kept && rate != 0 && channels != 0 => {
                tracing::warn!(error = %e, "no audio device yet: sound is mixed and dropped until there is one (BAREMETAL_SOUND_CALLS)");
                None
            }
            Err(e) => return Err(e),
        };
        let there = device.is_some();
        let queue = Arc::new(MixerQueue {
            device: Mutex::new(device),
            state,
            api,
            rate,
            channels,
            desk: if kept { Desk::listed() } else { Desk::new() },
        });
        if kept {
            let mine = Arc::downgrade(&queue);
            std::thread::Builder::new()
                .name("sound device".into())
                .spawn(move || keep(&mine, there))?;
        }
        Ok(queue)
    }

    /// Puts a new device in the place of the one that is gone, which is returned.
    fn open_again(&self, asked: bool) -> io::Result<Option<Device>> {
        if !sound_calls::session(asked) {
            return Err(io::Error::other("the audio session is not active"));
        }
        let resting = sound_calls::rests();
        let device = Device::open(self.api, self.rate, self.channels, &self.state, true, resting)?;
        self.state.silence_ms.store(0, Ordering::Relaxed);
        let mut mine = lock_unpoisoned(&self.device);
        let old = mine.replace(device);
        // Whoever pauses or starts the devices says so before it locks this one.
        let rests = sound_calls::rests();
        if let (true, Some(new)) = (rests != resting, &*mine) {
            // Should it not start, the keeper sees that it does not call.
            let _ = new.rest(rests);
        }
        drop(mine);
        if let Some(old) = &old {
            // SAFETY: freed by the drop below. Should iOS start it once more, it asks for nothing.
            unsafe { (*old.ctx).closing.store(true, Ordering::Release) };
        }
        self.state.refused.store(false, Ordering::Release);
        Ok(old)
    }

    /// Pauses the device, or starts it again. A device that is not there is the keeper's to open.
    fn rest(&self, on: bool) -> OSStatus {
        lock_unpoisoned(&self.device).as_ref().map_or(0, |device| {
            if !on {
                self.state.rested.store(true, Ordering::Release);
            }
            device.rest(on)
        })
    }

    fn attach(self: &Arc<Self>, render: Render) -> CoreAudio {
        let mut slots = lock_unpoisoned(&self.state.slots);
        let id = slots.next_id;
        slots.next_id += 1;
        let slot = Arc::new(Slot {
            id,
            state: Mutex::new(SlotState {
                render: Some(render),
                closed: false,
                in_call: None,
            }),
            done: Condvar::new(),
        });
        slots.active.push(slot.clone());
        drop(slots);
        CoreAudio {
            queue: self.clone(),
            slot,
        }
    }
}

/// The keeper's thread, for as long as the queue is there: looks at the device four times a second, asks for the
/// title's sound while there is none, and has it opened again. That runs on a thread of its own, as iOS may take its
/// time over it and the title's clock must not wait.
fn keep(queue: &Weak<MixerQueue>, there: bool) {
    let Some((desk, state, rate, channels)) =
        queue.upgrade().map(|q| (q.desk.clone(), q.state.clone(), q.rate, q.channels))
    else {
        return;
    };
    let mut keeper = Keeper::new(Instant::now(), there, sound_calls::aside());
    if sound_calls::rests() {
        keeper.told(Instant::now(), Told::Rests);
    }
    let samples = (quantum_frames(rate) * channels) as usize;
    let (mut out, mut scratch) = (vec![0.0f32; samples], vec![0.0f32; samples]);
    let mut snap: Vec<Arc<Slot>> = Vec::with_capacity(8);
    let done: Arc<Mutex<Option<io::Result<()>>>> = Arc::default();
    let (mut next, mut was, mut thrown) = (Instant::now(), None, Duration::ZERO);
    loop {
        for what in desk.wait(next) {
            tracing::info!(?what, "sound: iOS told the app");
            keeper.told(Instant::now(), what);
        }
        if queue.strong_count() == 0 {
            return;
        }
        let now = Instant::now();
        if let Some(result) = lock_unpoisoned(&done).take() {
            keeper.opened(now, result.is_ok());
            match result {
                Ok(()) => tracing::info!("sound: the device was opened again"),
                Err(e) => tracing::info!(error = %e, "sound: the device does not open yet"),
            }
        }
        if state.refused.swap(false, Ordering::AcqRel) {
            keeper.refused();
        }
        let silence = Duration::from_millis(state.silence_ms.load(Ordering::Relaxed));
        let plan = keeper.look(now, state.calls.load(Ordering::Relaxed), silence);
        match (was, keeper.gone()) {
            (None, Some(_)) => {
                thrown = Duration::ZERO;
                tracing::warn!("sound: the device does not call any more; the title's sound goes on and is thrown away (BAREMETAL_SOUND_CALLS)");
            }
            (Some(since), None) => tracing::info!(
                gone_ms = now.saturating_duration_since(since).as_millis() as u64,
                thrown_ms = thrown.as_millis() as u64,
                "sound: the device is back"
            ),
            _ => {}
        }
        was = keeper.gone();
        if plan.stand_in {
            // A pass at a time, by the clock; none is made up for time in which the app was frozen.
            if now >= next {
                snap.extend(lock_unpoisoned(&state.slots).active.iter().cloned());
                out.fill(0.0);
                mix(&snap, &mut scratch, &mut out);
                snap.clear();
                thrown += PASS;
                next = if now.saturating_duration_since(next) > PASS * 20 { now + PASS } else { next + PASS };
            }
        } else {
            next = now + plan.wait;
        }
        if let Some(asked) = plan.open {
            tracing::info!(asked, "sound: the device is being opened again");
            let (queue, into) = (queue.clone(), done.clone());
            let opener = std::thread::Builder::new().name("sound device opens".into()).spawn(move || {
                let (result, old) = match queue.upgrade().map(|q| q.open_again(asked)) {
                    Some(Ok(old)) => (Ok(()), old),
                    Some(Err(e)) => (Err(e), None),
                    None => (Ok(()), None),
                };
                *lock_unpoisoned(&into) = Some(result);
                // Last: a queue of media services that ended may be slow to go.
                drop(old);
            });
            if let Err(e) = opener {
                *lock_unpoisoned(&done) = Some(Err(e));
            }
        }
    }
}

impl Hub {
    const fn new(api: QueueApi, kept: bool) -> Self {
        Self {
            api,
            kept,
            queues: Mutex::new(BTreeMap::new()),
            resting: AtomicBool::new(false),
        }
    }

    /// Pauses every queue, or starts it again; how many did not start.
    fn rest(&self, on: bool) -> usize {
        if self.kept {
            sound_calls::told(if on { Told::Rests } else { Told::GoesOn });
        }
        let queues = lock_unpoisoned(&self.queues);
        self.resting.store(on, Ordering::Release);
        let mut refused = 0;
        for (key, q) in queues.iter().filter(|(_, q)| !q.state.failed.load(Ordering::Acquire)) {
            let status = q.rest(on);
            if status != 0 {
                tracing::warn!(status, rate = key.0, channels = key.1, on, "audio: a queue did not follow the app's rest");
                refused += usize::from(!on);
            }
        }
        refused
    }

    fn open(&self, rate: u32, channels: u32, render: Render) -> Result<CoreAudio, (io::Error, Render)> {
        let key = (rate, channels);
        if let Some(existing) = lock_unpoisoned(&self.queues)
            .get(&key)
            .filter(|q| !q.state.failed.load(Ordering::Acquire))
            .cloned()
        {
            return Ok(existing.attach(render));
        }
        let resting = self.resting.load(Ordering::Acquire);
        let created = match MixerQueue::open(self.api, rate, channels, self.kept, resting) {
            Ok(q) => q,
            Err(e) => return Err((e, render)),
        };
        let mut queues = lock_unpoisoned(&self.queues);
        let queue = match queues
            .get(&key)
            .filter(|q| !q.state.failed.load(Ordering::Acquire))
            .cloned()
        {
            Some(winner) => winner,
            None => {
                queues.insert(key, created.clone());
                // The app came back, or went, while this one was made.
                let rests = self.resting.load(Ordering::Acquire);
                if resting != rests {
                    created.rest(rests);
                }
                created
            }
        };
        drop(queues);
        Ok(queue.attach(render))
    }
}

pub struct CoreAudio {
    queue: Arc<MixerQueue>,
    slot: Arc<Slot>,
}

impl Output for CoreAudio {}

impl CoreAudio {
    fn open(rate: u32, channels: u32, render: Render) -> Result<CoreAudio, (io::Error, Render)> {
        DEFAULT_HUB.open(rate, channels, render)
    }
}

impl Drop for CoreAudio {
    fn drop(&mut self) {
        lock_unpoisoned(&self.queue.state.slots)
            .active
            .retain(|s| s.id != self.slot.id);
        let me = std::thread::current().id();
        let dropped = {
            let mut st = lock_unpoisoned(&self.slot.state);
            st.closed = true;
            let r = st.render.take();
            while st.in_call.is_some_and(|tid| tid != me) {
                st = self.slot.done.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            r
        };
        drop(dropped);
    }
}

/// No device: frames are pulled at the pace of the clock and dropped, so the
/// title's voices still advance and its callbacks still come.
pub struct Silent {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Output for Silent {
    #[cfg(test)]
    fn uses_silent_clock(&self) -> bool {
        true
    }
}

impl Silent {
    pub fn open(rate: u32, channels: u32, mut render: Render) -> Silent {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let chunk = quantum_frames(rate) as usize;
        let period = Duration::from_secs_f64(chunk as f64 / f64::from(rate));
        let thread = std::thread::spawn(move || {
            let mut buffer = vec![0.0f32; chunk * channels as usize];
            let mut next = Instant::now();
            while !flag.load(Ordering::Acquire) {
                render(Ok(&mut buffer));
                next += period;
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
            }
        });
        Silent {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Silent {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn the_device_opens_pulls_frames_and_closes() {
        let pulled = Arc::new(AtomicUsize::new(0));
        let count = pulled.clone();
        let render: Render = Box::new(move |out| {
            let out = out.unwrap();
            // A 440 Hz tone, as a title's mixer would give it.
            for (i, frame) in out.chunks_exact_mut(2).enumerate() {
                let x = (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.01;
                frame.fill(x);
            }
            count.fetch_add(out.len() / 2, Ordering::Relaxed);
        });
        match CoreAudio::open(48_000, 2, render) {
            Ok(device) => {
                std::thread::sleep(Duration::from_millis(200));
                assert!(pulled.load(Ordering::Relaxed) >= 480);
                drop(device);
                let after = pulled.load(Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(100));
                // Closed: nothing pulls any more.
                assert_eq!(pulled.load(Ordering::Relaxed), after);
            }
            // A machine with no output device (CI) says so; the silent
            // clock takes over, and that is tested next.
            Err((e, _)) => eprintln!("no CoreAudio output here: {e}"),
        }
    }

    #[test]
    fn the_silent_output_keeps_time() {
        let pulled = Arc::new(AtomicUsize::new(0));
        let count = pulled.clone();
        let silent = Silent::open(
            48_000,
            2,
            Box::new(move |out| {
                count.fetch_add(out.unwrap().len() / 2, Ordering::Relaxed);
            }),
        );
        std::thread::sleep(Duration::from_millis(300));
        drop(silent);
        let frames = pulled.load(Ordering::Relaxed);
        // About 14,400 frames in 300 ms.
        assert!((7_000..30_000).contains(&frames), "pulled {frames} frames");
    }

    /// Mock AudioQueue state so multi-stream mixing, 32 spatial stream re-activations,
    /// `'what'` (`0x77686174`) start retries, runtime enqueue errors, and re-entrant drops
    /// are tested deterministically even on headless runners with no audio hardware.
    struct MockDriver {
        next_handle: usize,
        new_calls: usize,
        start_calls: usize,
        pause_calls: usize,
        stop_calls: usize,
        dispose_calls: Vec<usize>,
        fail_starts_left: usize,
        enqueue_fail_status: OSStatus,
        active_queue: usize,
        active_cb: Option<(OutputCallback, *mut c_void)>,
        buffers: Vec<(*mut AudioQueueBuffer, Vec<u8>)>,
        /// The buffers given to the device, in order.
        given: Vec<*mut AudioQueueBuffer>,
    }

    // SAFETY: test-only mock guarded by `MOCK`'s `Mutex`.
    unsafe impl Send for MockDriver {}

    static MOCK: Mutex<MockDriver> = Mutex::new(MockDriver {
        next_handle: 0x1000,
        new_calls: 0,
        start_calls: 0,
        pause_calls: 0,
        stop_calls: 0,
        dispose_calls: Vec::new(),
        fail_starts_left: 0,
        enqueue_fail_status: 0,
        active_queue: 0,
        active_cb: None,
        buffers: Vec::new(),
        given: Vec::new(),
    });
    static MOCK_TEST_LOCK: Mutex<()> = Mutex::new(());

    impl MockDriver {
        fn reset(&mut self) {
            for (hdr, _) in self.buffers.drain(..) {
                // SAFETY: allocated by `mock_alloc_buf`.
                unsafe { drop(Box::from_raw(hdr)) };
            }
            self.next_handle = 0x1000;
            self.new_calls = 0;
            self.start_calls = 0;
            self.pause_calls = 0;
            self.stop_calls = 0;
            self.dispose_calls.clear();
            self.fail_starts_left = 0;
            self.enqueue_fail_status = 0;
            self.active_queue = 0;
            self.active_cb = None;
            self.given.clear();
        }
    }

    unsafe extern "C" fn mock_new(
        _format: *const AudioStreamBasicDescription,
        callback: OutputCallback,
        user: *mut c_void,
        _run_loop: *mut c_void,
        _mode: *const c_void,
        _flags: u32,
        out: *mut AudioQueueRef,
    ) -> OSStatus {
        let mut m = lock_unpoisoned(&MOCK);
        m.next_handle += 1;
        let q = m.next_handle;
        m.new_calls += 1;
        m.active_queue = q;
        m.active_cb = Some((callback, user));
        // SAFETY: caller's out pointer.
        unsafe { out.write(q as AudioQueueRef) };
        0
    }

    unsafe extern "C" fn mock_alloc_buf(
        _queue: AudioQueueRef,
        bytes: u32,
        out: *mut *mut AudioQueueBuffer,
    ) -> OSStatus {
        let mut m = lock_unpoisoned(&MOCK);
        let mut backing = vec![0u8; bytes as usize];
        let hdr = Box::into_raw(Box::new(AudioQueueBuffer {
            capacity: bytes,
            data: backing.as_mut_ptr().cast(),
            byte_size: 0,
            user_data: std::ptr::null_mut(),
            packet_description_capacity: 0,
            packet_descriptions: std::ptr::null_mut(),
            packet_description_count: 0,
        }));
        m.buffers.push((hdr, backing));
        // SAFETY: caller's out pointer.
        unsafe { out.write(hdr) };
        0
    }

    unsafe extern "C" fn mock_enqueue(
        _queue: AudioQueueRef,
        buffer: *mut AudioQueueBuffer,
        _packets: u32,
        _desc: *const c_void,
    ) -> OSStatus {
        let mut m = lock_unpoisoned(&MOCK);
        m.given.push(buffer);
        m.enqueue_fail_status
    }

    unsafe extern "C" fn mock_start(_queue: AudioQueueRef, _time: *const c_void) -> OSStatus {
        let mut m = lock_unpoisoned(&MOCK);
        m.start_calls += 1;
        if m.fail_starts_left > 0 {
            m.fail_starts_left -= 1;
            return 0x7768_6174; // 'what' (2003329396)
        }
        0
    }

    unsafe extern "C" fn mock_pause(_queue: AudioQueueRef) -> OSStatus {
        lock_unpoisoned(&MOCK).pause_calls += 1;
        0
    }

    unsafe extern "C" fn mock_stop(_queue: AudioQueueRef, _immediate: u8) -> OSStatus {
        lock_unpoisoned(&MOCK).stop_calls += 1;
        0
    }

    unsafe extern "C" fn mock_dispose(queue: AudioQueueRef, _immediate: u8) -> OSStatus {
        let mut m = lock_unpoisoned(&MOCK);
        let q = queue as usize;
        m.dispose_calls.push(q);
        if m.active_queue == q {
            m.active_queue = 0;
            m.active_cb = None;
        }
        0
    }

    const MOCK_API: QueueApi = QueueApi {
        new_output: mock_new,
        allocate_buffer: mock_alloc_buf,
        enqueue_buffer: mock_enqueue,
        start: mock_start,
        pause: mock_pause,
        stop: mock_stop,
        dispose: mock_dispose,
        retry_delay: Duration::ZERO,
    };

    /// After a halt the device gets the time it missed as one long silence, and the title is not asked for it;
    /// then its sound goes on. With the switch off the title is asked at once, as before.
    #[test]
    fn the_time_of_a_halt_goes_out_as_silence() {
        let _guard = lock_unpoisoned(&MOCK_TEST_LOCK);
        lock_unpoisoned(&MOCK).reset();
        let hub = Hub::new(MOCK_API, false);
        let asked = Arc::new(AtomicUsize::new(0));
        let asks = asked.clone();
        let _stream = hub
            .open(48_000, 2, Box::new(move |out| {
                asks.fetch_add(1, Ordering::Relaxed);
                out.unwrap().fill(0.5);
            }))
            .ok()
            .unwrap();
        let silence = || {
            let m = lock_unpoisoned(&MOCK);
            let &(buffer, ref bytes) = m.buffers.first().unwrap();
            assert!(bytes.iter().all(|&b| b == 0));
            // SAFETY: made by `mock_alloc_buf`, kept until the next reset.
            (buffer, unsafe { ((*buffer).byte_size, (*buffer).capacity) })
        };
        assert_eq!(silence().1, (0, 2 * 48_000 * 8));
        assert!(pump_once().iter().all(|&s| s == 0.5));
        std::thread::sleep(Duration::from_millis(340 + 10 * buffers() as u64));
        // A short one first; as it is back at once, not played, what is left of the time follows.
        assert!(pump_once().iter().all(|&s| s == 0.0));
        let trial = silence().1.0;
        assert_eq!(trial, 250 * 48 * 8);
        // It is with the device, in front of the buffer that came back.
        let given = || std::mem::take(&mut lock_unpoisoned(&MOCK).given);
        let was = given();
        assert_eq!(was.iter().filter(|&&b| b == silence().0).count(), 1);
        assert_eq!(was[was.len() - 2], silence().0);
        let come_back = || {
            let (cb, user) = lock_unpoisoned(&MOCK).active_cb.unwrap();
            cb(user, std::ptr::null_mut(), silence().0);
        };
        come_back();
        assert_eq!(given(), [silence().0]);
        let rest = silence().1.0;
        // All but 30 ms, which goes out in buffers.
        let missed = (340 - 30) * 48 * 8;
        assert!(rest.is_multiple_of(8) && rest != trial, "{rest} bytes of silence");
        assert!((trial + rest) as usize + quantum_frames(48_000) as usize * 8 >= missed, "{rest} bytes of silence");
        let mut quiet = 1;
        let rising = loop {
            let samples = pump_once();
            if samples.iter().any(|&s| s != 0.0) {
                break samples;
            }
            quiet += 1;
            assert!(quiet <= buffers() / 2 + 5, "still silent");
        };
        assert_eq!(asked.load(Ordering::Relaxed), 2, "the title was asked for time that is over");
        assert!(rising[0] > 0.0 && rising[0] < 0.01 && rising[2 * 64] == 0.5);
        assert!(pump_once().iter().all(|&s| s == 0.5));
        // The silence comes back by itself, and stays.
        given();
        come_back();
        assert_eq!(given(), [], "more silence than was missed");
        assert!(pump_once().iter().all(|&s| s == 0.5));
        assert_eq!(asked.load(Ordering::Relaxed), 4);
    }

    /// A stream of 0.5 on a hub with keepers, how often it was asked for sound, and how often it was told of a failure.
    fn kept_stream(hub: &Hub) -> (CoreAudio, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let (asked, failed) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (asks, fails) = (asked.clone(), failed.clone());
        let stream = hub
            .open(48_000, 2, Box::new(move |out| match out {
                Ok(out) => {
                    asks.fetch_add(1, Ordering::Relaxed);
                    out.fill(0.5);
                }
                Err(_) => drop(fails.fetch_add(1, Ordering::Relaxed)),
            }))
            .ok()
            .unwrap();
        (stream, asked, failed)
    }

    fn until(what: &str, mut there: impl FnMut() -> bool) {
        let start = Instant::now();
        while !there() {
            assert!(start.elapsed() < Duration::from_secs(8), "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The device's callbacks for `ms`, and how many there were.
    fn play(ms: u64) -> usize {
        let (start, mut n) = (Instant::now(), 0);
        while start.elapsed() < Duration::from_millis(ms) {
            pump_once();
            n += 1;
            std::thread::sleep(Duration::from_millis(10));
        }
        n
    }

    /// iOS takes the device for a call: the title is asked for its sound by the clock, nothing is opened before the call
    /// is over, and then its sound goes on on a new device.
    #[test]
    fn a_call_takes_the_device_and_the_title_goes_on() {
        use crate::modules::sound_calls::told;
        let _guard = lock_unpoisoned(&MOCK_TEST_LOCK);
        lock_unpoisoned(&MOCK).reset();
        let hub = Hub::new(MOCK_API, true);
        let (stream, asked, failed) = kept_stream(&hub);
        let played = play(700);
        assert_eq!(asked.load(Ordering::Relaxed), played, "the title was asked twice with the device there");

        told(Told::Interrupted);
        std::thread::sleep(Duration::from_millis(1_500));
        let alone = asked.load(Ordering::Relaxed) - played;
        assert!((40..=140).contains(&alone), "asked {alone} times in 1.5 s without a device");
        assert_eq!(lock_unpoisoned(&MOCK).new_calls, 1, "the device was taken back from a call");

        told(Told::Ended);
        until("no new device after the call", || !lock_unpoisoned(&MOCK).dispose_calls.is_empty());
        {
            let m = lock_unpoisoned(&MOCK);
            assert_eq!((m.new_calls, m.active_queue, &m.dispose_calls[..]), (2, 0x1002, &[0x1001][..]));
        }
        // The sound rises, and the clock asks no more.
        let first = pump_once();
        if baremetal_core::switches::SOUND_HALTS.on() {
            assert!(first[0] > 0.0 && first[0] < 0.01 && first[2 * 64] == 0.5);
        }
        play(300);
        let before = asked.load(Ordering::Relaxed);
        let played = play(700);
        assert_eq!(asked.load(Ordering::Relaxed) - before, played);
        assert_eq!(failed.load(Ordering::Relaxed), 0);

        drop(stream);
        drop(hub);
        until("the last device was kept", || lock_unpoisoned(&MOCK).dispose_calls == [0x1001, 0x1002]);
    }

    /// A device that takes no more buffers, and one that does not open at the start: the stream stays, hears of no
    /// failure, and gets a device as soon as there is one.
    #[test]
    fn a_stream_outlives_its_device() {
        let _guard = lock_unpoisoned(&MOCK_TEST_LOCK);
        lock_unpoisoned(&MOCK).reset();
        let hub = Hub::new(MOCK_API, true);
        let (stream, asked, failed) = kept_stream(&hub);
        pump_once();
        lock_unpoisoned(&MOCK).enqueue_fail_status = -66_632;
        pump_once();
        lock_unpoisoned(&MOCK).enqueue_fail_status = 0;
        until("no device after a refused buffer", || lock_unpoisoned(&MOCK).dispose_calls == [0x1001]);
        play(100);
        assert!(pump_once().iter().all(|&s| s == 0.5));
        assert_eq!(failed.load(Ordering::Relaxed), 0);
        let another = kept_stream(&hub);
        assert!(pump_once().iter().all(|&s| s == 1.0), "a new stream is not beside the old one");
        drop((stream, another, hub));
        until("the last device was kept", || lock_unpoisoned(&MOCK).dispose_calls.len() == 2);

        lock_unpoisoned(&MOCK).reset();
        lock_unpoisoned(&MOCK).fail_starts_left = RETRIES;
        let hub = Hub::new(MOCK_API, true);
        let (_stream, late, _) = kept_stream(&hub);
        until("nobody asked the title for its sound", || late.load(Ordering::Relaxed) > 0);
        until("no device was tried again", || lock_unpoisoned(&MOCK).start_calls == RETRIES + 1);
        play(100);
        assert!(pump_once().iter().all(|&s| s == 0.5));
        assert!(asked.load(Ordering::Relaxed) > 0);
    }

    #[test]
    fn a_resting_app_pauses_its_queues_and_starts_what_was_opened_meanwhile() {
        let _guard = lock_unpoisoned(&MOCK_TEST_LOCK);
        lock_unpoisoned(&MOCK).reset();
        let hub = Hub::new(MOCK_API, false);
        let _stereo = hub.open(48_000, 2, Box::new(|_| {})).ok().unwrap();
        assert_eq!(hub.rest(true), 0);
        let calls = || {
            let m = lock_unpoisoned(&MOCK);
            (m.pause_calls, m.start_calls, m.new_calls)
        };
        assert_eq!(calls(), (1, 1, 1));
        // The system would refuse a start now: the new queue waits for the end of the rest.
        lock_unpoisoned(&MOCK).fail_starts_left = 1;
        let _surround = hub.open(48_000, 6, Box::new(|_| {})).ok().expect("not left on the silent clock");
        assert_eq!(calls(), (1, 1, 2));
        // The first attempt after a call can be too early: one queue refuses, and the caller asks again.
        assert_eq!(hub.rest(false), 1);
        assert_eq!(hub.rest(false), 0);
        assert_eq!(calls(), (1, 5, 2));
    }

    /// A paused device calls nobody. That is no device gone: the title's sound stands with it, none is opened in its
    /// place, and what was not played is no halt to be made up for. One that ends meanwhile is replaced afterwards.
    #[test]
    fn a_device_paused_by_the_app_is_not_taken_for_one_that_is_gone() {
        let _guard = lock_unpoisoned(&MOCK_TEST_LOCK);
        lock_unpoisoned(&MOCK).reset();
        let hub = Hub::new(MOCK_API, true);
        let (stream, asked, _) = kept_stream(&hub);
        play(300);
        assert_eq!(hub.rest(true), 0);
        let before = asked.load(Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(1_800));
        assert_eq!(asked.load(Ordering::Relaxed), before, "the title was asked for sound while the app rests");
        assert_eq!(lock_unpoisoned(&MOCK).new_calls, 1, "a device was opened while the app rests");
        assert_eq!(hub.rest(false), 0);
        for _ in 0..12 {
            assert!(pump_once().iter().all(|&s| s == 0.5), "silence for time that nobody missed");
        }
        play(600);
        assert_eq!(lock_unpoisoned(&MOCK).new_calls, 1, "the device that goes on was taken for one that is gone");

        // It does not call any more after the next rest: another one comes.
        hub.rest(true);
        hub.rest(false);
        until("no other device", || !lock_unpoisoned(&MOCK).dispose_calls.is_empty());
        assert_eq!(lock_unpoisoned(&MOCK).new_calls, 2);
        drop((stream, hub));
        until("the last device was kept", || lock_unpoisoned(&MOCK).dispose_calls.len() == 2);
    }

    fn pump_once() -> Vec<f32> {
        let (cb, user, q, buf, len) = {
            let m = lock_unpoisoned(&MOCK);
            let (cb, user) = m.active_cb.expect("active mock queue");
            let &(buf, ref bytes) = m.buffers.last().expect("allocated buffer");
            (cb, user, m.active_queue as AudioQueueRef, buf, bytes.len() / 4)
        };
        cb(user, q, buf);
        // SAFETY: `buf` points into `m.buffers`'s `Vec<u8>` of `len * 4` bytes.
        unsafe { std::slice::from_raw_parts((*buf).data.cast::<f32>(), len).to_vec() }
    }

    #[test]
    fn windowed_mute_silences_and_restores_output_without_interrupting_rendering() {
        let _guard = lock_unpoisoned(&MOCK_TEST_LOCK);
        lock_unpoisoned(&MOCK).reset();
        let hub = Hub::new(MOCK_API, false);
        let pulls = Arc::new(AtomicUsize::new(0));
        let rendered = pulls.clone();
        let _stream = hub
            .open(48_000, 2, Box::new(move |out| {
                rendered.fetch_add(1, Ordering::Relaxed);
                out.unwrap().fill(0.5);
            }))
            .ok()
            .unwrap();

        let previous = WINDOW_MUTE.load(Ordering::Relaxed);
        set_windowed_mute(true);
        let muted = pump_once();
        set_windowed_mute(false);
        let audible = pump_once();
        WINDOW_MUTE.store(previous, Ordering::Relaxed);

        assert!(muted.iter().all(|&sample| sample == 0.0));
        assert!(audible.iter().all(|&sample| sample == 0.5));
        assert_eq!(pulls.load(Ordering::Relaxed), 2);
        assert_eq!(lock_unpoisoned(&MOCK).new_calls, 1);
    }

    #[test]
    fn explicit_mute_uses_the_silent_clock_even_with_windowed_audio() {
        const CHILD: &str = "BAREMETAL_TEST_EXPLICIT_MUTE_CHILD";
        if std::env::var_os(CHILD).is_some() {
            set_windowed_mute(true);
            let output = open_with_coreaudio(48_000, 2, Box::new(|_| {}), |_, _, _| {
                panic!("explicit mute must not open a hardware queue");
            }).unwrap();
            assert!(output.uses_silent_clock());
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "host_posix::coreaudio::tests::explicit_mute_uses_the_silent_clock_even_with_windowed_audio"])
            .env(CHILD, "1")
            .env(baremetal_core::switches::MUTE.name, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success() && stdout.contains("1 passed"), "{stdout}\n{stderr}");
    }

    #[test]
    fn streams_share_one_queue_mix_and_survive_repeated_reactivations() {
        let _guard = lock_unpoisoned(&MOCK_TEST_LOCK);
        lock_unpoisoned(&MOCK).reset();
        let hub = Hub::new(MOCK_API, false);

        let a = hub
            .open(48_000, 2, Box::new(|out| out.unwrap().fill(0.25)))
            .ok()
            .unwrap();
        let b = hub
            .open(48_000, 2, Box::new(|out| out.unwrap().fill(0.5)))
            .ok()
            .unwrap();
        {
            let m = lock_unpoisoned(&MOCK);
            assert_eq!(m.new_calls, 1, "both streams share one AudioQueue");
            assert_eq!(m.start_calls, 1);
        }
        let mixed = pump_once();
        assert!(mixed.iter().all(|&s| (s - 0.75).abs() < 1e-6));

        drop(a);
        let b_only = pump_once();
        assert!(b_only.iter().all(|&s| (s - 0.5).abs() < 1e-6));

        drop(b);
        let idle = pump_once();
        assert!(idle.iter().all(|&s| s == 0.0));
        assert!(lock_unpoisoned(&MOCK).dispose_calls.is_empty());

        // Simulate 32 mid-run spatial audio stream tear-downs and re-activations (#8, #258, #336):
        // zero additional `AudioQueueNewOutput` / `AudioQueueStart` calls occur.
        for step in 1..=32 {
            let val = step as f32 * 0.01;
            let s = hub
                .open(48_000, 2, Box::new(move |out| out.unwrap().fill(val)))
                .ok()
                .unwrap();
            let got = pump_once();
            assert!((got[0] - val).abs() < 1e-6, "step {step}: got {}", got[0]);
            drop(s);
        }
        {
            let m = lock_unpoisoned(&MOCK);
            assert_eq!(m.new_calls, 1);
            assert_eq!(m.start_calls, 1);
        }
        drop(hub);
        assert_eq!(lock_unpoisoned(&MOCK).dispose_calls, vec![0x1001]);
    }

    #[test]
    fn start_retry_disposes_failed_queue_and_recovers_after_runtime_error() {
        let _guard = lock_unpoisoned(&MOCK_TEST_LOCK);
        {
            let mut m = lock_unpoisoned(&MOCK);
            m.reset();
            // Fail attempt 0 with 'what' (2003329396); attempt 1 must dispose 0x1001 and start 0x1002.
            m.fail_starts_left = 1;
        }
        let hub = Hub::new(MOCK_API, false);
        let errors = Arc::new(AtomicUsize::new(0));
        let err_count = errors.clone();
        let s1 = hub
            .open(
                48_000,
                2,
                Box::new(move |res| match res {
                    Ok(out) => out.fill(0.125),
                    Err(_) => {
                        err_count.fetch_add(1, Ordering::Relaxed);
                    }
                }),
            )
            .ok()
            .unwrap();
        {
            let m = lock_unpoisoned(&MOCK);
            assert_eq!(m.new_calls, 2, "failed start recreated a fresh AudioQueue");
            assert_eq!(m.start_calls, 2);
            assert_eq!(m.dispose_calls, vec![0x1001], "broken handle 0x1001 was disposed");
            assert_eq!(m.active_queue, 0x1002);
        }
        assert!(pump_once().iter().all(|&s| (s - 0.125).abs() < 1e-6));

        // Inject a runtime `AudioQueueEnqueueBuffer` error: active streams get `Err(...)` and
        // the next `open` replaces the failed queue with `0x1003`.
        lock_unpoisoned(&MOCK).enqueue_fail_status = -50;
        let _ = pump_once();
        assert_eq!(errors.load(Ordering::Relaxed), 1);
        lock_unpoisoned(&MOCK).enqueue_fail_status = 0;

        let s2 = hub
            .open(48_000, 2, Box::new(|out| out.unwrap().fill(0.375)))
            .ok()
            .unwrap();
        drop(s1);
        assert_eq!(lock_unpoisoned(&MOCK).active_queue, 0x1003);
        assert!(pump_once().iter().all(|&s| (s - 0.375).abs() < 1e-6));
        drop(s2);
        drop(hub);
    }

    #[test]
    fn reentrant_drop_inside_render_callback_does_not_deadlock() {
        let _guard = lock_unpoisoned(&MOCK_TEST_LOCK);
        lock_unpoisoned(&MOCK).reset();
        let hub = Hub::new(MOCK_API, false);
        let self_handle: Arc<Mutex<Option<CoreAudio>>> = Arc::new(Mutex::new(None));
        let inside = self_handle.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_in = calls.clone();
        let out = hub
            .open(
                48_000,
                2,
                Box::new(move |buf| {
                    calls_in.fetch_add(1, Ordering::Relaxed);
                    buf.unwrap().fill(0.5);
                    // Drop our own `CoreAudio` handle from inside the callback thread.
                    let _ = lock_unpoisoned(&inside).take();
                }),
            )
            .ok()
            .unwrap();
        *lock_unpoisoned(&self_handle) = Some(out);
        let first = pump_once();
        assert!(first.iter().all(|&s| (s - 0.5).abs() < 1e-6));
        let second = pump_once();
        assert!(second.iter().all(|&s| s == 0.0), "dropped stream is not called again");
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        drop(hub);
    }
}
