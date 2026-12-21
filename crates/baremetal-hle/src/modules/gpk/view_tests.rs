use super::shared_tests::DATA;
use super::*;
use std::fs;
use std::path::Path;

const AT: u64 = 20_000;
const NAME: &str = "test/local";
const SIZE: u64 = 167_000;

fn sample(block: bool) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    // The requested stream starts well inside a sparse row. The BLOCK
    // version asks for only the last 96 decoded bytes of the shared unit.
    let mut bytes = b"abcdefgh".repeat(32);
    let stream = if block {
        bytes.drain(..160);
        (80, 96, 0, 160, BLOCK, 0)
    } else {
        (80, 256, 48, 72, XZ, 0)
    };
    let rows = [
        (20_000, 0, 0, 0, ABSENT, 0),
        stream,
        (146_920, 0, 0, 0, ABSENT, 0),
    ];
    let mut pack = pack_of(&DATA, &rows, None);
    if block {
        pack[20..24].copy_from_slice(&1u32.to_le_bytes());
        pack.extend_from_slice(&48u64.to_le_bytes());
        pack.extend_from_slice(&72u32.to_le_bytes());
        pack.extend_from_slice(&256u32.to_le_bytes());
    }
    let primary = sparse();
    let mut id = primary[..48].to_vec();
    id.extend_from_slice(&primary[u64_at(&primary, 24) as usize..]);
    let mut d = b"GPKVIEW1".to_vec();
    d.extend_from_slice(&SIZE.to_le_bytes());
    d.extend_from_slice(&(pack.len() as u64).to_le_bytes());
    d.extend_from_slice(&crc32(NAME.as_bytes()).to_le_bytes());
    d.extend_from_slice(&crc32(&id).to_le_bytes());
    d.extend_from_slice(&1u32.to_le_bytes());
    d.extend_from_slice(&AT.to_le_bytes());
    d.extend_from_slice(&80u32.to_le_bytes());
    d.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    d.extend_from_slice(&crc32(&bytes).to_le_bytes());
    d.extend_from_slice(&crc32(&d).to_le_bytes());
    (pack, d, bytes)
}

fn install(path: &Path, pack: &[u8], d: &[u8]) {
    fs::write(path.with_extension("views"), pack).unwrap();
    fs::write(path.with_extension("views.done"), d).unwrap();
}

fn open(path: &Path, local: bool) -> Pack<Vec<u8>> {
    let mut p = Pack::open(sparse())
        .unwrap()
        .keep_misses(NAME, path.to_owned());
    p.more.as_mut().unwrap().local_only = local;
    p
}

#[test]
fn complete_offline_zlib_views_only() {
    let _guard = MISSES.lock().unwrap_or_else(|e| e.into_inner());
    let dir = scratch("typed");
    let path = dir.join("test.gpk.more");
    for block in [false, true] {
        let (body, d, want) = sample(block);
        install(&path, &body, &d);
        let connected = open(&path, false);
        let n = want.len();
        assert!(connected.request_view(AT, 80, n, true).unwrap().is_none());
        assert!(connected.more.as_ref().unwrap().views.get().is_none());
        let p = open(&path, true);
        for (at, src, dst, zlib) in [
            (AT, 80, n, false),
            (AT, 79, n, true),
            (AT, 81, n, true),
            (AT, 80, n + 1, true),
            (AT, 80, n - 1, true),
            (AT + 1, 80, n, true),
            (AT, 0, n, true),
            (u64::MAX, 80, n, true),
        ] {
            assert!(p.request_view(at, src, dst, zlib).unwrap().is_none());
        }
        let before = p.index_bytes();
        std::thread::scope(|scope| {
            for _ in 0..6 {
                scope.spawn(|| {
                    let view = p.request_view(AT, 80, n, true).unwrap().unwrap();
                    assert_eq!(&*view, &want);
                });
            }
        });
        assert!(p.index_bytes() > before);
        let mut out = vec![0; n];
        assert_eq!(p.zlib_request(AT, 80, &mut out).unwrap(), n);
        assert_eq!(out, want);
        assert!(matches!(
            p.read_plain(AT, &mut out[..80]),
            Err(Error::Absent { .. })
        ));
        assert!(!path.exists());
        assert_eq!(fs::read(path.with_extension("views")).unwrap(), body);
        assert_eq!(fs::read(path.with_extension("views.done")).unwrap(), d);
    }
    fs::remove_dir_all(dir).unwrap();
}

fn seal(d: &mut [u8]) {
    let last = d.len() - 4;
    let crc = crc32(&d[..last]);
    d[last..].copy_from_slice(&crc.to_le_bytes());
}

