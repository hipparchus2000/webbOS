//! f64 architecture code (19 Dec 2026, LenaOS compiling slice).
//!
//! Interim target shape: rustc sees `target_arch = "riscv64"`
//! (cg_clif `CG_CLIF_F64=1` emits f64 machine code; proper
//! `f64-unknown-none` arch is ABI decision #7, still open).
//! Every `#[cfg(target_arch = "riscv64")]` in the kernel means
//! f64 until that lands.
//!
//! Boot contract (f64 DECISIONS #26 + BSP boot.s shim): boot ROM
//! loads the flat image from SD LBA 64, shim sets sp/gp/tp,
//! sstatus FS/VS, stvec trap entry, sscratch trap stack, zeroes
//! BSS, calls `_start`. Identity map, paging/PMP off, single
//! hart, S mode. Memory layout (256 MiB RAM):
//!   0x0010_0000  kernel image (shim + text/rodata/data/bss;
//!                ~77 MiB today: cg_clif unaligned-access
//!                dispatch expansion, no LTO — see PORT-F64.md)
//!   0x05D0_0000  tp page / trap stack below 0x05E0_0000
//!   0x05F0_0000  kernel stack top
//!   0x0600_0000  heap window, max 112 MiB (mm::HEAP_START)
//!   0x0D00_0000  framebuffer 1280x720 XRGB8888 (HDMI #25)
//!   0x1000_0000  SoC MMIO (UART/timer/GPIO/PLIC/SD/PS2/DDR/
//!                HDMI/Ethernet/audio, BSP memmap)

use webbos_shared::bootinfo::{
    BootInfo, DisplayMode, FramebufferInfo, PixelFormat, BOOTINFO_MAGIC, BOOTINFO_VERSION,
};
use webbos_shared::types::{ByteSize, MemoryRegion, MemoryRegionType, PhysAddr, VirtAddr};

pub const RAM_SIZE: u64 = 256 * 1024 * 1024;
pub const KERNEL_LOAD: u64 = 0x10_0000;
pub const STACK_TOP: u64 = 0x5F0_0000;
pub const FB_BASE: u64 = 0xD00_0000;
pub const FB_WIDTH: u32 = 1280;
pub const FB_HEIGHT: u32 = 720;

pub mod cpu {
    pub fn init() {
        // FS/VS enabled by boot shim; nothing else to bring up
        // (no SSE/NX/MSR equivalents, paging off by design).
        crate::println!("[cpu] f64 single hart, identity map, paging off");
    }
    pub fn halt() {
        f64_bsp::wfi();
    }
    pub fn reboot() -> ! {
        // No reset controller in the SoC map yet; park honestly.
        crate::println!("[cpu] reboot requested: no reset controller, halting");
        loop {
            f64_bsp::wfi();
        }
    }
    pub fn disable_interrupts() {
        f64_bsp::csr::interrupts_disable();
    }
    pub fn enable_interrupts() {
        f64_bsp::csr::interrupts_enable();
    }
    pub fn print_info() {
        crate::println!("  f64 single hart, 256 MiB RAM, identity map");
    }
    pub fn shutdown() -> ! {
        reboot()
    }
    pub fn interrupts_enabled() -> bool {
        f64_bsp::csr::sstatus() & 1 != 0
    }
}

pub mod interrupts {
    use core::sync::atomic::Ordering;

    /// Install PLIC routing + timer tick. Trap entry/dispatch is
    /// the BSP's (boot.s shim + f64_trap_dispatch): PLIC claim
    /// loop into SPSC rings, timer rearm, no alloc in handlers.
    pub fn init() {
        f64_bsp::init();
        // f64_bsp::init() quiesces every device, display included
        // (disable), so the _start enable is undone here -- that
        // was the black framebuffer (CTRL=0, frame count 0 at the
        // login prompt, 19 Dec 2026). Re-program scanout now that
        // BSP init is done; vsync IRQ stays off (polled present).
        let mode = f64_bsp::display::Mode {
            fb_base: super::FB_BASE as usize,
            width: super::FB_WIDTH,
            height: super::FB_HEIGHT,
            stride: super::FB_WIDTH * 4,
            format: f64_bsp::display::Format::Xrgb8888,
            period: 0,
        };
        let _ = f64_bsp::display::configure(&mode);
        f64_bsp::display::enable(&mode, false);
        // 1 ms tick period in mtime ticks (freq 10 MHz in sim;
        // read the real freq rather than assuming).
        let freq = f64_bsp::timer::freq_hz();
        f64_bsp::trap::set_tick_period((freq / 1000).max(1));
        f64_bsp::timer::arm((freq / 1000).max(1));
        f64_bsp::csr::set_sie(f64_bsp::csr::IRQ_SE | f64_bsp::csr::IRQ_ST);
        crate::println!("[interrupts] f64 PLIC + timer ({} Hz mtime)", freq);
    }
    pub fn enable() {
        f64_bsp::csr::interrupts_enable();
    }
    pub fn disable() {
        f64_bsp::csr::interrupts_disable();
    }
    pub fn are_enabled() -> bool {
        super::cpu::interrupts_enabled()
    }
    /// Milliseconds since boot (LenaOS tick units, 1000 Hz).
    /// Polls mtime directly so time advances even with IRQs
    /// masked during early boot; trap TICKS is the IRQ count.
    pub fn get_timer_ticks() -> u64 {
        let freq = f64_bsp::timer::freq_hz().max(1);
        f64_bsp::timer::mtime() * 1000 / freq
    }
    pub fn unmask_irq(irq: u8) {
        // LenaOS IRQ numbers are x86 PIC lines; f64 PLIC sources
        // are 1..=8. Map the ones common code unmasks (timer 0
        // has no PLIC source; keyboard 1 -> PS/2 kbd 4, mouse
        // 12 -> PS/2 mouse 5) and ignore the rest.
        let src = match irq {
            1 => f64_bsp::plic::SRC_PS2_KBD,
            12 => f64_bsp::plic::SRC_PS2_MOUSE,
            _ => return,
        };
        f64_bsp::plic::set_priority(src, 1);
        let cur = f64_bsp::plic::enable();
        f64_bsp::plic::set_enable(cur | (1 << src));
        let _ = Ordering::Relaxed;
    }
    pub fn send_eoi(_irq: u8) {
        // PLIC complete is done by the BSP dispatcher.
    }
}

