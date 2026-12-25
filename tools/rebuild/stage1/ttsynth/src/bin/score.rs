//! score TTPF CASES: how well each candidate texture's top level is rebuilt from level 1.
//! CASES lines: `id width height depth mips format layout base_page run_pages` (pages in 4 KB units, from
//! tools/rebuild/lists/ttdb_map2.py's map). Reads the texture's run from the .ttpf (RDS5 records, zlib streams only),
//! rebuilds mip 0 from mip 1 and prints `id psnr` (texels of mip 0, decoded), or `id skip REASON`.
use rayon::prelude::*;
use std::io::BufRead;

fn main() {
    let mut args = std::env::args().skip(1);
    let ttpf = args.next().expect("usage: score TTPF CASES");
    let cases = args.next().expect("usage: score TTPF CASES");
    let data = std::fs::read(&ttpf).expect("ttpf");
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
    let out: Vec<String> = lines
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
            let (base, run) = (v[7] as u32, v[8] as u32);
            match score(&data, &recs, &pos, count, &t, base, run) {
                Ok(p) => format!("{} {p:.2}", v[0]),
                Err(e) => format!("{} skip {e}", v[0]),
            }
        })
        .collect();
    for l in out {
        println!("{l}");
    }
}

fn score(
    data: &[u8],
    recs: &[u64],
    pos: &[u32],
    count: usize,
    t: &ttsynth::Tex,
    base: u32,
    run: u32,
) -> Result<f64, String> {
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
    let real = buf.clone();
    ttsynth::synth_top(t, &mut buf)?;
    let (w, h) = (l.mips[0].width as usize, l.mips[0].height as usize);
    let (mut a, mut b) = (vec![0u8; w * h * bs], vec![0u8; w * h * bs]);
    l.detile(&real, 0, 0, &mut a, w * bs, 0)
        .map_err(|e| format!("{e:?}"))?;
    l.detile(&buf, 0, 0, &mut b, w * bs, 0)
        .map_err(|e| format!("{e:?}"))?;
    let (mut se, mut cnt) = (0f64, 0u64);
    let (mut pa, mut pb) = ([0u8; 64], [0u8; 64]);
    for i in 0..w * h {
        ttsynth::decode_block(bc, &a[i * bs..][..bs], &mut pa);
        ttsynth::decode_block(bc, &b[i * bs..][..bs], &mut pb);
        for k in 0..64 {
            if k % 4 == 3 && bc != 3 && bc != 7 {
                continue;
            }
            let d = pa[k] as f64 - pb[k] as f64;
            se += d * d;
            cnt += 1;
        }
    }
    Ok(10.0 * (255.0f64 * 255.0 / (se / cnt as f64).max(1e-9)).log10())
}
