//! The boundary with the page. Everything the kernel would get from
//! hardware or the host comes through these imports.

use alloc::string::String;
use alloc::vec::Vec;

#[link(wasm_import_module = "gen")]
unsafe extern "C" {
    fn js_log(ptr: *const u8, len: usize);
    fn js_event(ptr: *const u8, len: usize);
    fn js_uptime_ms() -> f64;
    fn js_unix_secs() -> f64;
    /// Returns (ptr << 32 | len) of a buffer from `gen_alloc` holding the
    /// reply; a reply starting with "\0" is an error message.
    fn js_complete(system: *const u8, system_len: usize, messages: *const u8, messages_len: usize) -> u64;
    fn js_assemble(source: *const u8, len: usize) -> u64;
    fn js_disk_written(ptr: *const u8, len: usize);
}

pub fn log(line: &str) {
    unsafe { js_log(line.as_ptr(), line.len()) }
}

/// A structured event for the page's timeline (JSON).
pub fn event(json: &str) {
    unsafe { js_event(json.as_ptr(), json.len()) }
}

pub fn uptime_ms() -> u64 {
    unsafe { js_uptime_ms() as u64 }
}

pub fn complete(system: &str, messages: &str) -> Result<String, String> {
    reply(unsafe { js_complete(system.as_ptr(), system.len(), messages.as_ptr(), messages.len()) })
}

pub fn assemble(source: &str) -> Result<String, String> {
    reply(unsafe { js_assemble(source.as_ptr(), source.len()) })
}

pub fn disk_written(image: &[u8]) {
    unsafe { js_disk_written(image.as_ptr(), image.len()) }
}

fn reply(packed: u64) -> Result<String, String> {
    let text = take_string((packed >> 32) as usize as *const u8, (packed & 0xffff_ffff) as usize);
    match text.strip_prefix('\0') {
        Some(error) => Err(String::from(error)),
        None => Ok(text),
    }
}

/// Memory for the page to pass data in. Ownership comes back through
/// `take_bytes`.
#[unsafe(no_mangle)]
pub extern "C" fn gen_alloc(len: usize) -> *mut u8 {
    let mut buf = Vec::<u8>::with_capacity(len.max(1));
    let ptr = buf.as_mut_ptr();
    core::mem::forget(buf);
    ptr
}

pub fn take_bytes(ptr: *const u8, len: usize) -> Vec<u8> {
    // SAFETY: `ptr` came from `gen_alloc(len)` and the page filled `len` bytes.
    unsafe { Vec::from_raw_parts(ptr as *mut u8, len, len.max(1)) }
}

pub fn take_string(ptr: *const u8, len: usize) -> String {
    String::from_utf8(take_bytes(ptr, len)).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

static mut OUTPUT: String = String::new();

/// Leave text for the page to read with `gen_output_ptr`; returns its length.
pub fn set_output(text: String) -> usize {
    // SAFETY: single thread.
    unsafe {
        OUTPUT = text;
        OUTPUT.len()
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gen_output_ptr() -> *const u8 {
    unsafe { OUTPUT.as_ptr() }
}

#[unsafe(no_mangle)]
pub extern "C" fn gen_output_len() -> usize {
    unsafe { OUTPUT.len() }
}

/// Same format as `kernel/src/rtc.rs`, from the browser's clock.
pub fn iso8601() -> String {
    let secs = unsafe { js_unix_secs() } as u64;
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
    alloc::format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem / 60 % 60, rem % 60)
}
