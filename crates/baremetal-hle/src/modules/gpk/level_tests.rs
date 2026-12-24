use super::*;
use crate::modules::gpk::textures::{Tex, bc_of, decode_block, layout};

/// A zstd frame of raw blocks.
fn zstd(data: &[u8]) -> Vec<u8> {
    let mut f = vec![0x28, 0xB5, 0x2F, 0xFD, 0xA0];
    f.extend((data.len() as u32).to_le_bytes());
    let n = data.chunks(1 << 17).count();
    for (i, c) in data.chunks(1 << 17).enumerate() {
        f.extend(&((c.len() as u32) << 3 | u32::from(i + 1 == n)).to_le_bytes()[..3]);
        f.extend(c);
    }
    f
}

/// The packs of one texture whose finest `gone` levels are dropped: its layout, its bytes, and the pack. The levels
/// kept are one stream (row 0, packed size 100), each level dropped one more. `bcpack`: row 0 is a BCPack stream's,
/// stored unpacked.
struct Sample {
    tex: Tex,
    whole: Vec<u8>,
    levels: Vec<Range<usize>>,
    pack: Pack<Vec<u8>>,
}
use std::ops::Range;

fn sample(format: u32, mode: u32, side: u32, gone: usize, bcpack: bool) -> Sample {
    let tex = Tex { width: side, height: side, depth: 1, mips: side.ilog2() + 1, format, layout: 0x100 | mode };
    let l = layout(&tex).unwrap();
    let end = |m: usize| l.mips.iter().map(|n| n.offset).filter(|&o| o > l.mips[m].offset).min().unwrap_or(l.slice_size) as usize;
    let levels: Vec<_> = (0..l.mips.len()).map(|m| l.mips[m].offset as usize..end(m)).collect();
    let mut x = 1u32;
    let whole: Vec<u8> = (0..l.size)
        .map(|_| {
            x = x.wrapping_mul(0x0019_660D).wrapping_add(0x3C6E_F35F);
            (x >> 24) as u8
        })
        .collect();
    let kept = &whole[..levels[gone].end];
    let stored = if bcpack { zstd(kept) } else { miniz_oxide::deflate::compress_to_vec_zlib(kept, 1) };
    let mut rows = vec![(100, if bcpack { kept.len() as u32 } else { 100 }, 48, stored.len() as u32, if bcpack { XZ } else { RAW }, 0)];
    let mut t = b"TEX2\x01\0\0\0".to_vec();
    let mut u = |v: u32| t.extend(v.to_le_bytes());
    for v in [side, side, 1, tex.mips, format, tex.layout, 1000, (l.size as u32).div_ceil(4096), 1, gone as u32] {
        u(v);
    }
    for v in [0, 0, 1000, kept.len() as u32, if bcpack { 7 } else { 8 }] {
        u(v);
    }
    for (i, m) in (0..gone).rev().enumerate() {
        rows.push((100, levels[m].len() as u32, 0, 0, DROPPED, 0));
        for v in [100 * (i as u32 + 1), 0, 1000 + (levels[m].start / 4096) as u32] {
            u(v);
        }
    }
    let mut f = pack_of(&stored, &rows, Some(&t));
    if bcpack {
        let table = u64_at(&f, 24) as usize;
        f[table + 29] = UNPACKED;
    }
    Sample { tex, whole, levels, pack: Pack::open(f).unwrap() }
}

impl Sample {
    /// The texels of level `m` of a run that has it.
    fn texels(&self, run: &[u8], m: usize) -> Vec<[u8; 4]> {
        let l = layout(&self.tex).unwrap();
        let (bc, bs) = bc_of(self.tex.format).unwrap();
        let (w, h) = (l.mips[m].width as usize, l.mips[m].height as usize);
        let mut linear = vec![0; w * h * bs];
        let mut run = run.to_vec();
        run.resize(l.size as usize, 0);
        l.detile(&run, m as u32, 0, &mut linear, w * bs, 0).unwrap();
        let mut out = vec![[0; 4]; w * h * 16];
        for (i, b) in linear.chunks_exact(bs).enumerate() {
            let mut px = [0; 64];
            decode_block(bc, b, &mut px);
            for (k, p) in px.chunks_exact(4).enumerate() {
                out[(i / w * 4 + k / 4) * w * 4 + i % w * 4 + k % 4].copy_from_slice(p);
            }
        }
        out
    }

