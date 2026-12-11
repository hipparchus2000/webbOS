# PORT-TOP-AUDIT.md — webbOS full kernel → aarch64, SEAM 4 (top layers)

Branch: `pi-full-kernel-top` (from `pi-full-kernel` d325703, Stage 55).
Scope: every file under `kernel/src/common/` (75 files, 42,867 lines incl.
`kernel/src/main.rs`'s 1,596) plus `kernel/src/main.rs` itself — 76 files.
Method: grepped for real x86-isms (`asm!`/`naked_asm`, `core::arch::x86`,
`abi_x86_interrupt`, port I/O `inb/outb/inw/outw/inl/outl` + `PortIo`,
`0x3F8`/`0xB8000`/`0x60`/`0x64`/`0xCF8`, `wrmsr`/`rdmsr`/`swapgs`,
`VESA`/`PS/2`/`PCI`/`ATA`/`AHCI`/`NVMe`/`virtio`, `crate::arch::{gdt,
interrupts,paging}` uses) and read the `crate::` dependency edges per file.
Caveat: naive grep hits are noisy — e.g. `0x60`/`0x70`/`0x71` and `sse`
occur inside `desktop/embedded_icons.rs` byte tables and words like
"assemble"; every (c) claim below was confirmed by reading the code, not
by the grep alone.

Classes: **(a)** ports as-is · **(b)** ports behind a HAL trait (trait named,
seam that owns the impl) · **(c)** x86-only — needs an aarch64 replacement
or `cfg(target_arch)`-out on aarch64.

## Counts

| class | files | lines (approx) |
|---|---|---|
| (a) ports as-is | 29 | ~14,900 (js.rs alone 4,928; embedded_icons.rs 4,664) |
| (b) ports behind a HAL trait | 24 | ~13,600 |
| (c) x86-only / replacement needed | 23 | ~12,800 |
| total | 76 | 42,867 |

Headline: **~2/3 of the common tree by file count is portable or
HAL-gatable; the x86-only third is concentrated in `drivers/`,
`storage/{ata,ahci,nvme}`, `console/{serial,vga}`, `process/context.rs`,
`syscall` entry and `main.rs` entry/wiring.** No file in (a) or (b) needs
rewriting — only its hardware edge needs a trait impl or a stub.

## HAL traits assumed (seam ownership)

Declared already in `arch/aarch64/common/hal.rs`: `Board`, `Serial`
(`Pl011` impl exists), `Timer` (declared, no impl), `InterruptController`
(declared, no impl). Needed in addition — none of these exist yet:

| trait | methods the common code actually calls | owning seam |
|---|---|---|
| `Paging` | map/unmap page, frame allocator, `virt_to_phys`/`phys_to_virt`, heap mapping | CORE (heap/console/interrupts/context) — `arch/aarch64/.../paging.rs` has TTBR0 identity map + `virt_to_phys` identity stub + `init_heap()` stub |
| `Timer` (`hal::Timer` exists) | `ticks()` / `elapsed_ms()` / `sleep_ms()` / `read_rtc()` | CORE (generic timer CNTVCT_EL0; no RTC on Pi — `read_rtc` must be a stub or CNTVCT-derived wall time) |
| `BlockDevice` (exists as a trait in `common/storage/mod.rs`) | `read_blocks`/`write_blocks`/`block_size`/`block_count` + registry `register_device`/`read`/`write`/`device_count` | STORAGE (SD/SDHCI) |
| `Framebuffer` | init from mailbox mode, `draw_pixel`/`fill_rect`/`draw_text_prop`, glyph metrics `prop_advance`/`prop_text_width`/`get_char_bitmap`/`glyph_ink_bounds`, `driver()` global | GRAPHICS+INPUT (mailbox framebuffer) |
| `Input` | PS/2-replacement event queue: `poll_event`/`poll_keyboard_from_timer`/`poll_mouse_from_timer`, `mouse_position`/`mouse_buttons`, `take_button_press/release`, `get_irq_counts`, `set_mouse_screen_dimensions` | GRAPHICS+INPUT (USB HID) |
| `Interrupt` (`hal::InterruptController` exists) | `unmask_irq(n)`, `get_timer_ticks()`, `register_handler`, `timer_interrupt` | CORE |
| `Context` (arch CPU context) | `Context::new()` + `save_context`/`restore_context` (naked asm) + `new_kernel_thread`/`new_user_thread` | CORE (aarch64 `x0–x30/sp/pc/pstate`, no segments) |
| `SyscallEntry` | SVC entry trampoline + `handle_syscall(num, args) -> ret` dispatch | CORE (SVC handler in `arch/.../interrupts.rs` or new `syscall_entry.rs`); the dispatch table in `common/syscall/mod.rs` is portable |
| `NetDevice` | `NetworkInterface::send` / RX poll (`net::poll`, `send_packet`) | STORAGE? no — NET is unowned: needs a Pi NIC driver (Pi 3: SMSC9514 USB-Ethernet via USB seam; Pi 4/5: BCM54213 GENET via PCIe/RP1). No seam currently owns it |
| `Audio` | `audio::probe`/`tone`/`info` over a DMA-capable device | unowned (Pi: PWM/I2S or USB audio; HDA/AC97 are PCI-only) |
| `Console` (serial text) | `print!`/`println!` backend + `getchar`/`flush_serial_input` | CORE (PL011 already the kernel-pi console; common `console/` is x86-only and is replaced, not ported) |

## Per-file audit

### ai/ (9 files, 2,598 lines)

| file | class | notes / edges |
|---|---|---|
| `ai/mod.rs` (34) | (a) | Re-exports only. Effective class = max of children. |
| `ai/math.rs` (145) | (a) | Pure f32 (ln/exp/sin/cos via series). Comments mention SSE as a future optimisation only — no x86 asm. |
| `ai/dequant.rs` (209) | (a) | Pure block dequant (Q4_K/Q6_K/Q4_0/Q8_0/F32/F16). |
| `ai/gguf.rs` (596) | (a) | Pure GGUF v3 header/metadata/tensor-table parser. Only `println!`. |
| `ai/tokenizer.rs` (206) | (a) | Pure Qwen tokenizer-table loader. |
| `ai/matmul.rs` (141) | (a) | Pure streaming GEMV. Scalar f32; no SIMD. |
| `ai/transformer.rs` (533) | (a) | Pure Qwen2 forward pass (RMSNorm, GQA+RoPE, SwiGLU, KV cache, greedy sampling). |
| `ai/stream.rs` (229) | (b) | Needs `Fs` (`fs::boot_disk::open_paged` + `fs::fat32::PagedFile`) and `Paging`/heap (`mm::allocator::free_heap`). → STORAGE + CORE. |
| `ai/cmd.rs` (557) | (b) | `ai toy/gen/dequant` shell commands. Needs `Fs` (`fs::boot_disk::read_file`) + `Timer` (`drivers::timer::ticks()`). → STORAGE + CORE. Heap note: a real 986 MB Qwen file cannot be whole-file loaded (see `ai/mod.rs` header); `stream` is the only viable path on Pi. |

### browser/ (7 files, 8,360 lines)

| file | class | notes / edges |
|---|---|---|
| `browser/css.rs` (691) | (a) | Pure CSS parser. |
| `browser/html.rs` (988) | (a) | Pure HTML parser. |
| `browser/js.rs` (4,928) | (a) | Pure JS interpreter (own `ln` via atanh series; no asm). Biggest single portable file. |
| `browser/wasm.rs` (730) | (a) | Pure WASM interpreter (linear memory in a `Vec`). |
| `browser/layout.rs` (758) | (b) | Pure layout except one edge: `crate::drivers::vesa::prop_advance` (layout.rs:641) for text measurement. → GRAPHICS+INPUT `Framebuffer` font-metrics trait. The VESA font tables themselves are portable data — they should move out of `drivers/vesa` into a shared font module so layout/render don't drag the VESA driver in. |
| `browser/render.rs` (413) | (b) | Renders to an RGBA `Vec<u32>` buffer (portable) but glyph rasterisation calls `drivers::vesa::{prop_advance, get_char_bitmap, glyph_ink_bounds}`. → GRAPHICS+INPUT font trait. |
| `browser/mod.rs` (739) | (b) | Engine + `fetch_file` (`fs::boot_disk::read_file`) + `net` fetch + `with_framebuffer` (needs `Framebuffer`). → STORAGE + NET + GRAPHICS+INPUT. |

### console/ (3 files, 452 lines)

| file | class | notes / edges |
|---|---|---|
| `console/mod.rs` (106) | (c) | `ConsoleWriter` writes to VGA + 16550 serial; `getchar()` falls back to `drivers::input::poll_event` (PS/2). The `print!`/`println!` macro *shapes* are portable and are already re-implemented by kernel-pi's `console.rs` (PL011). Replace, don't port. |
| `console/serial.rs` (164) | (c) | 16550 UART, `out dx, al` / `in al, dx` asm, COM1 `0x3F8`. → replaced by `hal::Pl011` (CORE / already exists). |
| `console/vga.rs` (182) | (c) | VGA text buffer at `0xB8000`. No aarch64 equivalent; text output on Pi is serial-only until the framebuffer seam lands. |

### crypto/ (7 files, 1,463 lines)

All (a): `crypto/mod.rs`, `aes`, `chacha20`, `hkdf`, `sha256`, `sha384`,
`x25519` — pure Rust, no arch deps, only `println!`. Used by `tls` and
`users` (sha256). **Proven in this seam's slice: included in kernel-pi,
see below.**

### desktop/ (4 files, 9,290 lines)

| file | class | notes / edges |
|---|---|---|
| `desktop/embedded_icons.rs` (4,664) | (a) | Pure icon byte tables. (Grep hits for `0x60`/`ATA` are icon bytes, not code.) |
| `desktop/mod.rs` (1,516) | (a) | App registry / window-manager state; only deps are `println!` + `users`. No hw access itself. |
| `desktop/apps.rs` (634) | (b) | App implementations. Needs `Fs` (`fs::boot_disk::read_file` for notepad/filemanager, incl. PPM image load), `mm::allocator::{used,free}_heap` (task manager), `process::list_processes`, `users::list_users`. → STORAGE + CORE(Paging) . One x86-ism in a string only: terminal banner `"WebbOS v0.1.0 x86_64"` (apps.rs:282) — must become arch-parameterised. |
| `desktop/ui.rs` (2,476) | (b) | Whole GUI event loop + drawing. Needs `Framebuffer` (`drivers::vesa::{VesaDriver, colors}`, `prop_text_width`, `prop_advance`, `draw_text_prop`), `Input` (`drivers::input::{poll_*, take_button_*, mouse_*}`), `Timer` (`drivers::timer::read_rtc` for the menu-bar clock), `arch::interrupts` (ui.rs: `crate::arch::interrupts` — check which fn; timer ticks), plus `browser`, `fs`, `mm`, `process`, `users`. → GRAPHICS+INPUT + CORE(Timer/Interrupt). Largest (b) file; ports only after framebuffer + USB HID exist. |

### drivers/ (10 files, 3,378 lines)

| file | class | notes / edges |
|---|---|---|
| `drivers/mod.rs` (45) | (c) | `init()` calls `timer::init()` (PIT) + `pci::init()`. The `DriverError`/`DriverResult` types are portable; the init wiring is not. |
| `drivers/pci.rs` (345) | (c) | PCI config-space ports `0xCF8`/`0xCFC`, `asm!` `in/out`. No PCI config mechanism on Pi (Pi 4/5 PCIe is ECAM MMIO, a different driver). |
| `drivers/timer.rs` (207) | (c) | PIT `out 0x43/0x40` asm + CMOS RTC `out 0x70`/`in 0x71` asm + `arch::interrupts::{unmask_irq, get_timer_ticks}`. **But its API is the `Timer` HAL target**: `init/ticks/elapsed_ms/sleep_ms/read_rtc/print_stats` + `timer_interrupt()` calling `process::scheduler::timer_tick()`. The aarch64 replacement is CNTVCT_EL0 + generic-timer IRQ (CORE). Slice provides a polling-only subset (see below). |
| `drivers/input/mod.rs` (915) | (c) | PS/2 keyboard+mouse: ports `0x60`/`0x64`/`0x61`, `inb/outb/inw/outl` asm, `arch::interrupts::{unmask_irq(1,2,12), get_timer_ticks}`. The *event model* (queued `InputEvent`, `poll_event`, mouse position/buttons, IRQ counts) is the `Input` HAL shape for the USB HID seam. |
| `drivers/vesa/mod.rs` (1,200) | (c) | VBE framebuffer (`VesaInfo`, `init_with_pitch`, backbuffer, `driver()` global). Framebuffer *source* on Pi is the VideoCore mailbox (GRAPHICS+INPUT). Font/glyph helpers (`prop_advance`, `prop_text_width`, `get_char_bitmap`, `glyph_ink_bounds`, `draw_text_prop`, `colors`) are portable and should be split out of this file into a shared font module — `browser/layout.rs`, `browser/render.rs`, `desktop/ui.rs` all depend on them, not on VESA. |
| `drivers/storage/mod.rs` (94) | (c) | Calls `ahci::init()` only. |
| `drivers/storage/ahci.rs` (187) | (c) | AHCI over PCI (`drivers::pci::PciDevice`). |
| `drivers/audio/mod.rs` (428) | (c) | Defines `PortIo` with x86 `in/out` asm (used by AC97/HDA/virtio_net) and PCI audio probing. The mixer/playback *API* could become an `Audio` HAL, but no Pi audio driver exists yet. |
| `drivers/audio/ac97.rs` (205) | (c) | PCI + `PortIo::inw/outw` (NAMBAR mixer regs). |
| `drivers/audio/hda.rs` (554) | (c) | PCI (BAR MMIO) + `PciDevice`. |

### fs/ (5 files, 3,291 lines)

| file | class | notes / edges |
|---|---|---|
| `fs/mod.rs` (439) | (a*) | VFS types + mount table + `init`/`mount`/`open`/`print_stats`. Pure. (*Its submodules are (b); `init()` calls `ext2::init` + `fat32::init`, both print-only.) |
| `fs/initrd.rs` (351) | (a) | In-memory FS over `BTreeMap`; only `super::{FileSystem…}`. |
| `fs/ext2/mod.rs` (576) | (b) | Pure ext2 logic over `crate::storage::BlockDevice`. → STORAGE `BlockDevice`. |
| `fs/fat32/mod.rs` (1,654) | (b) | Pure FAT32 logic over `BlockDevice`, plus one heap edge: `crate::mm::allocator::free_heap()` (fat32.rs:233, read-size guard). → STORAGE `BlockDevice` + CORE(Paging/heap). |
| `fs/boot_disk.rs` (241) | (b) | Mounts first `storage::boot_disk::BootDisk` as FAT32; `read_file`/`write_file`/`open_paged` return `None`/`false` when unmounted (graceful — this is why `users` works with no disk). → STORAGE. |

### graphics/ (1 file, 431 lines)

| file | class | notes / edges |
|---|---|---|
| `graphics/mod.rs` | (b) | `GraphicsContext` + drawing primitives are portable; `print_info`/context resize reads the live mode from `drivers::vesa::driver()` (graphics/mod.rs:361). → GRAPHICS+INPUT `Framebuffer`. |

### login_screen.rs (521)

(b) — draws to `drivers::vesa::{VesaDriver, colors}` and reads
`crate::desktop::…` state; input via `handle_key(c)` (serial/PS2 byte).
→ GRAPHICS+INPUT `Framebuffer`. Gated out of the Pi slice (serial shell
is the login surface for now).

### mm/ (3 files, 372 lines)

| file | class | notes / edges |
|---|---|---|
| `mm/bump.rs` (111) | (a) | Pure bump allocator. |
| `mm/mod.rs` (194) | (b) | `init(boot_info)` builds an `OffsetPageTable` via `crate::arch::paging::{BootInfoFrameAllocator, Page, PhysFrame, PageTableFlags}` (x86_64-crate types) and `KERNEL_BASE` higher-half mapping. → CORE `Paging` HAL: aarch64 needs the same shape over TTBR0 identity map (heap at a fixed low address, not `KERNEL_BASE + 0x40000000`). `phys_to_virt`/`virt_to_phys`/`virt_to_phys_u64` must become identity on aarch64 (MMU is identity-mapped). |
| `mm/allocator.rs` (67) | (b) | `LockedHeap` global allocator + `init_heap(mapper, frame_allocator, size)` mapping heap pages. → CORE `Paging` HAL. The `LockedHeap` itself is arch-neutral; only the page-mapping half is x86. |

### net/ (11 files, 4,721 lines)

| file | class | notes / edges |
|---|---|---|
| `net/mod.rs` (540) | (a) | Types (`Ipv4Address`, `MacAddress`, `NetworkInterface` trait incl. `send(&[u8])`), interface registry, `send_packet`/`process_packet`. Pure. |
| `net/tcp.rs` (614) | (a) | Pure TCP state machine. |
| `net/udp.rs` (215) | (a) | Pure UDP. |
| `net/arp.rs` (330) | (b) | Pure ARP logic + `drivers::timer::elapsed_ms` timeouts. → CORE `Timer`. |
| `net/dhcp.rs` (511) | (b) | Pure DHCP + `Timer` (`elapsed_ms`/`sleep_ms`) + `net::{send_packet, poll, default_interface}`. → CORE `Timer` + NET device. |
| `net/dns.rs` (311) | (b) | Pure DNS + `Timer`. → CORE `Timer`. |
| `net/ip.rs` (422) | (b) | Pure IPv4 + `Timer` (`sleep_ms`/`elapsed_ms` in RX wait). → CORE `Timer`. |
| `net/socket.rs` (560) | (b) | Socket API over tcp/udp + `Timer` (`elapsed_ms` timeouts, `sleep_ms(10)` polls). → CORE `Timer`. |
| `net/http/mod.rs` (703) | (b) | Pure HTTP parse/serialise + `tls` + `net::{tcp, socket, dns}`. → CORE `Timer` (transitively) + NET device + `Tls`. |
| `net/drivers/mod.rs` (17) | (c) | Calls `virtio_net::init()` only. |
| `net/drivers/virtio_net.rs` (694) | (c) | virtio-net-pci: `drivers::pci::{read_config32…}`, `drivers::input::{inb,inl,inw,outb,outl,outw}` (port I/O), `mm::virt_to_phys_u64`. Needs a Pi NIC driver instead (see `NetDevice` above). |

### panic.rs (31)

(c) — `asm!("cli")` / `asm!("hlt")`. AArch64 equivalent is
`arch::cpu::disable_interrupts()` + `wfi` loop; kernel-pi already ships
its own panic handler (`arch/.../kernel-panic.rs`), so this file is
simply not included on aarch64.

### process/ (3 files, 862 lines)

| file | class | notes / edges |
|---|---|---|
| `process/mod.rs` (382) | (b) | Process/thread tables, `init` (creates idle PID 0), `create_process`, `list_processes`/`print_process_list`. Pure except `context: Context` field on `Thread`. → CORE `Context`. |
| `process/scheduler.rs` (282) | (b→a) | Round-robin queues, `timer_tick` (lock-safe, IRQ-aware per TK2-39), `print_stats`. Pure; `schedule_next`'s real switch is still a TODO even on x86. Counts as (b) only because it lives under `process/` with `context`. |
| `process/context.rs` (198) | (c) | x86_64 `Context` (`r15…rax/rsp/rip/rflags/cs/ss`, `cs 0x08/ss 0x10`, ring-3 `| 3`) + `naked_asm!` save/restore (`mov [rdi+…], r15` …). AArch64 replacement: `x0–x30/sp/pc/pstate` (+ `sp_el0`/`elr_el1`/`spsr_el1` for EL0 threads), no segments. CORE owns it. |

### storage/ (6 files, 2,128 lines)

| file | class | notes / edges |
|---|---|---|
| `storage/mod.rs` (176) | (c) | The `BlockDevice` trait + `StorageError` + registry (`register_device`, `read`/`write`, `print_devices`) are the portable HAL shape — but the file also declares `pub mod ata/ahci/nvme` and `init()` calls `nvme::init()` → `ahci::init()` → `ata::init()`. Split: trait+registry (a) vs driver wiring (c). On aarch64 the registry must be re-hosted without the x86 drivers (done in this seam's slice as a pi-local `storage` shim that `#[path]`-includes `boot_disk.rs`/`simple_disk.rs`). |
| `storage/ata.rs` (476) | (c) | Legacy ATA/IDE, ports `0x1F0…0x1F7`/`0x3F6`, `asm!` port I/O. |
| `storage/ahci.rs` (633) | (c) | AHCI over PCI (`drivers::pci::PciDevice`) + `mm::virt_to_phys_u64`. |
| `storage/nvme.rs` (651) | (c) | NVMe over PCI + `mm::virt_to_phys_u64`. |
| `storage/boot_disk.rs` (111) | (b) | `BootDisk` wrapper over registry device 0 (`storage::{device_count, read, write, device_block_count}`); no hw access itself. → STORAGE registry. |
| `storage/simple_disk.rs` (57) | (b) | Same shape as `boot_disk.rs` (registry-backed `BlockDevice`). → STORAGE registry. |

### syscall/ (1 file, 387 lines)

(c) as a file, (b) in part. `setup_syscall_msrs` (`wrmsr` IA32_STAR/LSTAR/
FMASK/EFER, `rdmsr`) + `syscall_entry` (`naked_asm!`, `swapgs`, `gs:[0/8]`,
`KERNEL_CODE_SELECTOR` from `crate::arch::gdt`) are x86-only; the
`Syscall` enum + `syscall_handler` dispatch (Exit/Write/Read/Open/…/
Yield/Sleep over `process`/`process::scheduler`) is portable and is the
`SyscallEntry` HAL's dispatch half. AArch64 entry is an SVC handler
(`SVC` immediate → `ESR_EL1.EC == 0x15`, args in `x0–x5`, return in `x0`).
CORE owns the entry; dispatch re-use needs the file split.

### testing/ (1 file, 276 lines)

(a) — `TestSuite`/`run_tests` over `println!` only. (Its assertions are
mostly stubs that report `Passed` unconditionally — porting it proves the
harness compiles/runs, not the subsystems.)

### tls/ (1 file, 399 lines)

(a) — TLS 1.3 record/handshake state machine over `crypto::{sha256,
hkdf, chacha20, x25519}` only. `connect()` needs a socket → NET device
at runtime, but the file itself compiles anywhere. **Included in slice
compile check only via crypto; `tls` module itself is NOT in the slice
yet (needs `net::socket` → `Timer` + NIC).**

### users/ (1 file, 545 lines)

(b) — `UserManager` (SHA-256 passwords via `crypto::sha256`, in-memory
tables, sessions). Only hw edge is persistence: `fs::boot_disk::{read,
write}_file("/users.txt")`, which degrades gracefully to built-in
defaults when no disk is mounted. → STORAGE (for persistence only).
**Proven in this seam's slice.**

### kernel/src/main.rs (1,596 lines)

(c) as a file. `_start` (`naked_asm!`, VGA `0xFFFF8000000B8000` write,
`rsp = 0xFFFF800000000000+0x520000`, `cli/hlt`) + `arch::{gdt,
interrupts}` wiring + VESA/login/desktop bring-up are x86-only. The
portable logic inside it — `process_command` dispatch, `kernel_main`
serial-shell loop, `desktop_event_loop` shape — is the template the Pi
slice re-implements in miniature (see `kernel-pi/src/shell.rs`). The Pi
does not get a copy of this file; it gets `kernel_entry` in
`kernel-pi/src/main.rs` + the slice shell.

## Dependency edges that matter (top-layer view)

```
desktop/ui.rs ──► drivers::vesa (Framebuffer) ──► bootinfo framebuffer (x86)
              └─► drivers::input (PS/2) ──► arch::interrupts (IDT/PIC)
              └─► drivers::timer::read_rtc (CMOS)
              └─► browser / fs / mm / process / users
browser/layout.rs, render.rs ──► drivers::vesa::{prop_advance, get_char_bitmap, ...}  (font only)
browser/mod.rs ──► fs::boot_disk::read_file ──► storage::BlockDevice (registry)
               └─► net::{tcp,socket,dns} ──► net::drivers::virtio_net ──► drivers::pci + PortIo
login_screen.rs ──► drivers::vesa ──► (mailbox framebuffer on Pi)
fs/{fat32,ext2} ──► storage::BlockDevice ──► {ata,ahci,nvme} (x86) / SDHCI (Pi, STORAGE seam)
fs/boot_disk.rs ──► storage::boot_disk::BootDisk ──► storage registry device 0
ai/{cmd,stream} ──► fs::boot_disk ──► storage::BlockDevice
                └─► mm::allocator::free_heap ──► arch::paging (x86 OffsetPageTable)
net/{arp,dhcp,dns,ip,socket} ──► drivers::timer::{elapsed_ms,sleep_ms} ──► PIT/CMOS (x86) / CNTVCT (Pi)
syscall/mod.rs ──► arch::gdt (selectors) + MSRs ──► process::scheduler
process/mod.rs ──► process/context.rs (x86 regs/naked asm)
mm/{mod,allocator}.rs ──► arch::paging::{OffsetPageTable, BootInfoFrameAllocator} ──► KERNEL_BASE higher-half
users/mod.rs ──► crypto::sha256 (a) ──► fs::boot_disk (b)
panic.rs ──► asm!("cli"/"hlt")
console/mod.rs ──► console::{vga (0xB8000), serial (0x3F8)} + drivers::input (PS/2)
```

## Hard seams (what blocks the full kernel on aarch64, in order)

1. **`Paging` / heap (CORE)** — everything alloc-based needs a heap;
   `mm/mod.rs`+`allocator.rs` assume the x86_64-crate `OffsetPageTable`
   and a higher-half `KERNEL_BASE`. The Pi MMU is TTBR0 identity-mapped,
   so heap = a fixed low-RAM region + `LockedHeap`. Slice works around
   it with a 16 MiB pi-local heap (see below); the real `mm` port is
   CORE's.
2. **`Context` + preemptive switch (CORE)** — `process/context.rs` is
   x86 regs + naked asm; scheduler's `schedule_next` is a TODO even on
   x86, so cooperative/single-threaded use works with a stub context
   (slice does this), real switching waits on CORE.
3. **`Timer` (CORE)** — PIT/CMOS → CNTVCT_EL0 + generic-timer IRQ.
   Five net files + `ai/cmd` + `desktop/ui` (RTC clock) all hang off
   `drivers::timer`. Slice provides polling-only `ticks/elapsed_ms/
   sleep_ms` + a `read_rtc` stub (no RTC on Pi).
4. **`BlockDevice` registry + SD (STORAGE)** — gates `fs/*`, `users`
   persistence, `ai`, `browser` file://. The registry trait itself is
   portable; only the drivers are x86. Slice re-hosts the registry
   pi-locally with zero devices so the (b) files compile and degrade
   gracefully.
5. **`Framebuffer` + font split (GRAPHICS+INPUT)** — gates `desktop/ui`,
   `login_screen`, `graphics`, `browser/{layout,render}`. The font
   helpers must be split out of `drivers/vesa` first; they are the only
   thing layout/render need.
6. **`Input` (GRAPHICS+INPUT)** — PS/2 → USB HID; gates `desktop/ui`
   and the x86 `console::getchar` fallback path.
7. **`NetDevice` (UNOWNED)** — virtio-net-pci → Pi NIC (Pi 3 USB
   Ethernet via the USB seam; Pi 4/5 GENET). Gates all of `net/*`
   at runtime (the files themselves are (a)/(b) and compile).
8. **`SyscallEntry` (CORE)** — MSR/`swapgs` → SVC. Gates user processes;
   the dispatch half is portable.
9. **`Audio` (UNOWNED)** — HDA/AC97 are PCI-only; Pi audio (PWM/I2S/
   USB) has no seam and no driver.
10. **`Console` replacement (done in slice)** — common `console/` is
    (c); kernel-pi's PL011 console is the replacement, not a port.

## What this seam did (slice, Stage 56-top)

`kernel-pi` extended with `#[path]` includes of the (a)/(b) files whose
edges are satisfied by pi-local shims — see `kernel-pi/src/main.rs` and
`PORT-TOP-SLICE.md` (in this worktree). Desktop/browser/AI are NOT
ported beyond the glue: they are marked as next steps against seams
5–7 above. One minimal cfg-gated edit to shared code:
`kernel/src/common/process/mod.rs` — on `target_arch = "aarch64"` the
`pub mod context` is an inline stub `Context` (all-zero regs,
`Context::new()`), marked TEMP for CORE to replace; x86 path untouched.
