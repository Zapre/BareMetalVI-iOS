//! halfpack TTPF CASES (score | pack OUT): half-resolution copies of single-level BC textures.
//! CASES lines as score.rs: `id width height depth mips format layout base_page run_pages`.
//! Level 0 (slice 0) is detiled, decoded, averaged 2x2 (in linear light for sRGB formats) and encoded again
//! (intel_tex_2, ISPC: BC1/BC3/BC4/BC5/BC7). `score` rebuilds level 0 from that copy as the phone does
//! (ttsynth::expand_half) and prints `id psnr half_bytes level_bytes`; `pack` writes OUT: per texture u32 id,
//! u32 length, the copy's linear blocks.
use intel_tex_2::{RSurface, RgSurface, RgbaSurface};
use rayon::prelude::*;
use std::io::{BufRead, Write};

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let (ttpf, cases, mode) = (&a[0], &a[1], a[2].as_str());
    let data = std::fs::read(ttpf).expect("ttpf");
    let u32_at = |o: usize| u32::from_le_bytes(data[o..o + 4].try_into().unwrap());
    let count = u32_at(4) as usize;
    let recs: Vec<u64> = (0..=count)
        .map(|j| u64::from_le_bytes(data[16 + 8 * j..24 + 8 * j].try_into().unwrap()))
        .collect();
    let pos: Vec<u32> = recs
        .iter()
        .map(|r| ((r >> 30) & 0x3F_FFFF) as u32)
        .collect();
    let lines: Vec<String> = std::io::BufReader::new(std::fs::File::open(cases).unwrap())
        .lines()
        .map(Result::unwrap)
        .collect();
    let res: Vec<(u64, Result<(Vec<u8>, f64, usize), String>)> = lines
        .par_iter()
        .map(|line| {
            let v: Vec<u64> = line
                .split_whitespace()
                .map(|x| x.parse().unwrap())
                .collect();
            let t = ttsynth::Tex {
                width: v[1] as u32,
                height: v[2] as u32,
                depth: v[3] as u32,
                mips: v[4] as u32,
                format: v[5] as u32,
                layout: v[6] as u32,
            };
            (
                v[0],
                one(
                    &data,
                    &recs,
                    &pos,
                    count,
                    &t,
                    v[7] as u32,
                    v[8] as u32,
                    mode == "score",
                ),
            )
        })
        .collect();
    let mut out = (mode == "pack")
        .then(|| std::io::BufWriter::new(std::fs::File::create(&a[3]).expect("out")));
    for (id, r) in res {
        match r {
            Ok((half, psnr, level)) => {
                if let Some(o) = out.as_mut() {
                    o.write_all(&(id as u32).to_le_bytes()).unwrap();
                    o.write_all(&(half.len() as u32).to_le_bytes()).unwrap();
                    o.write_all(&half).unwrap();
                }
                println!("{id} {psnr:.2} {} {level}", half.len());
            }
            Err(e) => println!("{id} skip {e}"),
        }
    }
}

fn srgb(format: u32) -> bool {
    matches!(format, 72 | 78 | 99)
}

