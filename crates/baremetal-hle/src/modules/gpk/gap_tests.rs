// Reads at holes in the offline files: what the title does with a failure, and what that costs.
use super::*;
use crate::modules::gpk::gaps::Policy;
use crate::modules::gpk::reading;
use std::time::Duration;

pub(super) const PAGE: usize = 4096;
pub(super) const ENDS: Policy = Policy::Movies { keep_length: false };
pub(super) const KEEPS: Policy = Policy::Movies { keep_length: true };

/// The sparse pack of `image` that lacks `holes` (sorted, apart from each other), opened for local files only.
pub(super) fn open_with(
    name: &str,
    image: &[u8],
    holes: &[(u64, u64)],
    policy: Policy,
) -> Pack<Vec<u8>> {
    let (mut rows, mut data, mut at) = (Vec::<Row>::new(), Vec::new(), 0u64);
    for &(a, b) in holes
        .iter()
        .chain([&(image.len() as u64, image.len() as u64)])
    {
        if a > at {
            rows.push((
                (a - at) as u32,
                0,
                48 + data.len() as u64,
                (a - at) as u32,
                RAW,
                0,
            ));
            data.extend_from_slice(&image[at as usize..a as usize]);
        }
        if b > a {
            rows.push(((b - a) as u32, 0, 0, 0, ABSENT, 0));
        }
        at = b;
    }
    let path = scratch(&format!("clips-{}", crc32(name.as_bytes()))).join("a.gpk.more");
    let mut pack = Pack::open(pack_of(&data, &rows, None))
        .unwrap()
        .keep_misses(name, path);
    let more = pack.more.as_mut().unwrap();
    (more.local_only, more.gaps) = (true, policy);
    pack
}

// ---- the title, as its code reads ----

/// The title's loose reads (image + 0x313fc0 and what it calls). `clock` is the time its waits add up to; nobody
/// sits through them here. After `patience` the model gives up, which the title never does.
pub(super) struct Title<'a, S: Source = Vec<u8>> {
    pack: &'a Pack<S>,
    pub(super) clock: Duration,
    patience: Duration,
    asks: u64,
    /// Whether the host knows the movie library's reads from others.
    pub(super) watched: bool,
}

pub(super) struct Stuck;

const ERROR_READ_FAULT: u32 = 30;
const ERROR_HANDLE_EOF: u32 = 38;

impl<'a, S: Source> Title<'a, S> {
    pub(super) fn of(pack: &'a Pack<S>) -> Title<'a, S> {
        Title {
            pack,
            clock: Duration::ZERO,
            patience: Duration::from_secs(240),
            asks: 0,
            watched: true,
        }
    }

    /// `ReadFile` on a packed file, overlapped: what `host_posix/files.rs` makes of [`Pack::read_file`].
    fn read_file(&mut self, at: u64, out: &mut [u8]) -> Result<usize, u32> {
        self.asks += 1;
        match self.pack.read_file(at, out) {
            Ok(0) => Err(ERROR_HANDLE_EOF),
            Ok(n) => Ok(n),
            Err(refused) => {
                self.clock += refused.pause();
                Err(ERROR_READ_FAULT)
            }
        }
    }

    /// Image + 0x314200: error 6 ends it with -1, 0x26 and 0x57 with what has arrived; for any other error it
    /// sleeps a millisecond and asks for the rest again.
    fn overlapped(&mut self, at: u64, out: &mut [u8]) -> Result<Option<usize>, Stuck> {
        let mut done = 0;
        while done < out.len() {
            match self.read_file(at + done as u64, &mut out[done..]) {
                Ok(n) => done += n,
                Err(6) => return Ok(None),
                Err(0x26 | 0x57) => break,
                Err(_) => self.clock += Duration::from_millis(1),
            }
            if self.clock > self.patience {
                return Err(Stuck);
            }
        }
        Ok(Some(done))
    }

    /// Image + 0x3142e0: asks again at once, whatever the error. (An ask is taken to cost 5 us.)
    fn synchronous(&mut self, at: u64, out: &mut [u8]) -> Result<(), Stuck> {
        while self.read_file(at, out).is_err() {
            self.clock += Duration::from_micros(5);
            if self.clock > self.patience {
                return Err(Stuck);
            }
        }
        Ok(())
    }

    /// The read callback of the movie library (image + 0x92ebc0, over 0x313fc0): whole pages, the part in front of
    /// the first whole page through a buffer of its own; the count that comes back is not looked at, and the
    /// library is told that it has everything it asked for.
    pub(super) fn for_library(&mut self, at: u64, out: &mut [u8]) -> Result<usize, Stuck> {
        match self.watched {
            true => reading(|| self.pages_for_library(at, out)),
            false => self.pages_for_library(at, out),
        }
    }

    fn pages_for_library(&mut self, at: u64, out: &mut [u8]) -> Result<usize, Stuck> {
        let head = (at.next_multiple_of(PAGE as u64) - at).min(out.len() as u64) as usize;
        let mut bounce = vec![0xAA; PAGE];
        if head != 0 {
            self.overlapped(at / PAGE as u64 * PAGE as u64, &mut bounce)?;
            let from = (at % PAGE as u64) as usize;
            out[..head].copy_from_slice(&bounce[from..from + head]);
        }
        let whole = (out.len() - head) / PAGE * PAGE;
        if whole != 0 {
            self.overlapped(at + head as u64, &mut out[head..head + whole])?;
        }
        let tail = head + whole;
        if tail < out.len() {
            self.overlapped(at + tail as u64, &mut bounce)?;
            let n = out.len() - tail;
            out[tail..].copy_from_slice(&bounce[..n]);
        }
        Ok(out.len())
    }
}

/// The log as the app writes it: level, message, fields.
struct Log(Arc<Mutex<Vec<String>>>);

#[derive(Default)]
struct Line {
    message: String,
    fields: String,
}

impl tracing::field::Visit for Line {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        match field.name() {
            "message" => self.message = format!("{value:?}"),
            name => self.fields.push_str(&format!(" {name}={value:?}")),
        }
    }
}

