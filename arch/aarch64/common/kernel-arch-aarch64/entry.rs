//! AArch64 kernel entry point

use core::arch::naked_asm;
use super::constants::uart::{self, ascii};

/// Kernel entry point from bootloader
#[naked]
#[no_mangle]
#[repr(align(16))]
pub unsafe extern "C" fn _start() -> ! {
    naked_asm!(
        // Save boot info pointer
        "mov x19, x0",
        
        // UART at base address — three 16-bit chunks (movz + two
        // movk), because the Pi 5 UART at 0x107D001000 is a 40-bit
        // address and does not fit in two chunks (see constants::uart).
        "movz x20, {uart_lo}",
        "movk x20, {uart_mid}, lsl 16",
        "movk x20, {uart_hi}, lsl 32",
        
        // Output "AKERNEL"
        "mov w3, {ascii_a}", "str w3, [x20]",
        "mov w3, {ascii_k}", "str w3, [x20]",
        "mov w3, {ascii_e}", "str w3, [x20]",
        "mov w3, {ascii_r}", "str w3, [x20]",
        "mov w3, {ascii_n}", "str w3, [x20]",
        "mov w3, {ascii_e}", "str w3, [x20]",
        "mov w3, {ascii_l}", "str w3, [x20]",
        
        // Set up the stack from the linker reservation
        // (__stack_bottom..__stack_top, after .bss in both Pi
        // linker scripts). This was a fixed top, 0x800000
        // (Stage 66, when the image ended ~0x600000); bundle2
        // grew .text+.rodata past it (.rodata 0x7A6000..0x8CE000
        // in the 15 Dec 2026 Pi 5 build), so the stack grew down
        // through live .rodata and overwrote &str fat pointers —
        // opening Notepad/Terminal faulted in memchr on a garbage
        // pointer (0x1007fc108, a stack address with bit 32 set).
        // The symbol moves with the image, so growth cannot
        // silently re-enter the stack; the linker scripts assert
        // the reservation stays below the heap window.
        "ldr x1, =__stack_top",
        "mov sp, x1",

        // Zero .bss before any Rust code runs. The bootloader used
        // to only zero LOAD segments with p_filesz > 0, and rust-lld
        // emits .bss as its own LOAD segment with filesz 0 — so without
        // this, .bss holds stale kernel-ELF file bytes (the staged
        // ELF image covers the .bss addresses). Every
        // zero-initialised static then starts as garbage; the first
        // casualty was the USB stack's spin::Once states (SEAM 3):
        // the DWC_OTG Once status byte happened to be 0x01
        // (Running), so the first DWC_OTG.lock() spun forever
        // waiting for an initializer that never runs. The linker
        // script aligns __bss_start/__bss_end to 4096, so 8-byte
        // stores cannot overshoot. (The bootloader filter is the
        // root cause and is fixed there too — Stage 59 follow-up 1,
        // load_elf_kernel now zeroes filesz == 0 LOAD segments.
        // This stays as belt-and-braces: it makes the kernel
        // correct regardless of which bootloader loads it.)
        "ldr x0, =__bss_start",
        "ldr x1, =__bss_end",
        "1:",
        "cmp x0, x1",
        "b.hs 2f",
        "str xzr, [x0], #8",
        "b 1b",
        "2:",

        // Output 'S' for stack setup
        "mov w3, {ascii_s}", "str w3, [x20]",

        // Enable FP/NEON (CPACR_EL1.FPEN = 0b11) before calling any
        // Rust code: the compiler saves SIMD registers (d8-d15) in
        // kernel_entry's prologue, and with FP disabled at reset that
        // traps as Undefined Instruction before a single Rust
        // instruction runs. (cpu::init() also enables FP, but that
        // is far too late — it runs after kernel_entry is entered.)
        // The Pi firmware / QEMU raspi3b happen to leave FP enabled,
        // which is why this only bites on `-machine virt`.
        "movz x21, #0x30, lsl #16",
        "msr cpacr_el1, x21",
        "isb",

        // Output 'X' for calling kernel_entry
        "mov w3, {ascii_x}", "str w3, [x20]",
        
        // Call kernel_entry
        "mov x0, x19",
        "bl {kernel_entry}",
        
        // Should not return
        "1: wfi",
        "b 1b",
        
        // Constants
        uart_lo = const uart::UART_LO,
        uart_mid = const uart::UART_MID,
        uart_hi = const uart::UART_HI,
        ascii_a = const ascii::A,
        ascii_k = const ascii::K,
        ascii_e = const ascii::E,
        ascii_r = const ascii::R,
        ascii_n = const ascii::N,
        ascii_l = const ascii::L,
        ascii_s = const ascii::S,
        ascii_x = const ascii::X,
        kernel_entry = sym crate::kernel_entry,
    );
}
