//! `sound_check <pack.gpk> <original> [<threads>] < list`: are the re-encoded sounds of a pack what the title needs?
//!
//! One sound file per line, `<offset> <length>` in the original archive (or gpk-check's `crc <offset> <length> <crc>`).
//! The new file comes from the phone's pack reader (`gpk.rs`), the old one from the original archive, and every packet of
//! both goes through the phone's own decoder: `baremetal-hle`'s `apu.rs`, taken as it is, driven as the title drives it
//! (connect, activate, process, dequeue). The containers are read here by a parser of its own, not by the encoder's.
//!
//! What must hold, or the file FAILS:
//! - the head of the container, its streams, the kinds and the number of their tags are the original's;
//! - every tag but the packets, their seek tables and the block count of music is the original's, byte for byte;
//! - each stream has as many packets as before, in each block; each gives 960 frames (20 ms), so the stream is as long as
//!   it was, and reaches the length its own header names;
//! - the seek tables name the sample each frame starts with;
//! - the mean error of the levels in 1/3-octave bands is at most `SOUND_CHECK_BAND_DB` (3.2 dB), and no channel is louder
//!   or quieter as a whole by more than `SOUND_CHECK_LEVEL_DB` (1.5 dB);
//! - at the start of a block of music there is no click: the step between two samples there is no larger, against the steps
//!   around it (their 99th percentile), than 1.5 or 1.5 times what it was in the original.
//!
//! Only told, not judged: the same steps for a decoder that is begun anew at each block, in the original and in the new
//! file. (There the originals themselves have steps of 20 and more, so the title cannot be doing that.)
//!
//! The last line starts with `ok` or `FAILED`; status 1 on any failure.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

#[path = "../../../crates/baremetal-hle/src/modules"]
mod modules {
    pub mod apu;
    pub mod gpk;
    pub(crate) mod sound_watch;
    /// What `apu.rs` and `sound_watch.rs` take from their neighbours: two names, and that there is no title here.
    pub(crate) mod stream_budget {
        pub(crate) fn image() -> Option<Option<usize>> { None }
    }
    pub mod xasync {
        pub const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;
    }
    pub mod xgameruntime {
        pub type HRESULT = i32;
        pub const S_OK: HRESULT = 0;
    }
}
/// The decoder's event is not asked for here: results are polled, as the title does.
mod host_posix {
    use std::ffi::c_void;
    pub fn CreateEventW(_: *const c_void, _: i32, _: i32, _: *const u16) -> *mut c_void { std::ptr::null_mut() }
    pub fn SetEvent(_: *mut c_void) -> i32 { 1 }
    pub fn CloseHandle(_: *mut c_void) -> i32 { 1 }
}
mod thread_class {
    pub(crate) fn sound_decoder() -> Option<&'static str> { None }
}
pub struct HleModule { pub name: &'static str, pub dlls: &'static [&'static str], pub exports: Vec<usize> }
#[macro_export]
macro_rules! hle_export { ($f:ident) => { $f as *const () as usize }; }

use modules::apu;
use modules::gpk::{self, Pack};

const FRAME: usize = 0x800;
const PACKET: usize = 960;
const DATA: u8 = 0x55;
const SEEK: u8 = 0xA3;
const MUSIC: u8 = 0x48;
const EFFECT: u8 = 0x76;
const OPUS: u8 = 0x0B;

fn word(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4).map(|w| u32::from_le_bytes(w.try_into().unwrap())).ok_or_else(|| format!("cut off at {at}"))
}

/// A container: where its tag table is, and each stream's id with its tags (kind, first byte, length).
struct Container<'a> { bytes: &'a [u8], table: usize, streams: Vec<(u32, Vec<(u8, usize, usize)>)> }