    /// Level `m` as the pack answers a request for it, over bytes that must all be written.
    fn answer(&self, gone: usize, m: usize, zlib: bool) -> Vec<u8> {
        let offset = 100 * (gone - m) as u64;
        let have = self.pack.request_view(offset, 100, self.levels[m].len(), zlib).unwrap().unwrap().to_vec();
        assert_eq!(have.len(), self.levels[m].len());
        let mut out = vec![0xEE; have.len()];
        assert_eq!(self.pack.bcpack_request(offset, 100, 7, &mut out).unwrap(), have.len());
        assert!(out == have);
        let mut run = vec![0; self.levels[m].start];
        run.extend(have);
        run
    }
}

/// A level that is not in the pack is the finest one that is, blown up: whichever of them is asked for first, and
/// whether or not the finest one kept lies in the tail.
#[test]
fn levels_far_above_the_ones_kept_are_these_blown_up() {
    // BC1 at 256 lies in the tail of a texture of 64 KiB blocks (mode 9), and outside that of 4 KiB blocks (mode 5).
    for (format, mode) in [(71, 9), (71, 5), (80, 9), (83, 9), (77, 5)] {
        for (side, gone) in [(512u32, 1usize), (1024, 2)] {
            for first in 0..gone {
                let s = sample(format, mode, side, gone, false);
                let kept = s.texels(&s.whole, gone);
                for m in (0..gone).map(|i| (first + i) % gone) {
                    let have = s.texels(&s.answer(gone, m, true), m);
                    let (w, by) = ((side >> m) as usize, 1 << (gone - m));
                    for (i, p) in have.iter().enumerate() {
                        assert_eq!(p, &kept[i / w / by * (w / by) + i % w / by], "{format} {mode} {side} level {m} texel {i}");
                    }
                }
            }
        }
    }
}

/// Nothing is made for the levels above the one asked for.
#[test]
fn only_the_levels_asked_for_are_rebuilt() {
    let s = sample(71, 9, 1024, 2, false);
    s.answer(2, 1, true);
    let key = Key { pack: s.pack.id, kind: Kind::Run, a: 0, b: 0 };
    assert_eq!(cached(key).unwrap().len(), s.levels[1].end);
    s.answer(2, 0, true);
    assert_eq!(cached(key).unwrap().len(), s.levels[0].end);
}

/// A BCPack stream stored unpacked: its decoded bytes for a BCPack request of exactly its size, a source for the levels
/// above it, and refused where its original bytes would be needed.
#[test]
fn a_bcpack_stream_may_be_stored_unpacked() {
    let s = sample(98, 9, 512, 1, true);
    let kept = &s.whole[..s.levels[1].end];
    assert!(s.pack.request_view(0, 100, kept.len(), false).unwrap().unwrap()[..] == *kept);
    let mut out = vec![0; kept.len()];
    assert_eq!(s.pack.bcpack_request(0, 100, 7, &mut out).unwrap(), kept.len());
    assert!(out == kept);
    assert!(s.pack.request_view(0, 100, kept.len(), true).unwrap().is_none(), "not a zlib stream");
    assert!(s.pack.request_view(0, 99, kept.len(), false).unwrap().is_none(), "another size");
    assert!(matches!(s.pack.read_plain(0, &mut [0; 100]), Err(Error::NoOriginal { offset: 0 })));
    let (have, below) = (s.texels(&s.answer(1, 0, false), 0), s.texels(&s.whole, 1));
    let off = have.iter().enumerate().map(|(i, p)| {
        let q = below[i / 1024 * 256 + i % 512 / 2];
        (0..4).map(|k| u64::from(p[k].abs_diff(q[k]))).sum::<u64>()
    });
    // (random blocks: a BC7 block of one mode stands for four texels' colours)
    assert!(off.sum::<u64>() / (have.len() as u64 * 4) < 40);
}

