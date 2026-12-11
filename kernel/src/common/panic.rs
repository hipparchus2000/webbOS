//! Panic handler for kernel

use core::panic::PanicInfo;
use crate::println;

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    // Disable interrupts (x86: cli; aarch64: mask DAIF via the
    // shared cpu helper — `cli`/`hlt` are not AArch64 mnemonics).
    #[cfg(target_arch = "x86_64")]
    unsafe { core::arch::asm!("cli") };
    #[cfg(target_arch = "aarch64")]
    crate::arch::cpu::disable_interrupts();
    
    println!("\n╔══════════════════════════════════════════════════╗");
    println!("║              KERNEL PANIC                        ║");
    println!("╚══════════════════════════════════════════════════╝");
    
    if let Some(location) = info.location() {
        println!("Location: {}:{}:{}", 
            location.file(), 
            location.line(), 
            location.column()
        );
    }
    
    println!("Message: {:?}", info.message());
    
    println!("\nSystem halted.");

    // Halt forever (x86: hlt; aarch64: wfi — `hlt` on AArch64
    // takes an immediate operand and is a halting debug
    // instruction, not a sleep, so use the shared cpu::halt).
    #[cfg(target_arch = "x86_64")]
    loop {
        unsafe { core::arch::asm!("hlt") };
    }
    #[cfg(target_arch = "aarch64")]
    loop {
        crate::arch::cpu::halt();
    }
}
