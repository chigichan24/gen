//! Font files for `font.rs`. The kernel embeds them; the page downloads
//! them (subsets made by `site/tools/subset_fonts.py`) and hands them over
//! before boot, in the order ja, zh-Hans, zh-Hant, ko.

use alloc::vec::Vec;

static mut FACES: [&[u8]; 4] = [&[]; 4];

#[unsafe(no_mangle)]
pub extern "C" fn gen_set_font(index: usize, ptr: *const u8, len: usize) {
    let bytes: &'static [u8] = Vec::leak(crate::web::take_bytes(ptr, len));
    // SAFETY: single thread, before the first text is drawn.
    unsafe { FACES[index] = bytes };
}

pub fn faces() -> &'static [&'static [u8]; 4] {
    // SAFETY: single thread; written only before boot.
    unsafe { &*(&raw const FACES) }
}
