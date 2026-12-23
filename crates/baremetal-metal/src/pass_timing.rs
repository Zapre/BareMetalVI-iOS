//! `BAREMETAL_PASS_TIMING=1`: GPU time per pass (#460), off by default.
//!
//! The host otherwise times whole command buffers (`GPUEndTime - GPUStartTime`), so a slow pass in
//! a world frame cannot be told from the others. With the switch, each compute, render and blit pass
//! of a submission gets two timestamp samples, at the start and the end of its encoder, through its
//! pass descriptor (`sampleBufferAttachments`; Apple GPUs sample at stage boundaries only, not
//! between dispatches or draws). One `MTLCounterSampleBuffer` per command buffer holds them; when
//! the command buffer completes, they are resolved and each pass's time is added to its key: the
//! names of its pipelines (or their addresses) and its dispatch or draw count. About every 10
//! seconds one `pass timing` line lists the passes that took the most GPU time since the last line,
//! with the total, the share of the command buffers' own GPU time that the passes cover and the
//! command buffers not sampled. A `pass timing by program` line follows: every timed pass's time
//! added to its programs (a pass of several programs is shared among them by dispatch or draw
//! count, an estimate), the longest first, with the share of the passes' time they hold.
//! A third line, `pass workload`, groups every resolved pass by kind, rendering extent or
//! compute work. Each field is a pass count and GPU milliseconds for the same reporting window.
//! Each axis partitions the whole of its pass kind. Adding across axes would count it twice.
//!
//! A device without timestamp counters at stage boundaries logs that once and times nothing. A
//! submission split into pieces (`BAREMETAL_PASSES_PER_BUFFER`), one whose sample buffer could not
//! be made and one the GPU failed are not timed: they are the `not sampled` count.
//!
//! `BAREMETAL_PASS_SPANS=1` also writes every timed pass's start and end, by key, to `pass-spans.txt`
//! (`Documents` in an app, else the temporary folder; [`baremetal_core::spans`] has the format). Its `C`
//! lines hold the device's CPU and GPU clocks and `mach_absolute_time`, read together, so that the passes
//! can be laid beside a trace of the system: the power readings say what a pass costs in joules, which its
//! time does not (passes that mostly wait take next to nothing).
//!
//! GPU timestamps are converted to nanoseconds by the device's own correlation of its GPU and CPU
//! clocks (`sampleTimestamps:gpuTimestamp:`), taken when timing starts and again at each line.

use std::collections::HashMap;
use std::fmt::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSRange;
use objc2_metal::*;

/// How often a `pass timing` line is logged.
const EVERY: Duration = Duration::from_secs(10);
/// How many passes a line names.
const TOP: usize = 12;
/// How many programs the `by program` line names.
const TOP_PROGRAMS: usize = 40;
/// Where `pass-spans.txt` stops growing: about half an hour of a world's passes.
const SPANS_LIMIT: usize = 128 << 20;

type Spans = Arc<Mutex<baremetal_core::spans::Spans<std::io::BufWriter<std::fs::File>>>>;

/// The file for `BAREMETAL_PASS_SPANS`, begun anew; `None` when the switch is off or it cannot be made.
fn spans_file() -> Option<Spans> {
    if !baremetal_core::env_on("BAREMETAL_PASS_SPANS") {
        return None;
    }
    let path = baremetal_core::sandbox::documents().unwrap_or_else(std::env::temp_dir).join("pass-spans.txt");
    match std::fs::File::create(&path) {
        Ok(f) => {
            tracing::info!("pass timing: each pass's start and end goes to {}", path.display());
            Some(Arc::new(Mutex::new(baremetal_core::spans::Spans::new(std::io::BufWriter::new(f), SPANS_LIMIT))))
        }
        Err(e) => {
            tracing::warn!("pass timing: no {}: {e}", path.display());
            None
        }
    }
}

/// Whether the switch is on.
pub(crate) fn asked() -> bool {
    asked_value(std::env::var("BAREMETAL_PASS_TIMING").ok().as_deref())
}

/// Whether the switch is on for `v`, its value: anything but unset, empty or `0`. A value meant as
/// an interval or a repeat count (`=12`) turns it on rather than off without a word.
fn asked_value(v: Option<&str>) -> bool {
    v.is_some_and(|v| !matches!(v.trim(), "" | "0"))
}

