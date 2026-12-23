include!("../../crates/baremetal-hle/build_c.rs");

fn main() {
    println!("cargo:rerun-if-changed=../../crates/baremetal-hle/build_c.rs");
    build_c(std::path::Path::new("../../crates/baremetal-hle"));
}
