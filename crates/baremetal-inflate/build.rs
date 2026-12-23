/// libdeflate's decompressor. The pack reader links libdeflate 1.26's compressor too (`baremetal-hle`'s `build_c.rs`,
/// whose output must stay byte for byte the same), so what both have under one name gets another one here.
const SHARED_NAMES: [&str; 9] = [
    "libdeflate_aligned_malloc",
    "libdeflate_aligned_free",
    "libdeflate_default_malloc_func",
    "libdeflate_default_free_func",
    "libdeflate_set_memory_allocator",
    "libdeflate_assertion_failed",
    "libdeflate_arm_cpu_features",
    "libdeflate_x86_cpu_features",
    "libdeflate_init_arm_cpu_features",
];

fn main() {
    println!("cargo:rerun-if-changed=libdeflate");
    let mut c = cc::Build::new();
    c.std("c11").opt_level(3).warnings(false).define("NDEBUG", None);
    c.flag_if_supported("-fvisibility=hidden");
    for name in SHARED_NAMES {
        c.define(name, Some(format!("inflate_{name}").as_str()));
    }
    for file in ["deflate_decompress.c", "zlib_decompress.c", "adler32.c", "utils.c", "arm/cpu_features.c", "x86/cpu_features.c"] {
        c.file(format!("libdeflate/lib/{file}"));
    }
    c.compile("inflate_libdeflate");
}