impl<'a> Container<'a> {
    fn read(bytes: &'a [u8]) -> Result<Self, String> {
        let (flags, count) = (word(bytes, 4)?, word(bytes, 8)? as usize);
        if &bytes[..4] != b"ADAT" || flags & 0xFF00_FFFF != 0xFF00_0001 || flags & 0x40_0000 != 0 { return Err(format!("not a sound file this can read: flags {flags:#x}")); }
        let mut at = 16 + if flags & 0x1_0000 != 0 { 2 * count } else { 0 } + if flags & 0x20_0000 != 0 { 4 + 4 * count } else { 0 };
        let ids = (0..count).map(|k| word(bytes, at + 4 * k)).collect::<Result<Vec<_>, _>>()?;
        at += 4 * count;
        let table = at;
        let mut streams = Vec::new();
        for id in ids {
            let mut tags = Vec::new();
            for _ in 0..id >> 29 {
                let t = u64::from(word(bytes, at)?) | u64::from(word(bytes, at + 4)?) << 32;
                let (kind, first, n) = ((t >> 56) as u8, (t & 0xFFF_FFFF) as usize, (t >> 28 & 0xFFF_FFFF) as usize);
                if first + n > bytes.len() { return Err(format!("tag {kind:#x} ends behind the file")); }
                tags.push((kind, first, n));
                at += 8;
            }
            streams.push((id, tags));
        }
        Ok(Self { bytes, table, streams })
    }
    fn tag(&self, stream: usize, kind: u8) -> Option<&'a [u8]> {
        self.streams[stream].1.iter().find(|t| t.0 == kind).map(|&(_, a, n)| &self.bytes[a..a + n])
    }
}

/// The packets of a run of frames, and how many each frame has.
fn packets(data: &[u8]) -> Result<(Vec<&[u8]>, Vec<usize>), String> {
    let (mut all, mut counts) = (Vec::new(), Vec::new());
    for frame in data.chunks(FRAME) {
        let (mut at, mut n) = (0, 0);
        while at + 2 <= frame.len() {
            let len = usize::from(u16::from_le_bytes([frame[at], frame[at + 1]]));
            if len == 0 { break; }
            all.push(frame.get(at + 2..at + 2 + len).ok_or("a packet crosses its frame")?);
            at += 2 + len;
            n += 1;
        }
        counts.push(n);
    }
    Ok((all, counts))
}

/// One channel group of a container, as it is played: its packets once each, and the packet each block starts with.
struct Sound<'a> { channels: usize, samples: u64, packets: Vec<&'a [u8]>, starts: Vec<usize>, per_block: Vec<(usize, u32, u32, u32)> }

/// Do the seek entries name the sample of every frame's first packet?
fn seeks(table: &[u8], counts: &[usize], first: u32, step: usize) -> Result<(), String> {
    let mut at = first;
    for (k, n) in counts.iter().enumerate() {
        if word(table, 4 * k)? != at { return Err(format!("seek entry {k} is {} and not {at}", word(table, 4 * k)?)); }
        at = at.wrapping_add((n * step) as u32);
    }
    Ok(())
}

fn effect<'a>(c: &Container<'a>, k: usize) -> Result<Option<Sound<'a>>, String> {
    let (Some(head), Some(data)) = (c.tag(k, EFFECT), c.tag(k, DATA)) else { return Ok(None) };
    if head[0x1c] != OPUS { return Ok(None); }
    let channels = usize::from(head[0x1d]);
    let (packets, counts) = packets(data)?;
    if let Some(table) = c.tag(k, SEEK) {
        seeks(table, &counts, 0, PACKET * channels)?;
        if table.len() != 4 * counts.len() + 4 || word(table, 4 * counts.len())? as usize != (packets.len() - 1) * PACKET * channels { return Err("the seek table ends elsewhere".into()); }
    }
    Ok(Some(Sound { channels, samples: u64::from(word(head, 0)?) / channels as u64, packets, starts: Vec::new(), per_block: Vec::new() }))
}

