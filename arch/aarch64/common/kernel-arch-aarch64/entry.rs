//! AArch64 kernel entry point

use core::arch::naked_asm;
use super::constants::{
    uart::{self, ascii},
    asm::{STACK_TOP_IMM, STACK_TOP_SHIFT},
};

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
        
        // Set up stack at physical address - load into temp register first
        "movz x1, {stack_imm}, lsl {stack_shift}",
        "mov sp, x1",
        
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
        stack_imm = const STACK_TOP_IMM,
        stack_shift = const STACK_TOP_SHIFT,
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
