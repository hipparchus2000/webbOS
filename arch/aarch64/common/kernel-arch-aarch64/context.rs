//! CPU context management (aarch64) — SEAM 1 port of
//! `kernel/src/common/process/context.rs` (x86_64).
//!
//! The x86 context saves the general-purpose registers, stack and
//! instruction pointers, flags and segment selectors. The aarch64
//! equivalent saves what a cooperative switch needs:
//! - callee-saved registers x19–x28, frame pointer x29, link register
//!   x30 (the AAPCS callee-saved set — x0–x18 are caller-saved and
//!   the compiler does not expect them to survive a call, which is
//!   what `switch_context` is);
//! - x0, the first argument register, so a fresh thread can be
//!   started with an argument in x0 (loaded on restore; see below);
//! - sp and pc (pc is the return address for a saved context — the
//!   x30 value at save time — and the thread entry for a fresh one);
//! - pstate (SPSR_EL1 value for a fresh thread: EL1h, DAIF masked,
//!   0x3C5). Saved contexts do not store pstate: the switch runs at
//!   EL1 with DAIF as the caller left it, and the scheduler never
//!   changes exception level.
//!
//! `switch_context` is cooperative only, exactly like the x86
//! `schedule_next` TODO it mirrors: no preemption, no user mode, no
//! FP/NEON state (the kernel does not use FP in threads yet; when it
//! does, q0–q31 + FPSR/FPCR join this struct). The scheduler
//! (`process::scheduler`) can switch between kernel threads with
//! this; user threads and syscall return are later work.
//!
//! Layout (offsets are load-bearing — the naked asm below uses them):
//! x19@0 x20@8 x21@16 x22@24 x23@32 x24@40 x25@48 x26@56 x27@64
//! x28@72 x29@80 x30@88 sp@96 pc@104 pstate@112 x0@120

use crate::println;

/// CPU context for aarch64.
#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub struct Context {
    pub x19: u64,
    pub x20: u64,
    pub x21: u64,
    pub x22: u64,
    pub x23: u64,
    pub x24: u64,
    pub x25: u64,
    pub x26: u64,
    pub x27: u64,
    pub x28: u64,
    /// Frame pointer.
    pub x29: u64,
    /// Link register.
    pub x30: u64,
    /// Stack pointer.
    pub sp: u64,
    /// Program counter (resume address).
    pub pc: u64,
    /// Saved processor state (SPSR_EL1) for a fresh thread.
    pub pstate: u64,
    /// First argument register (fresh-thread argument).
    pub x0: u64,
}

impl Default for Context {
    fn default() -> Self {
        Self::new()
    }
}

impl Context {
    /// Create a new empty context.
    pub const fn new() -> Self {
        Self {
            x19: 0, x20: 0, x21: 0, x22: 0, x23: 0, x24: 0, x25: 0,
            x26: 0, x27: 0, x28: 0, x29: 0, x30: 0, sp: 0, pc: 0,
            // EL1h (M[3:0]=0101), DAIF masked (bits 6-9 set): 0x3C5.
            pstate: 0x3C5,
            x0: 0,
        }
    }

    /// Create context for a new kernel thread.
    pub fn new_kernel_thread(entry: fn() -> !, stack_top: u64) -> Self {
        Self::new_kernel_thread_arg(entry as u64, stack_top, 0)
    }

    /// Create context for a new kernel thread with an argument in x0.
    /// `entry` is a raw address so a `fn(u64) -> !` thread body can be
    /// used as well as `fn() -> !`.
    pub fn new_kernel_thread_arg(entry: u64, stack_top: u64, arg: u64) -> Self {
        let mut ctx = Self::new();
        ctx.pc = entry;
        // AAPCS: the stack pointer must be 16-byte aligned at a
        // public interface; a thread entry is one.
        ctx.sp = stack_top & !15;
        ctx.x0 = arg;
        ctx
    }
}

/// Save the current context to `ctx`.
///
/// # Safety
/// Manipulates CPU registers directly. `ctx` must point at a valid,
/// writable `Context`. The saved pc is the return address of this
/// call (x30 at entry), so resuming the context returns here.
#[naked]
pub unsafe extern "C" fn save_context(ctx: *mut Context) {
    core::arch::naked_asm!(
        "stp x19, x20, [x0, #0]",
        "stp x21, x22, [x0, #16]",
        "stp x23, x24, [x0, #32]",
        "stp x25, x26, [x0, #48]",
        "stp x27, x28, [x0, #64]",
        "str x29, [x0, #80]",
        "str x30, [x0, #88]",
        "mov x9, sp",
        "str x9, [x0, #96]",
        // pc = return address (x30, saved above).
        "str x30, [x0, #104]",
        "ret",
    );
}

