/// The two C libraries the pack reader calls (`src/modules/gpk/payload.rs`): zstd's decoder and libdeflate's
/// compressor. `root`: this crate's folder. Also included by tools/gpk-check's build script.
fn build_c(root: &std::path::Path) {
    let root = root.join("third_party");
    println!("cargo:rerun-if-changed={}", root.display());
    let library = |name: &str, files: &[&str]| {
        let mut c = cc::Build::new();
        // the same code in a debug build: these unpack gigabytes
        c.opt_level(3).warnings(false).define("NDEBUG", None);
        for file in files {
            c.file(root.join(file));
        }
        c.compile(name);
    };
    library("gpk_zstd", &["zstd/zstddeclib.c"]);
    library("gpk_libdeflate", &["libdeflate/lib/deflate_compress.c", "libdeflate/lib/utils.c"]);
}
