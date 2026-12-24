//! The console's audio decoder (`xapu.dll`): Opus packets in, float PCM out.
//!
//! A title connects once for one kind of processing, gets a block of memory
//! for its packets and output, and then queues per-stream commands
//! (activate, process, reset, deactivate) and dequeues one result per
//! command. We decode each command when it is queued, so its result is ready
//! at once; the order of results is the order of commands.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::Layout;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::{Arc, Condvar, Mutex};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use opus_pure::OpusDecoder;

use super::sound_store::{self, Behind, Store};

// The native macOS host's own events: the title waits on the handle through
// `host_posix`'s `WaitForSingleObject`.
#[cfg(target_vendor = "apple")]
use crate::host_posix::{CloseHandle, CreateEventW, SetEvent};
type HANDLE = *mut c_void;

/// On other hosts this module is built for its tests alone, which run the decoding as the title drives it but
/// have no event to wait on: none is made, and a connection that asks for one is refused.
#[cfg(not(target_vendor = "apple"))]
mod no_events {
    use super::HANDLE;
    pub(super) fn CreateEventW(_: *const std::ffi::c_void, _: i32, _: i32, _: *const u16) -> HANDLE {
        std::ptr::null_mut()
    }
    pub(super) fn SetEvent(_: HANDLE) -> i32 {
        0
    }
    pub(super) fn CloseHandle(_: HANDLE) -> i32 {
        0
    }
}
#[cfg(not(target_vendor = "apple"))]
use no_events::{CloseHandle, CreateEventW, SetEvent};

use super::sound_watch::Watch;
use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
const QUEUE_FULL: HRESULT = 0x8AC8_1000_u32 as i32;
/// No result yet, which titles poll for.
pub(crate) const PENDING_RESULTS: HRESULT = 0x8AC8_1001_u32 as i32;
const INVALID_COMMAND: HRESULT = 0x8AC8_1002_u32 as i32;
const INVALID_STREAM: HRESULT = 0x8AC8_1003_u32 as i32;
const ALREADY_ACTIVE: HRESULT = 0x8AC8_1005_u32 as i32;
const BAD_PACKET: HRESULT = 0x8AC8_1008_u32 as i32;

/// Processing kinds; only plain decoding is implemented.
const DECODE_OPUS: u32 = 1;

const ACTIVATE: u32 = 1;
const DEACTIVATE: u32 = 2;
const PROCESS: u32 = 3;
const NOTIFY: u32 = 4;
const RESET: u32 = 5;

/// Command option: signal the connection's event when the result is ready.
const SIGNAL: u32 = 1;
/// Connect options.
const DEINTERLEAVED_OUTPUT: u32 = 4;
const RESULT_EVENT: u32 = 8;

/// The longest Opus packet duration at 48 kHz (120 ms).
const MAX_FRAMES: usize = 5760;

#[repr(C)]
pub struct ConnectInput {
    process: u32,
    streams: u32,
    commands_per_stream: u32,
    memory: u32,
    frames_per_output: u32,
    options: u32,
}

#[repr(C)]
pub struct ConnectOutput {
    memory: *mut c_void,
    result_event: HANDLE,
}

/// What every command starts with, and what its result echoes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct CommandId {
    kind: u32,
    stream: u32,
    sequence: u32,
    options: u32,
    context: u64,
}