/// Facts already available at encode time. A render extent is the intersection Metal renders
/// into, even if the attachments are different sizes. None denotes a pass without attachments.
/// Neither the viewport nor the number of fragments shaded follows from the extent.
#[derive(Clone, Copy)]
enum Work {
    Render(Option<(usize, usize)>),
    Compute(Compute),
    Blit,
}

/// Counts submitted dispatches. Indirect records can be gated off on the GPU. A missing
/// buffer-only proof leaves access unknown. The barrier count covers the final boundaries
/// between dispatches, excluding internal gate synchronization and encoder fences.
#[derive(Clone, Copy, Default)]
struct Compute {
    dispatches: usize,
    indirect: usize,
    buffers: usize,
    barriers: usize,
    groups: usize,
    threads: usize,
}

impl Compute {
    /// Only direct dispatches expose their dimensions here. Never inspect indirect buffers.
    /// Very large counts saturate into the last bin, including products beyond usize.
    fn direct_volume(&mut self, groups: [usize; 3], threads: [usize; 3]) {
        let n = groups.into_iter().fold(1usize, usize::saturating_mul);
        self.groups = self.groups.saturating_add(n);
        self.threads = self.threads.saturating_add(threads.into_iter().fold(n, usize::saturating_mul));
    }

    fn record(&mut self, indirect: bool, buffer_only: bool, barrier: bool) {
        self.dispatches += 1;
        self.indirect += usize::from(indirect);
        self.buffers += usize::from(buffer_only);
        self.barriers += usize::from(barrier);
    }
}

#[derive(Clone, Copy, Default)]
struct Bin {
    passes: u64,
    ticks: u64,
}

impl Bin {
    fn add(&mut self, ticks: u64) {
        self.passes += 1;
        self.ticks += ticks;
    }
}

/// Fixed bins avoid changing the existing top-pass keys, ranking or sample count.
#[derive(Default)]
struct Breakdown {
    kind: [Bin; 3],
    extent: [Bin; 8],
    dispatches: [Bin; 5],
    arguments: [Bin; 3],
    access: [Bin; 3],
    barriers: [Bin; 5],
    groups: [Bin; 7],
    threads: [Bin; 7],
}

impl Breakdown {
    fn add(&mut self, work: Work, ticks: u64) {
        match work {
            Work::Render(size) => {
                self.kind[0].add(ticks);
                let bin = match size {
                    Some((640, 360)) => 0,
                    Some((1280, 720)) => 1,
                    Some((1920, 1080)) => 2,
                    Some((3840, 2160)) => 3,
                    Some((2048, 2048)) => 4,
                    Some((4096, 4096)) => 5,
                    Some(_) => 6,
                    None => 7,
                };
                self.extent[bin].add(ticks);
            }
            Work::Compute(c) => {
                self.kind[1].add(ticks);
                let n = c.dispatches;
                let composition = |k| if k == 0 { 0 } else if k == n { 1 } else { 2 };
                self.dispatches[[4, 32, 127, 512].partition_point(|&limit| n > limit)].add(ticks);
                self.arguments[composition(c.indirect)].add(ticks);
                // Pass times cannot be divided between direct and indirect work.
                // Keep the full time of a mixed pass in its own bin on both axes.
                let volume = |n: usize, limits: [usize; 4]| match composition(c.indirect) {
                    0 => limits.partition_point(|&limit| n > limit),
                    1 => 5,
                    _ => 6,
                };
                self.groups[volume(c.groups, [16, 256, 4096, 65536])].add(ticks);
                self.threads[volume(c.threads, [1024, 16384, 262144, 4194304])].add(ticks);
                self.access[composition(c.buffers)].add(ticks);
                self.barriers[[0, 4, 32, 127].partition_point(|&limit| c.barriers > limit)].add(ticks);
            }
            Work::Blit => self.kind[2].add(ticks),
        }
    }

