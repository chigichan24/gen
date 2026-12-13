//! Take the home surface from the kernel's shell, so the demo boots into
//! exactly the same screen as the kernel.

use std::{env, fs, path::Path};

fn main() {
    let shell = "../../kernel/src/shell.rs";
    println!("cargo:rerun-if-changed={shell}");
    let src = fs::read_to_string(shell).expect("kernel/src/shell.rs");
    let start = src.find("const HOME: &str = r##\"").expect("HOME in shell.rs") + "const HOME: &str = r##\"".len();
    let end = start + src[start..].find("\"##;").expect("end of HOME");
    let out = Path::new(&env::var("OUT_DIR").unwrap()).join("home.json");
    fs::write(out, &src[start..end]).unwrap();
}
