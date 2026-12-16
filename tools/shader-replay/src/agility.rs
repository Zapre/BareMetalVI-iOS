//! The D3D12 Agility SDK markers the runtime reads from the executable (exported by build.rs):
//! it then loads `D3D12\D3D12Core.dll` from beside the executable when that file's SDK version is
//! [`D3D12SDKVersion`]. Windows 10's own runtime reports shader model 6.5 at most, and translated
//! programs are SM 6.6. Copy an Agility SDK `D3D12Core.dll` of this version there (README.md).

/// The Agility SDK version of the `D3D12Core.dll` expected beside the executable (1.620.x).
#[unsafe(no_mangle)]
#[used]
pub static D3D12SDKVersion: u32 = 620;

#[repr(transparent)]
pub struct CStr(*const u8);
// SAFETY: points at a static, immutable string.
unsafe impl Sync for CStr {}

/// Where that DLL is, relative to the executable.
#[unsafe(no_mangle)]
#[used]
pub static D3D12SDKPath: CStr = CStr(b".\\D3D12\\\0".as_ptr());

/// Whether the Agility runtime is beside the executable.
pub fn present() -> bool {
    std::env::current_exe().is_ok_and(|e| e.with_file_name("D3D12").join("D3D12Core.dll").is_file())
}

/// The file a module of this process was loaded from, by its name.
pub fn module_path(name: &str) -> Option<String> {
    use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY: a NUL-terminated name; the buffer's length is passed.
    unsafe {
        let h = GetModuleHandleW(windows::core::PCWSTR(wide.as_ptr())).ok()?;
        let mut buf = [0u16; 1024];
        let n = GetModuleFileNameW(Some(h), &mut buf) as usize;
        Some(String::from_utf16_lossy(&buf[..n]))
    }
}

/// Creates a WARP device at each feature level and says what happened and which
/// `d3d10warp.dll` was loaded (while the adapter is held).
pub fn warp_detail() {
    use windows::Win32::Graphics::Direct3D::*;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::*;
    // SAFETY: plain DXGI/D3D12 calls with valid out pointers.
    unsafe {
        if std::env::args().any(|a| a == "--debug-layer") {
            let mut debug: Option<ID3D12Debug> = None;
            match D3D12GetDebugInterface(&mut debug) {
                Ok(()) => {
                    debug.unwrap().EnableDebugLayer();
                    println!("debug layer on (messages go to the debug output)");
                }
                Err(e) => println!("debug layer: {}", e.message()),
            }
        }
        let Ok(factory) = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)) else {
            return;
        };
        let adapter: IDXGIAdapter1 = match factory.EnumWarpAdapter() {
            Ok(a) => a,
            Err(e) => return println!("EnumWarpAdapter: {}", e.message()),
        };
        if let Ok(d) = adapter.GetDesc1() {
            let n = d.Description.iter().position(|&c| c == 0).unwrap_or(128);
            println!(
                "warp adapter: {}",
                String::from_utf16_lossy(&d.Description[..n])
            );
        }
        for (name, fl) in [
            ("11_0", D3D_FEATURE_LEVEL_11_0),
            ("12_0", D3D_FEATURE_LEVEL_12_0),
            ("12_1", D3D_FEATURE_LEVEL_12_1),
        ] {
            let mut device: Option<ID3D12Device> = None;
            match D3D12CreateDevice(&adapter, fl, &mut device) {
                Ok(()) => {
                    let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL {
                        HighestShaderModel: D3D_SHADER_MODEL_6_6,
                    };
                    let r = device.as_ref().unwrap().CheckFeatureSupport(
                        D3D12_FEATURE_SHADER_MODEL,
                        (&raw mut sm).cast(),
                        size_of_val(&sm) as u32,
                    );
                    println!(
                        "warp device at {name}: ok, SM query {:?} -> {:#x}",
                        r.is_ok(),
                        sm.HighestShaderModel.0
                    );
                }
                Err(e) => println!("warp device at {name}: {}", e.message()),
            }
            println!(
                "  d3d10warp.dll loaded from: {}",
                module_path("d3d10warp.dll").unwrap_or_else(|| "(not loaded)".into())
            );
        }
    }
}