    fn report(&self, ns_per_tick: f64) -> String {
        fn axis<const N: usize>(out: &mut String, name: &str, bins: &[Bin; N], labels: [&str; N], unit: f64) {
            for (bin, label) in bins.iter().zip(labels) {
                if bin.passes != 0 {
                    let ms = bin.ticks as f64 * unit;
                    let _ = write!(out, " {name}.{label}={}/{ms:.3}", bin.passes);
                }
            }
        }
        let unit = ns_per_tick / 1e6;
        let mut out = String::from("passes/ms");
        axis(&mut out, "kind", &self.kind, ["render", "compute", "blit"], unit);
        let sizes = ["640x360", "1280x720", "1920x1080", "3840x2160", "2048x2048", "4096x4096", "other", "targetless"];
        axis(&mut out, "extent", &self.extent, sizes, unit);
        axis(&mut out, "dispatches", &self.dispatches, ["1-4", "5-32", "33-127", "128-512", "513+"], unit);
        axis(&mut out, "args", &self.arguments, ["direct", "indirect", "mixed"], unit);
        axis(&mut out, "access", &self.access, ["unknown", "buffers", "mixed"], unit);
        axis(&mut out, "barriers", &self.barriers, ["0", "1-4", "5-32", "33-127", "128+"], unit);
        axis(&mut out, "groups", &self.groups, ["0-16", "17-256", "257-4096", "4097-65536", "65537+", "indirect", "mixed"], unit);
        axis(&mut out, "threads", &self.threads, ["0-1024", "1025-16384", "16385-262144", "262145-4194304", "4194305+", "indirect", "mixed"], unit);
        out
    }
}

/// What the timed passes added up to since the last line.
#[derive(Default)]
pub(crate) struct Totals {
    breakdown: Breakdown,
    /// Per key: passes seen, GPU ticks.
    passes: HashMap<String, (u64, u64)>,
    /// Per program: dispatches or draws, GPU ticks (its share of each pass).
    programs: HashMap<String, (u64, f64)>,
    /// GPU ticks of the passes of several programs, shared among them by count.
    shared: u64,
    /// The command buffers' own GPU time (seconds) and how many there were.
    buffers: (f64, u64),
    /// Command buffers not sampled.
    unsampled: u64,
    since: Option<Instant>,
}

impl Totals {
    /// Adds one timed pass of `ticks`.
    fn add(&mut self, key: &Key, ticks: u64) {
        self.breakdown.add(key.work, ticks);
        let e = self.passes.entry(key.text.clone()).or_default();
        e.0 += 1;
        e.1 += ticks;
        let all = key.programs.iter().map(|p| p.1).sum::<usize>().max(1) as f64;
        if key.programs.len() > 1 {
            self.shared += ticks;
        }
        for (name, n) in &key.programs {
            let share = ticks as f64 * *n as f64 / all;
            match self.programs.get_mut(name) {
                Some(e) => *e = (e.0 + *n as u64, e.1 + share),
                None => {
                    self.programs.insert(name.clone(), (*n as u64, share));
                }
            }
        }
    }
}

/// Counts a command buffer not sampled.
fn unsampled(totals: &Mutex<Totals>) {
    totals.lock().unwrap_or_else(std::sync::PoisonError::into_inner).unsampled += 1;
}

/// Timing for one device.
pub(crate) struct PassTiming {
    set: Retained<ProtocolObject<dyn MTLCounterSet>>,
    totals: Arc<Mutex<Totals>>,
    spans: Option<Spans>,
    /// The device's CPU (ns) and GPU clocks when timing started.
    start: (u64, u64),
}

/// Two clocks read together: CPU in nanoseconds, GPU in its ticks.
fn clocks(dev: &ProtocolObject<dyn MTLDevice>) -> (u64, u64) {
    let (mut cpu, mut gpu) = (0u64, 0u64);
    // SAFETY: both pointers are valid for one write each.
    unsafe {
        dev.sampleTimestamps_gpuTimestamp(std::ptr::NonNull::from(&mut cpu), std::ptr::NonNull::from(&mut gpu))
    };
    (cpu, gpu)
}

/// The device's clocks and the system's own, for `pass-spans.txt`.
fn write_clocks(spans: &Spans, dev: &ProtocolObject<dyn MTLDevice>) {
    unsafe extern "C" {
        safe fn mach_absolute_time() -> u64;
    }
    let ((cpu, gpu), mach) = (clocks(dev), mach_absolute_time());
    let mut s = spans.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    s.clocks(&[cpu, gpu, mach]);
    s.flush();
}