fn music<'a>(c: &Container<'a>) -> Result<Vec<Sound<'a>>, String> {
    let (head, data) = (c.tag(0, MUSIC).ok_or("no music head")?, c.tag(0, DATA).ok_or("no music data")?);
    let (blocks, size, count) = (word(head, 0)? as usize, word(head, 4)? as usize, word(head, 8)? as usize);
    let mut out = Vec::new();
    for s in 0..count {
        let h = head.get(12 + 16 * s..28 + 16 * s).ok_or("music head cut off")?;
        if h[12] != OPUS || h[10..12] != 48_000u16.to_le_bytes() { return Err("music that is not Opus at 48 kHz".into()); }
        let channels = usize::from(h[13]);
        out.push(Sound { channels, samples: u64::from(word(h, 4)?) / channels as u64, packets: Vec::new(), starts: Vec::new(), per_block: Vec::new() });
    }
    for b in 0..blocks {
        let block = data.get(b * size..data.len().min((b + 1) * size)).ok_or("a block behind the end")?;
        let info = |s: usize, k: usize| word(block, 0x18 * s + 4 * k);
        let mut tables = 0x18 * count;
        let mut at = tables;
        for s in 0..count { at += 4 * info(s, 1)? as usize; }
        at = at.next_multiple_of(FRAME);
        for s in 0..count {
            let (frames, step) = (info(s, 1)? as usize, PACKET * out[s].channels);
            let (new, counts) = packets(block.get(at..at + frames * FRAME).ok_or("frames behind their block")?)?;
            let first = if frames > 0 { word(block, tables)? } else { 0 };
            seeks(&block[tables..], &counts, first, step)?;
            let k = first as usize / step;
            let have = out[s].packets.len();
            if frames > 0 {
                // the frame that lies across a block's end comes again in the next one
                if first as usize % step != 0 || k > have || (k..have).zip(&new).any(|(i, p)| out[s].packets[i] != *p) { return Err(format!("block {b} of stream {s} does not go on where the last one ended")); }
                if b > 0 { out[s].starts.push(k); }
            }
            out[s].per_block.push((new.len(), first, info(s, 2)?, info(s, 3)?));
            out[s].packets.extend(new.iter().skip(have - k.min(have)));
            tables += 4 * frames;
            at += frames * FRAME;
        }
    }
    Ok(out)
}

/// The phone's decoder, one stream of it.
struct Decoder { handle: *mut apu::Connection, memory: *mut u8, active: usize }
const AT_ONCE: usize = 16;
const ROOM: usize = 1500;
const OUT: usize = PACKET * 2 * 4;

#[repr(C)]
struct Connect { process: u32, streams: u32, commands: u32, memory: u32, frames: u32, options: u32 }
#[repr(C)]
struct Connected { memory: *mut u8, event: *mut u8 }
#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Id { kind: u32, stream: u32, sequence: u32, options: u32, context: u64 }
#[repr(C, packed)]
struct Activate { id: Id, channels: u32, init_length: u32, init: usize, pitch: f32, length: u32, processing: usize }
#[repr(C, packed)]
struct Process { id: Id, ramp: f32, pitch: f32, first: u32, count: u32, input_length: u32, input: *const u8, output_length: u32, output: *mut u8 }
#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Answer { id: Id, state: u32, data: u64, usec: u64, error: i32, frames: u32, output_length: u32, output: *mut u8, pitch: f32, input_length: u32, input: *const u8 }