pub mod gdt {
    //! No GDT on f64; names only, like the aarch64 shim.
    pub const KERNEL_CODE_SELECTOR: u16 = 0;
    pub fn init() {}
    pub fn set_kernel_stack(_stack_top: u64) {}
}

pub mod paging {
    //! Identity map, paging off (single-address-space appliance).
    pub const BLOCK_SIZE: u64 = 0x20_0000;
    pub fn init(_offset: u64) {}
    pub fn translate_addr(addr: u64, _offset: u64) -> Option<webbos_shared::types::PhysAddr> {
        Some(webbos_shared::types::PhysAddr::new(addr))
    }
}

pub mod context {
    //! Cooperative context: callee-saved s0-s11 + sp + ra.
    //! Switch itself is not wired yet (scheduler switch_context
    //! call is commented out in common code; single-threaded
    //! desktop loop first, real switch is a later slice and
    //! needs f64 asm via the shim, cg_clif asm! cannot emit
    //! f64 yet).
    #[derive(Debug, Clone, Copy, Default)]
    #[repr(C)]
    pub struct Context {
        pub s: [u64; 12],
        pub sp: u64,
        pub ra: u64,
    }
    impl Context {
        pub const fn new() -> Self {
            Self { s: [0; 12], sp: 0, ra: 0 }
        }
        pub fn new_kernel_thread(entry: fn() -> !, stack_top: u64) -> Self {
            Self { s: [0; 12], sp: stack_top, ra: entry as u64 }
        }
        pub fn new_user_thread(entry: u64, stack_top: u64, _cs: u64, _ss: u64) -> Self {
            Self { s: [0; 12], sp: stack_top, ra: entry }
        }
    }
    pub fn print_context(ctx: &Context) {
        crate::println!("Context sp={:#x} ra={:#x}", ctx.sp, ctx.ra);
    }
}

static MEMORY_MAP: [MemoryRegion; 2] = [
    MemoryRegion::new(
        PhysAddr::new(0),
        ByteSize::new(RAM_SIZE),
        MemoryRegionType::Available,
    ),
    MemoryRegion::new(
        PhysAddr::new(FB_BASE),
        ByteSize::new((FB_WIDTH * FB_HEIGHT * 4) as u64),
        MemoryRegionType::Framebuffer,
    ),
];

static BOOTLOADER_NAME: &[u8] = b"f64 boot ROM\0";

static BOOT_INFO: BootInfo = BootInfo {
    magic: BOOTINFO_MAGIC,
    version: BOOTINFO_VERSION,
    _reserved: 0,
    memory_map_addr: PhysAddr::new(0), // patched in _start (static addr)
    memory_map_count: 2,
    kernel_addr: PhysAddr::new(KERNEL_LOAD),
    kernel_size: 0,
    kernel_virt_addr: VirtAddr::new(KERNEL_LOAD),
    framebuffer: FramebufferInfo {
        addr: PhysAddr::new(FB_BASE),
        virt_addr: None,
        width: FB_WIDTH,
        height: FB_HEIGHT,
        bpp: 32,
        pitch: FB_WIDTH * 4,
        format: PixelFormat::Rgb,
    },
    rsdp_addr: None,
    cmdline: None,
    bootloader_name: PhysAddr::new(0), // patched in _start
    stack_top: VirtAddr::new(STACK_TOP),
    stack_size: 1024 * 1024,
    page_table_addr: None,
    display_modes: [DisplayMode { index: 0, width: FB_WIDTH, height: FB_HEIGHT, stride: FB_WIDTH * 4 };
        32],
    display_mode_count: 1,
    display_current: 0,
};

/// Entry from the BSP boot shim (sp/gp/tp/stvec/BSS already set).
/// Programs the HDMI framebuffer, patches BootInfo pointers that
/// cannot be const (static addresses), calls kernel_entry.
#[no_mangle]
pub extern "C" fn _start() -> ! {
    // HDMI scanout at FB_BASE, 1280x720 XRGB8888 (DECISIONS #25).
    let mode = f64_bsp::display::Mode {
        fb_base: FB_BASE as usize,
        width: FB_WIDTH,
        height: FB_HEIGHT,
        stride: FB_WIDTH * 4,
        format: f64_bsp::display::Format::Xrgb8888,
        period: 0,
    };
    let _ = f64_bsp::display::configure(&mode);
    f64_bsp::display::enable(&mode, false);

    // BootInfo is 'static but two fields are addresses of other
    // statics; patch through a raw pointer before kernel_entry
    // reads it (single hart, interrupts still masked).
    let info = &raw const BOOT_INFO as *mut BootInfo;
    unsafe {
        (*info).memory_map_addr = PhysAddr::new(&raw const MEMORY_MAP as u64);
        (*info).bootloader_name = PhysAddr::new(BOOTLOADER_NAME.as_ptr() as u64);
        crate::kernel_entry(&*info)
    }
}