impl PassTiming {
    /// Timing on `dev` if the switch is on and the device can sample timestamps at stage
    /// boundaries; otherwise `None` (logged once when the switch is on).
    pub(crate) fn new(dev: &ProtocolObject<dyn MTLDevice>) -> Option<PassTiming> {
        if !asked() {
            return None;
        }
        Self::on(dev)
    }

    /// [`Self::new`] whatever the switch says.
    pub(crate) fn on(dev: &ProtocolObject<dyn MTLDevice>) -> Option<PassTiming> {
        if !dev.supportsCounterSampling(MTLCounterSamplingPoint::AtStageBoundary) {
            tracing::warn!("pass timing: this GPU samples no counters at stage boundaries; nothing is timed");
            return None;
        }
        // SAFETY: a static string of the framework.
        let wanted = unsafe { MTLCommonCounterSetTimestamp };
        let sets = dev.counterSets()?;
        let set = (0..sets.count()).map(|i| sets.objectAtIndex(i)).find(|s| s.name().to_string() == wanted.to_string());
        let Some(set) = set else {
            tracing::warn!("pass timing: this GPU has no timestamp counter set; nothing is timed");
            return None;
        };
        tracing::info!("pass timing: on (BAREMETAL_PASS_TIMING); a line about every {}s", EVERY.as_secs());
        let (start, spans) = (clocks(dev), spans_file());
        if let Some(s) = &spans {
            write_clocks(s, dev);
        }
        Some(PassTiming { set, totals: Arc::default(), spans, start })
    }

    /// A sample buffer for a command buffer of `passes` passes.
    pub(crate) fn samples(&self, dev: &ProtocolObject<dyn MTLDevice>, passes: usize) -> Option<Samples> {
        if passes == 0 {
            return None;
        }
        let d = MTLCounterSampleBufferDescriptor::new();
        d.setCounterSet(Some(&self.set));
        d.setStorageMode(MTLStorageMode::Shared);
        // SAFETY: two samples per pass; Metal checks the count against its own limit.
        unsafe { d.setSampleCount(2 * passes) };
        let buf = match dev.newCounterSampleBufferWithDescriptor_error(&d) {
            Ok(b) => b,
            Err(e) => {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| tracing::warn!("pass timing: no sample buffer: {}", e.localizedDescription()));
                self.unsampled();
                return None;
            }
        };
        Some(Samples { buf, keys: Vec::new(), cap: passes })
    }

    /// Counts a command buffer not sampled (a submission split into pieces, say).
    pub(crate) fn unsampled(&self) {
        unsampled(&self.totals);
    }

    /// Each key's passes and GPU ticks since the last line, and the command buffers counted.
    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> (Vec<(String, u64, u64)>, u64) {
        let t = self.totals.lock().unwrap();
        (t.passes.iter().map(|(k, &(n, ticks))| (k.clone(), n, ticks)).collect(), t.buffers.1)
    }

    /// What to move into a command buffer's completed handler.
    pub(crate) fn sink(&self, dev: &Retained<ProtocolObject<dyn MTLDevice>>) -> Sink {
        Sink { totals: self.totals.clone(), spans: self.spans.clone(), dev: dev.clone(), start: self.start }
    }
}

/// The samples of one command buffer's passes, in order.
pub(crate) struct Samples {
    buf: Retained<ProtocolObject<dyn MTLCounterSampleBuffer>>,
    keys: Vec<Key>,
    cap: usize,
}

impl Samples {
    /// The start and end sample indices of the next pass, named `key`; `None` when full.
    fn next(&mut self, key: Key) -> Option<(usize, usize)> {
        if self.keys.len() >= self.cap {
            return None;
        }
        let n = self.keys.len();
        self.keys.push(key);
        Some((2 * n, 2 * n + 1))
    }

    /// A compute pass descriptor that samples the next pass.
    pub(crate) fn compute(
        &mut self,
        key: Key,
        dispatch_type: MTLDispatchType,
    ) -> Option<Retained<MTLComputePassDescriptor>> {
        let (a, b) = self.next(key)?;
        let d = MTLComputePassDescriptor::computePassDescriptor();
        d.setDispatchType(dispatch_type);
        // SAFETY: index 0 of the attachment array always exists; the indices are inside the buffer.
        unsafe {
            let s = d.sampleBufferAttachments().objectAtIndexedSubscript(0);
            s.setSampleBuffer(Some(&self.buf));
            s.setStartOfEncoderSampleIndex(a);
            s.setEndOfEncoderSampleIndex(b);
        }
        Some(d)
    }