fn to_lin(v: u8) -> f32 {
    let c = v as f32 / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn to_srgb(l: f32) -> u8 {
    let c = if l <= 0.0031308 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    };
    (c * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

#[allow(clippy::too_many_arguments)]
fn one(
    data: &[u8],
    recs: &[u64],
    pos: &[u32],
    count: usize,
    t: &ttsynth::Tex,
    base: u32,
    run: u32,
    score: bool,
) -> Result<(Vec<u8>, f64, usize), String> {
    let l = ttsynth::layout(t)?;
    let (bc, bs) = ttsynth::bc_of(t.format).ok_or("format")?;
    let mut buf = vec![0u8; run as usize * 4096];
    let first = pos[..count].partition_point(|&p| p < base);
    for j in first..count {
        if pos[j] >= base + run {
            break;
        }
        let r = recs[j];
        let off = ((r & 0x3FF_FFFF) * 256) as usize;
        let next = ((recs[j + 1] & 0x3FF_FFFF) * 256) as usize;
        let end = if next == 0 { data.len() } else { next } - (r >> 52) as usize;
        let codec = ((r >> 26) & 15) as u8;
        let span = if j + 1 < count && pos[j + 1] > pos[j] {
            (pos[j + 1] - pos[j]) as usize * 4096
        } else {
            (base + run - pos[j]) as usize * 4096
        };
        let d = ttsynth::unpack_stream(codec, &data[off..end.min(data.len())], span)?;
        let at = (pos[j] - base) as usize * 4096;
        let n = d.len().min(buf.len().saturating_sub(at));
        buf[at..at + n].copy_from_slice(&d[..n]);
    }
    if (buf.len() as u64) < l.size {
        return Err("run shorter than the layout".into());
    }
    let (w0, h0) = (l.mips[0].width as usize, l.mips[0].height as usize);
    let mut blocks = vec![0u8; w0 * h0 * bs];
    l.detile(&buf, 0, 0, &mut blocks, w0 * bs, 0)
        .map_err(|e| format!("{e:?}"))?;
    // decode level 0 to RGBA
    let (pw, ph) = (w0 * 4, h0 * 4);
    let mut img = vec![0u8; pw * ph * 4];
    let mut px = [0u8; 64];
    for by in 0..h0 {
        for bx in 0..w0 {
            ttsynth::decode_block(bc, &blocks[(by * w0 + bx) * bs..][..bs], &mut px);
            for y in 0..4 {
                let o = ((by * 4 + y) * pw + bx * 4) * 4;
                img[o..o + 16].copy_from_slice(&px[y * 16..y * 16 + 16]);
            }
        }
    }
    // 2x2 average (linear light for sRGB colour channels)
    let (hw, hh) = (w0.div_ceil(2) * 4, h0.div_ceil(2) * 4);
    let mut small = vec![0u8; hw * hh * 4];
    let lin = srgb(t.format);
    for y in 0..hh {
        for x in 0..hw {
            for k in 0..4 {
                let mut s = 0f32;
                for (dy, dx) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                    let (sx, sy) = ((2 * x + dx).min(pw - 1), (2 * y + dy).min(ph - 1));
                    let v = img[(sy * pw + sx) * 4 + k];
                    s += if lin && k < 3 { to_lin(v) } else { v as f32 };
                }
                s /= 4.0;
                small[(y * hw + x) * 4 + k] = if lin && k < 3 {
                    to_srgb(s)
                } else {
                    (s + 0.5).clamp(0.0, 255.0) as u8
                };
            }
        }
    }
    let half = encode(bc, &small, hw as u32, hh as u32);
    let mut psnr = 0.0;
    if score {
        let mut rebuilt = buf.clone();
        ttsynth::expand_half(t, &half, &mut rebuilt)?;
        let mut b2 = vec![0u8; w0 * h0 * bs];
        l.detile(&rebuilt, 0, 0, &mut b2, w0 * bs, 0)
            .map_err(|e| format!("{e:?}"))?;
        let (mut se, mut cnt) = (0f64, 0u64);
        let (mut pa, mut pb) = ([0u8; 64], [0u8; 64]);
        for i in 0..w0 * h0 {
            ttsynth::decode_block(bc, &blocks[i * bs..][..bs], &mut pa);
            ttsynth::decode_block(bc, &b2[i * bs..][..bs], &mut pb);
            for k in 0..64 {
                if k % 4 == 3 && bc != 3 && bc != 7 {
                    continue;
                }
                let d = pa[k] as f64 - pb[k] as f64;
                se += d * d;
                cnt += 1;
            }
        }
        psnr = 10.0 * (255.0f64 * 255.0 / (se / cnt as f64).max(1e-9)).log10();
    }
    Ok((half, psnr, w0 * h0 * bs))
}

fn encode(bc: u8, rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
    let s = RgbaSurface {
        data: rgba,
        width: w,
        height: h,
        stride: w * 4,
    };
    match bc {
        1 => intel_tex_2::bc1::compress_blocks(&s),
        3 => intel_tex_2::bc3::compress_blocks(&s),
        4 => {
            let r: Vec<u8> = rgba.chunks(4).map(|p| p[0]).collect();
            intel_tex_2::bc4::compress_blocks(&RSurface {
                data: &r,
                width: w,
                height: h,
                stride: w,
            })
        }
        5 => {
            let rg: Vec<u8> = rgba.chunks(4).flat_map(|p| [p[0], p[1]]).collect();
            intel_tex_2::bc5::compress_blocks(&RgSurface {
                data: &rg,
                width: w,
                height: h,
                stride: w * 2,
            })
        }
        _ => intel_tex_2::bc7::compress_blocks(&intel_tex_2::bc7::alpha_basic_settings(), &s),
    }
}