#[repr(C, packed)]
struct Activate {
    id: CommandId,
    channels: u32,
    init_length: u32,
    init: *const c_void,
    start_pitch: f32,
    processing_length: u32,
    processing: *mut c_void,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Process {
    id: CommandId,
    pitch_ramp: f32,
    target_pitch: f32,
    first_frame: u32,
    frame_count: u32,
    input_length: u32,
    input: *const u8,
    output_length: u32,
    output: *mut u8,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct ApuResult {
    id: CommandId,
    state: u32,
    state_data: u64,
    usec: u64,
    error: HRESULT,
    frames: u32,
    output_length: u32,
    output: *mut u8,
    pitch: f32,
    input_length: u32,
    input: *const u8,
}

// SAFETY: the raw pointers are title addresses carried through, never
// dereferenced after the result is made.
unsafe impl Send for ApuResult {}

pub struct Connection {
    memory: *mut u8,
    layout: Layout,
    event: HANDLE,
    per_stream: u32,
    shared: Arc<Shared>,
    decoder: Option<std::thread::JoinHandle<Watch>>,
}

/// What the title's calls and the connection's decoding thread share.
struct Shared {
    state: Mutex<State>,
    /// Woken for a new command, and to end.
    work: Condvar,
}

struct State {
    streams: usize,
    /// Results not yet dequeued, per stream.
    queued: Vec<u32>,
    /// One per command not yet dequeued, in command order: `None` until the
    /// decoding thread has run it. The first is command `first`.
    results: VecDeque<Option<ApuResult>>,
    first: u64,
    /// Commands for the decoding thread, with their number and when they came.
    commands_waiting: VecDeque<(u64, CommandId, Command, Instant)>,
    commands: u32,
    dequeued: u32,
    /// Commands refused as their stream's queue was full, since the decoding thread last looked.
    refused: u32,
    /// Deactivations that wait for the decoding thread, per stream.
    stopping: Vec<u32>,
    /// `BAREMETAL_SOUND_TAKE_OVER`: a deactivation over its stream's count is taken, up to [`MOST_PER_STREAM`].
    take_over: bool,
    /// Deactivations taken over their stream's count, since the decoding thread last looked.
    over: u32,
    closing: bool,
}

/// What the decoding thread leaves out or counts, by the switches of a start.
#[derive(Clone, Copy, Default)]
struct Lean {
    /// `BAREMETAL_SOUND_STOPPED_SKIP`: a packet whose sound the title stops behind it is not decoded.
    skip_stopped: bool,
    /// `BAREMETAL_SOUND_REPEATS`: packets that were decoded before are counted for the log.
    repeats: bool,
    /// `BAREMETAL_SOUND_TAKE_OVER`: a deactivation over its stream's count is taken, not refused.
    take_over: bool,
    /// `BAREMETAL_SOUND_STORE_MB`: the most that decoded packets kept for the next time may take.
    store_mb: usize,
}

impl Lean {
    fn of_switches() -> Lean {
        use baremetal_core::switches;
        Lean { skip_stopped: switches::SOUND_STOPPED_SKIP.on(), repeats: switches::SOUND_REPEATS.on(), take_over: switches::SOUND_TAKE_OVER.on(), store_mb: sound_store::megabytes(&switches::SOUND_STORE_MB.value()) }
    }
}

/// A command as the decoding thread runs it.
enum Command {
    Activate(u32),
    Deactivate,
    Reset,
    Notify,
    Process(Process),
}

// SAFETY: a process command's pointers are into the connection's memory,
// which outlives its decoding thread.
unsafe impl Send for Command {}

fn lock(c: &Connection) -> std::sync::MutexGuard<'_, State> {
    c.shared.state.lock().unwrap_or_else(|e| e.into_inner())
}

pub extern "system" fn XApuConnect(
    input: *const ConnectInput,
    output: *mut ConnectOutput,
    handle: *mut *mut Connection,
) -> HRESULT {
    connect(input, output, handle, Lean::of_switches())
}

fn connect(input: *const ConnectInput, output: *mut ConnectOutput, handle: *mut *mut Connection, lean: Lean) -> HRESULT {
    if input.is_null() || output.is_null() || handle.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null.
    let input = unsafe { &*input };
    if !(1..=500).contains(&input.streams)
        || !(1..=16).contains(&input.commands_per_stream)
        || input.memory == 0
    {
        return E_INVALIDARG;
    }
    if input.process != DECODE_OPUS {
        // shortcut: rate conversion (decode-convert, PCM convert) is not
        // implemented; add a resampler if a title connects for it.
        tracing::warn!(
            process = input.process,
            "audio decoder: processing kind not implemented"
        );
        return E_NOTIMPL;
    }
    if input.frames_per_output != 0 {
        return E_INVALIDARG;
    }
    let Ok(layout) = Layout::from_size_align(input.memory as usize, 16) else {
        return E_INVALIDARG;
    };
    // SAFETY: non-zero size.
    let memory = unsafe { std::alloc::alloc_zeroed(layout) };
    if memory.is_null() {
        return E_OUTOFMEMORY;
    }
    let event = if input.options & RESULT_EVENT != 0 {
        // A plain auto-reset event, no name.
        let event = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
        if event.is_null() {
            // SAFETY: allocated above with `layout`.
            unsafe { std::alloc::dealloc(memory, layout) };
            return E_OUTOFMEMORY;
        }
        event
    } else {
        std::ptr::null_mut()
    };
    let streams = input.streams as usize;
    tracing::info!(
        streams,
        memory = input.memory,
        options = input.options,
        "audio decoder connected"
    );
    let shared = Arc::new(Shared {
        state: Mutex::new(State {
            streams,
            queued: vec![0; streams],
            results: VecDeque::new(),
            first: 0,
            commands_waiting: VecDeque::new(),
            commands: 0,
            dequeued: 0,
            refused: 0,
            stopping: vec![0; streams],
            take_over: lean.take_over,
            over: 0,
            closing: false,
        }),
        work: Condvar::new(),
    });
    let decoder = {
        let (shared, options, event) = (shared.clone(), input.options, event as usize);
        std::thread::Builder::new()
            .name("baremetal Opus decoder".into())
            .spawn(move || decode_commands(&shared, streams, options, event, lean))
    };
    let Ok(decoder) = decoder else {
        if !event.is_null() {
            CloseHandle(event);
        }
        // SAFETY: allocated above with `layout`.
        unsafe { std::alloc::dealloc(memory, layout) };
        return E_OUTOFMEMORY;
    };
    let connection = Box::new(Connection {
        memory,
        layout,
        event,
        per_stream: input.commands_per_stream,
        shared,
        decoder: Some(decoder),
    });
    // SAFETY: checked non-null.
    unsafe {
        output.write(ConnectOutput {
            memory: memory.cast(),
            result_event: event,
        });
        handle.write(Box::into_raw(connection));
    }
    S_OK
}

pub extern "system" fn XApuDisconnect(handle: *mut Connection) -> HRESULT {
    if handle.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: made by `XApuConnect`; disconnected once.
    let mut connection = unsafe { Box::from_raw(handle) };
    // Its commands may still read and write the memory: it goes after them.
    lock(&connection).closing = true;
    connection.shared.work.notify_all();
    if let Some(decoder) = connection.decoder.take() {
        let _ = decoder.join();
    }
    if !connection.event.is_null() {
        // Our event.
        CloseHandle(connection.event);
    }
    // SAFETY: allocated in `XApuConnect` with this layout.
    unsafe { std::alloc::dealloc(connection.memory, connection.layout) };
    S_OK
}

pub extern "system" fn XApuEnqueueCommand(
    handle: *mut Connection,
    command: *const CommandId,
    total: *mut u32,
) -> HRESULT {
    if handle.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a connection from `XApuConnect`; every command starts with an id.
    let (connection, id) = unsafe { (&*handle, command.read_unaligned()) };
    let job = match id.kind {
        // SAFETY: an activate command is this struct.
        ACTIVATE => Command::Activate(unsafe { command.cast::<Activate>().read_unaligned() }.channels),
        DEACTIVATE => Command::Deactivate,
        RESET => Command::Reset,
        NOTIFY => Command::Notify,
        // SAFETY: a process command is this struct.
        PROCESS => Command::Process(unsafe { command.cast::<Process>().read_unaligned() }),
        _ => return INVALID_COMMAND,
    };
    let now = Instant::now();
    let mut state = lock(connection);
    if let Err(refusal) = file(&mut state, connection.per_stream, id, job, now) {
        return refusal;
    }
    if !total.is_null() {
        // SAFETY: optional out parameter.
        unsafe { total.write(state.commands) };
    }
    drop(state);
    connection.shared.work.notify_one();
    S_OK
}

/// The most commands a stream may have waiting when a deactivation over its count is taken: the most a title can
/// connect for.
const MOST_PER_STREAM: u32 = 16;

/// Puts a command at the end of the queue, with the place of its result.
///
/// The title connects for two commands a stream and never looks at what this returns (its calls at +0x4ee9978,
/// +0x4f20bb8, +0x483d5 and +0x4f2092d). Its own order keeps to two only while each result is there by the next
/// block it mixes. A sound that is stopped before its own end is reset (+0x43a770b, which asks nothing first) and
/// then let go (+0x4f2092d, which asks nothing either): with a packet or the activation still waiting these are
/// three. The console's decoder is hardware; ours is a thread that can be blocks behind. A deactivation that is refused never gives its result, and only that
/// result gives the title its stream and the packet's place in the memory back (+0x4eaa97b): one of 256 and one of
/// 128 are gone until the title is started again. With `BAREMETAL_SOUND_TAKE_OVER` it is taken, as the title
/// believes it was.
///
/// The one other command that can come over the count is a second reset behind one that waits. It stays refused:
/// the first one's result does all the title waits for, and the result of a second would come when the title has
/// gone on. If it resets once more then, that late result (+0x4eaa923) lets go of the next packet's place while
/// the packet still waits for the decoder, and another sound is written there.
fn file(state: &mut State, per_stream: u32, id: CommandId, job: Command, now: Instant) -> Result<(), HRESULT> {
    let stream = id.stream as usize;
    if stream >= state.streams {
        return Err(INVALID_STREAM);
    }
    if state.queued[stream] >= per_stream {
        let last = matches!(job, Command::Deactivate);
        if !(state.take_over && last) || state.queued[stream] >= MOST_PER_STREAM {
            state.refused = state.refused.saturating_add(1);
            return Err(QUEUE_FULL);
        }
        state.over = state.over.saturating_add(1);
    }
    state.queued[stream] += 1;
    state.stopping[stream] += u32::from(matches!(job, Command::Deactivate));
    state.commands = state.commands.wrapping_add(1);
    let number = state.first + state.results.len() as u64;
    state.results.push_back(None);
    state.commands_waiting.push_back((number, id, job, now));
    Ok(())
}

/// The next command for the decoding thread, and whether it is a packet of a sound that is stopped behind it.
///
/// The queue is in the order the commands came, so a deactivation that waits for a stream is behind every packet
/// of that stream taken before it. The title has let the sound go by then: it marks the stream as going at the
/// call that deactivates it (+0x4f2093d, in the function that destroys the voice) and from there on takes no
/// packet's result for it (+0x4eaa8b8); the stream leaves that state only with the deactivation's own result
/// (+0x4eaa8ff), which comes behind the packet's. Decoding it is work for nothing. The packet's place in the
/// connection's memory stays the stream's until that result too (+0x4eaa97b), so nothing else is there meanwhile.
fn take(state: &mut State) -> Option<(u64, CommandId, Command, Instant, bool)> {
    let (number, id, job, asked) = state.commands_waiting.pop_front()?;
    let stopping = &mut state.stopping[id.stream as usize];
    let stopped = match job {
        Command::Deactivate => {
            *stopping -= 1;
            false
        }
        Command::Process(_) => *stopping > 0,
        _ => false,
    };
    Some((number, id, job, asked, stopped))
}

/// The connection's decoding thread: runs the commands in the order they
/// came and files each result in its place. The console's decoder is
/// hardware, and the title polls for results; decoding on the title's
/// thread held it (and the connection's lock) for 32-121 ms a second on the
/// phone. The title's mixer plays silence where a packet comes too late.
fn decode_commands(shared: &Shared, streams: usize, options: u32, event: usize, lean: Lean) -> Watch {
    if let Some(class) = crate::thread_class::sound_decoder() {
        tracing::info!(class, "audio decoder: its thread stands right under the title's mixer (BAREMETAL_THREAD_CLASSES=sound)");
    }
    let mut watch = Watch::new(streams, Instant::now());
    let mut decoders: Vec<Option<OpusDecoder>> = (0..streams).map(|_| None).collect();
    // Decoders of deactivated streams by channel count less one, reset and
    // handed to the next activation: the title activates a stream per sound.
    let mut spare: [Vec<OpusDecoder>; 2] = [Vec::new(), Vec::new()];
    // Where a packet is decoded before the frames kept are copied out.
    let mut pcm = vec![0f32; MAX_FRAMES * 2];
    let mut left_out = LeftOut::new(Instant::now());
    let mut repeats = lean.repeats.then(|| Repeats::new(streams, Instant::now()));
    let mut store = Store::of_megabytes(lean.store_mb, Instant::now());
    let mut behind = Behind::of_streams(streams);
    loop {
        let (number, id, job, asked, stopped) = {
            let state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut state = shared
                .work
                .wait_while(state, |s| s.commands_waiting.is_empty() && !s.closing)
                .unwrap_or_else(|e| e.into_inner());
            if state.closing {
                #[cfg(test)]
                if decoders.iter().zip(&behind).any(|(d, b)| d.is_none() && !b.is_empty()) {
                    MISSED_BY_NOBODY.fetch_add(1, Relaxed);
                }
                return watch;
            }
            watch.taken(state.commands_waiting.len(), std::mem::take(&mut state.refused));
            left_out.over += std::mem::take(&mut state.over);
            let Some(next) = take(&mut state) else {
                continue;
            };
            next
        };
        let stream = id.stream as usize;
        let mut result = empty_result(id);
        let decoder = &mut decoders[stream];
        match job {
            Command::Activate(channels) => {
                tracing::debug!(stream, channels, "Opus stream activated");
                result.error = if decoder.is_some() {
                    ALREADY_ACTIVE
                } else if !(1..=2).contains(&channels) {
                    E_INVALIDARG
                } else {
                    let reused = spare[channels as usize - 1].pop().and_then(|mut d| d.reset_state().ok().map(|()| d));
                    #[cfg(test)]
                    REUSED.fetch_add(u64::from(reused.is_some()), Relaxed);
                    match reused.map_or_else(|| OpusDecoder::new(48_000, channels as usize), Ok) {
                        Ok(d) => {
                            *decoder = Some(d);
                            behind[stream].reset();
                            watch.begun(stream);
                            S_OK
                        }
                        Err(_) => E_INVALIDARG,
                    }
                };
                if result.error != S_OK {
                    watch.failed();
                }
            }
            Command::Deactivate => {
                if let Some(d) = decoder.take() {
                    spare[d.channels() - 1].push(d);
                    behind[stream].reset();
                    watch.ended(stream);
                }
                if let Some(r) = &mut repeats {
                    r.ended(stream);
                }
            }
            Command::Reset => {
                if let Some(d) = decoder {
                    let _ = d.reset_state();
                    behind[stream].reset();
                    watch.reset(stream);
                }
            }
            Command::Notify => {}
            Command::Process(command) => match decoder {
                Some(_) if stopped && lean.skip_stopped => {
                    // No frames: the stream's decoder is reset before another sound gets it, and nobody reads
                    // the output.
                    (result.input, result.input_length, result.output) = (command.input, command.input_length, command.output);
                    left_out.packet();
                }
                Some(d) => {
                    let begun = Instant::now();
                    let kept = store.as_mut().map(|s| (s, &mut behind[stream]));
                    process(d, kept, &mut pcm, options, &command, &mut result);
                    let packet = (result.error == S_OK)
                        // SAFETY: the title's packet, which was decoded just now.
                        .then(|| unsafe { std::slice::from_raw_parts(command.input, command.input_length as usize) });
                    let there = Instant::now();
                    if let (Some(r), Some(p)) = (&mut repeats, packet) {
                        r.packet(stream, p, there);
                    }
                    watch.packet(stream, asked, begun, there, packet.map(|p| (p, result.frames)));
                }
                None => {
                    result.error = INVALID_STREAM;
                    watch.failed();
                }
            },
        }
        let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        let at = (number - state.first) as usize;
        if let Some(slot) = state.results.get_mut(at) {
            *slot = Some(result);
        }
        drop(state);
        if id.options & SIGNAL != 0 && event != 0 {
            // Our event, closed only after this thread ends.
            SetEvent(event as HANDLE);
        }
        let now = Instant::now();
        watch.log(now);
        left_out.log(now);
        if let Some(r) = &mut repeats {
            r.log(now);
        }
        if let Some(s) = &mut store {
            s.log(now);
        }
    }
}

/// Time between two lines of [`LeftOut`] and of [`Repeats`].
const TOLD_EVERY: std::time::Duration = std::time::Duration::from_secs(10);

/// Packets of stopped sounds that were not decoded (`BAREMETAL_SOUND_STOPPED_SKIP`) and deactivations taken over
/// their stream's count (`BAREMETAL_SOUND_TAKE_OVER`), for a line each when there were any.
struct LeftOut {
    since: Instant,
    packets: u32,
    over: u32,
}

impl LeftOut {
    fn new(now: Instant) -> LeftOut {
        LeftOut { since: now, packets: 0, over: 0 }
    }

    fn packet(&mut self) {
        self.packets += 1;
        #[cfg(test)]
        LEFT_OUT.fetch_add(1, Relaxed);
    }

