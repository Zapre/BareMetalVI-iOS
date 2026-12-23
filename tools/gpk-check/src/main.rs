//! `gpk_check <pack.gpk> <overlay.gpk.more> <original> [<threads> [<source.gpk>]] < commands`: asks the phone's pack
//! reader for ranges and compares every answer with the original archive, byte for byte. The reader
//! runs as it does on an offline phone (`use_local_overlays_only`): `<overlay>.gpk.add`, `.more` and
//! `.extra` are taken from beside the second path, and no file is written.
//!
//! One command per line, numbers in decimal:
//!
//! | command | what must hold |
//! |---|---|
//! | `absent <offset> <length> <first>` | the plain read fails, naming `<first>` as the first missing byte |
//! | `noflate <offset> <length> <capacity> <first>` | the same for a zlib request |
//! | `plain <offset> <length>` | the plain read gives the original's bytes |
//! | `zlib <offset> <length> <capacity>` | both decoders give what the original's stream decodes to |
//! | `span <from> <to>` | the same as `plain`, in windows that cross every record boundary |
//! | `given <offset> <length> <decoded>` | the plain read answers, with whatever bytes; and unless `<decoded>` is 0, a zlib request gives that many |
//! | `whole` | (alone) every row of the pack: rows that keep the original as `span` and `zlib`, the others as `given`; an ABSENT row fails |
//! | `crc <offset> <length> <crc-32>` | the plain read gives bytes with this CRC-32: for a record that stands in for the original's bytes on purpose |
//!
//! With `<source.gpk>`, the finished pack this one was made from, `given` compares what comes: it must be what the
//! source gives, or nothing but zeros where data was left out on purpose (a texture level that is never shown, the rest
//! of a film after the original's first 64 KB). Without it any bytes of the right length pass.
//!
//! `GPK_CHECK_PART=1` checks a sample (a pack that lacks the rest of its archive) as strictly as a whole pack.
//!
//! The last line of the output starts with `ok` or `FAILED`; lines before it repeat what the reader
//! itself logged. Exit status 1 on the first command that does not hold.
#![allow(dead_code)]

use std::fs::File;
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

#[path = "../../../crates/baremetal-hle/src/modules"]
mod modules {
    pub mod gpk;
}
mod said;

use modules::gpk::{self, Error, Pack};

/// Not a power of two, and larger than any record: windows end inside records, not only between them.
const WINDOW: u64 = (1 << 20) - 15;

/// The longest stretch one command of `whole` reads.
const SPAN: u64 = 16 << 20;

#[derive(Clone, Copy, Debug)]
enum Command {
    Absent(u64, u32, u64),
    NoFlate(u64, u32, u32, u64),
    Plain(u64, u32),
    Zlib(u64, u32, u32),
    Span(u64, u64),
    Crc(u64, u32, u32),
    Given(u64, u32, u32),
}

/// The commands that ask for everything `pack` stands for. A row that lacks its bytes is an error, or left out if
/// only `part` of the archive is meant to be there.
fn everything(pack: &Pack<File>, part: bool) -> Result<Vec<Command>, String> {
    let (mut all, mut at, mut exact) = (Vec::new(), 0, None);
    while at < pack.original_size() {
        let (_, e) = pack.entry_at(at).filter(|(_, e)| e.orig == at && e.osz > 0).ok_or_else(|| format!("no row begins at {at}"))?;
        let end = at + u64::from(e.osz);
        let given_up = matches!(e.codec, gpk::DROPPED | gpk::MOVIE) || e.flags & (gpk::LOSSY | gpk::REPLACED) != 0;
        let stream = matches!(e.codec, gpk::XZ | gpk::BLOCK | gpk::ZSTD | gpk::DROPPED);
        let missing = e.codec == gpk::ABSENT;
        if missing && !part {
            return Err(format!("the pack lacks {} bytes at {at}", e.osz));
        }
        // rows that keep the original's bytes are read together, so that reads cross from one into the next
        if let Some(from) = exact.take_if(|from| given_up || missing || end - *from > SPAN) {
            all.push(Command::Span(from, at));
        }
        if given_up {
            all.push(Command::Given(at, e.osz, if stream { e.dsz } else { 0 }));
        } else if !missing {
            exact.get_or_insert(at);
            if stream {
                all.push(Command::Zlib(at, e.osz, e.dsz));
            }
        }
        at = end;
    }
    all.extend(exact.map(|from| Command::Span(from, at)));
    Ok(all)
}

