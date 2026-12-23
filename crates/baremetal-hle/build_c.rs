/// The C library the pack reader calls (`src/modules/gpk/payload.rs`): libdeflate's compressor. `root`: this crate's
/// folder. Also included by tools/gpk-check's build script.
fn build_c(root: &std::path::Path) {
    let root = root.join("third_party");
    println!("cargo:rerun-if-changed={}", root.display());
    let mut c = cc::Build::new();
    // the same code in a debug build
    c.opt_level(3).warnings(false).define("NDEBUG", None);
    for file in ["libdeflate/lib/deflate_compress.c", "libdeflate/lib/utils.c"] {
        c.file(root.join(file));
    }
    c.compile("gpk_libdeflate");
}