/// What the host compares the title's format with: the archive's format of a stream, and whether the pack has it.
#[test]
fn a_stream_s_format_and_whether_it_is_rebuilt_are_known() {
    let index = texture_index(512, &[(1024, 85), (1280, 90), (1536, 300)], &[(98, 85), (72, 256)]);
    let n = 1024u32;
    let mut data = index;
    data.resize(n as usize + 256, 0);
    let rows = [(n + 256, n + 256, 48, n + 256, RAW, 0), (256, 8192, 0, 0, DROPPED, 0), (256, 9, 48, 9, RAW, 0)];
    let p = Pack::open(pack_of(&data, &rows, None)).unwrap();
    let of = |offset| p.texture_stream(offset).map(|s| (s.format, s.rebuilt));
    assert_eq!([1024, 1280, 1536, 1792, 0].map(of), [Some((98, false)), Some((98, true)), Some((72, false)), None, None]);
}

/// Texture levels of real packs, rebuilt: `GPK_LEVELS=<pack folder>`. Every dropped stream must be rebuilt; says how
/// long that takes by format and level side, and how the archive's index compares with `GPK_FORMATS=<folder>` (u32
/// offset / 256, u32 format per stream).
#[test]
#[ignore = "needs a pack folder"]
fn dropped_levels_of_real_packs() {
    let dir = std::path::PathBuf::from(std::env::var_os("GPK_LEVELS").unwrap());
    let formats = std::path::PathBuf::from(std::env::var_os("GPK_FORMATS").unwrap());
    let most: usize = std::env::var("GPK_MOST").map_or(usize::MAX, |v| v.parse().unwrap());
    let mut packs = vec![];
    let mut dirs = vec![dir.join("data/ttdb")];
    while let Some(d) = dirs.pop() {
        for f in std::fs::read_dir(d).unwrap().flatten() {
            if f.path().is_dir() { dirs.push(f.path()) } else if f.path().to_string_lossy().ends_with(".ttpf.gpk") { packs.push(f.path()) }
        }
    }
    packs.sort();
    let mut times: std::collections::BTreeMap<(u32, u32), (u64, f64)> = Default::default();
    let (mut streams, mut wrong, mut unknown, mut sum) = (0u64, 0u64, 0u64, 0u64);
    for path in packs {
        let name = path.strip_prefix(&dir).unwrap().to_string_lossy().replace('\\', "/").replace(".gpk", "").to_lowercase();
        let p = Pack::open(std::fs::File::open(&path).unwrap()).unwrap();
        let known = std::fs::read(formats.join(name.replace('/', "_") + ".bin")).unwrap();
        for r in known.chunks_exact(8) {
            let got = p.texture_stream(u64::from(u32_at(r, 0)) * 256).unwrap().format;
            streams += 1;
            unknown += u64::from(u32_at(r, 4) == 0);
            wrong += u64::from(u32_at(r, 4) != 0 && got != u32_at(r, 4));
        }
        let mut done = std::collections::HashSet::new();
        for &(offset, k, _) in p.dropped.iter().take(most) {
            let Some((_, e)) = p.find(offset).unwrap() else { continue };
            if e.codec != DROPPED || e.dsz < 4096 { continue }
            let t = p.texture(k as usize).unwrap();
            let started = std::time::Instant::now();
            let d = p.rebuilt(offset, e).unwrap_or_else(|x| panic!("{name} {offset:#x}: {x}"));
            sum = sum.wrapping_mul(31).wrapping_add(fnv(&d));
            if done.insert(k) {
                let at = times.entry((t.format, t.width.max(t.height))).or_default();
                *at = (at.0 + 1, at.1 + started.elapsed().as_secs_f64());
            }
        }
    }
    println!("streams {streams}, format differs {wrong}, not in the list {unknown}; checksum of the rebuilt bytes {sum:016x}");
    for ((format, side), (n, s)) in times {
        println!("format {format} side {side}: {n} levels, {:.2} ms each", 1000. * s / n as f64);
    }
}
