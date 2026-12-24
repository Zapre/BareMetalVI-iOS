// Payloads made with Python's zstandard (level 19, no content size, no checksum) and libdeflate's own DLL.
use super::*;

/// [`text`] as one zstd frame.
const WHOLE: &[u8] = &[
    40, 181, 47, 253, 0, 8, 85, 7, 0, 242, 206, 33, 20, 176, 105, 56, 40, 128, 41, 72, 128, 193, 196, 73, 185, 147,
    76, 50, 205, 226, 37, 14, 6, 1, 146, 203, 23, 42, 247, 16, 202, 167, 147, 57, 203, 53, 18, 239, 232, 156, 179,
    205, 134, 115, 121, 66, 181, 30, 100, 63, 93, 231, 82, 46, 147, 248, 71, 233, 244, 246, 153, 157, 178, 77, 117,
    57, 170, 20, 142, 144, 150, 81, 164, 99, 121, 110, 53, 161, 169, 76, 84, 61, 142, 31, 159, 126, 126, 184, 58,
    98, 42, 205, 205, 43, 95, 174, 80, 209, 241, 249, 180, 243, 114, 93, 236, 178, 220, 72, 82, 249, 84, 62, 46,
    159, 206, 233, 18, 151, 12, 204, 0, 16, 14, 3, 129, 194, 32, 24, 20, 70, 1, 97, 204, 88, 32, 18, 1, 118, 168,
    17, 240, 201, 110, 255, 13, 192, 163, 164, 3, 16, 16, 37, 141, 196, 226, 3, 96, 44, 194, 14, 10, 175, 26, 21,
    245, 33, 255, 117, 245, 169, 102, 11, 175, 26, 133, 196, 37, 255, 117, 245, 32, 189, 172, 111, 63, 199, 1, 89,
    227, 85, 105, 241, 208, 166, 117, 1, 166, 98, 116, 49, 186, 24, 93, 140, 109, 21, 4, 61, 134, 61, 7, 123, 91,
    235, 49, 55, 153, 49, 181, 251, 180, 195, 107, 116, 29, 231, 73, 146, 169, 132, 4, 173, 10
];

/// Its first [`CUT`] bytes.
const FIRST: &[u8] = &[
    40, 181, 47, 253, 0, 0, 21, 4, 0, 242, 70, 19, 20, 160, 169, 13, 176, 185, 100, 152, 57, 0, 244, 179, 114, 211,
    78, 148, 192, 87, 253, 19, 6, 70, 204, 222, 253, 110, 189, 253, 156, 181, 99, 108, 185, 136, 76, 173, 167, 123,
    48, 241, 110, 183, 214, 158, 206, 31, 187, 213, 34, 170, 42, 76, 31, 211, 247, 115, 171, 189, 156, 199, 173, 10,
    200, 0, 196, 49, 8, 138, 33, 12, 197, 20, 136, 33, 179, 32, 73, 56, 168, 17, 64, 90, 239, 223, 1, 224, 229, 106,
    16, 16, 103, 197, 151, 15, 80, 205, 158, 181, 231, 64, 194, 82, 182, 174, 40, 61, 62, 185, 184, 237, 141, 101,
    205, 89, 171, 127, 118, 71, 161, 187, 103, 31, 198, 75, 130, 93, 5
];

/// The rest, with the first [`CUT`] bytes as its dictionary.
const SECOND: &[u8] = &[
    40, 181, 47, 253, 0, 0, 229, 3, 0, 114, 71, 15, 9, 176, 121, 72, 109, 25, 177, 157, 228, 184, 5, 212, 215, 164,
    55, 198, 4, 75, 140, 98, 120, 63, 98, 55, 1, 51, 108, 50, 129, 245, 29, 233, 139, 49, 128, 37, 22, 98, 190, 47,
    177, 158, 0, 130, 205, 171, 188, 45, 221, 28, 223, 20, 11, 244, 68, 14, 232, 243, 35, 189, 2, 62, 168, 32, 162,
    249, 192, 85, 42, 29, 16, 18, 109, 36, 118, 122, 127, 121, 156, 107, 193, 107, 155, 5, 187, 131, 194, 48, 115,
    172, 65, 80, 14, 228, 109, 59, 70, 187, 228, 204, 107, 178, 238, 135, 151, 57, 108, 34, 139, 109, 170, 76, 255,
    42, 206, 178, 20, 7, 3, 194, 3
];