    /// A blit pass descriptor that samples the next pass.
    pub(crate) fn blit(&mut self, key: Key) -> Option<Retained<MTLBlitPassDescriptor>> {
        let (a, b) = self.next(key)?;
        let d = MTLBlitPassDescriptor::blitPassDescriptor();
        // SAFETY: as for `compute`.
        unsafe {
            let s = d.sampleBufferAttachments().objectAtIndexedSubscript(0);
            s.setSampleBuffer(Some(&self.buf));
            s.setStartOfEncoderSampleIndex(a);
            s.setEndOfEncoderSampleIndex(b);
        }
        Some(d)
    }

    /// Samples the next pass, a render pass described by `d`: from the start of its vertex stage
    /// to the end of its fragment stage.
    pub(crate) fn render(&mut self, d: &MTLRenderPassDescriptor, key: Key) {
        let Some((a, b)) = self.next(key) else { return };
        // SAFETY: as for `compute`; the stages not named take no sample.
        unsafe {
            let s = d.sampleBufferAttachments().objectAtIndexedSubscript(0);
            s.setSampleBuffer(Some(&self.buf));
            s.setStartOfVertexSampleIndex(a);
            s.setEndOfVertexSampleIndex(MTLCounterDontSample);
            s.setStartOfFragmentSampleIndex(MTLCounterDontSample);
            s.setEndOfFragmentSampleIndex(b);
        }
    }

    /// Each sampled pass's key, and its start and end in GPU ticks (a pass whose samples did not resolve is left
    /// out).
    fn resolve(&self) -> Vec<(&Key, u64, u64)> {
        let n = self.keys.len();
        if n == 0 {
            return Vec::new();
        }
        // SAFETY: the range is inside the buffer, which the completed command buffer wrote.
        let Some(data) = (unsafe { self.buf.resolveCounterRange(NSRange::new(0, 2 * n)) }) else {
            return Vec::new();
        };
        let bytes = data.to_vec();
        let at = |i: usize| bytes.get(8 * i..8 * i + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()));
        self.keys
            .iter()
            .enumerate()
            .filter_map(|(i, k)| {
                let (a, b) = (at(2 * i)?, at(2 * i + 1)?);
                // An omitted or failed sample reads 0 or `MTLCounterErrorValue` (all ones).
                // A sample that went backwards is dropped, never subtracted.
                (a != 0 && b != u64::MAX && b >= a).then_some((k, a, b))
            })
            .collect()
    }
}

/// Adds a completed command buffer's passes to the totals, and logs a line when one is due.
pub(crate) struct Sink {
    totals: Arc<Mutex<Totals>>,
    spans: Option<Spans>,
    dev: Retained<ProtocolObject<dyn MTLDevice>>,
    start: (u64, u64),
}

impl Sink {
    pub(crate) fn add(&self, samples: &Samples, buffer_gpu_seconds: f64) {
        let times = samples.resolve();
        if let Some(s) = &self.spans {
            let mut s = s.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            for (k, a, b) in &times {
                s.span(*a, *b, &k.text);
            }
        }
        let mut t = self.totals.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for (k, a, b) in times {
            t.add(k, b - a);
        }
        t.buffers.0 += buffer_gpu_seconds;
        t.buffers.1 += 1;
        let since = *t.since.get_or_insert_with(Instant::now);
        if since.elapsed() < EVERY {
            return;
        }
        let ns_per_tick = ns_per_tick(self.start, clocks(&self.dev));
        let (line, programs) = report(&t, ns_per_tick);
        let breakdown = t.breakdown.report(ns_per_tick);
        *t = Totals { since: Some(Instant::now()), ..Totals::default() };
        drop(t);
        if let Some(s) = &self.spans {
            write_clocks(s, &self.dev);
        }
        tracing::info!("pass timing: {line}");
        tracing::info!("pass timing by program: {programs}");
        tracing::info!("pass workload: {breakdown}");
    }

    /// Counts a command buffer not sampled (one the GPU failed).
    pub(crate) fn unsampled(&self) {
        unsampled(&self.totals);
    }
}

