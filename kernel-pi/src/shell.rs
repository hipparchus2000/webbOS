//! Pi serial shell (SEAM 4 slice, Stage 56-top; integrated).
//!
//! A miniature re-implementation of the x86 `kernel_main` serial shell
//! (`kernel/src/main.rs: process_command`), running the common modules
//! this seam proved on aarch64. It is NOT a copy of `process_command`:
//! only commands whose dependencies are satisfied on Pi are offered.
//!
//! Working (common code, proved here): `help`, `info`, `memory`,
//! `processes`/`ps`, `scheduler`, `vfs`, `users`, `sessions`,
//! `login <user> <pass>`, `storage`, `time`, `test`, `spawn <name>`,
//! `heaptest <MB>`, `reboot`, `shutdown`, `ls`/`cat`/`write`
//! (FAT32 via `fs::boot_disk`, Stage 59 follow-up 2),
//! `gguf`/`ai` (common ai stack, Stage 59 follow-up 2).
//!
//! Gated out (need other seams — see PORT-TOP-AUDIT.md): `pci`,
//! `network`/`dhcp`/`ping`/`netstat`/`fetch`/`tls`/`http` (NET device),
//! `graphics`/`vesa`/`input`/`desktop`/`show`/`launch`/`login_screen`
//! (framebuffer + USB HID exist at boot, but no desktop yet),
//! `rm`/`mkdir`/`copy`/`writetest` (same one-line pattern as `ls`/
//! `cat`/`write` — not done yet), `audio` (no Pi audio driver).

use crate::{print, println};
use alloc::string::String;
use alloc::vec::Vec;
use crate::hal::{Board as BoardTrait, Serial as SerialTrait};
/// Run the serial shell forever. Input comes from the PL011 UART
/// (the same UART `println!` writes to); output is the serial console.
pub fn run() -> ! {
    println!("\n[pi] Serial shell ready. Type 'help' for available commands.");
    println!("[pi] (Pi integrated: core + storage + gfx/input + top slice on aarch64)");
    let mut uart = crate::hal::Pl011::new(crate::board::Board::UART0_BASE);
    let mut buffer = [0u8; 256];
    let mut pos = 0usize;
    let mut last_tick = crate::arch::intc::timer_ticks();
    let mut heartbeat_on = true;
    let mut last_usb_poll_ms = crate::drivers::timer::ticks();

    print!("[pi] $ ");
    loop {
        // USB HID (SEAM 3): drain keyboard events, throttled to
        // ~10 ms so the poll does not spin the loop.
        let now_ms = crate::drivers::timer::ticks();
        if now_ms.wrapping_sub(last_usb_poll_ms) >= 10 {
            last_usb_poll_ms = now_ms;
            crate::usb::poll();
            while let Some(ev) = crate::usb::get_event() {
                if ev.event_type == crate::input::EventType::KeyPress {
                    println!(
                        "[input] USB key: ascii={} (0x{:02x}) keycode=0x{:02x} mods=0x{:02x}",
                        ev.ascii as char, ev.ascii, ev.keycode, ev.modifiers
                    );
                    print!("[pi] $ ");
                    if pos > 0 {
                        for &b in &buffer[..pos] {
                            print!("{}", b as char);
                        }
                    }
                }
            }
        }

        // Heartbeat while idle so a stalled shell is distinguishable
        // from a dead kernel (1 s, driven by the timer IRQ tick —
        // CORE's proof the IRQ path is alive).
        let ticks = crate::arch::intc::timer_ticks();
        if heartbeat_on && ticks != last_tick {
            last_tick = ticks;
            println!("\n[pi] heartbeat {}", ticks);
            print!("[pi] $ ");
            if pos > 0 {
                // Re-echo the partial line after the heartbeat.
                for &b in &buffer[..pos] {
                    print!("{}", b as char);
                }
            }
        }

        let Some(c) = uart.read_byte() else {
            // No input: sleep until the next interrupt — but only
            // once the timer IRQ has proven itself alive (ticks >
            // 0). Before that, WFI could sleep forever if the IRQ
            // path is broken, so spin instead.
            if crate::arch::intc::timer_ticks() > 0 {
                unsafe { core::arch::asm!("wfi", options(nomem, nostack)) };
            } else {
                core::hint::spin_loop();
            }
            continue;
        };
        match c {
            b'\n' | b'\r' => {
                println!();
                if pos > 0 {
                    let cmd = String::from_utf8_lossy(&buffer[..pos]).into_owned();
                    process_command(cmd.trim(), &mut heartbeat_on);
                    pos = 0;
                }
                print!("[pi] $ ");
            }
            8 | 127 => {
                // Backspace.
                if pos > 0 {
                    pos -= 1;
                    print!("\x08 \x08");
                }
            }
            3 => {
                // Ctrl-C: abandon the current line.
                println!("^C");
                pos = 0;
                print!("[pi] $ ");
            }
            c if (32..127).contains(&c) => {
                if pos < buffer.len() {
                    buffer[pos] = c;
                    pos += 1;
                    print!("{}", c as char);
                }
            }
            _ => {}
        }
    }
}

