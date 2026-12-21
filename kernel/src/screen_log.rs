//! The console on screen, for boards without a serial port (phones): the
//! newest lines of kernel output drawn with the 8x8 font straight into the
//! board's framebuffer. It needs no heap, no MMU and no interrupts, so it
//! can also show why a boot stopped.

use crate::board;
use crate::framebuffer;
use crate::uart::{self, LOG_SIZE};

const SCALE: u32 = 3;
const LINE: u32 = 8 * SCALE + 4;
const TEXT: u32 = 0x00d0_d0d0;
const TITLE: u32 = 0x00ff_ffff;
const ALARM: u32 = 0x00ff_6060;
const BACKGROUND: u32 = 0x0010_1010;

/// Fill the screen with `title` and the tail of the log. With `alarm`, the
/// title and the last lines (a panic message) are red.
/// `show`, for progress through bring-up steps: only with `gen.bringup=1`.
/// Each redraw of the whole panel costs about a second on the Pixel 8
/// (several with the MMU still off), so a normal boot draws none.
pub fn progress(title: &str) {
    if crate::guest::args().get("bringup") == Some("1") {
        show(title, false);
    }
}

pub fn show(title: &str, alarm: bool) {
    let Some(fb) = board::FRAMEBUFFER else { return };
    // The newest SHOWN bytes of the log, more than a screen holds.
    const SHOWN: usize = 16 * 1024;
    const _: () = assert!(SHOWN <= LOG_SIZE);
    let mut log = [0u8; SHOWN];
    let mut total = 0;
    uart::with_log(|chunk| total += chunk.len());
    let mut skip = total.saturating_sub(SHOWN);
    let mut len = 0;
    uart::with_log(|chunk| {
        let k = skip.min(chunk.len());
        let chunk = &chunk[k..];
        skip -= k;
        log[len..len + chunk.len()].copy_from_slice(chunk);
        len += chunk.len();
    });
    let columns = (fb.width / (8 * SCALE)) as usize;
    let rows = (fb.height / LINE) as usize - 1;

    // Screen lines from the end of the log backwards: long lines wrap.
    let mut lines = [(0usize, 0usize); 160];
    let mut count = 0;
    let mut end = len;
    while end > 0 && count < rows.min(lines.len()) {
        let text = &log[..end];
        let start = text.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        let line = &log[start..end];
        // Wrapped pieces of this line, last piece first.
        let pieces = line.len().div_ceil(columns).max(1);
        for p in (0..pieces).rev() {
            if count == rows.min(lines.len()) {
                break;
            }
            let from = start + p * columns;
            lines[count] = (from, (start + line.len()).min(from + columns));
            count += 1;
        }
        end = start.saturating_sub(1);
    }

    framebuffer::clear(&fb, BACKGROUND);
    framebuffer::text(&fb, 8, 4, SCALE, title, if alarm { ALARM } else { TITLE }, BACKGROUND);
    for (row, &(from, to)) in lines[..count].iter().rev().enumerate() {
        let text = core::str::from_utf8(&log[from..to]).unwrap_or("?");
        let color = if alarm && row + 4 >= count { ALARM } else { TEXT };
        let y = LINE * (row as u32 + 1) + 4;
        framebuffer::text(&fb, 8, y, SCALE, text.trim_end_matches('\r'), color, BACKGROUND);
    }
    framebuffer::show();
}