impl Decoder {
    fn new() -> Result<Self, String> {
        let ask = Connect { process: 1, streams: 1, commands: AT_ONCE as u32, memory: (AT_ONCE * (ROOM + OUT)) as u32, frames: 0, options: 1 };
        let (mut got, mut handle) = (Connected { memory: std::ptr::null_mut(), event: std::ptr::null_mut() }, std::ptr::null_mut());
        let r = apu::XApuConnect((&raw const ask).cast(), (&raw mut got).cast(), &mut handle);
        if r != 0 { return Err(format!("the decoder does not connect: {r:#x}")); }
        Ok(Self { handle, memory: got.memory, active: 0 })
    }
    fn send<T>(&self, command: &T) -> Result<(), String> {
        match apu::XApuEnqueueCommand(self.handle, std::ptr::from_ref(command).cast(), std::ptr::null_mut()) { 0 => Ok(()), r => Err(format!("a command was refused: {r:#x}")) }
    }
    fn answer(&self) -> Result<Answer, String> {
        // SAFETY: the decoder writes one result there.
        let mut a: Answer = unsafe { std::mem::zeroed() };
        loop {
            match apu::XApuDequeueResult(self.handle, (&raw mut a).cast()) {
                0 if a.error == 0 => return Ok(a),
                0 => return Err(format!("the decoder refuses a packet: {:#x}", { a.error })),
                r if r == apu::PENDING_RESULTS => std::thread::yield_now(),
                r => return Err(format!("no result: {r:#x}")),
            }
        }
    }
    fn id(kind: u32) -> Id { Id { kind, stream: 0, sequence: 0, options: 0, context: 0 } }
    /// A decoder with nothing behind it, for that many channels.
    fn begin(&mut self, channels: usize) -> Result<(), String> {
        if self.active != 0 { self.send(&Self::id(2))?; self.answer()?; }
        self.send(&Activate { id: Self::id(1), channels: channels as u32, init_length: 0, init: 0, pitch: 1.0, length: 0, processing: 0 })?;
        self.answer()?;
        self.active = channels;
        Ok(())
    }
    /// Decodes on; every packet must give 20 ms.
    fn decode(&mut self, packets: &[&[u8]], pcm: &mut Vec<f32>) -> Result<(), String> {
        for some in packets.chunks(AT_ONCE) {
            for (k, p) in some.iter().enumerate() {
                if p.len() > ROOM { return Err("a packet too long for the decoder's memory".into()); }
                let input = self.memory.wrapping_add(k * ROOM);
                // SAFETY: slot k of the connection's memory; what was there has been answered.
                unsafe { std::ptr::copy_nonoverlapping(p.as_ptr(), input, p.len()) };
                self.send(&Process { id: Self::id(3), ramp: 0.0, pitch: 1.0, first: 0, count: 5760, input_length: p.len() as u32, input, output_length: OUT as u32, output: self.memory.wrapping_add(AT_ONCE * ROOM + k * OUT) })?;
            }
            for k in 0..some.len() {
                let a = self.answer()?;
                if a.frames as usize != PACKET { return Err(format!("a packet gives {} frames", { a.frames })); }
                // SAFETY: the decoder has written `frames` frames of `active` channels there.
                let got = unsafe { std::slice::from_raw_parts(self.memory.wrapping_add(AT_ONCE * ROOM + k * OUT), PACKET * self.active * 4) };
                pcm.extend(got.as_chunks::<4>().0.iter().map(|&b| f32::from_le_bytes(b)));
            }
        }
        Ok(())
    }
}
impl Drop for Decoder { fn drop(&mut self) { apu::XApuDisconnect(self.handle); } }

/// Levels in 1/3-octave bands from 100 Hz to 20 kHz of 20 ms pieces, in dB.
struct Bands { of: Vec<usize>, window: Vec<f32>, turn: Vec<(f32, f32)> }
const POINTS: usize = 1024;
const BANDS: usize = 23;

impl Bands {
    fn new() -> Self {
        let edge = |k: usize| 100.0 * 2f64.powf(k as f64 / 3.0);
        Self {
            of: (0..POINTS / 2).map(|k| { let f = k as f64 * 48_000.0 / POINTS as f64; (0..BANDS).find(|&b| f >= edge(b) && f < edge(b + 1)).unwrap_or(BANDS) }).collect(),
            window: (0..PACKET).map(|i| (0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / (PACKET - 1) as f64).cos()) as f32).collect(),
            turn: (0..POINTS / 2).map(|k| { let a = -std::f64::consts::TAU * k as f64 / POINTS as f64; (a.cos() as f32, a.sin() as f32) }).collect(),
        }
    }
    fn levels(&self, x: &[f32], channels: usize, out: &mut Vec<[f32; BANDS]>) {
        let mut z = [(0f32, 0f32); POINTS];
        for piece in x.chunks_exact(PACKET * channels) {
            z.fill((0.0, 0.0));
            for (i, f) in piece.chunks_exact(channels).enumerate() {
                z[(i as u16).reverse_bits() as usize >> 6].0 = f.iter().sum::<f32>() / channels as f32 * self.window[i];
            }
            let mut half = 1;
            while half < POINTS {
                for from in (0..POINTS).step_by(2 * half) {
                    for k in 0..half {
                        let (w, a, b) = (self.turn[k * (POINTS / 2 / half)], z[from + k], z[from + k + half]);
                        let t = (b.0 * w.0 - b.1 * w.1, b.0 * w.1 + b.1 * w.0);
                        z[from + k] = (a.0 + t.0, a.1 + t.1);
                        z[from + k + half] = (a.0 - t.0, a.1 - t.1);
                    }
                }
                half *= 2;
            }
            let mut e = [1e-12f32; BANDS + 1];
            for (k, &b) in self.of.iter().enumerate() { e[b] += z[k].0 * z[k].0 + z[k].1 * z[k].1; }
            out.push(std::array::from_fn(|b| 10.0 * e[b].log10()));
        }
    }
}

