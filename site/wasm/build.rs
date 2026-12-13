//! Reuse kernel sources that need a small change for the browser:
//!
//! - the home surface, taken from `kernel/src/shell.rs`, so the demo boots
//!   into exactly the kernel's first screen;
//! - `kernel/src/font.rs`, with its embedded fonts (`include_bytes!`) swapped
//!   for fonts the page downloads (see `src/fontdata.rs`).

use std::{env, fs, path::Path};

fn main() {
    let out = env::var("OUT_DIR").unwrap();

    let shell = "../../kernel/src/shell.rs";
    println!("cargo:rerun-if-changed={shell}");
    let src = fs::read_to_string(shell).expect("kernel/src/shell.rs");
    let marker = "const HOME: &str = r##\"";
    let start = src.find(marker).expect("HOME in shell.rs") + marker.len();
    let end = start + src[start..].find("\"##;").expect("end of HOME");
    fs::write(Path::new(&out).join("home.json"), &src[start..end]).unwrap();

    let font = "../../kernel/src/font.rs";
    println!("cargo:rerun-if-changed={font}");
    let src = fs::read_to_string(font).expect("kernel/src/font.rs");
    let start = src.find("static DATA: [&[u8]; 4] = [").expect("DATA in font.rs");
    let end = start + src[start..].find("\n];").expect("end of DATA") + 3;
    let mut patched = String::new();
    patched.push_str(&src[..start]);
    patched.push_str("use crate::fontdata::faces as data;");
    patched.push_str(&src[end..]);
    let patched = patched.replace("DATA.iter()", "data().iter()");
    assert!(patched.contains("data().iter()"), "font.rs no longer parses DATA with DATA.iter()");
    // include! does not allow inner doc comments.
    let patched = patched.replace("//!", "//");
    fs::write(Path::new(&out).join("font.rs"), patched).unwrap();
}