#[derive(Default)]
struct Counts {
    absent: AtomicU64,
    plain: AtomicU64,
    zlib: AtomicU64,
    windows: AtomicU64,
    bytes: AtomicU64,
    decoded: AtomicU64,
    other: AtomicU64,
    given: AtomicU64,
    given_bytes: AtomicU64,
}

fn parse(line: &str) -> Result<Command, String> {
    let words: Vec<&str> = line.split_ascii_whitespace().collect();
    let numbers: Vec<u64> = words[1..]
        .iter()
        .map(|w| w.parse().map_err(|_| format!("not a number in `{line}`")))
        .collect::<Result<_, _>>()?;
    let small = |n: u64| u32::try_from(n).map_err(|_| format!("too long in `{line}`"));
    match (words[0], numbers.as_slice()) {
        ("absent", &[at, n, first]) => Ok(Command::Absent(at, small(n)?, first)),
        ("noflate", &[at, n, room, first]) => {
            Ok(Command::NoFlate(at, small(n)?, small(room)?, first))
        }
        ("plain", &[at, n]) => Ok(Command::Plain(at, small(n)?)),
        ("zlib", &[at, n, room]) => Ok(Command::Zlib(at, small(n)?, small(room)?)),
        ("span", &[from, to]) if from < to => Ok(Command::Span(from, to)),
        ("given", &[at, n, room]) => Ok(Command::Given(at, small(n)?, small(room)?)),
        ("crc", &[at, n, crc]) => Ok(Command::Crc(at, small(n)?, small(crc)?)),
        _ => Err(format!("unknown command `{line}`")),
    }
}

/// The original's bytes at `at`; a range outside the file is an error, never a short read.
fn original(file: &mut File, at: u64, n: usize) -> Result<Vec<u8>, String> {
    let mut data = vec![0; n];
    file.seek(SeekFrom::Start(at))
        .and_then(|_| file.read_exact(&mut data))
        .map_err(|e| format!("the original at {at}: {e}"))?;
    Ok(data)
}

/// The decoder DirectStorage requests go through on the phone (`dstorage.rs`, `inflate`).
fn inflate(source: &[u8], room: usize) -> Result<Vec<u8>, String> {
    let mut out = vec![0; room];
    let (done, status) =
        zlib_rs::decompress_slice(&mut out, source, zlib_rs::InflateConfig::default());
    if status != zlib_rs::ReturnCode::Ok {
        return Err(format!("zlib: {status:?}"));
    }
    let n = done.len();
    out.truncate(n);
    Ok(out)
}

/// Whether the error says that `first` is the first byte missing. For a stream the pack holds decoded
/// the reader names the stream's start, not the byte.
fn lacks(pack: &Pack<File>, first: u64, error: &Error) -> bool {
    match *error {
        Error::Absent { offset } => offset == first,
        Error::NeedsDeflater { offset } | Error::NoOriginal { offset } => {
            offset <= first
                && pack
                    .entry_at(offset)
                    .is_some_and(|(_, e)| first < e.orig + u64::from(e.osz))
        }
        _ => false,
    }
}

/// Whether the answers for a row that does not hold the original's bytes are the ones they must be.
fn like_source(
    pack: &Pack<File>,
    source: &Pack<File>,
    file: &mut File,
    at: u64,
    have: &[u8],
    stream: Option<&[u8]>,
) -> Result<(), String> {
    let e = pack.entry_at(at).ok_or("no row")?.1;
    let empty = |b: &[u8]| b.iter().all(|&b| b == 0);
    let right = match stream {
        Some(got) if e.codec == gpk::DROPPED && e.dsz < 4096 => empty(got),
        Some(got) => {
            let mut want = vec![0; got.len()];
            matches!(source.zlib_request(at, e.osz, &mut want), Ok(n) if n == got.len()) && want == got
        }
        None => {
            let mut want = vec![0; have.len()];
            source
                .read_plain(at, &mut want)
                .map_err(|e| format!("the source pack: {e}"))?;
            // or a film that was cut out, in one or more rows: a head, then nothing
            let cut = gpk::LOSSY | gpk::REPLACED;
            let head = (e.dsz as usize).min(have.len());
            want == have
                || e.flags & cut == cut
                    && have[..head] == original(file, at, head)?[..]
                    && empty(&have[head..])
        }
    };
    if right {
        Ok(())
    } else {
        Err("neither the source pack's bytes nor left out".into())
    }
}