/// How large the step at `at` is against the steps around it (their 99th percentile).
fn click(x: &[f32], channels: usize, at: usize) -> f32 {
    let step = |i: usize| (0..channels).map(|c| (x[i * channels + c] - x[(i - 1) * channels + c]).abs()).fold(0.0, f32::max);
    let mut all: Vec<f32> = (1..x.len() / channels).map(step).collect();
    let here = (at.saturating_sub(8).max(1)..(at + 8).min(x.len() / channels)).map(step).fold(0.0, f32::max);
    all.sort_by(f32::total_cmp);
    let usual = all[all.len() * 99 / 100];
    if usual > 1e-5 { here / usual } else { 0.0 }
}

#[derive(Default)]
struct Totals { files: usize, streams: usize, changed: usize, packets: u64, joints: usize, band: Vec<f32>, level: Vec<f32>, old_bytes: u64, new_bytes: u64, click: [f32; 4], above: [usize; 2] }

struct Tools { new: Decoder, old: Decoder, bands: Bands }

/// Compares two forms of a stream. Returns (mean band error, largest level difference of a channel, clicks old/new going on, old/new anew, joints with a step above 1.5 anew old/new).
fn compare(t: &mut Tools, old: &Sound, new: &Sound) -> Result<(f32, f32, [f32; 4], [usize; 2]), String> {
    let ch = old.channels;
    if new.channels != ch || new.samples != old.samples || old.packets.len() != new.packets.len() || old.starts != new.starts || old.per_block != new.per_block { return Err("another length, or other blocks".into()); }
    t.old.begin(ch)?;
    t.new.begin(ch)?;
    let (mut a, mut b, mut la, mut lb, mut clicks) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), [0f32; 4]);
    let mut above = [0; 2];
    let (mut energy, mut frames) = ([[0f64; 2]; 2], 0u64);
    for (o, n) in old.packets.chunks(4096).zip(new.packets.chunks(4096)) {
        a.clear();
        b.clear();
        t.old.decode(o, &mut a)?;
        t.new.decode(n, &mut b)?;
        if a.len() != b.len() || a.len() != o.len() * PACKET * ch { return Err("decodes to another length".into()); }
        frames += (o.len() * PACKET) as u64;
        t.bands.levels(&a, ch, &mut la);
        t.bands.levels(&b, ch, &mut lb);
        for (x, e) in [&a, &b].into_iter().zip(&mut energy) { for (i, v) in x.iter().enumerate() { e[i % ch] += f64::from(*v).powi(2); } }
    }
    let extra = frames.checked_sub(old.samples).ok_or("shorter than its header says")?;
    if extra > 4 * PACKET as u64 { return Err(format!("{extra} frames longer than its header says")); }
    // (the first packet is before the sound begins)
    let top = la.iter().skip(1).flatten().copied().fold(f32::MIN, f32::max);
    let (mut sum, mut count) = (0f64, 0u64);
    if top > -60.0 {
        for (x, y) in la.iter().zip(&lb).skip(1) { for (p, q) in x.iter().zip(y) { if *p > top - 40.0 { sum += f64::from((p - q).abs()); count += 1; } } }
    }
    let loudest = energy[0].iter().copied().fold(0.0, f64::max);
    let level = (0..ch).filter(|&c| energy[0][c] > loudest * 1e-3 && loudest > 1e-6).map(|c| (10.0 * (energy[1][c].max(1e-12) / energy[0][c]).log10()).abs() as f32).fold(0.0, f32::max);
    for &s in &old.starts {
        let from = s.saturating_sub(50);
        let to = (s + 10).min(old.packets.len());
        let mut here = 0f32;
        for (k, (d, p)) in [(&mut t.old, &old.packets), (&mut t.new, &new.packets)].into_iter().enumerate() {
            let mut x = Vec::new();
            d.begin(ch)?;
            d.decode(&p[from..to], &mut x)?;
            let on = click(&x, ch, (s - from) * PACKET);
            x.truncate((s - from) * PACKET * ch);
            d.begin(ch)?;
            d.decode(&p[s..to], &mut x)?;
            let anew = click(&x, ch, (s - from) * PACKET);
            if k == 1 {
                if on > (1.5 * here).max(1.5) { return Err(format!("a click at the block that starts with packet {s}: {on:.2} times the usual step, {here:.2} in the original")); }
            }
            here = on;
            clicks[k] = clicks[k].max(on);
            clicks[2 + k] = clicks[2 + k].max(anew);
            above[k] += usize::from(anew > 1.5);
        }
    }
    Ok((if count > 0 { (sum / count as f64) as f32 } else { 0.0 }, level, clicks, above))
}

