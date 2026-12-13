// Link with linker.ld by absolute path, so the kernel builds the same from
// any directory (for example `cargo build --manifest-path kernel/Cargo.toml`).
fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rustc-link-arg=-T{dir}/linker.ld");
    println!("cargo:rerun-if-changed=linker.ld");
}