fn run(
    pack: &Pack<File>,
    like: Option<&Pack<File>>,
    file: &mut File,
    command: Command,
    counts: &Counts,
) -> Result<(), String> {
    match command {
        Command::Absent(at, n, first) => {
            match pack.read_plain(at, &mut vec![0; n as usize]) {
                Err(e) if lacks(pack, first, &e) => {}
                other => return Err(format!("expected a gap at {first}, got {other:?}")),
            }
            counts.absent.fetch_add(1, Relaxed);
        }
        Command::NoFlate(at, n, room, first) => {
            match pack.zlib_request(at, n, &mut vec![0; room as usize]) {
                Err(e) if lacks(pack, first, &e) => {}
                other => return Err(format!("expected a gap at {first}, got {other:?}")),
            }
            counts.absent.fetch_add(1, Relaxed);
        }
        Command::Plain(at, n) => {
            let want = original(file, at, n as usize)?;
            let mut have = vec![0; n as usize];
            match pack.read_plain(at, &mut have) {
                Ok(true) if have == want => {}
                Ok(exact) => {
                    return Err(format!("other bytes than the original's (exact: {exact})"));
                }
                Err(e) => return Err(e.to_string()),
            }
            counts.plain.fetch_add(1, Relaxed);
            counts.bytes.fetch_add(u64::from(n), Relaxed);
        }
        Command::Zlib(at, n, room) => {
            let want = inflate(&original(file, at, n as usize)?, room as usize)
                .map_err(|e| format!("the original's stream: {e}"))?;
            let mut have = vec![0; room as usize];
            let got = pack
                .zlib_request(at, n, &mut have)
                .map_err(|e| e.to_string())?;
            if have[..got] != want[..] {
                return Err(format!(
                    "the request decodes to {got} other bytes, wanted {}",
                    want.len()
                ));
            }
            // A stream the pack keeps decoded has no original bytes to read: only the request answers.
            if pack
                .entry_at(at)
                .is_none_or(|(_, e)| matches!(e.codec, gpk::RAW | gpk::CHUNKED | gpk::ABSENT))
            {
                let mut source = vec![0; n as usize];
                match pack.read_plain(at, &mut source) {
                    Ok(true) if inflate(&source, room as usize)? == want => {}
                    Ok(_) => return Err("the source bytes decode to something else".into()),
                    Err(e) => return Err(format!("the source bytes: {e}")),
                }
            }
            counts.zlib.fetch_add(1, Relaxed);
            counts.decoded.fetch_add(want.len() as u64, Relaxed);
        }
        Command::Span(mut at, to) => {
            let mut have = vec![0; WINDOW as usize];
            while at < to {
                let n = WINDOW.min(to - at) as usize;
                let want = original(file, at, n)?;
                match pack.read_plain(at, &mut have[..n]) {
                    Ok(true) if have[..n] == want[..] => {}
                    Ok(exact) => {
                        return Err(format!(
                            "other bytes than the original's in the window at {at} (exact: {exact})"
                        ));
                    }
                    Err(e) => return Err(format!("the window at {at}: {e}")),
                }
                at += n as u64;
                counts.windows.fetch_add(1, Relaxed);
                counts.bytes.fetch_add(n as u64, Relaxed);
            }
        }
        Command::Given(at, n, room) => {
            let mut have = vec![0; n as usize];
            pack.read_plain(at, &mut have)
                .map_err(|e| format!("a plain read: {e}"))?;
            let mut decoded = vec![0; room as usize];
            if room > 0 {
                match pack.zlib_request(at, n, &mut decoded) {
                    Ok(got) if got == room as usize => {}
                    other => return Err(format!("a zlib request for {room} bytes: {other:?}")),
                }
            }
            if let Some(source) = like {
                let stream = (room > 0).then_some(&decoded[..]);
                like_source(pack, source, file, at, &have, stream)?;
            }
            counts.given.fetch_add(1, Relaxed);
            counts.given_bytes.fetch_add(u64::from(n), Relaxed);
        }
        Command::Crc(at, n, want) => {
            let mut have = vec![0; n as usize];
            pack.read_plain(at, &mut have).map_err(|e| e.to_string())?;
            let got = crc32fast::hash(&have);
            if got != want {
                return Err(format!("other bytes than the stand-in's (CRC-32 {got})"));
            }
            counts.other.fetch_add(1, Relaxed);
        }
    }
    Ok(())
}