fn one(pack: &Pack<File>, file: &mut File, t: &mut Tools, at: u64, n: usize, limit: (f32, f32), sum: &Mutex<Totals>) -> Result<(), String> {
    let (mut old, mut new) = (vec![0; n], vec![0; n]);
    file.seek(SeekFrom::Start(at)).and_then(|_| file.read_exact(&mut old)).map_err(|e| e.to_string())?;
    if pack.read_plain(at, &mut new).map_err(|e| e.to_string())? { return Err("the pack has the original here".into()); }
    let (a, b) = (Container::read(&old)?, Container::read(&new)?);
    if a.table != b.table || old[..a.table] != new[..b.table] || a.streams.len() != b.streams.len() { return Err("another head".into()); }
    let end = b.streams.iter().flat_map(|s| &s.1).map(|t| t.1 + t.2).max().unwrap_or(0);
    if new[end..].iter().any(|&x| x != 0) { return Err("something behind the end of the new file".into()); }
    let mut own = Totals { files: 1, ..Totals::default() };
    let is_music = !a.streams.is_empty() && a.tag(0, MUSIC).is_some();
    for (k, (x, y)) in a.streams.iter().zip(&b.streams).enumerate() {
        if x.1.len() != y.1.len() { return Err(format!("stream {k}: another number of tags")); }
        for (p, q) in x.1.iter().zip(&y.1) {
            if p.0 != q.0 { return Err(format!("stream {k}: a tag of another kind")); }
            let (p1, q1) = (&old[p.1..p.1 + p.2], &new[q.1..q.1 + q.2]);
            let same = match p.0 { DATA | SEEK => continue, MUSIC => p1.len() == q1.len() && p1[4..] == q1[4..], _ => p1 == q1 };
            if !same { return Err(format!("stream {k}: tag {:#x} is not the original's", p.0)); }
        }
    }
    let mut pairs = Vec::new();
    if is_music {
        let (x, y) = (music(&a)?, music(&b)?);
        if x.len() == 1 {
            // one stream is laid into blocks anew: its own starts, and the block table names them
            let table = b.tag(0, SEEK).ok_or("no block table")?;
            for (k, w) in [0].iter().chain(&y[0].starts).enumerate() { if word(table, 4 * k)? as usize != w * PACKET * y[0].channels { return Err("the block table names other places".into()); } }
            let (mut x, mut y) = (x, y);
            let starts = std::mem::take(&mut y[0].starts);
            x[0].starts.clone_from(&starts);
            y[0].starts = starts;
            x[0].per_block.clear();
            y[0].per_block.clear();
            pairs.extend(x.into_iter().zip(y));
        } else {
            if a.tag(0, SEEK) != b.tag(0, SEEK) || a.tag(0, MUSIC) != b.tag(0, MUSIC) { return Err("the block tables differ".into()); }
            pairs.extend(x.into_iter().zip(y));
        }
    } else {
        for k in 0..a.streams.len() {
            if a.tag(k, DATA) == b.tag(k, DATA) { if a.tag(k, SEEK) != b.tag(k, SEEK) { return Err(format!("stream {k}: another seek table")); } own.streams += 1; continue; }
            match (effect(&a, k)?, effect(&b, k)?) { (Some(x), Some(y)) => pairs.push((x, y)), _ => return Err(format!("stream {k} changed and is not Opus")) }
        }
    }
    for (k, (x, y)) in pairs.iter().enumerate() {
        own.streams += 1;
        if x.packets == y.packets { continue; }
        let (band, level, clicks, above) = compare(t, x, y).map_err(|e| format!("changed stream {k}: {e}"))?;
        if band > limit.0 || level > limit.1 { return Err(format!("changed stream {k}: the band levels are {band:.2} dB off, a channel {level:.2} dB")); }
        own.changed += 1;
        own.packets += x.packets.len() as u64;
        own.joints += x.starts.len();
        own.band.push(band);
        own.level.push(level);
        own.old_bytes += x.packets.iter().map(|p| p.len() as u64).sum::<u64>();
        own.new_bytes += y.packets.iter().map(|p| p.len() as u64).sum::<u64>();
        for (m, c) in own.click.iter_mut().zip(clicks) { *m = m.max(c); }
        for (m, c) in own.above.iter_mut().zip(above) { *m += c; }
    }
    let mut s = sum.lock().unwrap();
    s.files += 1;
    s.streams += own.streams;
    s.changed += own.changed;
    s.packets += own.packets;
    s.joints += own.joints;
    s.band.extend(own.band);
    s.level.extend(own.level);
    s.old_bytes += own.old_bytes;
    s.new_bytes += own.new_bytes;
    for (m, c) in s.click.iter_mut().zip(own.click) { *m = m.max(c); }
    for (m, c) in s.above.iter_mut().zip(own.above) { *m += c; }
    Ok(())
}