impl tracing::Subscriber for Log {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut line = Line::default();
        event.record(&mut line);
        let level = event.metadata().level();
        self.0
            .lock()
            .unwrap()
            .push(format!("{level} {}{}", line.message, line.fields));
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// The log lines `f` writes.
pub(super) fn log_of(f: impl FnOnce()) -> Vec<String> {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let log = tracing::Dispatch::new(Log(lines.clone()));
    tracing::dispatcher::with_default(&log, f);
    std::mem::take(&mut *lines.lock().unwrap())
}

/// What tonight's run did (one page of an archive missing, asked for 95,095 times in four minutes) and what it
/// does now, for both of the title's loops, over four minutes by the clock of their own waits.
#[test]
fn an_endless_retry_costs_nearly_nothing() {
    let image: Vec<u8> = (0..20 * PAGE as u64).map(byte_at).collect();
    let hole = [(8 * PAGE as u64, 9 * PAGE as u64)];
    let mut out = vec![0; 4 * PAGE];
    let mut asks = |policy, synchronous: bool| {
        // (in an archive of anything: its data means nothing to this module)
        let pack = open_with("pack/loops.rpf", &image, &hole, policy);
        let mut title = Title::of(&pack);
        let stuck = match synchronous {
            true => title.synchronous(6 * PAGE as u64, &mut out).is_err(),
            false => title.overlapped(6 * PAGE as u64, &mut out).is_err(),
        };
        assert!(stuck, "neither loop ends by itself");
        title.asks
    };
    // as it was: the title's Sleep(1), and nothing at all, between two asks
    assert_eq!(asks(Policy::Plain, false), 240_001);
    assert!(asks(Policy::Plain, true) > 40_000_000);
    // now: four asks a second after the first quarter of a second
    for policy in [Policy::Wait, ENDS] {
        for synchronous in [false, true] {
            let asks = asks(policy, synchronous);
            assert!(
                (900..=980).contains(&asks),
                "{policy:?} synchronous {synchronous}: {asks}"
            );
        }
    }
}

/// The first failures of a request come back at once, and one that succeeds later has waited a quarter of a second
/// at most; other requests are not held up by it at all.
#[test]
fn only_the_read_that_keeps_failing_waits() {
    let image: Vec<u8> = (0..20 * PAGE as u64).map(byte_at).collect();
    let pack = open_with(
        "pack/first.rpf",
        &image,
        &[(8 * PAGE as u64, 9 * PAGE as u64)],
        ENDS,
    );
    let mut out = vec![0; PAGE];
    let fails = |at: u64, out: &mut [u8]| match pack.read_file(at, out) {
        Err(refused) => refused.pause().as_millis(),
        Ok(n) => panic!("{n} bytes read at a hole"),
    };
    let hole = 8 * PAGE as u64;
    let pauses: Vec<_> = (0..14).map(|_| fails(hole, &mut out)).collect();
    assert_eq!(
        pauses,
        [0, 0, 0, 0, 2, 4, 8, 16, 32, 64, 128, 250, 250, 250]
    );
    // the same hole by another read, and any read that succeeds, know nothing of it
    assert_eq!(fails(hole + 16, &mut out[..64]), 0);
    for at in [0, 7 * PAGE as u64, 9 * PAGE as u64] {
        assert_eq!(pack.read_file(at, &mut out).unwrap(), PAGE);
        assert!(out.iter().zip(at..).all(|(&b, at)| b == byte_at(at)));
    }
    // past the end there is nothing, which is no failure
    assert_eq!(pack.read_file(20 * PAGE as u64, &mut out).unwrap(), 0);
    assert_eq!(
        pack.read_file(19 * PAGE as u64 + 96, &mut out).unwrap(),
        PAGE - 96
    );
}

/// A refusal carries no guard and borrows nothing: whoever waits it out holds no lock of the reader's.
#[test]
fn nothing_is_held_while_a_refused_read_waits() {
    fn free<T: Send + 'static>() {}
    free::<Refused>();
    // and other threads read on meanwhile, from the same pack
    let image: Vec<u8> = (0..20 * PAGE as u64).map(byte_at).collect();
    let pack = Arc::new(open_with(
        "pack/held.rpf",
        &image,
        &[(8 * PAGE as u64, 9 * PAGE as u64)],
        ENDS,
    ));
    let waits = {
        let pack = pack.clone();
        std::thread::spawn(move || {
            let (mut out, started) = (vec![0; PAGE], std::time::Instant::now());
            // on a full machine this thread may not run for seconds: a request that comes so late starts over
            let (mut told, mut late, mut last) = (Duration::ZERO, false, started);
            for _ in 0..13 {
                let refused = pack.read_file(8 * PAGE as u64, &mut out).unwrap_err();
                late |= last.elapsed() > Duration::from_secs(1);
                told += refused.pause();
                refused.wait();
                last = std::time::Instant::now();
            }
            (started.elapsed(), told, late)
        })
    };
    let (mut out, mut reads) = (vec![0; PAGE], 0u64);
    while !waits.is_finished() {
        assert_eq!(pack.read_file(3 * PAGE as u64, &mut out).unwrap(), PAGE);
        reads += 1;
    }
    let (waited, told, late) = waits.join().unwrap();
    assert!(
        late || told >= Duration::from_millis(754),
        "254 ms of growing pauses and two of 250: {told:?}"
    );
    assert!(waited >= told, "told to wait {told:?}, waited {waited:?}");
    assert!(
        reads > 10_000,
        "{reads} reads while another thread waited for {waited:?}"
    );
}

/// A missing range and the request for it have a line each, once, in the words they always had: the app's verdict on
/// a run and the tools that fill holes read them.
#[test]
fn the_log_names_a_hole_once() {
    let image: Vec<u8> = (0..20 * PAGE as u64).map(byte_at).collect();
    let hole = [(8 * PAGE as u64, 9 * PAGE as u64)];
    let ask = |pack: &Pack<Vec<u8>>, page: usize, pages: usize, times: usize| {
        let mut out = vec![0; pages * PAGE];
        for _ in 0..times {
            assert!(pack.read_file((page * PAGE) as u64, &mut out).is_err());
        }
    };
    let lines = |page: usize, pages: usize| {
        let (at, len) = (page * PAGE, pages * PAGE);
        [
            "ERROR gpk: required range is missing offline archive=pack/said.rpf offset=32768 bytes=4096"
                .to_string(),
            format!(
                "ERROR ReadFile on a packed file failed: \
                 gpk: the pack does not hold the data at 0x8000 (sparse pack) offset={at} len={len}"
            ),
        ]
    };
    // as it was: both for every read
    let pack = open_with("pack/said.rpf", &image, &hole, Policy::Plain);
    let before = log_of(|| ask(&pack, 6, 4, 3));
    assert_eq!(before, [lines(6, 4), lines(6, 4), lines(6, 4)].concat());
    // now: both once, and what else asks for the same range has its own request line
    for policy in [Policy::Wait, ENDS] {
        let pack = open_with("pack/said.rpf", &image, &hole, policy);
        let [range, request] = lines(6, 4);
        let first = log_of(|| ask(&pack, 6, 4, 1000));
        match policy {
            Policy::Wait => assert_eq!(first, [range, request]),
            // (the range is known by now, the file is another one)
            _ => assert_eq!(first, [request]),
        }
        assert_eq!(log_of(|| ask(&pack, 7, 2, 1000)), [lines(7, 2)[1].clone()]);
        assert!(log_of(|| ask(&pack, 6, 4, 1000)).is_empty());
    }
}

/// What one loose read costs: refused, as it was and as it is, and one that finds its data.
#[test]
#[ignore = "a measurement: run it by name, with --nocapture"]
fn cost_of_a_loose_read() {
    let image: Vec<u8> = (0..4096 * PAGE as u64).map(byte_at).collect();
    let hole = [(8 * PAGE as u64, 9 * PAGE as u64)];
    let mut out = vec![0; 32 * PAGE];
    let mut time = |policy, at: usize, pages: usize, times: u32| {
        let pack = open_with("pack/cost.rpf", &image, &hole, policy);
        let out = &mut out[..pages * PAGE];
        let _ = pack.read_file((at * PAGE) as u64, out);
        let started = std::time::Instant::now();
        for i in 0..times as usize {
            // (a hole is asked for again and again, data once)
            let page = if at == 8 { at } else { at + i * 7 % 4000 };
            let _ = std::hint::black_box(pack.read_file((page * PAGE) as u64, out));
        }
        started.elapsed().as_nanos() / u128::from(times)
    };
    for (policy, name) in [(Policy::Plain, "as it was"), (ENDS, "now")] {
        let mut refused = 0;
        let lines = log_of(|| refused = time(policy, 8, 1, 100_000)).len();
        println!(
            "{name}: a refused read {refused} ns without its pause, {lines} log lines in 100000"
        );
        let small = time(policy, 16, 1, 1_000_000);
        let large = time(policy, 16, 32, 100_000);
        println!("{name}: a read of 4 KiB {small} ns, of 128 KiB {large} ns");
    }
}
