use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};

// Synthetic CHECK_NONE stream for "abcdefgh" repeated 32 times.
const DATA: [u8; 72] = [
    253, 55, 122, 88, 90, 0, 0, 0, 255, 18, 217, 65, 2, 0, 33, 1, 22, 0, 0, 0, 116, 47, 229, 163,
    224, 0, 255, 0, 14, 93, 0, 48, 152, 136, 152, 62, 203, 226, 111, 59, 62, 59, 120, 168, 0, 0, 0,
    0, 0, 1, 34, 128, 2, 0, 0, 0, 249, 8, 222, 146, 168, 0, 10, 252, 2, 0, 0, 0, 0, 0, 89, 90,
];

struct Delay {
    data: Vec<u8>,
    reads: AtomicUsize,
    paused: AtomicBool,
    failed: AtomicBool,
}

fn until(ready: impl Fn() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < Duration::from_secs(5), "timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
}

impl Source for Delay {
    fn size(&self) -> std::io::Result<u64> {
        self.data.size()
    }
    fn read_at(&self, at: u64, out: &mut [u8]) -> std::io::Result<()> {
        if at == 48 {
            self.reads.fetch_add(1, SeqCst);
            until(|| !self.paused.load(SeqCst));
            if self.failed.load(SeqCst) {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
        }
        self.data.read_at(at, out)
    }
}

fn pack(fail: bool) -> Pack<Delay> {
    let rows = [
        (128, 128, 0, 0, BLOCK, 0),
        (128, 128, 0, 128, BLOCK, 0),
        (256, 256, 48, 72, XZ, 0),
        (256, 256, 120, 72, XZ, 0),
    ];
    let mut bytes = pack_of(&DATA.repeat(2), &rows, None);
    bytes[20..24].copy_from_slice(&1u32.to_le_bytes());
    bytes.extend_from_slice(&48u64.to_le_bytes());
    bytes.extend_from_slice(&72u32.to_le_bytes());
    bytes.extend_from_slice(&256u32.to_le_bytes());
    Pack::open(Delay {
        data: bytes,
        reads: AtomicUsize::new(0),
        paused: AtomicBool::new(true),
        failed: AtomicBool::new(fail),
    })
    .unwrap()
}

#[test]
fn packed_zlib_matches_complete_requests_without_short_success() {
    let p = pack(false);
    p.src.paused.store(false, SeqCst);
    for (offset, len) in [(0, 128), (256, 256)] {
        let mut out = [0x55; 300];
        let size = len as u32;
        assert!(p.request_view(offset, size, len, false).unwrap().is_none());
        assert!(p.request_view(offset, size - 1, len, true).unwrap().is_none());
        assert!(p.request_view(offset, size + 1, len, true).unwrap().is_none());
        assert!(p.zlib_request(offset, size, &mut out[..len - 1]).is_err());
        assert_eq!(out, [0x55; 300]);
        assert_eq!(p.zlib_request(offset, size, &mut out).unwrap(), len);
        assert_eq!(out[..len], b"abcdefgh".repeat(len / 8));
        assert!(out[len..].iter().all(|&b| b == 0x55));
    }
}

#[test]
fn overlapping_reads_share_one_decode_even_during_budget_shrink() {
    let _one = BUDGET.lock().unwrap_or_else(|e| e.into_inner());
    for (unit, offset, n) in [
        (shared::Unit::Block(0), 0, 128),
        (shared::Unit::Stream(256), 256, 256),
    ] {
        set_cache_budget(512);
        let p = pack(false);
        std::thread::scope(|scope| {
            let readers: Vec<_> = (0..6)
                .map(|i| {
                    let at = if offset == 0 && i % 2 != 0 {
                        128
                    } else {
                        offset
                    };
                    let p = &p;
                    scope.spawn(move || p.decoded_view(at).unwrap().unwrap())
                })
                .collect();
            until(|| p.shared.readers(unit) == 6);
            // A second unit of the same pack must progress while the first read is blocked.
            assert_eq!(p.decoded(512).unwrap().unwrap(), b"abcdefgh".repeat(32));
            set_cache_budget(0);
            p.src.paused.store(false, SeqCst);
            let views: Vec<_> = readers.into_iter().map(|r| r.join().unwrap()).collect();
            let backing = |view: &Decoded| match view {
                Decoded::Block(b, _) | Decoded::Stream(b) => Arc::as_ptr(b),
                Decoded::Private(_) => panic!("unnecessary copy"),
            };
            for view in &views {
                assert_eq!(&view[..], b"abcdefgh".repeat(n / 8));
                assert_eq!(backing(view), backing(&views[0]));
            }
            for view in views {
                let mut bytes = view.into_vec();
                assert_eq!(&bytes[..], b"abcdefgh".repeat(n / 8));
                bytes[0] = 0;
            }
        });
        assert_eq!(p.src.reads.load(SeqCst), 1);
        assert_eq!(cache_use().bytes, 0);
        assert_eq!(p.shared.readers(unit), 0);
        p.decoded(offset).unwrap();
        assert_eq!(p.src.reads.load(SeqCst), 2);
    }
    set_cache_budget(CACHE_DEFAULT);
}

#[test]
fn invalid_transforms_and_block_ranges_are_rejected() {
    let _one = BUDGET.lock().unwrap_or_else(|e| e.into_inner());
    let mut p = pack(false);
    p.src.paused.store(false, SeqCst);
    let table = p.table_at as usize;
    p.src.data[table + 29] = PRDX;
    p.src.data[table + 2 * 32 + 29] = PRDX;
    p.src.data[table + 32 + 24..table + 32 + 28].copy_from_slice(&200u32.to_le_bytes());
    for offset in [0, 128, 256] {
        assert!(matches!(p.decoded_view(offset), Err(Error::Format(_))));
    }
    assert_eq!(p.shared.readers(shared::Unit::Stream(256)), 0);
    assert_eq!(p.decoded(512).unwrap().unwrap(), b"abcdefgh".repeat(32));
}

#[test]
fn shared_read_errors_are_retryable() {
    let p = pack(true);
    std::thread::scope(|scope| {
        let a = scope.spawn(|| p.decoded(256));
        let b = scope.spawn(|| p.decoded(256));
        until(|| p.shared.readers(shared::Unit::Stream(256)) == 2);
        p.src.paused.store(false, SeqCst);
        for reader in [a, b] {
            assert!(
                matches!(reader.join().unwrap(), Err(Error::Io(e)) if e.kind()==std::io::ErrorKind::UnexpectedEof)
            );
        }
    });
    assert_eq!(p.src.reads.load(SeqCst), 1);
    p.src.failed.store(false, SeqCst);
    assert_eq!(p.decoded(256).unwrap().unwrap(), b"abcdefgh".repeat(32));
    assert_eq!(p.src.reads.load(SeqCst), 2);
}