fn check() -> Result<String, String> {
    let mut args = std::env::args_os().skip(1).map(PathBuf::from);
    let mut next = |what: &str| args.next().ok_or_else(|| format!("missing: {what}"));
    let (base, more, source) = (
        next("the pack")?,
        next("the overlay")?,
        next("the original")?,
    );
    let threads = match args.next() {
        Some(n) => n
            .to_string_lossy()
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=64).contains(n))
            .ok_or("threads: 1 to 64")?,
        None => 1,
    };
    let like = args.next();
    let lines = std::io::stdin()
        .lock()
        .lines()
        .filter(|l| l.as_ref().map_or(true, |l| !l.trim().is_empty()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    gpk::use_local_overlays_only();
    let open = |p: &PathBuf| File::open(p).map_err(|e| format!("{}: {e}", p.display()));
    // (as the app opens it; `GPK_CHECK_PART=1`: plain reads of what a sample holds are answered too)
    let pack = Pack::open(open(&base)?).map_err(|e| e.to_string())?.answer_every_read();
    let pack = if std::env::var_os("GPK_CHECK_PART").is_some() { pack.answer_what_it_holds() } else { pack };
    let size = open(&source)?.metadata().map_err(|e| e.to_string())?.len();
    if pack.original_size() != size {
        return Err(format!(
            "the pack stands for {} bytes, the original has {size}",
            pack.original_size()
        ));
    }
    let pack = pack.keep_misses("check", more);
    let like = match &like {
        Some(p) => Some(
            Pack::open(open(p)?)
                .map_err(|e| format!("{}: {e}", p.display()))?
                .answer_every_read(),
        ),
        None => None,
    };
    if like.as_ref().is_some_and(|l| l.original_size() != size) {
        return Err("the source pack is of another original".into());
    }
    let commands = if lines.len() == 1 && lines[0].trim() == "whole" {
        everything(&pack, std::env::var_os("GPK_CHECK_PART").is_some())?
    } else {
        lines.iter().map(|l| parse(l)).collect::<Result<Vec<_>, _>>()?
    };
    let counts = Counts::default();
    let (turn, failed) = (AtomicUsize::new(0), Mutex::new(None));
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                let mut file = match File::open(&source) {
                    Ok(f) => f,
                    Err(e) => {
                        failed.lock().unwrap().get_or_insert(e.to_string());
                        return;
                    }
                };
                loop {
                    let k = turn.fetch_add(1, Relaxed);
                    if k >= commands.len() || failed.lock().unwrap().is_some() {
                        return;
                    }
                    if let Err(why) = run(&pack, like.as_ref(), &mut file, commands[k], &counts) {
                        failed
                            .lock()
                            .unwrap()
                            .get_or_insert(format!("{:?}: {why}", commands[k]));
                    }
                }
            });
        }
    });
    if let Some(why) = failed.into_inner().unwrap() {
        return Err(why);
    }
    let [absent, plain, zlib, windows, bytes, decoded, other, given, given_bytes] = [
        &counts.absent,
        &counts.plain,
        &counts.zlib,
        &counts.windows,
        &counts.bytes,
        &counts.decoded,
        &counts.other,
        &counts.given,
        &counts.given_bytes,
    ]
    .map(|n| n.load(Relaxed));
    Ok(format!(
        "ok{} commands={} absent={absent} plain={plain} zlib={zlib} windows={windows} bytes={bytes} decoded={decoded} crc={other} given={given} given_bytes={given_bytes}",
        if like.is_some() {
            " like-source"
        } else {
            ""
        },
        commands.len()
    ))
}

