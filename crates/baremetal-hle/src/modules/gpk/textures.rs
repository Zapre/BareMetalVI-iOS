//! Texture levels a phone pack does not store, rebuilt (the port of gta6-port `tools/ttsynth`, which Larp's reader
//! uses): dropped levels are magnified from the one below in the console's tiled layout ([`rebuild`]), a single-level
//! texture from its half-resolution copy ([`expand_half`]); [`unpack_stream`] decodes a level-1 stream (zlib or
//! BCPack). Block-domain work for BC1/3/4/5, decode + mode-6 encode for BC7.

use baremetal_formats::texture::{Dimension, Layout, Swizzle, Texture, TextureDesc};
use std::ops::Range;

#[derive(Debug, Clone, Copy)]
pub struct Tex {
    pub width: u32,
    pub height: u32,
    /// Array size (2D textures only).
    pub depth: u32,
    pub mips: u32,
    /// DXGI format number.
    pub format: u32,
    /// The D3D12 layout field: `0x100 | swizzle mode`.
    pub layout: u32,
}

/// The BC family of a DXGI format and its block bytes.
pub fn bc_of(format: u32) -> Option<(u8, usize)> {
    Some(match format {
        70..=72 => (1, 8),
        76..=78 => (3, 16),
        79..=81 => (4, 8),
        82..=84 => (5, 16),
        97..=99 => (7, 16),
        _ => return None,
    })
}

pub fn layout(t: &Tex) -> Result<Layout, String> {
    let swizzle = match t.layout {
        1 => Swizzle::LINEAR,
        l if l & !0xff == 0x100 => Swizzle(l & 0xff),
        l => return Err(format!("layout {l:#x}")),
    };
    let tex = Texture::new(&TextureDesc {
        dimension: Dimension::Tex2d,
        width: t.width,
        height: t.height,
        depth_or_array: t.depth.max(1),
        mips: t.mips,
        format: t.format,
        samples: 1,
        swizzle,
    })
    .map_err(|e| format!("{e:?}"))?;
    let plane = tex.planes.into_iter().next().ok_or("no plane")?;
    if !plane.layout.addressable() {
        return Err("layout not addressable".into());
    }
    Ok(plane.layout)
}

/// Fills the levels of `run` (the whole texture, `layout.size` bytes) that are not in it: from the finest level that
/// lies in the `kept` byte ranges whole, level by level up to the one byte `end - 1` lies in. The bytes behind that
/// level are cut off: they hold nothing. Level 1 is taken for whole when no level is.
pub fn rebuild(t: &Tex, run: &mut Vec<u8>, kept: &mut [Range<usize>], end: usize) -> Result<(), String> {
    let l = layout(t)?;
    let slices = t.depth.max(1) as usize;
    if l.mips.len() < 2 || (run.len() as u64) < l.size {
        return Err("no level below the top, or short buffer".into());
    }
    // A level reaches to the next one behind it; those of the tail share its block.
    let slice = l.slice_size;
    let last = |m: usize| l.mips.iter().map(|n| n.offset).filter(|&o| o > l.mips[m].offset).min().unwrap_or(slice);
    kept.sort_by_key(|r| r.start);
    let whole = |m: usize| {
        (0..slices as u64).all(|s| {
            let (from, to) = ((s * slice + l.mips[m].offset) as usize, (s * slice + last(m)) as usize);
            kept.iter().fold(from, |have, r| if r.start <= have { have.max(r.end) } else { have }) >= to
        })
    };
    let finest = (1..l.mips.len()).find(|&m| whole(m)).unwrap_or(1);
    let wanted = if slices > 1 { 0 } else { (0..finest).rev().find(|&m| last(m) >= end as u64).unwrap_or(0) };
    for m in (wanted..finest).rev() {
        magnify(t, &l, run, m)?;
    }
    if wanted > 0 {
        run.truncate(last(wanted) as usize);
    }
    Ok(())
}

