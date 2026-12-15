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
 *     too), and the entry code sets SP to __stack_top. It used to
 *     set a fixed top, 0x800000, above this reservation — until
 *     bundle2 grew .rodata (0x7A6000..0x8CE000, 15 Dec 2026 Pi 5
 *     build) across 0x800000 and the stack grew down through live
 *     .rodata, corrupting &str fat pointers (Notepad/Terminal
 *     memchr fault on a garbage pointer). The symbol moves with
 *     the image; the ASSERT below keeps the reservation below the
 *     heap window, so further growth fails the link loudly
 *     instead of corrupting memory at runtime. Note the
 *     reservation is not inside any PT_LOAD memsz, so the
 *     bootloader neither zeroes nor bounds-checks it — this
 *     ASSERT is the guard.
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

    /* Stack space reservation — 512 KiB; entry SP = __stack_top
     * (see note above). */
    . = ALIGN(4096);
    __stack_bottom = .;
    . += 512 * 1024;
    __stack_top = .;

    __kernel_end = .;

    /* The stack must stay below the fixed heap window at
     * 0x1000000 (kernel/src/common/mm/ HEAP_START). If image
     * growth pushes it there, fail the link — do not move the
     * stack back to a fixed address inside the image. */
    ASSERT(__stack_top <= 0x1000000,
           "kernel image + stack reservation reached the heap window at 0x1000000")

    /DISCARD/ : {
        *(.comment)
        *(.note*)
        *(.eh_frame*)
    }
}

__kernel_size = __kernel_end - __kernel_start;
__bss_size = __bss_end - __bss_start;