/// Nanoseconds per GPU tick from two readings of both clocks (1 when the GPU clock did not move).
fn ns_per_tick(a: (u64, u64), b: (u64, u64)) -> f64 {
    let (cpu, gpu) = (b.0.saturating_sub(a.0), b.1.saturating_sub(a.1));
    if gpu == 0 { 1.0 } else { cpu as f64 / gpu as f64 }
}

/// The lines for `t`: the total, the share of command-buffer time, the command buffers not sampled,
/// then the top passes; and the programs, longest first.
fn report(t: &Totals, ns_per_tick: f64) -> (String, String) {
    let ms = |ticks: f64| ticks * ns_per_tick / 1e6;
    let mut passes: Vec<(&String, u64, f64)> = t.passes.iter().map(|(k, &(n, ticks))| (k, n, ms(ticks as f64))).collect();
    passes.sort_by(|a, b| b.2.total_cmp(&a.2));
    let total: f64 = passes.iter().map(|p| p.2).sum();
    let buffers_ms = t.buffers.0 * 1e3;
    let share = if buffers_ms > 0.0 { 100.0 * total / buffers_ms } else { 0.0 };
    let mut line = format!(
        "{:.1} ms in {} passes over {} command buffers ({:.1} ms, {share:.0}% covered), {} not sampled; top:",
        total,
        passes.iter().map(|p| p.1).sum::<u64>(),
        t.buffers.1,
        buffers_ms,
        t.unsampled
    );
    for (k, n, ms) in passes.iter().take(TOP) {
        line.push_str(&format!(" [{ms:.2} ms x{n}: {k}]"));
    }
    let mut programs: Vec<(&String, u64, f64)> = t.programs.iter().map(|(k, &(n, ticks))| (k, n, ms(ticks))).collect();
    programs.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.0.cmp(b.0)));
    let named: f64 = programs.iter().take(TOP_PROGRAMS).map(|p| p.2).sum();
    let pct = |part: f64| if total > 0.0 { 100.0 * part / total } else { 0.0 };
    let mut by = format!(
        "{} programs; the top {} hold {:.0}% of {total:.1} ms; {:.0}% is from passes of several programs, shared by count:",
        programs.len(),
        programs.len().min(TOP_PROGRAMS),
        pct(named),
        pct(ms(t.shared as f64)),
    );
    for (k, n, ms) in programs.iter().take(TOP_PROGRAMS) {
        by.push_str(&format!(" [{ms:.2} ms x{n}: {k}]"));
    }
    (line, by)
}

/// What a pass is filed under: its key, and its programs with their dispatch or draw counts.
pub(crate) struct Key {
    text: String,
    programs: Vec<(String, usize)>,
    work: Work,
}

pub(crate) fn blit_key(ops: usize) -> Key {
    key(Work::Blit, ops, &[])
}

pub(crate) fn render_key(draws: usize, pipes: &[(String, usize)], extent: Option<(usize, usize)>) -> Key {
    key(Work::Render(extent), draws, pipes)
}