/// All of it as libdeflate level 12 writes it.
const ZLIB: &[u8] = &[
    120, 218, 93, 207, 49, 106, 67, 65, 12, 132, 225, 171, 188, 3, 164, 144, 180, 35, 173, 68, 78, 147, 128, 67,
    138, 128, 193, 24, 114, 253, 132, 29, 220, 76, 251, 127, 76, 49, 143, 251, 239, 101, 215, 253, 235, 122, 126,
    223, 174, 231, 199, 231, 207, 237, 237, 178, 247, 199, 127, 117, 169, 126, 106, 72, 197, 169, 75, 234, 156, 10,
    169, 94, 39, 167, 228, 200, 147, 75, 242, 170, 147, 183, 100, 204, 201, 45, 185, 112, 242, 72, 110, 231, 23,
    147, 238, 102, 4, 87, 8, 39, 132, 2, 64, 88, 10, 53, 4, 40, 76, 17, 82, 32, 34, 9, 165, 144, 69, 216, 10, 61,
    132, 22, 88, 1, 194, 40, 20, 127, 132, 9, 192, 140, 224, 10, 112, 66, 40, 52, 8, 75, 32, 99, 8, 80, 216, 69, 72,
    129, 138, 36, 148, 194, 107, 177, 5, 118, 12, 161, 21, 26, 132, 17, 104, 240, 199, 50, 129, 49, 35, 184, 66, 57,
    33, 4, 220, 2, 148, 165, 98, 61, 20, 168, 120, 22, 37, 85, 34, 146, 82, 42, 49, 69, 217, 42, 171, 134, 210, 42,
    0, 40, 163, 146, 193, 63, 48, 149, 50, 163, 184, 74, 181, 83, 66, 101, 23, 40, 75, 165, 49, 20, 168, 204, 42,
    74, 138, 132, 69, 82, 74, 197, 189, 40, 91, 37, 108, 40, 173, 178, 12, 148, 81, 129, 241, 79, 154, 74, 154, 81,
    92, 165, 94, 155, 80, 217, 6, 202, 82, 105, 27, 10, 84, 198, 139, 146, 34, 203, 34, 41, 165, 226, 171, 40, 91,
    37, 48, 148, 86, 89, 5, 202, 168, 160, 253, 253, 15, 171, 88, 194, 209
];

const CUT: usize = 700;

fn text() -> Vec<u8> {
    (0..60).flat_map(|i| format!("row {i} of the table, {};", i * i).into_bytes()).collect()
}

fn with_dict(block: u32, frame: &[u8]) -> Vec<u8> {
    [&payload::WITH_DICT[..], &block.to_le_bytes(), frame].concat()
}

/// A pack of two streams (the second one's payload names block 0), and CHUNKED and RAW rows of the same text.
/// `codec` XZ: each stream is its own payload; BLOCK: both are blocks. Rows are as long as ZLIB where a zlib request
/// reads them.
fn pack(second: &[u8], codec: u8) -> Vec<u8> {
    let (all, z) = (text(), ZLIB.len() as u32);
    let chunked = [&(3u32 << 30 | WHOLE.len() as u32).to_le_bytes()[..], WHOLE].concat();
    let mut data = Vec::new();
    let mut put = |b: &[u8]| {
        data.extend_from_slice(b);
        ((48 + data.len() - b.len()) as u64, b.len() as u32)
    };
    let (first, rest, chunks, whole) = (put(FIRST), put(second), put(&chunked), put(WHOLE));
    let n = |at: usize| (all.len() - at) as u32;
    let rows: [Row; 4] = if codec == BLOCK {
        [(z, CUT as u32, 0, 0, BLOCK, 0), (z, n(CUT), 1, 0, BLOCK, 0), (n(0), n(0), chunks.0, chunks.1, CHUNKED, 12), (z, n(0), 2, 0, BLOCK, 0)]
    } else {
        [(z, CUT as u32, first.0, first.1, XZ, 0), (z, n(CUT), rest.0, rest.1, XZ, 0), (n(0), n(0), chunks.0, chunks.1, CHUNKED, 12), (z, n(0), whole.0, whole.1, XZ, 0)]
    };
    let mut f = pack_of(&data, &rows, None);
    f[20] = 3;
    for ((at, len), size) in [(first, CUT as u32), (rest, n(CUT)), (whole, n(0))] {
        f.extend_from_slice(&at.to_le_bytes());
        f.extend_from_slice(&len.to_le_bytes());
        f.extend_from_slice(&size.to_le_bytes());
    }
    f
}

#[test]
fn zstd_payloads_read_as_xz_ones_do() {
    let all = text();
    for codec in [XZ, BLOCK] {
        let p = Pack::open(pack(&with_dict(0, SECOND), codec)).unwrap();
        let z = ZLIB.len() as u32;
        let mut out = vec![0u8; all.len()];
        assert_eq!(p.zlib_request(0, z, &mut out).unwrap(), CUT);
        assert_eq!(out[..CUT], all[..CUT]);
        assert_eq!(p.zlib_request(u64::from(z), z, &mut out).unwrap(), all.len() - CUT);
        assert_eq!(out[..all.len() - CUT], all[CUT..], "with a dictionary");
        out.fill(0);
        assert!(p.read_plain(u64::from(2 * z), &mut out).unwrap());
        assert_eq!(out, all, "a chunk");
    }
}

