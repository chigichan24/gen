/* QEMU `virt` places RAM at 0x4000_0000; a raw kernel is loaded at +0x80000. */
ENTRY(_start)

SECTIONS
{
    . = 0x40080000;

    .text : {
        KEEP(*(.text.boot))
        *(.text .text.*)
    }

    .rodata : ALIGN(8) { *(.rodata .rodata.*) }
    .data   : ALIGN(8) { *(.data .data.*) }

    .bss (NOLOAD) : ALIGN(16) {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(16);
        __bss_end = .;
    }

    . = ALIGN(16);
    . += 0x40000; /* 256 KiB boot stack: deep JSON from agents recurses */
    __stack_top = .;
    . += 0x4000; /* 16 KiB stack for the hypervisor at EL2 (src/hyp.rs) */
    __hyp_stack_top = .;

    . = ALIGN(4096);
    __heap_start = .; /* 16 MiB kernel heap, see src/heap.rs */

    /DISCARD/ : { *(.comment) *(.eh_frame*) }
}