/// Writes mip `m` of every array slice of `buf` from the mip below it.
fn magnify(t: &Tex, l: &Layout, buf: &mut [u8], m: usize) -> Result<(), String> {
    let (bc, bs) = bc_of(t.format).ok_or("not a BC format")?;
    let (w0, h0) = (l.mips[m].width as usize, l.mips[m].height as usize);
    let (w1, h1) = (l.mips[m + 1].width as usize, l.mips[m + 1].height as usize);
    let mut src = vec![0u8; w1 * h1 * bs];
    let mut dst = vec![0u8; w0 * h0 * bs];
    for slice in 0..t.depth.max(1) {
        l.detile(buf, m as u32 + 1, slice, &mut src, w1 * bs, 0).map_err(|e| format!("detile {e:?}"))?;
        for y in 0..h0 {
            for x in 0..w0 {
                let (sx, sy) = ((x / 2).min(w1 - 1), (y / 2).min(h1 - 1));
                let s = &src[(sy * w1 + sx) * bs..][..bs];
                let d = &mut dst[(y * w0 + x) * bs..][..bs];
                upsample(bc, s, (x & 1) as u32 * 2, (y & 1) as u32 * 2, d);
            }
        }
        l.tile(buf, m as u32, slice, &dst, w0 * bs, 0).map_err(|e| format!("tile {e:?}"))?;
    }
    Ok(())
}

/// The destination block covering the 2x2 source texels at (`qx`, `qy`) of block `s`, magnified.
fn upsample(bc: u8, s: &[u8], qx: u32, qy: u32, d: &mut [u8]) {
    let src_texel = |i: u32| {
        let (px, py) = (i % 4, i / 4);
        (qy + py / 2) * 4 + qx + px / 2
    };
    match bc {
        1 => bc1(&s[..8], &mut d[..8], src_texel),
        4 => bc4(&s[..8], &mut d[..8], src_texel),
        3 => {
            bc4(&s[..8], &mut d[..8], src_texel);
            bc1(&s[8..16], &mut d[8..16], src_texel);
        }
        5 => {
            bc4(&s[..8], &mut d[..8], src_texel);
            bc4(&s[8..16], &mut d[8..16], src_texel);
        }
        _ => bc7(s, d, src_texel),
    }
}

fn bc1(s: &[u8], d: &mut [u8], src: impl Fn(u32) -> u32) {
    d[..4].copy_from_slice(&s[..4]);
    let idx = u32::from_le_bytes(s[4..8].try_into().unwrap());
    let mut out = 0u32;
    for i in 0..16 {
        out |= ((idx >> (2 * src(i))) & 3) << (2 * i);
    }
    d[4..8].copy_from_slice(&out.to_le_bytes());
}

fn bc4(s: &[u8], d: &mut [u8], src: impl Fn(u32) -> u32) {
    d[..2].copy_from_slice(&s[..2]);
    let mut b = [0u8; 8];
    b[..6].copy_from_slice(&s[2..8]);
    let idx = u64::from_le_bytes(b);
    let mut out = 0u64;
    for i in 0..16 {
        out |= ((idx >> (3 * src(i))) & 7) << (3 * i);
    }
    d[2..8].copy_from_slice(&out.to_le_bytes()[..6]);
}

/// BC7: the source block's texels, magnified, as one mode 6 block: four colours, each over 2x2 texels.
fn bc7(s: &[u8], d: &mut [u8], src: impl Fn(u32) -> u32) {
    let mut px = [0u8; 64];
    bcdec_rs::bc7(s, &mut px, 16);
    let mut c = [[0u8; 4]; 4];
    for (c, i) in c.iter_mut().zip([0, 2, 8, 10]) {
        let k = src(i) as usize * 4;
        c.copy_from_slice(&px[k..k + 4]);
    }
    encode(&c, |i| i / 8 * 2 + i % 4 / 2, d);
}

const W4: [i32; 16] = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];

