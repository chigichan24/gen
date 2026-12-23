/* KERNEL_BASE comes from build.rs: 512 KiB into the board's RAM
   (QEMU `virt`: 0x4008_0000, where it loads a raw kernel). */
ENTRY(_start)

SECTIONS
{
    . = KERNEL_BASE;

    .text : {
        KEEP(*(.text.boot))
        *(.text .text.*)
    }

    .rodata : ALIGN(8) { *(.rodata .rodata.*) }
    .data   : ALIGN(8) { *(.data .data.*) }
    . = ALIGN(8);
    __image_end = .; /* what a raw image holds; boot code copies this much */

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
    . += 4 * 0x10000; /* 64 KiB EL1 stacks for up to 4 worker cores (src/smp.rs) */
    __worker_stacks_top = .;
    . += 4 * 0x4000; /* and their 16 KiB EL2 stacks */
    __worker_hyp_stacks_top = .;

    . = ALIGN(4096);
    __heap_start = .; /* 32 MiB kernel heap, see src/heap.rs */
    . += 0x2000000;
    /* The Image header's image_size: a bootloader keeps this much free
       from the load address, with room for the copy to move up 2 MiB. */
    __image_size = . - ADDR(.text) + 0x200000;

    /DISCARD/ : { *(.comment) *(.eh_frame*) }
}