    fn log(&mut self, now: Instant) {
        if now.saturating_duration_since(self.since) < TOLD_EVERY {
            return;
        }
        if self.packets > 0 {
            tracing::info!(packets = self.packets, "audio decoder: packets of sounds the title had stopped were not decoded (BAREMETAL_SOUND_STOPPED_SKIP)");
        }
        if self.over > 0 {
            tracing::info!(ends = self.over, "audio decoder: ends of sounds over their stream's count were taken; refused, each loses the title a stream for good (BAREMETAL_SOUND_TAKE_OVER)");
        }
        *self = LeftOut::new(now);
    }
}

/// How long a packet's bytes are remembered by [`Repeats`], and the most of them.
const REPEAT_WITHIN: std::time::Duration = std::time::Duration::from_secs(60);
const REPEATS_KEPT: usize = 250_000;

/// `BAREMETAL_SOUND_REPEATS`: how many of the packets decoded had been decoded within the last minute, with the
/// same bytes. A loop and a sound played again give the same packets; a store of their samples would give them
/// without the decoder. The decoder's output also hangs on the packets before, so those whose packet before was
/// the same too are counted by themselves: only they could come from a store unchanged.
struct Repeats {
    since: Instant,
    /// A packet's bytes: when they were last decoded, and the packet before them on that stream.
    seen: std::collections::HashMap<u64, (Instant, u64)>,
    /// The last packet of each stream, 0 before its first.
    last: Vec<u64>,
    counts: RepeatCounts,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RepeatCounts {
    packets: u32,
    /// With the same bytes as one of the last minute.
    again: u32,
    /// Of those, behind the same packet as then.
    again_in_place: u32,
}

impl Repeats {
    fn new(streams: usize, now: Instant) -> Repeats {
        Repeats { since: now, seen: std::collections::HashMap::new(), last: vec![0; streams], counts: RepeatCounts::default() }
    }

    fn ended(&mut self, stream: usize) {
        self.last[stream] = 0;
    }

    fn packet(&mut self, stream: usize, bytes: &[u8], now: Instant) {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hash = DefaultHasher::new();
        bytes.hash(&mut hash);
        let this = hash.finish() | 1;
        let before = std::mem::replace(&mut self.last[stream], this);
        self.counts.packets += 1;
        if let Some(&(when, then_before)) = self.seen.get(&this)
            && now.saturating_duration_since(when) < REPEAT_WITHIN
        {
            self.counts.again += 1;
            self.counts.again_in_place += u32::from(then_before == before);
        }
        if self.seen.len() < REPEATS_KEPT || self.seen.contains_key(&this) {
            self.seen.insert(this, (now, before));
        }
    }

    /// The counts of the last ten seconds, once they are over.
    fn due(&mut self, now: Instant) -> Option<RepeatCounts> {
        if now.saturating_duration_since(self.since) < TOLD_EVERY {
            return None;
        }
        self.since = now;
        self.seen.retain(|_, (when, _)| now.saturating_duration_since(*when) < REPEAT_WITHIN);
        Some(std::mem::take(&mut self.counts)).filter(|c| c.packets > 0)
    }