fn run() -> Result<bool, String> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [pack, original, more @ ..] = a.as_slice() else { return Err("sound_check <pack.gpk> <original> [<threads>] < list".into()) };
    let threads = more.first().map_or(Ok(2), |n| n.parse::<usize>()).map_err(|e| e.to_string())?.clamp(1, 16);
    let number = |name: &str, usual: f32| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(usual);
    let limit = (number("SOUND_CHECK_BAND_DB", 3.2), number("SOUND_CHECK_LEVEL_DB", 1.5));
    let mut list = Vec::new();
    for l in std::io::stdin().lock().lines() {
        let l = l.map_err(|e| e.to_string())?;
        let n: Vec<u64> = l.split_ascii_whitespace().filter_map(|w| w.parse().ok()).collect();
        if n.len() < 2 { return Err(format!("not an offset and a length: `{l}`")); }
        list.push((n[0], n[1] as usize));
    }
    list.sort_by_key(|x| std::cmp::Reverse(x.1));
    gpk::use_local_overlays_only();
    let open = |p: &String| File::open(p).map_err(|e| format!("{p}: {e}"));
    let pack = Pack::open(open(pack)?).map_err(|e| e.to_string())?;
    let (turn, bad, sum) = (AtomicUsize::new(0), Mutex::new(BTreeMap::new()), Mutex::new(Totals::default()));
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                let made = open(original).and_then(|f| Ok((f, Tools { new: Decoder::new()?, old: Decoder::new()?, bands: Bands::new() })));
                let (mut file, mut tools) = match made { Ok(m) => m, Err(e) => { bad.lock().unwrap().insert(0, e); return; } };
                while let Some(&(at, n)) = list.get(turn.fetch_add(1, Relaxed)) {
                    if let Err(e) = one(&pack, &mut file, &mut tools, at, n, limit, &sum) { bad.lock().unwrap().insert(at, e); }
                }
            });
        }
    });
    let (bad, mut s) = (bad.into_inner().unwrap(), sum.into_inner().unwrap());
    for (at, e) in bad.iter().take(400) { println!("{at}: {e}"); }
    s.band.sort_by(f32::total_cmp);
    s.level.sort_by(f32::total_cmp);
    let of = |v: &[f32], q: usize| v.get((v.len() * q / 100).min(v.len().saturating_sub(1))).copied().unwrap_or(0.0);
    println!("{} files={} failed={} streams={} re-encoded={} hours={:.2} packet_bytes {} -> {} | band dB median {:.2} p95 {:.2} most {:.2} | level dB median {:.2} p99 {:.2} most {:.2} | block starts {} largest step there, original {:.2} new {:.2}, decoder begun anew: original {:.2} new {:.2}, above 1.5 at {} and {}",
        if bad.is_empty() && s.files == list.len() { "ok" } else { "FAILED" }, s.files, bad.len(), s.streams, s.changed, s.packets as f64 * 0.02 / 3600.0, s.old_bytes, s.new_bytes,
        of(&s.band, 50), of(&s.band, 95), of(&s.band, 100), of(&s.level, 50), of(&s.level, 99), of(&s.level, 100), s.joints, s.click[0], s.click[1], s.click[2], s.click[3], s.above[0], s.above[1]);
    Ok(bad.is_empty() && s.files == list.len())
}

fn main() {
    match run() { Ok(true) => {} Ok(false) => std::process::exit(1), Err(e) => { println!("FAILED {e}"); std::process::exit(1) } }
}