/// Another size than the row says, a frame cut short, a damaged one, a dictionary that is missing, names itself or
/// needs one: all refused, none a panic.
#[test]
fn a_damaged_zstd_payload_is_refused() {
    let n = text().len() - CUT;
    assert!(payload::unpack(FIRST, CUT, None).is_ok());
    for (payload, size) in [(FIRST, CUT - 1), (FIRST, CUT + 1), (&FIRST[..FIRST.len() - 1], CUT), (&FIRST[..4], CUT), (&FIRST[..3], CUT), (&[], 0)] {
        assert!(payload::unpack(payload, size, None).is_err(), "{} bytes for {size}", payload.len());
    }
    assert!(payload::unpack(&with_dict(0, SECOND), n, None).is_err());
    assert!(payload::unpack(&with_dict(0, SECOND), n, Some(&baremetal_zstd::Dictionary::new(&text()[..CUT]).unwrap())).unwrap() == text()[CUT..]);
    for second in [with_dict(1, SECOND), with_dict(9, SECOND), with_dict(0, &[]), with_dict(0, &SECOND[..9]), payload::WITH_DICT.to_vec()] {
        for codec in [XZ, BLOCK] {
            let p = Pack::open(pack(&second, codec)).unwrap();
            let z = ZLIB.len() as u32;
            assert!(matches!(p.zlib_request(u64::from(z), z, &mut vec![0; n]), Err(Error::Format(_))), "{second:?}");
            assert!(p.zlib_request(0, z, &mut [0; CUT]).is_ok(), "its neighbour still reads");
        }
    }
}

/// A plain read inside a packed stream gives the original's bytes when the pack holds its whole archive, and stays
/// refused (left to the overlays) when it does not.
#[test]
fn a_whole_pack_answers_plain_reads_of_its_streams() {
    let z = ZLIB.len() as u64;
    let at = 2 * z + text().len() as u64;
    let whole = pack(&with_dict(0, SECOND), XZ);
    let mut out = [0u8; 40];
    let plain = Pack::open(whole.clone()).unwrap();
    assert!(matches!(plain.read_plain(at + 5, &mut out), Err(Error::NeedsDeflater { .. })));
    let p = plain.answer_every_read();
    assert!(p.read_plain(at + 5, &mut out).unwrap());
    assert_eq!(out, ZLIB[5..45]);
    // across the end of the chunked row into the stream
    assert!(p.read_plain(at - 10, &mut out).unwrap());
    assert_eq!((&out[..10], &out[10..]), (&text()[text().len() - 10..], &ZLIB[..30]));
    // one ABSENT row anywhere: a part of an archive, read as before
    let mut part = whole;
    let table = u64_at(&part, 24) as usize;
    part[table + 32 + 28] = ABSENT;
    let p = Pack::open(part.clone()).unwrap().answer_every_read_of(false);
    assert!(matches!(p.read_plain(at + 5, &mut out), Err(Error::NeedsDeflater { .. })));
    // with no source to ask, the part it holds is answered, and what it lacks stays missing
    let p = Pack::open(part).unwrap().answer_every_read_of(true);
    assert!(p.read_plain(at + 5, &mut out).unwrap());
    assert_eq!(out, ZLIB[5..45]);
    assert!(matches!(p.read_plain(z + 5, &mut out), Err(Error::Absent { .. })));
}

#[test]
fn deflate_gives_the_title_builders_bytes() {
    assert_eq!(payload::deflate(&text()).unwrap(), ZLIB);
    for n in [0usize, 1, 63, 70_000] {
        let data: Vec<u8> = (0..n as u64).map(byte_at).collect();
        let z = payload::deflate(&data).unwrap();
        assert_eq!(miniz_oxide::inflate::decompress_to_vec_zlib(&z).unwrap(), data, "{n} bytes");
    }
}

