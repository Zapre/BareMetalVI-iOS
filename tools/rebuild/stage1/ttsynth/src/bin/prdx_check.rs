//! prdx_check FORWARD ORIGINAL: ttsynth::prdx_inverse(FORWARD) must equal ORIGINAL (tools/gpk-pack/prdx.py cross-check).
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let mut f = std::fs::read(&a[0]).unwrap();
    let o = std::fs::read(&a[1]).unwrap();
    let ok = ttsynth::prdx_inverse(&mut f);
    println!("{} {}", ok, f == o);
}
