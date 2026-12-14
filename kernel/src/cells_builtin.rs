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
    movz    x0, #{kernel_16}, lsl #16 // the kernel image
    movk    x0, #{kernel_32}, lsl #32
    mov     x1, #16
    mov     x8, #1                  // log(kernel address) must be refused
    svc     #0
    cbz     x0, 3f
    adr     x0, 1f
    mov     x1, #(2f - 1f)
    mov     x8, #1
    svc     #0
3:  movz    x0, #{kernel_16}, lsl #16
    movk    x0, #{kernel_32}, lsl #32
    ldr     x1, [x0]                // must fault: kernel memory is EL1-only
    mov     x0, #0
    mov     x8, #0
    svc     #0
1:  .ascii  "the kernel refused a buffer outside this Cell"
2:
.balign 4
cell_snoop_end:

// Reads an FP/SIMD register: must fault (CPACR_EL1.FPEN traps EL0).
.global cell_fpu_start, cell_fpu_end
cell_fpu_start:
    fmov    x0, d0
    mov     x8, #0
    svc     #0
.balign 4
cell_fpu_end:

// Never exits: must be stopped by its CPU budget.
.global cell_spin_start, cell_spin_end
cell_spin_start:
1:  b       1b
.balign 4
cell_spin_end:

// Calls clock#now, then two Functions it may not or cannot use.
.global cell_clock_start, cell_clock_end
cell_clock_start:
    sub     sp, sp, #256            // result buffer on the Cell's stack
    adr     x0, .Lid_clock
    mov     x1, #(.Lid_clock_end - .Lid_clock)
    bl      .Lcall
    mov     x1, x0                  // log the JSON result
    mov     x0, sp
    mov     x8, #1
    svc     #0

    adr     x0, .Lid_contacts
    mov     x1, #(.Lid_contacts_end - .Lid_contacts)
    bl      .Lcall
    cmn     x0, #3                  // ERR_NOT_GRANTED
    b.ne    1f
    adr     x0, .Lmsg_not_granted
    mov     x1, #(.Lmsg_not_granted_end - .Lmsg_not_granted)
    mov     x8, #1
    svc     #0

1:  adr     x0, .Lid_weather
    mov     x1, #(.Lid_weather_end - .Lid_weather)
    bl      .Lcall
    cmn     x0, #4                  // ERR_NOT_FOUND
    b.ne    2f
    adr     x0, .Lmsg_not_found
    mov     x1, #(.Lmsg_not_found_end - .Lmsg_not_found)
    mov     x8, #1
    svc     #0

2:  mov     x0, #0
    mov     x8, #0
    svc     #0

// call(id in x0/x1) with empty arguments, writing the result at sp
.Lcall:
    adr     x2, .Largs
    mov     x3, #2
    mov     x4, sp
    mov     x5, #256
    mov     x8, #2
    svc     #0
    ret

.Lid_clock:         .ascii "clock#now"
.Lid_clock_end:
.Lid_contacts:      .ascii "contacts#list"
.Lid_contacts_end:
.Lid_weather:       .ascii "weather#today"
.Lid_weather_end:
.Largs:             .ascii "{{}}"
.Lmsg_not_granted:  .ascii "contacts#list: not granted to this Cell"
.Lmsg_not_granted_end:
.Lmsg_not_found:    .ascii "weather#today: granted but does not exist yet"
.Lmsg_not_found_end:
.balign 4
cell_clock_end:

// Leaves a pattern in every byte of the user window after its own code:
// arguments, result buffer and stack. The next Cell must not see it.
.global cell_stash_start, cell_stash_end
cell_stash_start:
    adr     x0, cell_stash_end
    adr     x1, cell_stash_start
    movz    x2, #{window_hi}, lsl #16
    add     x1, x1, x2              // the end of the window
    movz    x3, #0x5a5a
    movk    x3, #0x5a5a, lsl #16
1:  str     x3, [x0], #8
    cmp     x0, x1
    b.lo    1b
    mov     x0, #0
    mov     x8, #0
    svc     #0
.balign 8
cell_stash_end:

// Counts the non-zero 8-byte words in the user window after its own code,
// and exits with that count. A fresh window gives 0.
.global cell_scan_start, cell_scan_end
cell_scan_start:
    adr     x0, cell_scan_end
    adr     x1, cell_scan_start
    movz    x2, #{window_hi}, lsl #16
    add     x1, x1, x2
    mov     x3, #0
1:  ldr     x4, [x0], #8
    cbz     x4, 2f
    add     x3, x3, #1
2:  cmp     x0, x1
    b.lo    1b
    mov     x0, x3
    mov     x8, #0
    svc     #0
.balign 8
cell_scan_end:

// Calls the Function whose id is its arguments, with arguments {{}}, and
// exits with what the call returned: the result length (the result is
// already in the Cell's result buffer) or an error code.
.global cell_relay_start, cell_relay_end
cell_relay_start:
    mov     x4, x2                  // the result buffer and its size
    mov     x5, x3
    adr     x2, 1f
    mov     x3, #2
    mov     x8, #2
    svc     #0
    mov     x8, #0
    svc     #0
1:  .ascii  "{{}}"
.balign 4
cell_relay_end:
"#,
    kernel_16 = const (KERNEL_IMAGE >> 16) & 0xffff,
    kernel_32 = const KERNEL_IMAGE >> 32,
    window_hi = const crate::isolation::USER_WINDOW_SIZE >> 16,
);

/// Where the kernel image starts; 'snoop' tries to reach it.
pub const KERNEL_IMAGE: u64 = crate::isolation::RAM_START + 0x8_0000;
const _: () = assert!(KERNEL_IMAGE & 0xffff == 0 && KERNEL_IMAGE >> 48 == 0, "movz + movk must load it");

pub fn clock() -> &'static [u8] {
    cell_bytes!(cell_clock_start, cell_clock_end)
}

pub fn hello() -> &'static [u8] {
    cell_bytes!(cell_hello_start, cell_hello_end)
}

pub fn snoop() -> &'static [u8] {
    cell_bytes!(cell_snoop_start, cell_snoop_end)
}

pub fn fpu() -> &'static [u8] {
    cell_bytes!(cell_fpu_start, cell_fpu_end)
}

pub fn spin() -> &'static [u8] {
    cell_bytes!(cell_spin_start, cell_spin_end)
}

pub fn stash() -> &'static [u8] {
    cell_bytes!(cell_stash_start, cell_stash_end)
}

pub fn scan() -> &'static [u8] {
    cell_bytes!(cell_scan_start, cell_scan_end)
}

#[allow(dead_code)] // used by conformance builds
pub fn relay() -> &'static [u8] {
    cell_bytes!(cell_relay_start, cell_relay_end)
}
