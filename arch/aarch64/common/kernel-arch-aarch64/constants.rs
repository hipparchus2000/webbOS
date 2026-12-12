//! AArch64 architecture constants

/// UART (PL011) constants for AArch64 early output
///
/// The target is the board selected by the `board-pi3` / `board-pi4` /
/// `board-pi5` cargo feature: the PL011 UART0 on BCM2835/6/7 (Pi 3)
/// lives at 0x3F201000, on BCM2711 (Pi 4) at 0xFE201000, on BCM2712
/// (Pi 5) at 0x107D001000. The address comes from the board module
/// (`crate::board::Board::UART0_BASE`) — there is no runtime detection
/// this early in boot and no `qemu-virt` feature any more (the virt
/// machine needs its own load address as well as its own UART, so it
/// needs a board of its own; see Stage 50 blocker 3).
pub mod uart {
    // Brings the Board trait's associated constants into scope for the
    // `crate::board::Board::UART0_BASE` use below (imports do not
    // cascade into child modules, so this must live here, not at the
    // top of this file).
    use crate::hal::Board as BoardTrait;

    /// UART0 base address (PL011), from the selected board.
    pub const UART0_BASE: u64 = crate::board::Board::UART0_BASE;

    /// UART data register offset
    pub const DATA_OFFSET: u64 = 0x00;

    /// UART flag register offset
    pub const FLAG_OFFSET: u64 = 0x18;

    /// ASCII characters for boot messages
    pub mod ascii {
        pub const A: u8 = b'A';
        pub const K: u8 = b'K';
        pub const E: u8 = b'E';
        pub const R: u8 = b'R';
        pub const N: u8 = b'N';
        pub const L: u8 = b'L';
        pub const S: u8 = b'S';
        pub const X: u8 = b'X';
        pub const C: u8 = b'C';
    }

    /// Build UART address using movz/movk immediate values, three
    /// 16-bit chunks — one movz + two movk. Two chunks are not enough:
    /// the Pi 5 UART at 0x107D001000 is a 40-bit address, so its bits
    /// 32..47 (0x0001) need the third chunk (`movk ..., lsl 32`).
    /// - Pi 3: movz 0x1000, movk 0x3F20 lsl 16, movk 0x0000 lsl 32
    ///   produces 0x3F201000.
    /// - Pi 4: movz 0x1000, movk 0xFE20 lsl 16, movk 0x0000 lsl 32
    ///   produces 0xFE201000.
    /// - Pi 5: movz 0x1000, movk 0x07D0 lsl 16, movk 0x0001 lsl 32
    ///   produces 0x107D001000.
    pub const UART_LO: u16 = (UART0_BASE & 0xFFFF) as u16;
    pub const UART_MID: u16 = ((UART0_BASE >> 16) & 0xFFFF) as u16;
    pub const UART_HI: u16 = ((UART0_BASE >> 32) & 0xFFFF) as u16;
}

/// Memory layout constants
pub mod memory {
    /// Physical stack top address (8 MiB). Stage 66: was 0x500000,
    /// which is inside the full kernel's .text (the full kernel
    /// image runs 0x200000..~0x600000) — the stack would have grown
    /// down through live code. 0x800000 is above the image and its
    /// 512 KiB stack reservation, below the heap window at
    /// 0x1000000, for both kernels (kernel-pi's image is smaller).
    pub const PHYS_STACK_TOP: u64 = 0x800000;
    
    /// Page size (4KB)
    pub const PAGE_SIZE: u64 = 4096;
    
    /// Size of a large page (2MB)
    pub const LARGE_PAGE_SIZE: u64 = 2 * 1024 * 1024;
}

/// CPU register and system constants
pub mod cpu {
    /// Current Exception Level 1 (EL1)
    pub const EL1: u8 = 1;
    
    /// CPACR_EL1 register: FP/NEON enable bits
    pub const CPACR_FPEN_SHIFT: u8 = 20;
    pub const CPACR_FPEN_ENABLE: u64 = 0b11;
}

/// BootInfo field offsets
pub mod bootinfo {
    // aarch64 uses the same BootInfo structure
    use webbos_shared::bootinfo::BOOTINFO_PAGE_TABLE_OFFSET;
    
    /// Offset to page_table_addr field in BootInfo
    pub const PAGE_TABLE_OFFSET: usize = BOOTINFO_PAGE_TABLE_OFFSET;
}

/// Move immediate constants for inline assembly
pub mod asm {
    /// movz xN, 0x80, lsl 16 produces 0x800000 (see
    /// memory::PHYS_STACK_TOP for why it moved in Stage 66)
    pub const STACK_TOP_IMM: u16 = 0x80;
    pub const STACK_TOP_SHIFT: u8 = 16;
}