/// Split a command line into whitespace-separated tokens.
fn split_tokens(s: &str) -> Vec<String> {
    s.split_whitespace().map(|t| String::from(t)).collect()
}

/// Quote-aware token split, mirroring x86 `split_shell_tokens`
/// (`kernel/src/main.rs`, TK2-31): `write "/sp ace.txt" hi` takes
/// the quoted path as one token, and `write /q.txt "hello world"`
/// stores `hello world` (11 bytes), not the quotes. Unquoted input
/// tokenises exactly as `split_tokens` does.
fn split_shell_tokens(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut has = false;
    for ch in s.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                has = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if has {
                    out.push(core::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        out.push(cur);
    }
    out
}

/// Execute one shell command (subset of the x86 `process_command`).
///
/// File commands (`ls`/`cat`/`write`/`gguf`/`ai`, Stage 59
/// follow-up 2) are prefix arms before the token match, exactly as
/// in the x86 shell (`kernel/src/main.rs`): they need the rest of
/// the line, not just the first token. Semantics mirror x86 —
/// `ls` defaults to `/`, `cat` of a directory says so (TK2-33),
/// `write` is quote-aware via `split_shell_tokens` (TK2-31) and a
/// bare `write <path>` creates an empty file (TK-16). One deliberate
/// difference: a failed `write` prints an error here, where x86
/// stays silent.
fn process_command(cmd_str: &str, heartbeat_on: &mut bool) {
    // --- file commands (prefix arms) ---
    if cmd_str == "ls" || cmd_str.starts_with("ls ") {
        let path = cmd_str.strip_prefix("ls").unwrap_or("").trim();
        let path = if path.is_empty() { "/" } else { path };
        match crate::fs::boot_disk::list_dir(path) {
            Some(names) => {
                for name in names {
                    println!("  {}", name);
                }
            }
            None => {
                if crate::fs::boot_disk::is_file(path) {
                    println!("ls: {}: Not a directory", path);
                } else {
                    println!("ls: cannot list {}", path);
                }
            }
        }
        return;
    }
    if let Some(path) = cmd_str.strip_prefix("cat ") {
        let path = path.trim();
        if path.is_empty() {
            println!("Usage: cat <path>");
        } else {
            match crate::fs::boot_disk::read_file(path) {
                Some(data) => {
                    println!("{}", core::str::from_utf8(&data).unwrap_or("<not valid UTF-8>"));
                }
                None => {
                    if crate::fs::boot_disk::is_dir(path) {
                        println!("cat: {}: is a directory", path);
                    } else {
                        println!("cat: {}: no such file", path);
                    }
                }
            }
        }
        return;
    }
    if let Some(rest) = cmd_str.strip_prefix("write ") {
        let rest = rest.trim();
        let tokens = split_shell_tokens(rest);
        match tokens.len() {
            0 => {
                println!("Usage: write <path> <text>");
                println!("Example: write /test.txt hello world");
            }
            1 => {
                // TK-16: bare `write <path>` (no text) creates an
                // empty file instead of printing Usage.
                if crate::fs::boot_disk::write_file(&tokens[0], &[]) {
                    println!("Wrote 0 bytes to {}", tokens[0]);
                } else {
                    println!("write: cannot write {}", tokens[0]);
                }
            }
            _ => {
                let path = &tokens[0];
                let text = tokens[1..].join(" ");
                if crate::fs::boot_disk::write_file(path, text.as_bytes()) {
                    println!("Wrote {} bytes to {}", text.len(), path);
                } else {
                    println!("write: cannot write {}", path);
                }
            }
        }
        return;
    }
    if let Some(path) = cmd_str.strip_prefix("gguf ") {
        // LenaOS M1: inspect a GGUF model file (header + metadata +
        // tensor table only — no weights are loaded; see
        // kernel/src/common/ai/). Whole-file read, so only for
        // small files — a real model needs `ai` streaming.
        let path = path.trim();
        if path.is_empty() {
            println!("Usage: gguf <path>");
            println!("Example: gguf /tiny.gguf");
        } else {
            match crate::fs::boot_disk::read_file(path) {
                Some(data) => match crate::ai::gguf::parse(&data) {
                    Ok(file) => crate::ai::gguf::print_summary(&file, data.len()),
                    Err(e) => println!("[gguf] parse failed: {}", e),
                },
                None => println!("gguf: cannot read {}", path),
            }
        }
        return;
    }
    if cmd_str == "ai" || cmd_str.starts_with("ai ") {
        // LenaOS M3: `ai toy ...` / `ai gen ...` / `ai dequant ...`
        // — all logic in kernel/src/common/ai/cmd.rs; weights
        // stream, never whole-file. Bare `ai` prints the usage.
        let rest = cmd_str.strip_prefix("ai ").unwrap_or("");
        crate::ai::handle_command(rest.trim());
        return;
    }

    let tokens = split_tokens(cmd_str);
    let cmd = tokens.first().map(|s| s.as_str()).unwrap_or("");
    match cmd {
        "" => {}
        "help" => {
            println!("Available commands (Pi slice):");
            println!("  help       - Show this help message");
            println!("  info       - Show system information");
            println!("  memory     - Show memory statistics");
            println!("  processes  - Show process list (ps also works)");
            println!("  scheduler  - Show scheduler statistics");
            println!("  vfs        - Show VFS statistics");
            println!("  users      - List user accounts");
            println!("  sessions   - List active sessions");
            println!("  login      - Login (e.g. login admin admin)");
            println!("  storage    - Show storage devices");
            println!("  time       - Show time/timers");
            println!("  test       - Run test suite");
            println!("  spawn      - Create a process (e.g. spawn testproc)");
            println!("  heaptest   - Allocate <megabytes> on the heap, stamp, verify, free");
            println!("  heartbeat  - Toggle the 1 s heartbeat");
            println!("  timer      - Generic timer + IRQ status");
            println!("  uptime     - Seconds since boot");
            println!("  ls [path]  - List a directory (default /)");
            println!("  cat <path> - Print a file");
            println!("  write <path> <text> - Write a text file");
            println!("  gguf <path> - Inspect a GGUF model file header");
            println!("  ai ...     - Local AI: toy/gen/dequant/fwd1/bench");
            println!("  reboot     - Reboot the system");
            println!("  shutdown   - Shut down (halt)");
            println!("Gated out until other seams land: pci, network, desktop,");
            println!("  browser, rm/mkdir/copy/writetest, audio — see PORT-TOP-AUDIT.md");
        }
        "info" => {
            println!("System Information:");
            println!("  OS: WebbOS v0.1.0 (Pi slice)");
            println!("  Architecture: aarch64");
            println!(
                "  Board: {} ({}, {})",
                crate::board::Board::NAME,
                crate::board::Board::SOC,
                crate::board::Board::CPU
            );
            crate::arch::cpu::print_info();
        }
        "memory" => {
            crate::mm::print_stats();
        }
        "processes" | "ps" => {
            crate::process::print_process_list();
        }
        "scheduler" => {
            crate::process::scheduler::print_stats();
        }
        "vfs" => {
            crate::fs::print_stats();
        }
        "users" => {
            crate::users::print_users();
        }
        "sessions" => {
            crate::users::print_sessions();
        }
        "storage" => {
            crate::storage::print_devices();
        }
        "time" => {
            crate::drivers::timer::print_stats();
        }
        "test" => {
            crate::testing::run_tests();
        }
        "login" => {
            if tokens.len() >= 3 {
                match crate::users::login(&tokens[1], &tokens[2]) {
                    Some(session_id) => {
                        println!("Logged in as {} (session {})", tokens[1], session_id);
                    }
                    None => println!("Login failed for user {}", tokens[1]),
                }
            } else {
                println!("Usage: login <username> <password>");
                println!("Example: login admin admin");
            }
        }
        "spawn" => {
            if tokens.len() >= 2 {
                match crate::process::create_process(&tokens[1], None) {
                    Ok(pid) => println!("Created process {} ({})", pid.as_u64(), tokens[1]),
                    Err(e) => println!("Failed to create process: {:?}", e),
                }
            } else {
                println!("Usage: spawn <name>");
            }
        }
        "heaptest" => {
            let mb: usize = tokens.get(1).and_then(|s| s.parse().ok()).unwrap_or(1);
            heaptest(mb);
        }
        "heartbeat" => {
            *heartbeat_on = !*heartbeat_on;
            println!("heartbeat {}", if *heartbeat_on { "on" } else { "off" });
        }
        "timer" => {
            println!("Generic timer: CNTFRQ={} Hz CNTVCT={} ticks={} uptime={} s",
                crate::arch::timer::ArmTimer::freq_hz(),
                crate::arch::timer::ArmTimer::counter(),
                crate::arch::intc::timer_ticks(),
                crate::arch::timer::ArmTimer::uptime_secs());
            let ctl = crate::arch::timer::ArmTimer::ctl();
            println!("  CNTV_CTL=0x{:x} (EN={} IMASK={} ISTATUS={}) CVAL={} IRQ_ENTRIES={} FIQ_ENTRIES={}",
                ctl, ctl & 1, (ctl >> 1) & 1, (ctl >> 2) & 1,
                crate::arch::timer::ArmTimer::cval(),
                crate::arch::interrupts::irq_entries(), crate::arch::interrupts::fiq_entries());
        }
        "uptime" => {
            println!("uptime: {} s ({} timer ticks)", crate::arch::timer::ArmTimer::uptime_secs(), crate::arch::intc::timer_ticks());
        }
        "reboot" => {
            println!("Rebooting...");
            crate::arch::cpu::reboot();
        }
        // Bare forms print usage (the prefix arms above do the work).
        "cat" => {
            println!("Usage: cat <path>");
        }
        "write" => {
            println!("Usage: write <path> <text>");
        }
        "gguf" => {
            println!("Usage: gguf <path>");
            println!("Example: gguf /tiny.gguf");
        }
        "shutdown" => {
            println!("Shutting down...");
            crate::arch::cpu::shutdown();
        }
        _ => {
            println!("Unknown command: {}", cmd_str);
            println!("Type 'help' for available commands.");
        }
    }
}

/// Allocate `mb` megabytes on the heap, stamp one byte per page,
/// verify, then free — proves the pi-local heap works under load.
fn heaptest(mb: usize) {
    let bytes = mb.saturating_mul(1024 * 1024);
    println!("[heaptest] Allocating {} MiB...", mb);
    let before = crate::heap::used_heap();
    let mut v: Vec<u8> = Vec::new();
    // Grow in 1 MiB chunks so a huge request fails gracefully.
    let mut ok = true;
    for chunk in 0..mb {
        let _ = chunk;
        match v.try_reserve_exact(1024 * 1024) {
            Ok(()) => v.resize(v.len() + 1024 * 1024, 0),
            Err(_) => {
                println!("[heaptest] Allocation failed at {} MiB", chunk);
                ok = false;
                break;
            }
        }
    }
    if !ok {
        println!("[heaptest] FAILED (heap used before: {} bytes)", before);
        return;
    }
    for (i, b) in v.iter_mut().enumerate().step_by(4096) {
        *b = (i / 4096 % 251) as u8;
    }
    let mut bad = 0usize;
    for (i, b) in v.iter().enumerate().step_by(4096) {
        if *b != (i / 4096 % 251) as u8 {
            bad += 1;
        }
    }
    println!(
        "[heaptest] {} bytes stamped, {} bad pages, heap used {} -> {} bytes",
        bytes,
        bad,
        before,
        crate::heap::used_heap()
    );
    drop(v);
    println!("[heaptest] Freed; heap used now {} bytes", crate::heap::used_heap());
    if bad == 0 {
        println!("[heaptest] PASS");
    } else {
        println!("[heaptest] FAIL");
    }
}
