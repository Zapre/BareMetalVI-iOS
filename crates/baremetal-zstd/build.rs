fn main() {
    println!("cargo:rerun-if-changed=zstd");
    cc::Build::new()
        .file("zstd/zstddeclib.c")
        .opt_level(3)
        .flag_if_supported("-fvisibility=hidden")
        .warnings(false)
        .compile("zstddec");
}