/// Restore the context in `ctx` and jump to its pc.
///
/// # Safety
/// Manipulates CPU registers and the stack directly; never returns
/// to the caller. `ctx` must point at a valid `Context` whose sp/pc
/// are a live stack and a valid entry point.
#[naked]
pub unsafe extern "C" fn restore_context(ctx: *const Context) -> ! {
    core::arch::naked_asm!(
        "ldp x19, x20, [x0, #0]",
        "ldp x21, x22, [x0, #16]",
        "ldp x23, x24, [x0, #32]",
        "ldp x25, x26, [x0, #48]",
        "ldp x27, x28, [x0, #64]",
        "ldr x29, [x0, #80]",
        // x30 is restored last-but-one: it is the return address of
        // a saved context, but a fresh context jumps via pc instead.
        "ldr x9, [x0, #96]",
        "mov sp, x9",
        "ldr x10, [x0, #104]",
        "ldr x30, [x0, #88]",
        "ldr x0, [x0, #120]",
        "br x10",
    );
}

/// Switch context from `old` to `new` (cooperative).
///
/// Single naked block on purpose: it must NOT be `save_context`
/// followed by `restore_context`. Resuming a saved context returns
/// to the instruction after its `save_context` call — if that call
/// lived inside `switch_context`, the resumed thread would run the
/// `restore_context(new)` half again and ping-pong forever. Saving
/// and restoring in one block means a resumed context lands on the
/// `br` it never took, i.e. back in its caller.
///
/// # Safety
/// Manipulates CPU registers and the stack directly. Both pointers
/// must be valid; `new` must hold a context saved by `save_context`
/// or built by `new_kernel_thread`. Returns in the `old` context
/// when something switches back to it.
#[naked]
pub unsafe extern "C" fn switch_context(old: *mut Context, new: *const Context) {
    core::arch::naked_asm!(
        // Save the callee-saved set + sp + pc (x30) into `old` (x0).
        "stp x19, x20, [x0, #0]",
        "stp x21, x22, [x0, #16]",
        "stp x23, x24, [x0, #32]",
        "stp x25, x26, [x0, #48]",
        "stp x27, x28, [x0, #64]",
        "str x29, [x0, #80]",
        "str x30, [x0, #88]",
        "mov x9, sp",
        "str x9, [x0, #96]",
        "str x30, [x0, #104]",
        // Restore `new` (x1; untouched by the saves above).
        "ldp x19, x20, [x1, #0]",
        "ldp x21, x22, [x1, #16]",
        "ldp x23, x24, [x1, #32]",
        "ldp x25, x26, [x1, #48]",
        "ldp x27, x28, [x1, #64]",
        "ldr x29, [x1, #80]",
        "ldr x9, [x1, #96]",
        "mov sp, x9",
        "ldr x10, [x1, #104]",
        "ldr x30, [x1, #88]",
        "ldr x0, [x1, #120]",
        "br x10",
    );
}

/// Initialise a kernel thread's stack.
///
/// On aarch64 a fresh thread needs no stack frame: `Context` carries
/// pc/sp directly, so this just aligns the top. Kept for API parity
/// with the x86 `init_kernel_stack` the scheduler expects.
pub unsafe fn init_kernel_stack(stack_top: u64, _entry: fn() -> !, _arg: u64) -> u64 {
    stack_top & !15
}

/// Print a context for debugging.
pub fn print_context(ctx: &Context) {
    println!("Context:");
    println!("  X19={:016X} X20={:016X} X21={:016X} X22={:016X}",
        ctx.x19, ctx.x20, ctx.x21, ctx.x22);
    println!("  X23={:016X} X24={:016X} X25={:016X} X26={:016X}",
        ctx.x23, ctx.x24, ctx.x25, ctx.x26);
    println!("  X27={:016X} X28={:016X} X29={:016X} X30={:016X}",
        ctx.x27, ctx.x28, ctx.x29, ctx.x30);
    println!("  SP ={:016X} PC ={:016X} PSTATE={:03X} X0 ={:016X}",
        ctx.sp, ctx.pc, ctx.pstate, ctx.x0);
}

// --- Self-test: cooperative switch to a thread and back -----------

static mut TEST_STACK: [u8; 4096] = [0; 4096];
static mut MAIN_CTX: Context = Context::new();
static mut TEST_CTX: Context = Context::new();

fn test_thread() -> ! {
    println!("[ctx] test thread running on its own stack");
    unsafe {
        switch_context(
            core::ptr::addr_of_mut!(TEST_CTX),
            core::ptr::addr_of!(MAIN_CTX),
        );
    }
    // Unreachable in practice: switching back to MAIN_CTX resumes
    // `self_test` after its switch_context call, never here.
    loop {
        unsafe { core::arch::asm!("wfi", options(nomem, nostack)) }
    }
}

/// Self-test: switch to a fresh thread on its own stack and back.
/// Prints PASS on return. Panics (via the test thread never
/// returning) if the switch is broken — a silent bad switch is
/// worse than a loud one.
pub fn self_test() {
    println!("[ctx] self-test: switching to test thread...");
    unsafe {
        let stack_top = core::ptr::addr_of!(TEST_STACK) as u64 + 4096;
        *core::ptr::addr_of_mut!(TEST_CTX) =
            Context::new_kernel_thread(test_thread, stack_top);
        switch_context(
            core::ptr::addr_of_mut!(MAIN_CTX),
            core::ptr::addr_of!(TEST_CTX),
        );
    }
    println!("[ctx] self-test PASS (switched to test thread and back)");
}