#[test]
fn missing_or_malformed_directory_never_enables_views() {
    let dir = scratch("typed-marker");
    let path = dir.join("test.gpk.more");
    let (body, d, _) = sample(false);
    let first = open(&path, true);
    let absent = |p: &Pack<Vec<u8>>| assert!(p.request_view(AT, 80, 256, true).unwrap().is_none());
    absent(&first);
    install(&path, &body, &d);
    absent(&first); // immutable for this open
    for i in [0, 8, 16, 24, 28, 32, 36, 44, 48, 56] {
        let mut bad = d.clone();
        bad[i] ^= 1;
        if i != 56 {
            seal(&mut bad);
        }
        install(&path, &body, &bad);
        absent(&open(&path, true));
    }
    let mut overlap = d[..56].to_vec();
    overlap.extend_from_slice(&d[36..]);
    overlap[32] = 2;
    seal(&mut overlap);
    install(&path, &body, &overlap);
    absent(&open(&path, true));
    install(&path, &body, &d[..57]);
    absent(&open(&path, true));
    install(&path, &body[..body.len() - 1], &d);
    absent(&open(&path, true));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn wrong_entry_or_damaged_data_never_publishes_output() {
    let _guard = MISSES.lock().unwrap_or_else(|e| e.into_inner());
    let dir = scratch("typed-geometry");
    let path = dir.join("test.gpk.more");
    for block in [false, true] {
        let (body, d, want) = sample(block);
        let row = u64_at(&body, 24) as usize + 32;
        for i in [
            0,
            4,
            8,
            16,
            20,
            32,
            40,
            row + 8,
            row + 12,
            row + 16,
            row + 22,
            row + 24,
            row + 28,
            row + 29,
        ] {
            let mut bad = body.clone();
            bad[i] ^= 1;
            install(&path, &bad, &d);
            let p = open(&path, true);
            assert!(
                !matches!(p.request_view(AT, 80, want.len(), true), Ok(Some(_))),
                "{block} {i}"
            );
        }
        let mut wrong = d.clone();
        wrong[52] ^= 1;
        seal(&mut wrong);
        install(&path, &body, &wrong);
        let p = open(&path, true);
        let mut out = vec![0x55; want.len()];
        assert!(matches!(
            p.zlib_request(AT, 80, &mut out),
            Err(Error::Format(_))
        ));
        assert!(out.iter().all(|&b| b == 0x55));
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn existing_partial_and_damaged_originals_take_precedence() {
    let _guard = MISSES.lock().unwrap_or_else(|e| e.into_inner());
    let dir = scratch("typed-overlay");
    let path = dir.join("test.gpk.more");
    let (body, d, _) = sample(false);
    install(&path, &body, &d);
    for ext in ["more", "add", "extra"] {
        let layer = path.with_extension(ext);
        for (at, n) in [(AT - 10, 11), (AT, 80), (AT + 79, 2), (AT + 10, 1)] {
            let raw = overlay_of(SIZE, &[(at, vec![42; n])]);
            fs::write(&layer, &raw).unwrap();
            let p = open(&path, true);
            assert!(p.request_view(AT, 80, 256, true).unwrap().is_none());
            let mut dst = [0];
            p.read_plain(at, &mut dst).unwrap();
            assert_eq!(dst, [42]);
            assert_eq!(fs::read(&layer).unwrap(), raw);
        }
        let mut raw = overlay_of(SIZE, &[(AT, vec![42; 80])]);
        *raw.last_mut().unwrap() ^= 1;
        fs::write(&layer, &raw).unwrap();
        {
            let p = open(&path, true);
            assert!(p.read_plain(AT, &mut [0; 80]).is_err());
            assert!(p.request_view(AT, 80, 256, true).unwrap().is_none());
        }
        fs::write(&layer, &raw[..raw.len() - 1]).unwrap();
        assert!(
            open(&path, true)
                .request_view(AT, 80, 256, true)
                .unwrap()
                .is_none()
        );
        fs::remove_file(&layer).unwrap();
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_directory_may_approve_several_ranges_but_the_row_must_match() {
    let dir = scratch("typed-many");
    let path = dir.join("test.gpk.more");
    let (body, d, _) = sample(false);
    let mut many = d[..36].to_vec();
    many[32] = 3;
    for at in [AT - 80, AT, AT + 80] {
        many.extend_from_slice(&at.to_le_bytes());
        many.extend_from_slice(&d[44..56]);
    }
    many.extend_from_slice(&[0; 4]);
    seal(&mut many);
    install(&path, &body, &many);
    {
        let p = open(&path, true);
        for at in [AT - 80, AT, AT + 80] {
            assert_eq!(
                p.request_view(at, 80, 256, true).unwrap().is_some(),
                at == AT
            );
        }
    }
    let mut short = body.clone();
    let tail = u64_at(&body, 24) as usize + 2 * 32 + 8;
    short[tail] -= 1;
    install(&path, &short, &many);
    assert!(
        open(&path, true)
            .request_view(AT, 80, 256, true)
            .unwrap()
            .is_none()
    );
    fs::remove_dir_all(dir).unwrap();
}
