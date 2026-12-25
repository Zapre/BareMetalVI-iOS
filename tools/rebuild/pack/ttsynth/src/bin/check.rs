//! check DIR: for each line of DIR/cases.txt (`name width height depth mips format layout entries
//! page_0 .. page_{entries-1} base_page`, pages in 4 KB units, the file DIR/name holding the texture's
//! decoded run from base_page), checks larp-formats' mip offsets against the game's level offsets and
//! the run size, synthesises mip 0 from mip 1 and prints its PSNR against the real mip 0.
use std::io::BufRead;

fn main() {
    let dir = std::path::PathBuf::from(std::env::args().nth(1).expect("usage: check DIR"));
    let cases = std::fs::File::open(dir.join("cases.txt")).expect("cases.txt");
    let (mut ok, mut bad) = (0, 0);
    let mut psnrs = Vec::new();
    for line in std::io::BufReader::new(cases).lines() {
        let line = line.unwrap();
        let v: Vec<&str> = line.split_whitespace().collect();
        let n = |i: usize| v[i].parse::<u64>().unwrap();
        let t = ttsynth::Tex { width: n(1) as u32, height: n(2) as u32, depth: n(3) as u32, mips: n(4) as u32, format: n(5) as u32, layout: n(6) as u32 };
        let entries = n(7) as usize;
        let pages: Vec<u64> = (0..entries).map(|e| n(8 + e)).collect();
        let base = n(8 + entries);
        let run = std::fs::read(dir.join(v[0])).unwrap();
        let l = match ttsynth::layout(&t) {
            Ok(l) => l,
            Err(e) => {
                println!("{} layout error {e}", v[0]);
                bad += 1;
                continue;
            }
        };
        // Level entries 0 .. entries-2 are single mips; the last is the rest (from mip entries-1 down).
        let mut offsets_ok = true;
        for e in 0..(entries - 1).min(2) {
            if l.mips[e].offset != (pages[e] - base) * 4096 {
                offsets_ok = false;
                println!("{} mip {e}: layout offset {:#x}, game {:#x}", v[0], l.mips[e].offset, (pages[e] - base) * 4096);
            }
        }
        if (run.len() as u64) < l.size {
            println!("{} run {} bytes, layout {}", v[0], run.len(), l.size);
            offsets_ok = false;
        }
        if !offsets_ok {
            bad += 1;
            continue;
        }
        let mut buf = run.clone();
        // Clear mip 0 so the result cannot come from the original bytes.
        let m0 = &l.mips[0];
        let (bc, bs) = ttsynth::bc_of(t.format).unwrap();
        let (w, h) = (m0.width as usize, m0.height as usize);
        let zero = vec![0u8; w * h * bs];
        l.tile(&mut buf, 0, 0, &zero, w * bs, 0).unwrap();
        if let Err(e) = ttsynth::synth_top(&t, &mut buf) {
            println!("{} synth error {e}", v[0]);
            bad += 1;
            continue;
        }
        let mut a = vec![0u8; w * h * bs];
        let mut b = vec![0u8; w * h * bs];
        l.detile(&run, 0, 0, &mut a, w * bs, 0).unwrap();
        l.detile(&buf, 0, 0, &mut b, w * bs, 0).unwrap();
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
        let psnr = 10.0 * (255.0f64 * 255.0 / (se / cnt as f64).max(1e-9)).log10();
        println!("{} {}x{} fmt {} layout {:#x}: offsets match, mip 0 from mip 1 PSNR {psnr:.1} dB", v[0], t.width, t.height, t.format, t.layout);
        psnrs.push(psnr);
        // CHECK_DUMP: mip 0 as RGBA, real and synthesised (name.real.rgba / name.synth.rgba, width x height).
        if std::env::var_os("CHECK_DUMP").is_some() {
            let (bw, bh) = (w, h);
            for (tag, blocks) in [("real", &a), ("synth", &b)] {
                let mut img = vec![0u8; bw * 4 * bh * 4 * 4];
                let mut px = [0u8; 64];
                for by in 0..bh {
                    for bx in 0..bw {
                        ttsynth::decode_block(bc, &blocks[(by * bw + bx) * bs..][..bs], &mut px);
                        for r in 0..4 {
                            let at = ((by * 4 + r) * bw * 4 + bx * 4) * 4;
                            img[at..at + 16].copy_from_slice(&px[r * 16..r * 16 + 16]);
                        }
                    }
                }
                std::fs::write(dir.join(format!("{}.{tag}.rgba", v[0])), &img).unwrap();
            }
        }
        ok += 1;
    }
    psnrs.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let med = psnrs.get(psnrs.len() / 2).copied().unwrap_or(0.0);
    println!("{ok} synthesised, {bad} failed; PSNR median {med:.1}, min {:.1}", psnrs.first().copied().unwrap_or(0.0));
}
