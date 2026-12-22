// Link with linker.ld by absolute path, so the kernel builds the same from
// any directory (for example `cargo build --manifest-path kernel/Cargo.toml`).
fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rustc-link-arg=-T{dir}/linker.ld");
    // Where the kernel is linked: 512 KiB into the RAM its board gives it
    // (isolation::RAM_START). It copies itself there from wherever the
    // bootloader loads it.
    let board = |name: &str| std::env::var_os(format!("CARGO_FEATURE_BOARD_{name}")).is_some();
    let ram_start: u64 = if board("PIXEL4") {
        0xc000_0000
    } else if board("PIXEL8") {
        0x9_0000_0000
    } else {
        0x4000_0000
    };
    println!("cargo:rustc-link-arg=--defsym=KERNEL_BASE={:#x}", ram_start + 0x8_0000);
    println!("cargo:rerun-if-changed=linker.ld");
    // When gen was built: a clock that says less is wrong (src/rtc.rs).
    // Reproducible builds set SOURCE_DATE_EPOCH.
    let built = std::env::var("SOURCE_DATE_EPOCH").unwrap_or_else(|_| {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        now.expect("a clock after 1970").as_secs().to_string()
    });
    println!("cargo:rustc-env=GEN_BUILT={built}");
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    println!("cargo:rerun-if-changed=src");
}
