//! FFmpeg in place of the phone's video hardware: a child that takes the units one by one and gives the pictures.
use crate::modules::films::pack::Stream;
use crate::modules::films::picture::Raw;
use crate::modules::films::player::{Decoder, Make, Picture};
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::time::Duration;

/// Faults for the tests: after so many pictures of a decoder it fails (0: never), and decoders made so far.
#[derive(Default)]
pub struct Faults {
    pub after: AtomicU64,
    /// No new decoder can be made.
    pub dead: std::sync::atomic::AtomicBool,
    /// Every picture takes this many milliseconds.
    pub slow: AtomicU64,
    pub made: AtomicU64,
}

struct Ffmpeg {
    child: Child,
    input: Option<ChildStdin>,
    pictures: Receiver<Vec<u16>>,
    size: (u32, u32),
    sent: i64,
    got: i64,
    faults: Arc<Faults>,
}

struct Held {
    samples: Vec<u16>,
    size: (u32, u32),
}

impl Picture for Held {
    fn look(&self, with: &mut dyn FnMut(&Raw<'_>)) -> Result<(), String> {
        let (width, height) = (self.size.0 as usize, self.size.1 as usize);
        let (luma, chroma) = self.samples.split_at(width * height);
        let chroma_stride = 2 * width.div_ceil(2);
        with(&Raw { width, height, luma, luma_stride: width, chroma, chroma_stride });
        Ok(())
    }
}

pub fn maker(ffmpeg: String, faults: Arc<Faults>) -> Arc<Make> {
    Arc::new(move |stream| Ok(Box::new(Ffmpeg::new(&ffmpeg, stream, faults.clone())?) as Box<dyn Decoder>))
}

/// A process that has been started already, and another one started for the next: that takes longer than anything else.
fn ready(ffmpeg: &str) -> std::io::Result<Child> {
    static READY: Mutex<VecDeque<Child>> = Mutex::new(VecDeque::new());
    // (the samples come out as they are in the file: neither range nor matrix is touched)
    let args = "-hide_banner -loglevel fatal -probesize 32 -analyzeduration 0 -flags low_delay -threads 1 \
                -c:v libdav1d -f ivf -i pipe:0 -fps_mode passthrough -flush_packets 1 \
                -vf format=p010le -f rawvideo pipe:1";
    let start = || {
        Command::new(ffmpeg).args(args.split_whitespace()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()
    };
    let mut ready = READY.lock().unwrap();
    while ready.len() < 4 {
        ready.push_back(start()?);
    }
    Ok(ready.pop_front().unwrap())
}

impl Ffmpeg {
    fn new(ffmpeg: &str, stream: &Stream, faults: Arc<Faults>) -> Result<Ffmpeg, String> {
        if faults.dead.load(Relaxed) {
            return Err("no decoder (asked for by a test)".into());
        }
        faults.made.fetch_add(1, Relaxed);
        let (w, h) = stream.size;
        let mut child = ready(ffmpeg).map_err(|e| e.to_string())?;
        let mut input = child.stdin.take().ok_or("no pipe")?;
        let mut head = b"DKIF\0\0\x20\0AV01".to_vec();
        head.extend((w as u16).to_le_bytes());
        head.extend((h as u16).to_le_bytes());
        for v in [30u32, 1, 0, 0] {
            head.extend(v.to_le_bytes());
        }
        input.write_all(&head).map_err(|e| e.to_string())?;
        let mut output = child.stdout.take().ok_or("no pipe")?;
        let samples = (w * h + 2 * w.div_ceil(2) * h.div_ceil(2)) as usize;
        let (send, pictures) = sync_channel(4);
        std::thread::spawn(move || {
            let mut bytes = vec![0; samples * 2];
            while output.read_exact(&mut bytes).is_ok() {
                let picture = bytes.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
                if send.send(picture).is_err() {
                    break;
                }
            }
        });
        Ok(Ffmpeg { child, input: Some(input), pictures, size: (w, h), sent: 0, got: 0, faults })
    }
}

impl Decoder for Ffmpeg {
    fn decode(&mut self, unit: &[u8]) -> Result<(), String> {
        // (a Matroska block has no temporal delimiter, which this container wants)
        let mut frame = (unit.len() as u32 + 2).to_le_bytes().to_vec();
        frame.extend(self.sent.to_le_bytes());
        frame.extend([0x12, 0]);
        frame.extend(unit);
        self.sent += 1;
        let input = self.input.as_mut().ok_or("closed")?;
        input.write_all(&frame).and_then(|()| input.flush()).map_err(|e| e.to_string())
    }

    fn picture(&mut self) -> Result<Option<Box<dyn Picture>>, String> {
        let after = self.faults.after.load(Relaxed) as i64;
        if after != 0 && self.got >= after {
            return Err("the decoder fails (asked for by a test)".into());
        }
        // FFmpeg holds a few units back, now and then more: the more are in, the longer a picture is waited for
        let wait = match self.sent - self.got {
            ..5 => 0,
            5..10 => 200,
            10..60 => 25,
            _ => 20_000,
        };
        let samples = match self.pictures.recv_timeout(Duration::from_millis(wait)) {
            Ok(s) => s,
            Err(RecvTimeoutError::Timeout) if wait < 1000 => return Ok(None),
            Err(e) => return Err(format!("FFmpeg gives no picture: {e}")),
        };
        std::thread::sleep(Duration::from_millis(self.faults.slow.load(Relaxed)));
        self.got += 1;
        Ok(Some(Box::new(Held { samples, size: self.size })))
    }
}

impl Drop for Ffmpeg {
    fn drop(&mut self) {
        drop(self.input.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
