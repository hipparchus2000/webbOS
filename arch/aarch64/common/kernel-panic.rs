//! Panic handler for kernel

use core::panic::PanicInfo;
use crate::println;

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    // Disable interrupts (architecture-specific)
    #[cfg(target_arch = "x86_64")]
    unsafe { core::arch::asm!("cli") };
    #[cfg(target_arch = "aarch64")]
    unsafe { core::arch::asm!("msr daifset, #0b1111", options(nomem, nostack)) };
    
    // aarch64: print through the early PL011 UART, which works even
    // before console::init() (e.g. a panic over bad BootInfo raised
    // from kernel_entry). println! would go through ConsoleWriter,
    // whose serial port is None until console::init() runs, so the
    // message would be lost and the halt silent.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        crate::console::early_print_fmt(format_args!(
            "\n╔══════════════════════════════════════════════════╗\n"
        ));
        crate::console::early_print_fmt(format_args!(
            "║              KERNEL PANIC                        ║\n"
        ));
        crate::console::early_print_fmt(format_args!(
            "╚══════════════════════════════════════════════════╝\n"
        ));

        if let Some(location) = info.location() {
            crate::console::early_print_fmt(format_args!(
                "Location: {}:{}:{}\n",
                location.file(),
                location.line(),
                location.column()
            ));
        }

        crate::console::early_print_fmt(format_args!("Message: {:?}\n", info.message()));
        crate::console::early_print_fmt(format_args!("\nSystem halted.\n"));
    }

    #[cfg(target_arch = "x86_64")]
    {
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
    }
    
    // Halt forever (architecture-specific)
    loop {
        #[cfg(target_arch = "x86_64")]
        unsafe { core::arch::asm!("hlt") };
        #[cfg(target_arch = "aarch64")]
        unsafe { core::arch::asm!("wfi", options(nomem, nostack)) };
    }
}
