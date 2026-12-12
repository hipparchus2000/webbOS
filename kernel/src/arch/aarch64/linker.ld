/* WebbOS full-kernel Pi linker script — Stage 66.
 *
 * Adapted from arch/aarch64/common/kernel-arch-aarch64/linker.ld
 * (the kernel-pi bring-up kernel's script). Same link base, for the
 * same reason: the Stage 51 self-clobber fix. bootloader-pi stages
 * the kernel ELF at 0x100000 and copies its PT_LOAD segments to
 * their p_paddr; linking at 0x200000 (the standard Linux Pi load
 * address) keeps every segment clear of the bootloader itself
 * ([0x80000, 0x100000)), the staged ELF source bytes the loader
 * still needs, and the memory map at 0x90000. The bootloader
 * refuses any segment outside [0x200000, 0x1000000), so the full
 * kernel image (text + rodata + data + bss, ~4 MiB in the dev
 * profile at Stage 66) must stay inside that 14 MiB window — the
 * build is checked against it, and the window is the guard that
 * catches image growth before it clobbers the heap at 0x1000000.
 *
 * Differences from the bring-up script:
 *   - No 4 MiB heap reservation after .bss: the full kernel's heap
 *     is the fixed window at 0x1000000 (kernel/src/common/mm/),
 *     sized from RAM at boot, not a link-time reservation.
 *   - The stack reservation is 512 KiB (the x86 kernel stack size;
 *     the desktop/browser recursion that sized it there exists here
 *     too). The entry code sets SP to the fixed top 0x800000
 *     (arch/aarch64/common/kernel-arch-aarch64/constants.rs), above
 *     this reservation; the reservation exists so the segment
 *     memsz accounts for stack space and the bootloader zeroes it,
 *     and so __stack_bottom/__stack_top stay meaningful if the
 *     entry ever switches to the symbol.
 *
 * Identity-mapped (no higher-half offset): the MMU runs the
 * Stage 55 TTBR0 identity map, so every address is physical.
 */

ENTRY(_start)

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

    /* Stack space reservation — 512 KiB (see note above; the
     * entry SP is the fixed 0x800000). */
    . = ALIGN(4096);
    __stack_bottom = .;
    . += 512 * 1024;
    __stack_top = .;

    __kernel_end = .;

    /DISCARD/ : {
        *(.comment)
        *(.note*)
        *(.eh_frame*)
    }
}

__kernel_size = __kernel_end - __kernel_start;
__bss_size = __bss_end - __bss_start;