/// Reuse the existing pipeline tally traversal. The caller has already planned the dispatches
/// and their barriers. No new Metal queries, encoder splits or indirect-buffer reads.
pub(crate) fn compute_key(
    active: &[(&crate::backend::Dispatch<'_, crate::metal::Metal>, crate::backend::BarrierBefore)],
    barriers_enabled: bool,
    pipe_name: impl Fn(usize) -> String,
) -> Key {
    let mut c = Compute::default();
    let ids = tally(active.iter().map(|(d, before)| {
        c.record(d.indirect.is_some(), d.heap_access.buffer_only, barriers_enabled && before.is_set());
        if d.indirect.is_none() {
            c.direct_volume(d.groups, d.threads_per_group);
        }
        Retained::as_ptr(&d.pipeline.0) as *const u8 as usize
    }));
    let pipes: Vec<_> = ids.into_iter().map(|(k, n)| (pipe_name(k), n)).collect();
    key(Work::Compute(c), c.dispatches, &pipes)
}

/// Preserve the original text keys. A blit or a render pass that only clears is filed under
/// its kind as a program.
fn key(work: Work, count: usize, pipes: &[(String, usize)]) -> Key {
    let (kind, what) = match work {
        Work::Render(_) => ("render", "draws"),
        Work::Compute(_) => ("compute", "dispatches"),
        Work::Blit => ("blit", "ops"),
    };
    let mut k = format!("{kind} {count} {what}");
    for (name, n) in pipes.iter().take(4) {
        k.push_str(&format!(" {name}x{n}"));
    }
    if pipes.len() > 4 {
        k.push_str(&format!(" +{}", pipes.len() - 4));
    }
    let programs = if pipes.is_empty() { vec![(format!("{kind} (no pipeline)"), 1)] } else { pipes.to_vec() };
    Key { text: k, programs, work }
}

/// Counts the distinct values of `ids`, in first-seen order.
pub(crate) fn tally(ids: impl Iterator<Item = usize>) -> Vec<(usize, usize)> {
    let mut seen: Vec<(usize, usize)> = Vec::new();
    for k in ids {
        match seen.iter_mut().find(|(p, _)| *p == k) {
            Some((_, n)) => *n += 1,
            None => seen.push((k, 1)),
        }
    }
    seen
}

#[cfg(test)]
mod tests {
    use super::*;

    fn direct(dispatches: usize, pipes: &[(String, usize)]) -> Key {
        let c = Compute { dispatches, ..Compute::default() };
        key(Work::Compute(c), dispatches, pipes)
    }

    #[test]
    fn the_switch_is_on_for_any_value_but_zero() {
        assert!(!asked_value(None), "unset is off");
        assert!(!asked_value(Some("")), "empty is off");
        assert!(!asked_value(Some("0")), "0 is off");
        assert!(!asked_value(Some(" 0 ")), "0 with spaces is off");
        assert!(asked_value(Some("1")), "1 is on");
        assert!(asked_value(Some("12")), "a value meant as a count is on, not silently off");
        assert!(asked_value(Some("true")), "any other value is on");
    }

    #[test]
    fn the_report_ranks_passes_by_time_and_shares_the_buffers_time() {
        let mut t = Totals::default();
        let slow = direct(1, &[("slow".into(), 1)]);
        t.add(&slow, 1_500_000);
        t.add(&slow, 1_500_000);
        t.add(&blit_key(1), 1_000_000);
        t.buffers = (0.008, 2);
        t.unsampled = 3;
        let (line, _) = report(&t, 1.0);
        assert!(
            line.starts_with("4.0 ms in 3 passes over 2 command buffers (8.0 ms, 50% covered), 3 not sampled"),
            "{line}"
        );
        let slow = line.find("slowx1").unwrap();
        let blit = line.find("blit 1 ops").unwrap();
        assert!(slow < blit, "the longest first: {line}");
    }

    #[test]
    fn every_pass_adds_to_its_programs_shared_by_count() {
        let mut t = Totals::default();
        // 4 ms over 3 dispatches of a and 1 of b; then 2 ms of b alone; then a 1 ms blit.
        t.add(&direct(4, &[("a".into(), 3), ("b".into(), 1)]), 4_000_000);
        t.add(&direct(2, &[("b".into(), 2)]), 2_000_000);
        t.add(&blit_key(5), 1_000_000);
        let (_, by) = report(&t, 1.0);
        assert!(
            by.starts_with("3 programs; the top 3 hold 100% of 7.0 ms; 57% is from passes of several programs"),
            "{by}"
        );
        let a = by.find("[3.00 ms x3: a]").expect(&by);
        let b = by.find("[3.00 ms x3: b]").expect(&by);
        let blit = by.find("[1.00 ms x1: blit (no pipeline)]").expect(&by);
        assert!(a < b && b < blit, "the longest first, ties by name: {by}");
    }

    #[test]
    fn keys_name_each_pipeline_once_with_its_count() {
        let t = tally([5, 7, 5, 5].into_iter());
        assert_eq!(t, vec![(5, 3), (7, 1)]);
        let pipes: Vec<(String, usize)> = t.iter().map(|&(k, n)| (format!("p{k}"), n)).collect();
        assert_eq!(render_key(4, &pipes, None).text, "render 4 draws p5x3 p7x1");
    }

    #[test]
    fn extents_partition_render_ticks_without_fragmenting_legacy_keys() {
        let mut t = Totals::default();
        for size in [(640, 360), (1280, 720), (1920, 1080), (3840, 2160), (2048, 2048), (4096, 4096), (853, 480)] {
            t.add(&render_key(0, &[], Some(size)), 500_000);
        }
        t.add(&render_key(0, &[], None), 1_000_000);
        t.add(&blit_key(2), 250_000);
        assert_eq!(t.passes["render 0 draws"], (8, 4_500_000));
        assert_eq!(t.passes.len(), 2);
        assert_eq!(t.breakdown.report(2.0), concat!(
            "passes/ms kind.render=8/9.000 kind.blit=1/0.500",
            " extent.640x360=1/1.000 extent.1280x720=1/1.000 extent.1920x1080=1/1.000",
            " extent.3840x2160=1/1.000 extent.2048x2048=1/1.000 extent.4096x4096=1/1.000",
            " extent.other=1/1.000 extent.targetless=1/2.000",
        ));
    }

    #[test]
    fn unknown_or_mixed_access_never_counts_as_buffer_only() {
        let mut t = Totals::default();
        let mut c = Compute::default();
        c.record(true, true, false);
        t.add(&key(Work::Compute(c), 1, &[]), 1_000_000);
        c.record(false, false, true);
        t.add(&key(Work::Compute(c), 2, &[]), 2_000_000);
        t.add(&direct(2, &[]), 3_000_000);
        assert_eq!(t.breakdown.report(1.0), concat!(
            "passes/ms kind.compute=3/6.000 dispatches.1-4=3/6.000",
            " args.direct=1/3.000 args.indirect=1/1.000 args.mixed=1/2.000",
            " access.unknown=1/3.000 access.buffers=1/1.000 access.mixed=1/2.000",
            " barriers.0=2/4.000 barriers.1-4=1/2.000",
            " groups.0-16=1/3.000 groups.indirect=1/1.000 groups.mixed=1/2.000",
            " threads.0-1024=1/3.000 threads.indirect=1/1.000 threads.mixed=1/2.000",
        ));
    }

    #[test]
    fn compute_axes_each_account_for_every_sample_once_at_cutoffs() {
        let mut b = Breakdown::default();
        for (dispatches, barriers) in [(1, 0), (4, 1), (5, 4), (32, 5), (33, 32), (127, 33), (128, 127), (512, 128), (513, 512)] {
            b.add(Work::Compute(Compute { dispatches, barriers, ..Compute::default() }), 100);
        }
        for axis in [&b.kind[..], &b.dispatches, &b.arguments, &b.access, &b.barriers, &b.groups, &b.threads] {
            assert_eq!(axis.iter().map(|v| v.passes).sum::<u64>(), 9);
            assert_eq!(axis.iter().map(|v| v.ticks).sum::<u64>(), 900);
        }
        assert_eq!(b.dispatches.map(|v| v.passes), [2, 2, 2, 2, 1]);
        assert_eq!(b.barriers.map(|v| v.passes), [1, 2, 2, 2, 2]);
        assert_eq!(Breakdown::default().report(1.0), "passes/ms");
    }

    #[test]
    fn direct_volumes_sum_and_saturate_without_counting_mixed_work() {
        let mut b = Breakdown::default();
        let mut c = Compute::default();
        for _ in 0..2 {
            c.record(false, true, false);
            c.direct_volume([2, 2, 2], [8, 8, 1]);
        }
        assert_eq!((c.groups, c.threads), (16, 1024));
        b.add(Work::Compute(c), 100);
        c.record(false, true, true);
        c.direct_volume([1, 1, 1], [1, 1, 1]);
        b.add(Work::Compute(c), 200);
        c.direct_volume([usize::MAX, 2, 1], [1024, 1, 1]);
        assert_eq!((c.groups, c.threads), (usize::MAX, usize::MAX));
        b.add(Work::Compute(c), 300);
        c.record(true, false, false);
        b.add(Work::Compute(c), 400);
        assert_eq!(b.groups.map(|v| v.ticks), [100, 200, 0, 0, 300, 0, 400]);
        assert_eq!(b.threads.map(|v| v.ticks), [100, 200, 0, 0, 300, 0, 400]);
    }

    #[test]
    fn ticks_convert_by_the_two_clocks() {
        assert_eq!(ns_per_tick((100, 10), (300, 110)), 2.0);
        assert_eq!(ns_per_tick((100, 10), (300, 10)), 1.0);
    }
}
