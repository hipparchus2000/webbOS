/* WebbOS Pi kernel linker script — Stage 51.
 *
 * THE SELF-CLOBBER FIX (Stage 50 blocker 1): the donor kernel linked at
 * 0x80000 — the bootloader's own load address. The bootloader stages the
 * kernel ELF at 0x100000 and copies its PT_LOAD segments to their
 * p_paddr, so a kernel linked at 0x80000 overwrote the running
 * bootloader and clobbered BOOT_INFO in its .bss. This script links the
 * kernel at 0x200000 (2 MB) instead:
 *   - 0x200000 is the standard Linux kernel load address on Pi;
 *   - clear of the bootloader (0x80000, image + stack growing down
 *     from 0x80000), the ELF staging area (0x100000, kernel ELF
 *     ~256 KB), the memory map (0x90000) and the kernel stack
 *     (0x500000, 128 KB);
 *   - no bootloader change needed: it already copies segments to
 *     p_paddr and jumps to e_entry, and it now also refuses any
 *     segment that would overlap the bootloader (see
 *     bootloader-pi/src/main.rs).
 * The alternative fixes were bootloader self-relocation (the bootloader
 * moves itself out of the way before copying) and stage-then-copy
 * (copy the ELF to scratch first). Both add moving parts to the
 * bootloader for no benefit: the link base is a one-line change and
 * the bootloader already supports arbitrary p_paddr.
 *
 * Identity-mapped (no higher-half offset): this kernel runs with the
 * MMU off, like the bootloader, and every address it touches is
 * physical. The donor's higher-half linker variant is not used.
 */

ENTRY(_start)

/* Kernel physical load address (see note above). */
KERNEL_BASE = 0x200000;

SECTIONS
{
    . = KERNEL_BASE;

    __kernel_start = .;

    .text : {
        KEEP(*(.text.boot))
        *(.text .text.*)
    }

    /* Exception vector table: 2 KB aligned, VBAR_EL1 points here. */
    . = ALIGN(2048);
    .exception_vectors : {
        *(.exception_vectors)
    }

    . = ALIGN(4096);
    __rodata_start = .;

    .rodata : {
        *(.rodata .rodata.*)
        *(.got .got.*)
    }

    . = ALIGN(4096);
    __data_start = .;

    .data : {
        *(.data .data.*)
    }

    . = ALIGN(4096);
    __bss_start = .;

    .bss : {
        *(.bss .bss.*)
        *(COMMON)
    }

    . = ALIGN(4096);
    __bss_end = .;

    /* Stack space - 512 KiB; entry SP = __stack_top (the entry
     * code used to set a fixed 0x800000, which the full kernel's
     * .rodata grew across — see kernel/src/arch/aarch64/linker.ld).
     * Same reservation size as the full kernel. */
    . = ALIGN(4096);
    __stack_bottom = .;
    . += 512 * 1024;
    __stack_top = .;

    /* Heap space - 4MB for kernel */
    . = ALIGN(4096);
    __heap_start = .;
    . += 4 * 1024 * 1024;
    __heap_end = .;

    __kernel_end = .;

    /* Image + stack + heap reservation must stay below the
     * fixed heap window at 0x1000000 (see the full kernel's
     * linker script for the 0x800000 stack/.rodata collision
     * this guards against). */
    ASSERT(__kernel_end <= 0x1000000,
           "kernel image + stack/heap reservation reached 0x1000000")

    /DISCARD/ : {
        *(.comment)
        *(.note*)
        *(.eh_frame*)
    }
}

__kernel_size = __kernel_end - __kernel_start;
__bss_size = __bss_end - __bss_start;
