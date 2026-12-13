//! Hand-written Cells used to exercise the Cell ABI before anything is
//! generated. They are position-independent and run from the user window.

use core::slice;

macro_rules! cell_bytes {
    ($start:ident, $end:ident) => {{
        unsafe extern "C" {
            static $start: u8;
            static $end: u8;
        }
        // SAFETY: both labels are in the same section, start before end.
        unsafe {
            let start = &raw const $start;
            let len = (&raw const $end).offset_from(start) as usize;
            slice::from_raw_parts(start, len)
        }
    }};
}

core::arch::global_asm!(
    r#"
.section .rodata.cells, "a"
.balign 4

// Says hello and exits with code 7.
.global cell_hello_start, cell_hello_end
cell_hello_start:
    adr     x0, 1f
    mov     x1, #(2f - 1f)
    mov     x8, #1              // log
    svc     #0
    mov     x0, #7
    mov     x8, #0              // exit
    svc     #0
1:  .ascii  "hello from EL0"
2:
.balign 4
cell_hello_end:

// Tries to reach kernel memory twice: through a system call, then directly.
.global cell_snoop_start, cell_snoop_end
cell_snoop_start:
    movz    x0, #0x4008, lsl #16    // the kernel image
    mov     x1, #16
    mov     x8, #1                  // log(kernel address) must be refused
    svc     #0
    cbz     x0, 3f
    adr     x0, 1f
    mov     x1, #(2f - 1f)
    mov     x8, #1
    svc     #0
3:  movz    x0, #0x4008, lsl #16
    ldr     x1, [x0]                // must fault: kernel memory is EL1-only
    mov     x0, #0
    mov     x8, #0
    svc     #0
1:  .ascii  "the kernel refused a buffer outside this Cell"
2:
.balign 4
cell_snoop_end:
"#
);

pub fn hello() -> &'static [u8] {
    cell_bytes!(cell_hello_start, cell_hello_end)
}

pub fn snoop() -> &'static [u8] {
    cell_bytes!(cell_snoop_start, cell_snoop_end)
}
