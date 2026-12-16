// Exports the D3D12 Agility SDK markers (`D3D12SDKVersion`, `D3D12SDKPath`, defined in
// src/agility.rs) from the executable, so the D3D12 runtime loads `D3D12\D3D12Core.dll` beside it:
// Windows 10's own runtime offers shader model 6.5 at most and the translations need 6.6.
fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKVersion,DATA");
        println!("cargo:rustc-link-arg-bins=/EXPORT:D3D12SDKPath,DATA");
    }
}