/// A mode 6 block for 16 RGBA texels: endpoints the two texels furthest apart, each quantised to
/// 7 bits plus a p bit, indices the nearest interpolant.
#[cfg(test)]
pub fn encode_mode6(c: &[[u8; 4]; 16], d: &mut [u8]) {
    encode(c, |i| i, d);
}

/// The same for texels that are each one (`of`) of the colours `c`, of which the first is texel 0's.
fn encode<const N: usize>(c: &[[u8; 4]; N], of: impl Fn(usize) -> usize, d: &mut [u8]) {
    let dist = |a: &[u8; 4], b: &[u8; 4]| (0..4).map(|k| (a[k] as i32 - b[k] as i32).pow(2)).sum::<i32>();
    let (mut ia, mut ib, mut best) = (0, 0, -1);
    for i in 0..N {
        for j in i + 1..N {
            let v = dist(&c[i], &c[j]);
            if v > best {
                (ia, ib, best) = (i, j, v);
            }
        }
    }
    // Endpoint: 7 bits per channel and a p bit shared by the endpoint's channels.
    let quant = |e: &[u8; 4]| {
        let mut best = ([0u8; 4], 0u8, i32::MAX);
        for p in 0..2u8 {
            let mut q = [0u8; 4];
            let mut err = 0;
            for k in 0..4 {
                let v = ((e[k] as i32 - p as i32 + 1) / 2).clamp(0, 127) as u8;
                q[k] = v;
                err += (e[k] as i32 - (((v as i32) << 1) | p as i32)).pow(2);
            }
            if err < best.2 {
                best = (q, p, err);
            }
        }
        (best.0, best.1)
    };
    let (mut q0, mut p0) = quant(&c[ia]);
    let (mut q1, mut p1) = quant(&c[ib]);
    let full = |q: &[u8; 4], p: u8| q.map(|v| ((v << 1) | p) as i32);
    let pick = |e0: &[i32; 4], e1: &[i32; 4]| {
        let mut idx = [0u8; N];
        let steps = W4.map(|w| [0, 1, 2, 3].map(|ch| (e0[ch] * (64 - w) + e1[ch] * w + 32) >> 6));
        for (i, t) in c.iter().enumerate() {
            let mut b = (0u8, i32::MAX);
            for (k, step) in steps.iter().enumerate() {
                let err = (0..4).map(|ch| (step[ch] - t[ch] as i32).pow(2)).sum::<i32>();
                if err < b.1 {
                    b = (k as u8, err);
                }
            }
            idx[i] = b.0;
        }
        idx
    };
    let mut idx = pick(&full(&q0, p0), &full(&q1, p1));
    if idx[0] >= 8 {
        std::mem::swap(&mut q0, &mut q1);
        std::mem::swap(&mut p0, &mut p1);
        for v in idx.iter_mut() {
            *v = 15 - *v;
        }
    }
    // Bits, LSB first: mode (7: 0b1000000), R0 R1 G0 G1 B0 B1 A0 A1 (7 each), P0, P1, indices (first 3 bits).
    let mut bits: u128 = 1 << 6;
    let mut at = 7;
    let mut put = |v: u128, n: u32| {
        bits |= v << at;
        at += n;
    };
    for ch in 0..4 {
        put(q0[ch] as u128, 7);
        put(q1[ch] as u128, 7);
    }
    put(p0 as u128, 1);
    put(p1 as u128, 1);
    for i in 0..16 {
        put(idx[of(i)] as u128, if i == 0 { 3 } else { 4 });
    }
    d[..16].copy_from_slice(&bits.to_le_bytes());
}