    fn log(&mut self, now: Instant) {
        let Some(c) = self.due(now) else { return };
        tracing::info!(
            packets = c.packets,
            again = c.again,
            again_in_place = c.again_in_place,
            remembered = self.seen.len(),
            "sound: packets decoded in ten seconds, and those whose bytes were decoded within the minute before (BAREMETAL_SOUND_REPEATS)"
        );
    }
}

/// Packets left out as their sound was stopped.
#[cfg(test)]
static LEFT_OUT: AtomicU64 = AtomicU64::new(0);

/// Connections that ended with missed packets kept for a stream that was let go of.
#[cfg(test)]
static MISSED_BY_NOBODY: AtomicU64 = AtomicU64::new(0);

/// Activations that took a kept decoder.
#[cfg(test)]
static REUSED: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
thread_local! {
    /// Packets decoded on this thread.
    static DECODED_HERE: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

fn empty_result(id: CommandId) -> ApuResult {
    ApuResult {
        id,
        state: 0,
        state_data: 0,
        usec: 0,
        error: S_OK,
        frames: 0,
        output_length: 0,
        output: std::ptr::null_mut(),
        pitch: 1.0,
        input_length: 0,
        input: std::ptr::null(),
    }
}

/// Nanoseconds spent in [`process`] and packets it took, since [`take_decode_stats`] last read
/// them. The console's APU decodes in hardware; here it is the title's own thread that waits.
static DECODE_NS: AtomicU64 = AtomicU64::new(0);
static DECODE_PACKETS: AtomicU64 = AtomicU64::new(0);

/// The decode time (ns) and packets since the last call, for the WASAPI line once a second.
pub(crate) fn take_decode_stats() -> (u64, u64) {
    (DECODE_NS.swap(0, Relaxed), DECODE_PACKETS.swap(0, Relaxed))
}

/// Decodes one packet into the command's output buffer, keeping the frames
/// from `first_frame` on, at most `frame_count` of them.
fn process(decoder: &mut OpusDecoder, kept: Option<(&mut Store, &mut Behind)>, pcm: &mut [f32], options: u32, command: &Process, result: &mut ApuResult) {
    let started = std::time::Instant::now();
    #[cfg(test)]
    DECODED_HERE.with(|n| n.set(n.get() + 1));
    decode(decoder, kept, pcm, options, command, result);
    DECODE_NS.fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
    DECODE_PACKETS.fetch_add(1, Relaxed);
}

fn decode(decoder: &mut OpusDecoder, kept: Option<(&mut Store, &mut Behind)>, pcm: &mut [f32], options: u32, command: &Process, result: &mut ApuResult) {
    let channels = decoder.channels();
    let (input, input_length) = (command.input, command.input_length);
    let (output, output_length) = (command.output, command.output_length);
    result.input = input;
    result.input_length = input_length;
    result.output = output;
    if input.is_null() || output.is_null() || input_length == 0 {
        result.error = E_INVALIDARG;
        return;
    }
    // SAFETY: the title's packet in its connection memory.
    let packet = unsafe { std::slice::from_raw_parts(input, input_length as usize) };
    let pcm = &mut pcm[..MAX_FRAMES * channels];
    let samples = match kept {
        Some((store, behind)) => store.decode(behind, decoder, packet, MAX_FRAMES, pcm),
        None => decoder.decode(packet, MAX_FRAMES, pcm).map(|n| &pcm[..n * channels]),
    };
    let Ok(samples) = samples else {
        result.error = BAD_PACKET;
        return;
    };
    let decoded = samples.len() / channels;
    let first = (command.first_frame as usize).min(decoded);
    let frames = (decoded - first)
        .min(command.frame_count as usize)
        .min(output_length as usize / (4 * channels));
    let kept = &samples[first * channels..(first + frames) * channels];
    let bytes = frames * channels * 4;
    if bytes > 0 {
        // SAFETY: `output` is non-null and holds at least `bytes <= output_length` bytes;
        // writing raw bytes avoids requiring 4-byte alignment on the title's `*mut u8`.
        let out = unsafe { std::slice::from_raw_parts_mut(output, bytes) };
        if options & DEINTERLEAVED_OUTPUT != 0 && channels == 2 {
            let (left, right) = out.split_at_mut(frames * 4);
            let (left, _) = left.as_chunks_mut::<4>();
            let (right, _) = right.as_chunks_mut::<4>();
            for (i, frame) in kept.as_chunks::<2>().0.iter().enumerate() {
                left[i] = frame[0].to_le_bytes();
                right[i] = frame[1].to_le_bytes();
            }
        } else {
            for (dst, &sample) in out.as_chunks_mut::<4>().0.iter_mut().zip(kept) {
                *dst = sample.to_le_bytes();
            }
        }
    }
    result.frames = frames as u32;
    result.output_length = bytes as u32;
}

pub extern "system" fn XApuDequeueResult(handle: *mut Connection, out: *mut ApuResult) -> HRESULT {
    if handle.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a connection from `XApuConnect`.
    let mut state = lock(unsafe { &*handle });
    // The oldest command's result, once it has been run.
    let Some(Some(result)) = state.results.front().copied() else {
        return PENDING_RESULTS;
    };
    state.results.pop_front();
    state.first += 1;
    let stream = result.id.stream as usize;
    state.queued[stream] -= 1;
    state.dequeued = state.dequeued.wrapping_add(1);
    // SAFETY: the title passes room for one result.
    unsafe { out.write_unaligned(result) };
    S_OK
}

pub extern "system" fn XApuGetResultCount(handle: *mut Connection, total: *mut u32) -> u32 {
    if handle.is_null() {
        return 0;
    }
    // SAFETY: a connection from `XApuConnect`.
    let state = lock(unsafe { &*handle });
    if !total.is_null() {
        // SAFETY: optional out parameter.
        unsafe { total.write(state.dequeued) };
    }
    // The results that can be dequeued now: those before the first not run yet.
    state.results.iter().take_while(|r| r.is_some()).count() as u32
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "apu",
        dlls: &["xapu.dll"],
        exports: vec![
            hle_export!(XApuConnect),
            hle_export!(XApuDisconnect),
            hle_export!(XApuEnqueueCommand),
            hle_export!(XApuDequeueResult),
            hle_export!(XApuGetResultCount),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opus_pure::{Application, OpusEncoder};

    /// The next result, waiting while it is not decoded yet.
    fn dequeue(handle: *mut Connection, out: *mut ApuResult) -> HRESULT {
        let start = std::time::Instant::now();
        loop {
            let hr = XApuDequeueResult(handle, out);
            if hr != PENDING_RESULTS || start.elapsed() > std::time::Duration::from_secs(5) {
                return hr;
            }
            std::thread::yield_now();
        }
    }

    /// Waits until `count` results can be dequeued.
    fn wait_for_results(handle: *mut Connection, count: u32) {
        let start = std::time::Instant::now();
        while XApuGetResultCount(handle, std::ptr::null_mut()) < count {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "results never came");
            std::thread::yield_now();
        }
        assert_eq!(XApuGetResultCount(handle, std::ptr::null_mut()), count);
    }

    fn id(kind: u32, stream: u32) -> CommandId {
        CommandId {
            kind,
            stream,
            sequence: 7,
            options: 0,
            context: 0x1234,
        }
    }

    /// The result event is a handle the title waits on: ours on both hosts.
    #[cfg(target_vendor = "apple")]
    #[test]
    fn a_result_signals_the_connections_event() {
        use crate::host_posix::WaitForSingleObject;
        let input = ConnectInput {
            process: DECODE_OPUS,
            streams: 1,
            commands_per_stream: 2,
            memory: 0x1000,
            frames_per_output: 0,
            options: RESULT_EVENT,
        };
        let mut output = ConnectOutput {
            memory: std::ptr::null_mut(),
            result_event: std::ptr::null_mut(),
        };
        let mut handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        assert!(!output.result_event.is_null());
        assert_eq!(WaitForSingleObject(output.result_event, 0), 0x102);
        let mut notify = id(NOTIFY, 0);
        notify.options = SIGNAL;
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const notify).cast(), std::ptr::null_mut()),
            S_OK
        );
        assert_eq!(WaitForSingleObject(output.result_event, 1000), 0);
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn decodes_opus_as_the_title_drives_it() {
        assert_eq!(size_of::<ApuResult>(), 0x50);
        // 256 mono/stereo streams, two commands each, as the title connects.
        let input = ConnectInput {
            process: DECODE_OPUS,
            streams: 256,
            commands_per_stream: 2,
            memory: 0x10_4000,
            frames_per_output: 0,
            options: 1,
        };
        let mut output = ConnectOutput {
            memory: std::ptr::null_mut(),
            result_event: std::ptr::null_mut(),
        };
        let mut handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        let base = output.memory.cast::<u8>();

        let activate = Activate {
            id: id(ACTIVATE, 3),
            channels: 2,
            init_length: 0,
            init: std::ptr::null(),
            start_pitch: 1.0,
            processing_length: 0,
            processing: std::ptr::null_mut(),
        };
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const activate).cast(), std::ptr::null_mut()),
            S_OK
        );

        // A 20 ms stereo packet of a 440 Hz tone.
        let tone: Vec<f32> = (0..960 * 2)
            .map(|i| ((i / 2) as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();
        // SAFETY: inside the connection memory.
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
        let process = Process {
            id: id(PROCESS, 3),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: 960,
            input_length: n as u32,
            input: base,
            output_length: 0xf00 * 2,
            output: base.wrapping_add(0x14000),
        };
        let mut total = 0;
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const process).cast(), &mut total),
            S_OK
        );
        assert_eq!(total, 2);
        // Two results queued for stream 3: its queue is full.
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const process).cast(), &mut total),
            QUEUE_FULL
        );
        wait_for_results(handle, 2);
        // The decode is counted for the WASAPI line (other tests may decode meanwhile: at least).
        let (ns, packets) = take_decode_stats();
        assert!(packets >= 1 && ns > 0, "{packets} packets in {ns} ns");

        let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
        assert_eq!(dequeue(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let first = unsafe { result.assume_init() };
        let (kind, error, context) = (first.id.kind, first.error, first.id.context);
        assert_eq!((kind, error, context), (ACTIVATE, S_OK, 0x1234));
        assert_eq!(dequeue(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let decoded = unsafe { result.assume_init() };
        let (kind, error, frames, length) = (
            decoded.id.kind,
            decoded.error,
            decoded.frames,
            decoded.output_length,
        );
        assert_eq!((kind, error, frames, length), (PROCESS, S_OK, 960, 960 * 8));
        // SAFETY: the decoder wrote 960 stereo frames there.
        let pcm =
            unsafe { std::slice::from_raw_parts(base.wrapping_add(0x14000).cast::<f32>(), 1920) };
        let energy: f32 = pcm.iter().map(|s| s * s).sum::<f32>() / 1920.0;
        assert!(energy > 0.01, "decoded a tone, energy {energy}");
        assert_eq!(
            XApuDequeueResult(handle, result.as_mut_ptr()),
            PENDING_RESULTS
        );
        let mut dequeued = 0;
        assert_eq!(XApuGetResultCount(handle, &mut dequeued), 0);
        assert_eq!(dequeued, 2);

        // A process on a stream that was never activated fails in its result.
        let mut stray = process;
        stray.id.stream = 4;
        assert_eq!(
            XApuEnqueueCommand(handle, (&raw const stray).cast(), &mut total),
            S_OK
        );
        assert_eq!(dequeue(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let error = unsafe { result.assume_init() }.error;
        assert_eq!(error, INVALID_STREAM);
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    #[test]
    fn decodes_into_unaligned_output_interleaved_and_deinterleaved() {
        let tone: Vec<f32> = (0..960 * 2)
            .map(|i| {
                let phase = (i / 2) as f32 * std::f32::consts::TAU / 48_000.0;
                if i % 2 == 0 {
                    (phase * 440.0).sin() * 0.5
                } else {
                    (phase * 880.0).sin() * 0.25
                }
            })
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();

        for (options, deinterleaved) in [(0u32, false), (DEINTERLEAVED_OUTPUT, true)] {
            let input = ConnectInput {
                process: DECODE_OPUS,
                streams: 4,
                commands_per_stream: 4,
                memory: 0x4_0000,
                frames_per_output: 0,
                options,
            };
            let mut output = ConnectOutput {
                memory: std::ptr::null_mut(),
                result_event: std::ptr::null_mut(),
            };
            let mut handle = std::ptr::null_mut();
            assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
            let base = output.memory.cast::<u8>();

            // Invalid channel counts fail cleanly without activating the stream.
            for bad_channels in [0u32, 3, u32::MAX] {
                let bad = Activate {
                    id: id(ACTIVATE, 0),
                    channels: bad_channels,
                    init_length: 0,
                    init: std::ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: std::ptr::null_mut(),
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const bad).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(dequeue(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let err = unsafe { res.assume_init() }.error;
                assert_eq!(err, E_INVALIDARG, "channels={bad_channels}");
            }

            // Activate two identical stereo decoders so aligned and unaligned outputs match bit-for-bit.
            for stream in [0u32, 1] {
                let activate = Activate {
                    id: id(ACTIVATE, stream),
                    channels: 2,
                    init_length: 0,
                    init: std::ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: std::ptr::null_mut(),
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const activate).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(dequeue(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let err = unsafe { res.assume_init() }.error;
                assert_eq!(err, S_OK);
            }

            // SAFETY: inside the connection memory.
            unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
            let aligned_out = base.wrapping_add(0x10000);
            let unaligned_out = base.wrapping_add(0x20001); // 1 mod 4: misaligned for f32

            for (stream, out_ptr, frame_count) in [
                (0u32, aligned_out, 960u32),
                (1u32, unaligned_out, 960u32),
                (1u32, base.wrapping_add(0x30003), 0u32), // zero frames at misaligned ptr
            ] {
                let proc_cmd = Process {
                    id: id(PROCESS, stream),
                    pitch_ramp: 0.0,
                    target_pitch: 1.0,
                    first_frame: 0,
                    frame_count,
                    input_length: n as u32,
                    input: base,
                    output_length: 960 * 8,
                    output: out_ptr,
                };
                assert_eq!(
                    XApuEnqueueCommand(handle, (&raw const proc_cmd).cast(), std::ptr::null_mut()),
                    S_OK
                );
                let mut res = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(dequeue(handle, res.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let decoded = unsafe { res.assume_init() };
                let (err, frames, len) = (decoded.error, decoded.frames, decoded.output_length);
                assert_eq!((err, frames, len), (S_OK, frame_count, frame_count * 8));
            }

            // SAFETY: both output regions are inside connection memory and hold 960 * 8 bytes.
            let (aligned_bytes, unaligned_bytes) = unsafe {
                (
                    std::slice::from_raw_parts(aligned_out, 960 * 8),
                    std::slice::from_raw_parts(unaligned_out, 960 * 8),
                )
            };
            assert_eq!(
                unaligned_bytes, aligned_bytes,
                "unaligned output must match aligned output (deinterleaved={deinterleaved})"
            );
            let samples: Vec<f32> = unaligned_bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| f32::from_le_bytes(*c))
                .collect();
            let energy: f32 = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
            assert!(
                energy > 0.01,
                "expected decoded tone (deinterleaved={deinterleaved}), energy={energy}"
            );
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    /// A stream activated after another was deactivated reuses its decoder,
    /// reset: what it decodes is what a new decoder decodes.
    #[test]
    fn a_reused_decoder_decodes_as_a_new_one() {
        let tone: Vec<f32> = (0..960).map(|i| (i as f32 * 300.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.4).collect();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();
        let input = ConnectInput { process: DECODE_OPUS, streams: 2, commands_per_stream: 4, memory: 0x4_0000, frames_per_output: 0, options: 0 };
        let mut output = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        let base = output.memory.cast::<u8>();
        // SAFETY: inside the connection memory.
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
        let enqueue = |command: *const CommandId| {
            assert_eq!(XApuEnqueueCommand(handle, command, std::ptr::null_mut()), S_OK);
            let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
            assert_eq!(dequeue(handle, result.as_mut_ptr()), S_OK);
            // SAFETY: written by `XApuDequeueResult`.
            let error = unsafe { result.assume_init() }.error;
            assert_eq!(error, S_OK);
        };
        let activate = |stream| Activate { id: id(ACTIVATE, stream), channels: 1, init_length: 0, init: std::ptr::null(), start_pitch: 1.0, processing_length: 0, processing: std::ptr::null_mut() };
        let decode_into = |stream, at: usize| {
            let process = Process { id: id(PROCESS, stream), pitch_ramp: 0.0, target_pitch: 1.0, first_frame: 0, frame_count: 960, input_length: n as u32, input: base, output_length: 960 * 4, output: base.wrapping_add(at) };
            enqueue((&raw const process).cast());
            // SAFETY: 960 mono frames were written there.
            unsafe { std::slice::from_raw_parts(base.wrapping_add(at).cast::<f32>(), 960) }.to_vec()
        };
        // Stream 0 decodes twice, so its decoder holds state from a packet.
        let first = activate(0);
        enqueue((&raw const first).cast());
        let fresh = decode_into(0, 0x10000);
        decode_into(0, 0x11000);
        let deactivate = id(DEACTIVATE, 0);
        enqueue((&raw const deactivate).cast());
        let reused = REUSED.load(Relaxed);
        let second = activate(1);
        enqueue((&raw const second).cast());
        assert!(REUSED.load(Relaxed) > reused, "the next activation takes the kept decoder");
        assert_eq!(decode_into(1, 0x12000), fresh, "the reused decoder kept state");
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    /// A packet for a stream that was not activated, and a command more than
    /// the stream's queue holds, are both in the count for the log.
    #[test]
    fn a_refused_command_is_counted() {
        let input = ConnectInput { process: DECODE_OPUS, streams: 1, commands_per_stream: 2, memory: 0x1000, frames_per_output: 0, options: 0 };
        let mut output = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut handle = std::ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        let memory = output.memory.cast::<u8>();
        let process = Process { id: id(PROCESS, 0), pitch_ramp: 0.0, target_pitch: 1.0, first_frame: 0, frame_count: 960, input_length: 1, input: memory, output_length: 64, output: memory };
        let give = |command: *const CommandId| XApuEnqueueCommand(handle, command, std::ptr::null_mut());
        for expected in [S_OK, S_OK, QUEUE_FULL] {
            assert_eq!(give((&raw const process).cast()), expected);
        }
        let answer = || {
            let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
            assert_eq!(dequeue(handle, result.as_mut_ptr()), S_OK);
            // SAFETY: written by `XApuDequeueResult`.
            unsafe { result.assume_init() }.error
        };
        assert_eq!((answer(), answer()), (INVALID_STREAM, INVALID_STREAM));
        // The thread looks at what was refused as it takes the next command.
        let notify = id(NOTIFY, 0);
        assert_eq!(give(&raw const notify), S_OK);
        assert_eq!(answer(), S_OK);
        // SAFETY: a connection from `XApuConnect`, used by this thread alone.
        let connection = unsafe { &mut *handle };
        lock(connection).closing = true;
        connection.shared.work.notify_all();
        let mut watch = connection.decoder.take().unwrap().join().unwrap();
        let counts = watch.due(Instant::now() + std::time::Duration::from_secs(10)).unwrap();
        assert_eq!((counts.packets, counts.bad, counts.refused), (0, 2, 1));
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    /// A packet is decoded on the connection's own thread, not the title's:
    /// its result is pending until then. That thread asks for its class.
    #[test]
    fn packets_decode_off_the_title_thread() {
        let tone: Vec<f32> = (0..960).map(|i| (i as f32 * 500.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.3).collect();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();
        let input = ConnectInput { process: DECODE_OPUS, streams: 1, commands_per_stream: 2, memory: 0x1_0000, frames_per_output: 0, options: 0 };
        let mut output = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut handle = std::ptr::null_mut();
        let classed = crate::thread_class::SOUND_DECODERS.load(Relaxed);
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), S_OK);
        let base = output.memory.cast::<u8>();
        // SAFETY: inside the connection memory.
        unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, n) };
        let activate = Activate { id: id(ACTIVATE, 0), channels: 1, init_length: 0, init: std::ptr::null(), start_pitch: 1.0, processing_length: 0, processing: std::ptr::null_mut() };
        let process = Process { id: id(PROCESS, 0), pitch_ramp: 0.0, target_pitch: 1.0, first_frame: 0, frame_count: 960, input_length: n as u32, input: base, output_length: 960 * 4, output: base.wrapping_add(0x8000) };
        assert_eq!(XApuEnqueueCommand(handle, (&raw const activate).cast(), std::ptr::null_mut()), S_OK);
        assert_eq!(XApuEnqueueCommand(handle, (&raw const process).cast(), std::ptr::null_mut()), S_OK);
        let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
        assert_eq!(dequeue(handle, result.as_mut_ptr()), S_OK);
        assert_eq!(dequeue(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written by `XApuDequeueResult`.
        let decoded = unsafe { result.assume_init() };
        let (kind, error, frames) = (decoded.id.kind, decoded.error, decoded.frames);
        assert_eq!((kind, error, frames), (PROCESS, S_OK, 960));
        assert_eq!(DECODED_HERE.with(std::cell::Cell::get), 0, "decoded on the enqueuing thread");
        assert!(crate::thread_class::SOUND_DECODERS.load(Relaxed) > classed);
        // The thread's own count for the log has the packet.
        // SAFETY: a connection from `XApuConnect`, used by this thread alone.
        let connection = unsafe { &mut *handle };
        lock(connection).closing = true;
        connection.shared.work.notify_all();
        let mut watch = connection.decoder.take().unwrap().join().unwrap();
        let counts = watch.due(Instant::now() + std::time::Duration::from_secs(10)).unwrap();
        assert_eq!((counts.streams, counts.begun, counts.packets, counts.bad, counts.refused), (1, 1, 1, 0, 0));
        assert!(counts.busy > std::time::Duration::ZERO && counts.busy <= counts.longest && counts.waiting >= 1);
        assert_eq!(XApuDisconnect(handle), S_OK);
    }

    /// A 20 ms mono packet of a tone, as the title's sounds are.
    fn tone_packet(hz: f32) -> Vec<u8> {
        let tone: Vec<f32> = (0..960).map(|i| (i as f32 * hz * std::f32::consts::TAU / 48_000.0).sin() * 0.4).collect();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let n = encoder.encode(&tone, 960, &mut packet).unwrap();
        packet[..n].to_vec()
    }

    fn connected(streams: u32, per_stream: u32, lean: Lean) -> (*mut Connection, *mut u8) {
        let input = ConnectInput { process: DECODE_OPUS, streams, commands_per_stream: per_stream, memory: 0x10_4000, frames_per_output: 0, options: 1 };
        let mut output = ConnectOutput { memory: std::ptr::null_mut(), result_event: std::ptr::null_mut() };
        let mut handle = std::ptr::null_mut();
        assert_eq!(connect(&input, &mut output, &mut handle, lean), S_OK);
        (handle, output.memory.cast())
    }

    fn activation(stream: u32) -> Activate {
        Activate { id: id(ACTIVATE, stream), channels: 1, init_length: 0, init: std::ptr::null(), start_pitch: 1.0, processing_length: 0, processing: std::ptr::null_mut() }
    }

    fn result_of(handle: *mut Connection) -> ApuResult {
        let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
        assert_eq!(dequeue(handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written by `XApuDequeueResult`.
        unsafe { result.assume_init() }
    }

    /// The title stops a sound while a packet of it still waits for the decoder: with the switch that packet is
    /// not decoded and its place in the memory is not written;
    /// the result still comes, in its turn, and the stream's next sound decodes as on a new decoder. Without the
    /// switch the packet is decoded as before.
    #[test]
    fn a_packet_of_a_sound_stopped_behind_it_is_not_decoded() {
        let packet = tone_packet(700.0);
        for skip in [true, false] {
            let (handle, base) = connected(4, 2, Lean { skip_stopped: skip, ..Lean::default() });
            // SAFETY: inside the connection memory.
            unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, packet.len()) };
            let give = |command: *const CommandId| assert_eq!(XApuEnqueueCommand(handle, command, std::ptr::null_mut()), S_OK);
            let packet_into = |stream, at: usize| Process { id: id(PROCESS, stream), pitch_ramp: 0.0, target_pitch: 1.0, first_frame: 0, frame_count: 960, input_length: packet.len() as u32, input: base, output_length: 960 * 4, output: base.wrapping_add(at) };
            let samples = |at: usize| {
                // SAFETY: 960 mono frames inside the connection memory.
                unsafe { std::slice::from_raw_parts(base.wrapping_add(at).cast::<f32>(), 960) }.to_vec()
            };
            // What a new decoder makes of the packet, on stream 1.
            let (first, fresh_packet) = (activation(1), packet_into(1, 0x20000));
            give((&raw const first).cast());
            give((&raw const fresh_packet).cast());
            assert_eq!((result_of(handle).error, { result_of(handle).frames }), (S_OK, 960));
            let fresh = samples(0x20000);
            assert!(fresh.iter().any(|s| s.abs() > 0.01));

            let begin = activation(0);
            give((&raw const begin).cast());
            assert_eq!({ result_of(handle).error }, S_OK);
            let left_out = LEFT_OUT.load(Relaxed);
            {
                // Both under one lock, so the thread sees the packet with its sound's end behind it.
                // SAFETY: a connection from `XApuConnect`.
                let connection = unsafe { &*handle };
                let mut state = lock(connection);
                let now = Instant::now();
                file(&mut state, 2, id(PROCESS, 0), Command::Process(packet_into(0, 0x30000)), now).unwrap();
                file(&mut state, 2, id(DEACTIVATE, 0), Command::Deactivate, now).unwrap();
                drop(state);
                connection.shared.work.notify_one();
            }
            let (stopped, end) = (result_of(handle), result_of(handle));
            let (kind, error, frames, length, input, output) = (stopped.id.kind, stopped.error, stopped.frames, stopped.output_length, stopped.input, stopped.output);
            assert_eq!((kind, error, input, output), (PROCESS, S_OK, base.cast_const(), base.wrapping_add(0x30000)));
            let (kind, error) = (end.id.kind, end.error);
            assert_eq!((kind, error), (DEACTIVATE, S_OK));
            if skip {
                assert_eq!((frames, length), (0, 0), "a packet of a stopped sound was decoded");
                assert!(samples(0x30000).iter().all(|s| *s == 0.0), "its output was written");
                assert_eq!(LEFT_OUT.load(Relaxed), left_out + 1);
            } else {
                assert_eq!((frames, length, samples(0x30000) == fresh), (960, 960 * 4, true));
            }
            // The stream's next sound: its decoder is as new, whether the last packet went through it or not.
            let (again, next) = (activation(0), packet_into(0, 0x40000));
            give((&raw const again).cast());
            give((&raw const next).cast());
            assert_eq!((result_of(handle).error, { result_of(handle).frames }), (S_OK, 960));
            assert_eq!(samples(0x40000), fresh);
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    /// The title plays a sound again, on the same stream after a reset or an end and on another one: with the store its packets
    /// are not decoded again, without it they are, and the title gets the same samples.
    #[test]
    fn a_sound_played_again_is_not_decoded_again() {
        for (store_mb, hz) in [(24usize, 1234.5f32), (0, 987.6)] {
            let packet = tone_packet(hz);
            let (handle, base) = connected(4, 2, Lean { store_mb, ..Lean::default() });
            // SAFETY: inside the connection memory.
            unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, packet.len()) };
            let give = |command: *const CommandId| {
                assert_eq!(XApuEnqueueCommand(handle, command, std::ptr::null_mut()), S_OK);
                assert_eq!({ result_of(handle).error }, S_OK);
            };
            // Three packets, of which the title leaves out some of the frames, as after a jump.
            let play = |stream: u32| -> Vec<Vec<u32>> {
                (0..3u32)
                    .map(|i| {
                        let at = base.wrapping_add(0x20001);
                        let process = Process { id: id(PROCESS, stream), pitch_ramp: 0.0, target_pitch: 1.0, first_frame: 312 * (i % 2), frame_count: 960, input_length: packet.len() as u32, input: base, output_length: 960 * 4, output: at };
                        give((&raw const process).cast());
                        // SAFETY: the frames asked for, inside the connection memory.
                        let bytes = unsafe { std::slice::from_raw_parts(at, (960 - 312 * (i as usize % 2)) * 4) };
                        bytes.as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b)).collect()
                    })
                    .collect()
            };
            let (first, second, reset, end) = (activation(0), activation(1), id(RESET, 0), id(DEACTIVATE, 0));
            give((&raw const first).cast());
            let fresh = play(0);
            assert_ne!(fresh[0], fresh[2]);
            assert!(!sound_store::was_given(&packet));
            give(&raw const reset);
            assert_eq!(play(0), fresh);
            assert_eq!(sound_store::was_given(&packet), store_mb > 0);
            // The next sound of the stream has nothing to do with what its decoder missed.
            give(&raw const end);
            give((&raw const first).cast());
            assert_eq!(play(0), fresh);
            give((&raw const second).cast());
            assert_eq!(play(1), fresh);
            // What its decoder missed goes with a sound, not with the next one of its stream.
            give(&raw const end);
            assert_eq!(XApuDisconnect(handle), S_OK);
            assert_eq!(MISSED_BY_NOBODY.load(Relaxed), 0);
        }
    }

    /// All at once, as the phone has it: a sound that plays from the store is stopped with a packet waiting, that packet is
    /// left out, and the end comes over the stream's count. What its decoder had missed goes with it: the next sound of
    /// the stream begins from the store too and then has a packet of its own, which its decoder can only decode right
    /// when it catches up on that sound's packets and no others.
    #[test]
    fn a_stopped_sound_from_the_store_leaves_nothing_for_the_next_one() {
        let packets = [311.0f32, 523.7, 834.1, 1371.3].map(tone_packet);
        let place = |i: usize| i * 0x1000;
        let set_up = |lean: Lean| {
            let (handle, base) = connected(4, 2, lean);
            for (i, p) in packets.iter().enumerate() {
                // SAFETY: inside the connection memory, each packet in its own place.
                unsafe { std::ptr::copy_nonoverlapping(p.as_ptr(), base.wrapping_add(place(i)), p.len()) };
            }
            (handle, base)
        };
        let packet = |base: *mut u8, stream: u32, i: usize| Process { id: id(PROCESS, stream), pitch_ramp: 0.0, target_pitch: 1.0, first_frame: 0, frame_count: 960, input_length: packets[i].len() as u32, input: base.wrapping_add(place(i)), output_length: 960 * 4, output: base.wrapping_add(0x20000) };
        let begin = |handle, stream: u32| {
            let first = activation(stream);
            assert_eq!(XApuEnqueueCommand(handle, (&raw const first).cast(), std::ptr::null_mut()), S_OK);
            assert_eq!({ result_of(handle).error }, S_OK);
        };
        let play = |handle, base: *mut u8, stream: u32, which: &[usize]| -> Vec<Vec<u32>> {
            let one = |&i: &usize| {
                let process = packet(base, stream, i);
                assert_eq!(XApuEnqueueCommand(handle, (&raw const process).cast(), std::ptr::null_mut()), S_OK);
                let result = result_of(handle);
                assert_eq!((result.error, { result.frames }), (S_OK, 960));
                // SAFETY: 960 mono frames inside the connection memory.
                unsafe { std::slice::from_raw_parts(base.wrapping_add(0x20000).cast::<u32>(), 960) }.to_vec()
            };
            which.iter().map(one).collect()
        };
        // What the decoder alone makes of the sounds.
        let (plain, base) = set_up(Lean::default());
        begin(plain, 0);
        let long = play(plain, base, 0, &[0, 1, 2, 0]);
        begin(plain, 1);
        let other = play(plain, base, 1, &[3, 2, 1]);
        assert_eq!(XApuDisconnect(plain), S_OK);

        let (handle, base) = set_up(Lean { skip_stopped: true, repeats: true, take_over: true, store_mb: 24 });
        // Both sounds are in the store, but for the last packet of the second.
        begin(handle, 1);
        assert_eq!(play(handle, base, 1, &[0, 1, 2, 0]), long);
        begin(handle, 2);
        assert_eq!(play(handle, base, 2, &[3, 2]), other[..2]);
        // The first one on another stream, all from the store: its decoder has missed two packets.
        begin(handle, 0);
        assert_eq!(play(handle, base, 0, &[0, 1]), long[..2]);
        {
            // Two packets that wait fill the count of 2, and the end comes over it, all under one lock.
            // SAFETY: a connection from `XApuConnect`.
            let connection = unsafe { &*handle };
            let mut state = lock(connection);
            let now = Instant::now();
            for i in [2, 0] {
                file(&mut state, 2, id(PROCESS, 0), Command::Process(packet(base, 0, i)), now).unwrap();
            }
            file(&mut state, 2, id(DEACTIVATE, 0), Command::Deactivate, now).unwrap();
            drop(state);
            connection.shared.work.notify_one();
        }
        for (kind, frames) in [(PROCESS, 0), (PROCESS, 0), (DEACTIVATE, 0)] {
            let result = result_of(handle);
            assert_eq!(({ result.id.kind }, result.error, { result.frames }), (kind, S_OK, frames));
        }
        // The next sound of the stream: two packets from the store, then one that nobody has decoded behind these.
        begin(handle, 0);
        assert_eq!(play(handle, base, 0, &[3, 2, 1]), other);
        assert_eq!(XApuDisconnect(handle), S_OK);
        assert_eq!(MISSED_BY_NOBODY.load(Relaxed), 0);
    }

    /// All that is done for the phone's decoder at once, over a long random run of sounds that begin, loop, are reset and
    /// are stopped with a packet waiting: each packet is, bit for bit, what a decoder without any of it makes of it.
    #[test]
    fn a_long_random_run_of_sounds_is_what_the_plain_decoder_makes_of_it() {
        const STREAMS: usize = 6;
        const PLACE: usize = 0x1000;
        let packets: Vec<Vec<u8>> = (0..12).map(|i| tone_packet(211.0 + 137.3 * i as f32).to_vec()).collect();
        let run = |lean: Lean, seed: u64| -> (Vec<Option<Vec<u32>>>, u32) {
            let (handle, base) = connected(STREAMS as u32, 2, lean);
            for (i, p) in packets.iter().enumerate() {
                // SAFETY: inside the connection memory, each packet in its own place.
                unsafe { std::ptr::copy_nonoverlapping(p.as_ptr(), base.wrapping_add(i * PLACE), p.len()) };
            }
            let packet = |stream: usize, i: usize| Process {
                id: id(PROCESS, stream as u32),
                pitch_ramp: 0.0,
                target_pitch: 1.0,
                first_frame: 0,
                frame_count: 960,
                input_length: packets[i].len() as u32,
                input: base.wrapping_add(i * PLACE),
                output_length: 960 * 4,
                output: base.wrapping_add(0x20000 + stream * 0x2000),
            };
            let give = |command: *const CommandId| assert_eq!(XApuEnqueueCommand(handle, command, std::ptr::null_mut()), S_OK);
            let only = |kind, stream: usize| {
                // SAFETY: a connection from `XApuConnect`.
                let connection = unsafe { &*handle };
                let job = if kind == RESET { Command::Reset } else { Command::Deactivate };
                file(&mut lock(connection), 2, id(kind, stream as u32), job, Instant::now()).unwrap();
                connection.shared.work.notify_one();
            };
            let mut seed = seed;
            let mut random = move |below: usize| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (seed >> 9) as usize % below
            };
            // The title's sounds, and which one each stream plays, and how far it is.
            let sounds: Vec<Vec<usize>> = (0..8).map(|_| (0..2 + random(5)).map(|_| random(12)).collect()).collect();
            let mut playing = [None::<(usize, usize)>; STREAMS];
            let (mut heard, mut left_out) = (Vec::new(), 0);
            for _ in 0..1500 {
                let s = random(STREAMS);
                let Some((sound, at)) = playing[s] else {
                    let begin = activation(s as u32);
                    give((&raw const begin).cast());
                    assert_eq!({ result_of(handle).error }, S_OK);
                    playing[s] = Some((random(sounds.len()), 0));
                    continue;
                };
                match random(16) {
                    0 => {
                        only(RESET, s);
                        assert_eq!({ result_of(handle).error }, S_OK);
                        playing[s] = Some((sound, 0));
                    }
                    1 => {
                        only(DEACTIVATE, s);
                        assert_eq!({ result_of(handle).error }, S_OK);
                        playing[s] = None;
                    }
                    2 => {
                        // Stopped with a packet waiting: nobody hears that one.
                        let waits = packet(s, sounds[sound][at]);
                        give((&raw const waits).cast());
                        only(DEACTIVATE, s);
                        let last = result_of(handle);
                        assert_eq!((last.id.kind, last.error), (PROCESS, S_OK));
                        left_out += u32::from({ last.frames } == 0);
                        assert_eq!({ result_of(handle).id.kind }, DEACTIVATE);
                        playing[s] = None;
                        heard.push(None);
                    }
                    _ => {
                        let next = packet(s, sounds[sound][at]);
                        give((&raw const next).cast());
                        let result = result_of(handle);
                        assert_eq!((result.error, { result.frames }), (S_OK, 960));
                        // SAFETY: 960 mono frames inside the connection memory.
                        heard.push(Some(unsafe { std::slice::from_raw_parts(base.wrapping_add(0x20000 + s * 0x2000).cast::<u32>(), 960) }.to_vec()));
                        playing[s] = Some((sound, (at + 1) % sounds[sound].len()));
                    }
                }
            }
            assert_eq!(XApuDisconnect(handle), S_OK);
            (heard, left_out)
        };
        for seed in 1..=6u64 {
            let seed = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let (plain, none) = run(Lean::default(), seed);
            assert_eq!(none, 0);
            // A store of 24 MB, as on the phone, and one so small that it gives up sounds all the time.
            for store_mb in [24, 1] {
                let (lean, _) = run(Lean { skip_stopped: true, repeats: true, take_over: true, store_mb }, seed);
                let other = plain.iter().zip(&lean).position(|(a, b)| a != b);
                assert_eq!((plain.len(), other), (lean.len(), None), "seed {seed:#x}, store of {store_mb} MB");
            }
        }
        assert_eq!(MISSED_BY_NOBODY.load(Relaxed), 0);
    }

    /// What a connection of so many streams shares before its first command.
    fn idle(streams: usize, take_over: bool) -> State {
        State { streams, queued: vec![0; streams], results: VecDeque::new(), first: 0, commands_waiting: VecDeque::new(), commands: 0, dequeued: 0, refused: 0, stopping: vec![0; streams], take_over, over: 0, closing: false }
    }

    /// Only a packet with its own stream's deactivation behind it is one of a stopped sound: not one of another
    /// stream, not one of the stream's next sound, and no command but a packet.
    #[test]
    fn only_packets_in_front_of_their_streams_end_are_of_a_stopped_sound() {
        let mut state = idle(3, false);
        let packet = |stream| Command::Process(Process { id: id(PROCESS, stream), pitch_ramp: 0.0, target_pitch: 1.0, first_frame: 0, frame_count: 960, input_length: 0, input: std::ptr::null(), output_length: 0, output: std::ptr::null_mut() });
        let now = Instant::now();
        // Stream 0: a packet, its end, the next sound with a packet, its end. Stream 1 goes on. Stream 2 only ends.
        let commands = [
            (0, Command::Activate(1), false),
            (0, packet(0), true),
            (1, packet(1), false),
            (0, Command::Deactivate, false),
            (0, Command::Activate(1), false),
            (0, Command::Notify, false),
            (0, packet(0), true),
            (2, Command::Deactivate, false),
            (0, Command::Deactivate, false),
            (0, Command::Activate(1), false),
            (0, packet(0), false),
            (1, packet(1), false),
        ];
        let stopped: Vec<bool> = commands.iter().map(|c| c.2).collect();
        for (stream, job, _) in commands {
            file(&mut state, 16, id(0, stream), job, now).unwrap();
        }
        assert_eq!(state.stopping, [2, 0, 1]);
        let taken: Vec<bool> = std::iter::from_fn(|| take(&mut state)).map(|t| t.4).collect();
        assert_eq!(taken, stopped);
        assert_eq!(state.stopping, [0, 0, 0]);
        // A refused command is not counted as waiting.
        state.queued[1] = 2;
        assert_eq!(file(&mut state, 2, id(DEACTIVATE, 1), Command::Deactivate, now), Err(QUEUE_FULL));
        assert_eq!(state.stopping, [0, 0, 0]);
    }

    /// The decoder is behind: a packet of a sound still waits when the title resets the stream and then lets the
    /// sound go, three commands on a stream it connected two for. Refused, the deactivation never gives its result,
    /// which alone gives the title its stream and the packet's place back. With the switch it is taken: every
    /// result comes in its turn and the stream's next sound decodes as on a new decoder. Without it the command is
    /// refused as before, and counted.
    #[test]
    fn a_sounds_end_over_its_streams_count_is_taken_on_request() {
        let packet = tone_packet(700.0);
        for take_over in [true, false] {
            let (handle, base) = connected(4, 2, Lean { take_over, ..Lean::default() });
            // SAFETY: inside the connection memory.
            unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, packet.len()) };
            let give = |command: *const CommandId| assert_eq!(XApuEnqueueCommand(handle, command, std::ptr::null_mut()), S_OK);
            let packet_into = |stream, at: usize| Process { id: id(PROCESS, stream), pitch_ramp: 0.0, target_pitch: 1.0, first_frame: 0, frame_count: 960, input_length: packet.len() as u32, input: base, output_length: 960 * 4, output: base.wrapping_add(at) };
            let samples = |at: usize| {
                // SAFETY: 960 mono frames inside the connection memory.
                unsafe { std::slice::from_raw_parts(base.wrapping_add(at).cast::<f32>(), 960) }.to_vec()
            };
            let (first, fresh_packet) = (activation(1), packet_into(1, 0x20000));
            give((&raw const first).cast());
            give((&raw const fresh_packet).cast());
            assert_eq!((result_of(handle).error, { result_of(handle).frames }), (S_OK, 960));
            let fresh = samples(0x20000);

            let begin = activation(0);
            give((&raw const begin).cast());
            assert_eq!({ result_of(handle).error }, S_OK);
            let end = {
                // All under one lock, as with a decoder that has not come to the first of them yet.
                // SAFETY: a connection from `XApuConnect`.
                let connection = unsafe { &*handle };
                let mut state = lock(connection);
                let now = Instant::now();
                file(&mut state, 2, id(PROCESS, 0), Command::Process(packet_into(0, 0x30000)), now).unwrap();
                file(&mut state, 2, id(RESET, 0), Command::Reset, now).unwrap();
                let end = file(&mut state, 2, id(DEACTIVATE, 0), Command::Deactivate, now);
                assert_eq!((state.over, state.refused, state.queued[0]), if take_over { (1, 0, 3) } else { (0, 1, 2) });
                // A second reset stays refused, and there is a most even for an end.
                state.queued[3] = 2;
                assert_eq!(file(&mut state, 2, id(RESET, 3), Command::Reset, now), Err(QUEUE_FULL));
                state.queued[3] = MOST_PER_STREAM;
                assert_eq!(file(&mut state, 2, id(DEACTIVATE, 3), Command::Deactivate, now), Err(QUEUE_FULL));
                state.queued[3] = 0;
                drop(state);
                connection.shared.work.notify_one();
                end
            };
            let kinds = |n: usize| -> Vec<(u32, HRESULT)> { (0..n).map(|_| result_of(handle)).map(|r| (r.id.kind, r.error)).collect() };
            if take_over {
                assert_eq!(end, Ok(()));
                assert_eq!(kinds(3), [(PROCESS, S_OK), (RESET, S_OK), (DEACTIVATE, S_OK)]);
                // The title has its stream back: the next sound on it begins and decodes as on a new decoder.
                let (again, next) = (activation(0), packet_into(0, 0x40000));
                give((&raw const again).cast());
                give((&raw const next).cast());
                assert_eq!((result_of(handle).error, { result_of(handle).frames }), (S_OK, 960));
                assert_eq!(samples(0x40000), fresh);
            } else {
                assert_eq!(end, Err(QUEUE_FULL));
                assert_eq!(kinds(2), [(PROCESS, S_OK), (RESET, S_OK)]);
                // No third result ever comes: to the title the stream stays one that is going.
                wait_for_results(handle, 0);
                let mut none = std::mem::MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(handle, none.as_mut_ptr()), PENDING_RESULTS);
            }
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    /// The title's own bookkeeping of its streams and places (+0x4eaa840, +0x4eaa940, +0x4eaa9b0, +0x4f20a60) over
    /// a decoder that is up to some blocks behind, with sounds that are reset and let go at any moment. With the
    /// switch no stream and no place is ever lost, none is given to another sound while a packet of it waits, and
    /// a packet is only left out when the title has let its sound go. Without it streams are lost.
    ///
    /// A sound that goes on is not reset twice at once here: the title resets it where its loop begins again
    /// (+0x48387), and it comes there only with nothing waiting (+0x4e6421c). One that is stopped may be.
    #[test]
    fn the_title_keeps_its_streams_and_places_with_a_late_decoder() {
        const STREAMS: usize = 24;
        const PLACES: usize = 12;
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Is {
            Free,
            Activating,
            Resetting,
            Going,
            Idle,
            Full,
        }
        /// Streams and places the title has at the end of a run, and the ends that were taken over the count.
        fn run(take_over: bool, seed: u64) -> (usize, usize, u32) {
            let mut seed = seed;
            let mut random = move |below: u64| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed % below
            };
            let mut state = idle(STREAMS, take_over);
            let mut is = [Is::Free; STREAMS];
            let mut place: [Option<usize>; STREAMS] = [None; STREAMS];
            let mut free: Vec<usize> = (0..PLACES).collect();
            // A voice that has asked for a packet asks again only when it has got it.
            let mut asked = [false; STREAMS];
            let now = Instant::now();
            for block in 0..4_000 {
                let ending = block >= 3_900;
                // The decoder does some of what waits, or nothing for a while; at the end all of it.
                let steps = if ending { 1_000 } else { [0, 0, 1, 3, 8, 40][random(6) as usize] };
                for _ in 0..steps {
                    let Some((number, id, job, _, stopped)) = take(&mut state) else { break };
                    let stream = id.stream as usize;
                    if let Command::Process(p) = job {
                        assert!(!stopped || is[stream] == Is::Going, "a packet the title still wants is left out");
                        assert_eq!(place[stream], Some(p.first_frame as usize), "the packet's place was given away before it was decoded");
                    }
                    let at = (number - state.first) as usize;
                    state.results[at] = Some(empty_result(id));
                }
                // The title takes the results at the start of a block (+0x4eaa840).
                while let Some(Some(result)) = state.results.front().copied() {
                    state.results.pop_front();
                    state.first += 1;
                    let (kind, s) = (result.id.kind, result.id.stream as usize);
                    state.queued[s] -= 1;
                    match (kind, is[s]) {
                        (DEACTIVATE, _) => {
                            free.extend(place[s].take());
                            (is[s], asked[s]) = (Is::Free, false);
                        }
                        (ACTIVATE, Is::Activating) => is[s] = Is::Idle,
                        (RESET, Is::Resetting) => {
                            free.extend(place[s].take());
                            is[s] = Is::Idle;
                        }
                        (PROCESS, Is::Idle) => is[s] = Is::Full,
                        _ => {}
                    }
                }
                // It mixes: each voice is let go, reset, read or fed.
                for s in 0..STREAMS {
                    let mut give = |kind, job| {
                        let _ = file(&mut state, 2, id(kind, s as u32), job, now);
                    };
                    match is[s] {
                        Is::Free if !ending => {
                            give(ACTIVATE, Command::Activate(1));
                            is[s] = Is::Activating;
                        }
                        Is::Free | Is::Going => {}
                        _ if random(20) == 0 || ending => {
                            // Most are stopped, which resets them; some have come to their end.
                            if random(4) != 0 {
                                give(RESET, Command::Reset);
                            }
                            give(DEACTIVATE, Command::Deactivate);
                            is[s] = Is::Going;
                        }
                        Is::Idle | Is::Full if random(6) == 0 => {
                            give(RESET, Command::Reset);
                            (is[s], asked[s]) = (Is::Resetting, false);
                        }
                        Is::Full => {
                            free.extend(place[s].take());
                            (is[s], asked[s]) = (Is::Idle, false);
                        }
                        Is::Idle if !asked[s] && place[s].is_none() => {
                            let Some(p) = free.pop() else { continue };
                            (place[s], asked[s]) = (Some(p), true);
                            give(PROCESS, Command::Process(Process { id: id(PROCESS, s as u32), pitch_ramp: 0.0, target_pitch: 1.0, first_frame: p as u32, frame_count: 960, input_length: 0, input: std::ptr::null(), output_length: 0, output: std::ptr::null_mut() }));
                        }
                        _ => {}
                    }
                }
            }
            (is.iter().filter(|i| **i == Is::Free).count(), free.len(), state.over)
        }
        for seed in 1..=40u64 {
            let (streams, places, over) = run(true, seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            assert_eq!((streams, places), (STREAMS, PLACES), "seed {seed}");
            assert!(over > 0, "seed {seed}: no end came over the count");
        }
        let (streams, places, _) = run(false, 0x9E37_79B9_7F4A_7C15);
        assert!(streams < STREAMS && places < PLACES, "refused ends lost no stream: {streams} streams, {places} places");
    }

    /// A loop gives its packets again behind the same ones; the same packet in another place is told from that;
    /// what is older than a minute is new again.
    #[test]
    fn packets_decoded_before_are_counted() {
        let start = Instant::now();
        let at = |ms: u64| start + std::time::Duration::from_millis(ms);
        let mut repeats = Repeats::new(2, start);
        let play = |repeats: &mut Repeats, stream: usize, from: u64, packets: &[u8]| {
            for (i, p) in packets.iter().enumerate() {
                repeats.packet(stream, &[*p, 9, 9], at(from + 20 * i as u64));
            }
        };
        play(&mut repeats, 0, 0, &[1, 2, 3, 4]);
        assert_eq!(repeats.counts, RepeatCounts { packets: 4, again: 0, again_in_place: 0 });
        // The loop once more: its first packet now follows its last, the rest follow as they did.
        play(&mut repeats, 0, 80, &[1, 2, 3, 4]);
        assert_eq!(repeats.counts, RepeatCounts { packets: 8, again: 4, again_in_place: 3 });
        // And again: now the first follows the last as it did the time before.
        play(&mut repeats, 0, 160, &[1, 2, 3, 4]);
        assert_eq!(repeats.counts, RepeatCounts { packets: 12, again: 8, again_in_place: 7 });
        // Another stream plays two of the packets, each behind another packet than before.
        play(&mut repeats, 1, 240, &[2, 4]);
        assert_eq!(repeats.counts, RepeatCounts { packets: 14, again: 10, again_in_place: 7 });
        repeats.ended(1);
        play(&mut repeats, 1, 300, &[7, 7]);
        assert_eq!(repeats.counts, RepeatCounts { packets: 16, again: 11, again_in_place: 7 });
        assert_eq!(repeats.due(at(9_999)), None);
        assert_eq!(repeats.due(at(10_000)), Some(RepeatCounts { packets: 16, again: 11, again_in_place: 7 }));
        assert_eq!(repeats.due(at(20_000)), None, "nothing was decoded");
        // After more than a minute the packets are not remembered.
        play(&mut repeats, 0, 70_000, &[1, 2]);
        assert_eq!(repeats.counts, RepeatCounts { packets: 2, again: 0, again_in_place: 0 });
        repeats.due(at(140_000));
        assert!(repeats.seen.is_empty());
    }

    /// Not a test: the core time of the title's sound packets for a scene with 235 voices, as the title drives
    /// the decoder (256 streams, 128 places, one packet of a voice at a time, results taken every 256 samples).
    ///
    /// `cargo test --release -p baremetal-hle --lib -- --ignored --nocapture core_time_of_235_voices`
    ///
    /// In the environment (names of this measurement, no switches): `OPUS_BENCH_PACKETS=<file>`: packets of the
    /// title's own files instead of made ones (`OPKT`, a count, then for each sound a byte of channels, two
    /// unused, a count and its packets, each behind its length in two bytes). `OPUS_BENCH_VOICES`, `_SECONDS`,
    /// `_LIFE_MS` (a voice's mean life, 0 = it never ends) and `_LATE` (the decoder has its work done, and
    /// results are taken, only every so many blocks: a decoder that is behind by up to that).
    #[test]
    #[ignore = "a measurement"]
    fn core_time_of_235_voices() {
        let number = |name: &str, default: u64| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default);
        let (voices, seconds) = (number("OPUS_BENCH_VOICES", 235) as usize, number("OPUS_BENCH_SECONDS", 10));
        let (life_ms, late) = (number("OPUS_BENCH_LIFE_MS", 0), number("OPUS_BENCH_LATE", 1).max(1));
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        // The sounds: the title's own, or tones with noise at the title's rate of bits.
        let sounds: Vec<Vec<Vec<u8>>> = match std::env::var("OPUS_BENCH_PACKETS") {
            Ok(path) => {
                let d = std::fs::read(path).unwrap();
                assert_eq!(&d[..4], b"OPKT");
                let mut at = 8;
                (0..u32::from_le_bytes(d[4..8].try_into().unwrap()))
                    .map(|_| {
                        let (channels, count) = (d[at], u32::from_le_bytes(d[at + 3..at + 7].try_into().unwrap()));
                        at += 7;
                        let packets: Vec<Vec<u8>> = (0..count)
                            .map(|_| {
                                let len = u16::from_le_bytes([d[at], d[at + 1]]) as usize;
                                at += 2 + len;
                                d[at - len..at].to_vec()
                            })
                            .collect();
                        (channels == 1).then_some(packets)
                    })
                    .flatten()
                    .collect()
            }
            Err(_) => (0..24)
                .map(|n| {
                    let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
                    encoder.bitrate_bps = 48_000;
                    let hz = 90.0 + 37.0 * n as f32;
                    (0..150)
                        .map(|p| {
                            let pcm: Vec<f32> = (0..960)
                                .map(|i| {
                                    let t = (p * 960 + i) as f32 / 48_000.0;
                                    let noise = (random() >> 40) as f32 / (1u64 << 24) as f32 - 0.5;
                                    0.3 * (t * hz * std::f32::consts::TAU).sin() + 0.1 * (t * hz * 5.3).sin() + 0.2 * noise
                                })
                                .collect();
                            let mut packet = [0u8; 1500];
                            let n = encoder.encode(&pcm, 960, &mut packet).unwrap();
                            packet[..n].to_vec()
                        })
                        .collect()
                })
                .collect(),
        };
        assert!(!sounds.is_empty());
        #[derive(Clone, Copy, PartialEq)]
        enum Stream {
            Free,
            Activating,
            Idle,
            Decoding(usize),
            Stopping,
        }
        struct Voice {
            stream: usize,
            sound: usize,
            packet: usize,
            ahead: i64,
            ends: u64,
        }
        for skip in [false, true] {
            let (handle, base) = connected(256, 2, Lean { skip_stopped: skip, ..Lean::default() });
            let mut streams = [Stream::Free; 256];
            let mut places: Vec<usize> = (0..128).rev().collect();
            let mut playing: Vec<Voice> = Vec::new();
            let (mut calls, mut packets, mut left_out, mut dry) = (std::time::Duration::ZERO, 0u64, 0u64, 0u64);
            let _ = take_decode_stats();
            let (cpu_before, began) = (thread_time(handle), Instant::now());
            let rounds = seconds * 48_000 / 256;
            for round in 0..rounds {
                let call = Instant::now();
                // Results, as the title takes them at the start of a block.
                if round % late == 0 {
                    for _ in 0..XApuGetResultCount(handle, std::ptr::null_mut()) {
                        let mut result = std::mem::MaybeUninit::<ApuResult>::zeroed();
                        assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), S_OK);
                        // SAFETY: written by `XApuDequeueResult`.
                        let result = unsafe { result.assume_init() };
                        let (kind, stream, frames) = (result.id.kind, result.id.stream as usize, result.frames);
                        match (kind, streams[stream]) {
                            (DEACTIVATE, _) => streams[stream] = Stream::Free,
                            (_, Stream::Stopping) => {
                                if kind == PROCESS {
                                    left_out += u64::from(frames == 0);
                                }
                            }
                            (ACTIVATE, _) => streams[stream] = Stream::Idle,
                            (PROCESS, Stream::Decoding(place)) => {
                                places.push(place);
                                streams[stream] = Stream::Idle;
                                if let Some(v) = playing.iter_mut().find(|v| v.stream == stream) {
                                    v.ahead += i64::from(frames);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                // Sounds that end are let go, with whatever waits for them; their places are free at once.
                playing.retain(|v| {
                    if v.ends > round {
                        return true;
                    }
                    if let Stream::Decoding(place) = streams[v.stream] {
                        places.push(place);
                    }
                    let end = id(DEACTIVATE, v.stream as u32);
                    assert_eq!(XApuEnqueueCommand(handle, &raw const end, std::ptr::null_mut()), S_OK);
                    streams[v.stream] = Stream::Stopping;
                    false
                });
                while playing.len() < voices {
                    let Some(stream) = streams.iter().position(|s| *s == Stream::Free) else { break };
                    let begin = activation(stream as u32);
                    assert_eq!(XApuEnqueueCommand(handle, (&raw const begin).cast(), std::ptr::null_mut()), S_OK);
                    streams[stream] = Stream::Activating;
                    let life = if life_ms == 0 { u64::MAX / 2 } else { 1 + random() % (2 * life_ms * 48 / 256) };
                    let sound = (random() % sounds.len() as u64) as usize;
                    playing.push(Voice { stream, sound, packet: (random() % sounds[sound].len() as u64) as usize, ahead: 0, ends: round + life });
                }
                // The block is mixed: every voice gives 256 samples, and asks for its next packet while its ring
                // of 240 ms has room for one.
                for v in &mut playing {
                    dry += u64::from(v.ahead < 256 && streams[v.stream] != Stream::Activating);
                    v.ahead = (v.ahead - 256).max(0);
                    if streams[v.stream] != Stream::Idle || v.ahead > 11_520 - 960 {
                        continue;
                    }
                    let Some(place) = places.pop() else { continue };
                    let bytes = &sounds[v.sound][v.packet];
                    v.packet = (v.packet + 1) % sounds[v.sound].len();
                    // SAFETY: the place's 640 bytes of the connection memory, as the title lays it out.
                    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), base.add(place * 0x280), bytes.len().min(0x280)) };
                    let process = Process { id: id(PROCESS, v.stream as u32), pitch_ramp: 0.0, target_pitch: 1.0, first_frame: 0, frame_count: 960, input_length: bytes.len().min(0x280) as u32, input: base.wrapping_add(place * 0x280), output_length: 0xf00, output: base.wrapping_add(0x14000 + place * 0x1e00) };
                    assert_eq!(XApuEnqueueCommand(handle, (&raw const process).cast(), std::ptr::null_mut()), S_OK);
                    streams[v.stream] = Stream::Decoding(place);
                    packets += 1;
                }
                calls += call.elapsed();
                // A decoder that keeps up has all of it done before the next block; one that is behind has it
                // done only when the title looks again.
                // SAFETY: a connection from `XApuConnect`.
                while round % late == late - 1 && lock(unsafe { &*handle }).results.iter().any(Option::is_none) {
                    std::thread::yield_now();
                }
            }
            let (wall, cpu) = (began.elapsed(), thread_time(handle).zip(cpu_before).map(|(a, b)| a - b));
            let (decode_ns, decoded) = take_decode_stats();
            let per = |d: std::time::Duration| d.as_secs_f64() * 1000.0 / seconds as f64;
            println!(
                "{voices} voices, {seconds} s of sound, stopped packets {}: {:.0} packets a second asked, {decoded} decoded, {left_out} left out, {dry} dry blocks | decoding {:.1} ms a second of sound ({:.1} us a packet), the decoder's thread {} ms, the title's calls {:.1} ms | took {:.1} s",
                if skip { "left out" } else { "decoded" },
                packets as f64 / seconds as f64,
                decode_ns as f64 / 1e6 / seconds as f64,
                decode_ns as f64 / 1e3 / decoded.max(1) as f64,
                cpu.map_or("?".into(), |c| format!("{:.1}", per(c))),
                per(calls),
                wall.as_secs_f64()
            );
            assert_eq!(XApuDisconnect(handle), S_OK);
        }
    }

    /// The processor time the connection's decoding thread has had, where the system tells it.
    fn thread_time(handle: *mut Connection) -> Option<std::time::Duration> {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            unsafe extern "system" {
                fn GetThreadTimes(thread: *mut c_void, created: *mut u64, ended: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
            }
            // SAFETY: a connection from `XApuConnect`, whose thread runs.
            let thread = unsafe { &*handle }.decoder.as_ref()?.as_raw_handle();
            let (mut created, mut ended, mut kernel, mut user) = (0u64, 0u64, 0u64, 0u64);
            // SAFETY: the thread's handle, and four counts of 100 ns to write.
            (unsafe { GetThreadTimes(thread.cast(), &mut created, &mut ended, &mut kernel, &mut user) } != 0)
                .then(|| std::time::Duration::from_nanos((kernel + user) * 100))
        }
        #[cfg(not(windows))]
        {
            let _ = handle;
            None
        }
    }
}