fn main() {
    said::listen();
    let result = check();
    for line in said::take() {
        println!("reader: {line}");
    }
    match result {
        Ok(line) => println!("{line}"),
        Err(why) => {
            println!("FAILED {why}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod check_tests {
    use super::*;

    #[test]
    fn commands_are_read_whole_or_not_at_all() {
        assert!(matches!(
            parse("absent 10 20 15"),
            Ok(Command::Absent(10, 20, 15))
        ));
        assert!(matches!(parse("zlib 1 2 3"), Ok(Command::Zlib(1, 2, 3))));
        assert!(matches!(parse("given 1 2 0"), Ok(Command::Given(1, 2, 0))));
        assert!(matches!(
            parse("crc 1 2 4294967295"),
            Ok(Command::Crc(1, 2, u32::MAX))
        ));
        for line in [
            "absent 10 20",
            "plain 1 x",
            "span 9 9",
            "plain 1 4294967296",
            "crc 1 2",
            "given 1 2",
            "whole",
            "other 1 2",
        ] {
            assert!(parse(line).is_err(), "{line}");
        }
    }
}

#[cfg(test)]
mod source_tests {
    use super::*;

    /// A pack of CHUNKED rows, each one stored chunk: (original size, flags, stored bytes).
    fn pack(path: &std::path::Path, rows: &[(u32, u8, &[u8])]) -> Pack<File> {
        let (mut head, mut body, mut at) = (vec![], Vec::<u8>::new(), 0u64);
        for &(size, flags, x) in rows {
            let place = 48 + 32 * rows.len() + body.len();
            head.extend(at.to_le_bytes());
            head.extend(size.to_le_bytes());
            head.extend((x.len() as u32).to_le_bytes());
            head.extend((place as u64).to_le_bytes());
            head.extend((x.len() as u32 + 4).to_le_bytes());
            head.extend([gpk::CHUNKED, flags, 20, 0]);
            body.extend((x.len() as u32).to_le_bytes());
            body.extend(x);
            at += u64::from(size);
        }
        let mut f = b"GPK2\x02\0\0\0".to_vec();
        f.extend(at.to_le_bytes());
        f.extend((rows.len() as u32).to_le_bytes());
        f.extend(0u32.to_le_bytes());
        for v in [48, 48 + head.len() as u64, 0] {
            f.extend(v.to_le_bytes());
        }
        f.extend(head);
        f.extend(body);
        std::fs::write(path, f).unwrap();
        Pack::open(File::open(path).unwrap()).unwrap()
    }

    /// Sound that was encoded again has to be the source pack's, and what stays of a film the original's.
    #[test]
    fn reduced_rows_are_the_source_packs_or_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let (film, sound) = ([3u8; 4000], [4u8; 3000]);
        std::fs::write(dir.path().join("original"), [&film[..], &sound].concat()).unwrap();
        let both = gpk::LOSSY | gpk::REPLACED;
        let source = pack(
            &dir.path().join("source"),
            &[(4000, 0, &film), (3000, both, &[5; 100])],
        );
        let mut n = 0;
        let mut good = |film: &[u8], sound: &[u8]| {
            n += 1;
            let p = pack(
                &dir.path().join(n.to_string()),
                &[(4000, both, film), (3000, both, sound)],
            );
            let mut file = File::open(dir.path().join("original")).unwrap();
            [Command::Given(0, 4000, 0), Command::Given(4000, 3000, 0)].map(|c| {
                assert!(run(&p, None, &mut file, c, &Counts::default()).is_ok());
                run(&p, Some(&source), &mut file, c, &Counts::default()).is_ok()
            })
        };
        assert_eq!(good(&film[..1000], &[5; 100]), [true, true]);
        assert_eq!(good(&[9; 1000], &[6; 100]), [false, false]);
    }
}