/// A texture's level 1 kept as the original has it (RAW) rebuilds the same top level as one stored decoded.
#[test]
fn a_level_1_stream_kept_raw_rebuilds_the_top_level() {
    let u = |v: u32| v.to_le_bytes();
    // 512x512 BC1: 32 pages of level 0 and what follows; the one level 1 stream lies on every page
    let mut t = [&b"TEX2"[..], &u(1)].concat();
    let pages = 64;
    for v in [512, 512, 1, 10, 71, 0x105, 0, pages, pages, 1] {
        t.extend(u(v));
    }
    for page in 0..pages {
        t.extend(0u64.to_le_bytes());
        t.extend([u(page), u(text().len() as u32), u(8)].concat());
    }
    t.extend((ZLIB.len() as u64).to_le_bytes());
    t.extend(u(0));
    let top = |payload: &[u8], codec: u8| {
        let level1 = (ZLIB.len() as u32, if codec == RAW { 0 } else { text().len() as u32 }, 48, payload.len() as u32, codec, 0);
        let p = Pack::open(pack_of(payload, &[level1, (16, 65536, 0, 0, DROPPED, 0)], Some(&t))).unwrap();
        let mut out = vec![0u8; 65536];
        p.zlib_request(ZLIB.len() as u64, 16, &mut out).map(|n| (n, out))
    };
    let (n, bytes) = top(WHOLE, XZ).unwrap();
    assert_eq!(n, 65536);
    assert!(bytes.iter().any(|&b| b != 0));
    assert!(top(ZLIB, RAW).unwrap() == (n, bytes));
}

/// Plain reads of a LOSSY and of a DROPPED stream of a whole pack: as long as the original, and it unpacks to what a
/// zlib request gets; to zeros where that does not fit. Refused, as before, when the pack holds a part.
#[test]
fn a_whole_pack_stands_in_for_streams_it_gave_up() {
    let table = |spare: usize| {
        let mut f = pack_of(WHOLE, &[((ZLIB.len() + spare) as u32, text().len() as u32, 48, WHOLE.len() as u32, XZ, 0), (9, 0, 48, 9, RAW, 0)], None);
        let row = u64_at(&f, 24) as usize;
        f[row + 29] = LOSSY;
        f
    };
    for spare in [0, 1, 4, 5, 6, 23, 5000] {
        let long = ZLIB.len() + spare;
        let p = Pack::open(table(spare)).unwrap().answer_every_read();
        let mut out = vec![9u8; long + 9];
        assert!(!p.read_plain(0, &mut out).unwrap(), "not the original's");
        assert_eq!(out[long..], WHOLE[..9], "the row after it");
        assert_eq!(inflate(true, &out[..long], text().len()).unwrap(), text(), "{spare} to spare");
        let mut part = vec![0u8; 20];
        assert!(!p.read_plain(3, &mut part).unwrap());
        assert_eq!(part, out[3..23]);
    }
    // 200 bytes hold zeros, not the text
    let mut f = table(0);
    let row = u64_at(&f, 24) as usize;
    f[row..][8..12].copy_from_slice(&200u32.to_le_bytes());
    f[row + 32..][..8].copy_from_slice(&200u64.to_le_bytes());
    f[8..16].copy_from_slice(&209u64.to_le_bytes());
    let p = Pack::open(f).unwrap().answer_every_read();
    let mut out = [0u8; 200];
    assert!(!p.read_plain(0, &mut out).unwrap());
    assert_eq!(inflate(true, &out, text().len()).unwrap(), vec![0; text().len()]);
    assert!(matches!(Pack::open(table(0)).unwrap().read_plain(0, &mut out), Err(Error::NoOriginal { .. })));
}

/// A stream of the list gets the short answer, whatever the request's codec, and nothing is read for it: not even the
/// entry table. Its neighbour, and a request of another size, are served as ever.
#[test]
fn a_stream_that_is_never_shown_is_not_read() {
    struct Gone(Vec<u8>, std::sync::atomic::AtomicBool);
    impl Source for Gone {
        fn size(&self) -> std::io::Result<u64> {
            self.0.size()
        }
        fn read_at(&self, at: u64, out: &mut [u8]) -> std::io::Result<()> {
            assert!(!self.1.load(std::sync::atomic::Ordering::Relaxed), "read");
            self.0.read_at(at, out)
        }
    }
    let z = ZLIB.len() as u32;
    let f = pack_of(&[ZLIB, WHOLE].concat(), &[(z, z, 48, z, RAW, 0), (z, text().len() as u32, 48 + u64::from(z), WHOLE.len() as u32, XZ, 0)], None);
    let mut p = Pack::open(Gone(f, false.into())).unwrap();
    p.unshown = unshown::tests::streams(2 * u64::from(z), &[(0, z)]);
    p.src.1.store(true, std::sync::atomic::Ordering::Relaxed);
    for zlib in [true, false] {
        assert_eq!(p.request_view(0, z, text().len(), zlib).unwrap().unwrap()[..], [0; 16]);
    }
    p.src.1.store(false, std::sync::atomic::Ordering::Relaxed);
    assert!(p.request_view(0, z - 1, text().len(), true).unwrap().is_none(), "another size: read plain");
    assert_eq!(p.request_view(u64::from(z), z, text().len(), true).unwrap().unwrap()[..], text());
    let mut plain = vec![0; ZLIB.len()];
    p.read_plain(0, &mut plain).unwrap();
    assert_eq!(plain, ZLIB, "a plain read still gives the original");
}