/// RGBA texels of a BC block (for checks).
#[allow(dead_code)]
pub fn decode_block(bc: u8, s: &[u8], out: &mut [u8; 64]) {
    match bc {
        1 => bcdec_rs::bc1(s, out, 16),
        3 => bcdec_rs::bc3(s, out, 16),
        4 => {
            let mut r = [0u8; 16];
            bcdec_rs::bc4(s, &mut r, 4, false);
            for i in 0..16 {
                out[i * 4..i * 4 + 4].copy_from_slice(&[r[i], 0, 0, 255]);
            }
        }
        5 => {
            let mut rg = [0u8; 32];
            bcdec_rs::bc5(s, &mut rg, 8, false);
            for i in 0..16 {
                out[i * 4..i * 4 + 4].copy_from_slice(&[rg[i * 2], rg[i * 2 + 1], 0, 255]);
            }
        }
        _ => bcdec_rs::bc7(s, out, 16),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode6_round_trips_a_two_colour_block() {
        let mut c = [[10u8, 200, 30, 255]; 16];
        for i in 8..16 {
            c[i] = [250, 20, 120, 128];
        }
        let mut d = [0u8; 16];
        encode_mode6(&c, &mut d);
        let mut out = [0u8; 64];
        bcdec_rs::bc7(&d, &mut out, 16);
        for i in 0..16 {
            for k in 0..4 {
                assert!((out[i * 4 + k] as i32 - c[i][k] as i32).abs() <= 1, "texel {i} ch {k}");
            }
        }
    }
}

/// Level 0 of slice 0 rebuilt from a half-resolution copy of it (the phone pack's store for textures that have
/// no level 1 to rebuild from, docs/STORAGE.md): `half` is linear BC blocks, ceil(w0/2) x ceil(h0/2) blocks of
/// the level's block width w0 and height h0, magnified 2x in the block domain exactly as [`rebuild`] does
/// and tiled into level 0 of `buf` (the texture's decoded run).
pub fn expand_half(t: &Tex, half: &[u8], buf: &mut [u8]) -> Result<(), String> {
    let (bc, bs) = bc_of(t.format).ok_or("not a BC format")?;
    let l = layout(t)?;
    if (buf.len() as u64) < l.size {
        return Err("short buffer".into());
    }
    let (w0, h0) = (l.mips[0].width as usize, l.mips[0].height as usize);
    let (w1, h1) = (w0.div_ceil(2), h0.div_ceil(2));
    if half.len() < w1 * h1 * bs {
        return Err("short half-resolution copy".into());
    }
    let mut dst = vec![0u8; w0 * h0 * bs];
    for y in 0..h0 {
        for x in 0..w0 {
            let s = &half[((y / 2) * w1 + x / 2) * bs..][..bs];
            upsample(bc, s, (x & 1) as u32 * 2, (y & 1) as u32 * 2, &mut dst[(y * w0 + x) * bs..][..bs]);
        }
    }
    l.tile(buf, 0, 0, &dst, w0 * bs, 0).map_err(|e| format!("tile {e:?}"))
}

/// The decoded bytes of one .ttpf stream (RDS5 record codec): 8 zlib (RFC 1950), 1-7 BCPack of that BC number
/// (baremetal-formats' decoder and built-in tables; `dst_len` bytes, the stream's decoded page span), 0 plain.
pub fn unpack_stream(codec: u8, src: &[u8], dst_len: usize) -> Result<Vec<u8>, String> {
    match codec {
        8 => miniz_oxide::inflate::decompress_to_vec_zlib(src).map_err(|e| format!("zlib {:?}", e.status)),
        1..=7 => {
            static TABLES: std::sync::OnceLock<Result<baremetal_formats::bcpack::Tables, String>> = std::sync::OnceLock::new();
            let t = TABLES
                .get_or_init(|| baremetal_formats::bcpack::Tables::builtin().map_err(|e| format!("{e:?}")))
                .as_ref()
                .map_err(Clone::clone)?;
            let mut d = vec![0u8; dst_len];
            baremetal_formats::bcpack::decode(codec, src, &mut d, t).map_err(|e| format!("bcpack {e:?}"))?;
            Ok(d)
        }
        0 => Ok(src[..src.len().min(dst_len)].to_vec()),
        c => Err(format!("codec {c}")),
    }
}
