//! Host test for the kernel heap core
//! (`kernel/src/common/mm/heap.rs` — TLSF two-level segregated
//! fit with boundary-tag coalescing, OOM slice 1, 18 Dec 2026).
//!
//! Compiles standalone, no cargo / no kernel build:
//!   rustc -O --edition 2021 tests/allocator_host_test.rs -o /tmp/allocator_host_test
//!   /tmp/allocator_host_test
//!
//! Covers: basic alloc/free and reuse, alignment up to 4096,
//! splitting and remainder reuse, coalescing in both
//! directions, the fragmentation regression that panicked the
//! old allocator (per-keystroke churn: ~10 MB carved per
//! character, ~62 KB/char retained, then a ~0.7 MB allocation
//! failing with most of the heap free), double-free guard,
//! allocation failure leaving the heap usable, pinned-block
//! fragmentation honestly failing, and a randomised stress
//! run against a shadow model with `Heap::validate` checks.

#[path = "../kernel/src/common/mm/heap.rs"]
mod heap;

use heap::Heap;
use std::alloc::{alloc as host_alloc, dealloc as host_dealloc, Layout};

static mut CHECKS: usize = 0;

macro_rules! check {
    ($cond:expr, $msg:expr) => {{
        unsafe { CHECKS += 1 };
        if !$cond {
            panic!("CHECK FAILED ({}): {}", unsafe { CHECKS }, $msg);
        }
    }};
}

/// A heap over a host allocation of `bytes`, 4096-aligned.
struct TestHeap {
    heap: Heap,
    backing: *mut u8,
    layout: Layout,
}

impl TestHeap {
    fn new(bytes: usize) -> Self {
        let layout = Layout::from_size_align(bytes, 4096).unwrap();
        let backing = unsafe { host_alloc(layout) };
        assert!(!backing.is_null());
        // Poison the backing so stale reads stand out.
        unsafe { std::ptr::write_bytes(backing, 0xA5, bytes) };
        let mut heap = Heap::empty();
        unsafe { heap.init(backing, bytes) };
        Self { heap, backing, layout }
    }
    fn alloc(&mut self, size: usize, align: usize) -> *mut u8 {
        unsafe { self.heap.alloc(size, align) }
    }
    fn free(&mut self, ptr: *mut u8) {
        unsafe { self.heap.dealloc(ptr) }
    }
    fn validate(&self, ctx: &str) {
        if let Err(e) = self.heap.validate() {
            panic!("validate failed ({ctx}): {e}");
        }
        unsafe { CHECKS += 1 };
    }
}

impl Drop for TestHeap {
    fn drop(&mut self) {
        unsafe { host_dealloc(self.backing, self.layout) };
    }
}

/// Deterministic PRNG (xorshift64*) so failures reproduce.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn fill(ptr: *mut u8, size: usize, byte: u8) {
    unsafe { std::ptr::write_bytes(ptr, byte, size) };
}
fn verify(ptr: *mut u8, size: usize, byte: u8) -> bool {
    (0..size).all(|i| unsafe { *ptr.add(i) } == byte)
}

fn test_basic() {
    let mut h = TestHeap::new(1 << 20);
    check!(h.heap.used() == 0, "used starts at 0");
    check!(h.heap.largest_free() == h.heap.total(), "one free block at init");
    let a = h.alloc(100, 8);
    check!(!a.is_null(), "alloc 100");
    check!(a as usize % 16 == 0, "at least 16-aligned");
    fill(a, 100, 0x11);
    let used_after_a = h.heap.used();
    check!(used_after_a >= 100 && used_after_a <= 160, "used accounts block");
    let b = h.alloc(100, 8);
    check!(!b.is_null() && b != a, "second alloc distinct");
    check!(verify(a, 100, 0x11), "first block untouched by second alloc");
    h.free(a);
    check!(h.heap.used() == used_after_a, "used drops on free");
    // Same size again should reuse a hole, not grow used beyond
    // the two-block level.
    let c = h.alloc(100, 8);
    check!(!c.is_null(), "realloc after free");
    check!(h.heap.used() == used_after_a * 2, "hole reused, no growth");
    h.free(b);
    h.free(c);
    check!(h.heap.used() == 0, "all freed");
    check!(h.heap.largest_free() == h.heap.total(), "coalesced back to one block");
    h.validate("basic");

    // Zero-size allocation: non-null, freeable.
    let z = h.alloc(0, 8);
    check!(!z.is_null(), "alloc 0 non-null");
    h.free(z);
    // Null free is a no-op.
    h.free(std::ptr::null_mut());
    h.validate("basic zero/null");
    println!("basic ok");
}

fn test_alignment() {
    let mut h = TestHeap::new(4 << 20);
    let mut ptrs = Vec::new();
    for &align in &[1usize, 2, 4, 8, 16, 32, 64, 128, 256, 512, 1024, 4096] {
        for &size in &[1usize, 17, 100, 4096, 70_000] {
            let p = h.alloc(size, align);
            check!(!p.is_null(), "aligned alloc succeeds");
            check!(p as usize % align.max(16) == 0, "alignment honoured");
            fill(p, size, 0x5A);
            ptrs.push((p, size));
        }
    }
    for &(p, size) in &ptrs {
        check!(verify(p, size, 0x5A), "aligned block contents intact");
    }
    h.validate("alignment live");
    for (p, _) in ptrs {
        h.free(p);
    }
    check!(h.heap.used() == 0, "alignment all freed");
    check!(h.heap.largest_free() == h.heap.total(), "alignment coalesced");
    h.validate("alignment freed");
    println!("alignment ok");
}

fn test_split_and_remainder() {
    let mut h = TestHeap::new(1 << 20);
    let total = h.heap.total();
    // Small alloc from the single big block splits it; the
    // remainder must serve a large alloc.
    let small = h.alloc(48, 16);
    check!(!small.is_null(), "small alloc");
    let big = h.alloc(total - 4096, 16);
    check!(!big.is_null(), "remainder serves large alloc");
    h.free(big);
    h.free(small);
    check!(h.heap.largest_free() == total, "split blocks re-coalesce");
    // Whole-heap allocation (minus overhead), twice.
    for _ in 0..2 {
        let whole = h.alloc(total - 24, 16);
        check!(!whole.is_null(), "whole-heap alloc");
        fill(whole, total - 24, 0x77);
        check!(verify(whole, total - 24, 0x77), "whole-heap contents");
        h.free(whole);
    }
    h.validate("split/remainder");
    println!("split/remainder ok");
}

fn test_coalescing() {
    let mut h = TestHeap::new(1 << 20);
    let total = h.heap.total();
    let a = h.alloc(10_000, 16);
    let b = h.alloc(10_000, 16);
    let c = h.alloc(10_000, 16);
    check!(!a.is_null() && !b.is_null() && !c.is_null(), "abc alloc");
    // Free middle, then left (merges right), then right
    // (merges left): exercises both coalesce directions.
    h.free(b);
    h.validate("coalesce middle freed");
    h.free(a);
    h.validate("coalesce left freed");
    check!(h.heap.largest_free() > 20_000, "left+middle merged");
    h.free(c);
    check!(h.heap.largest_free() == total, "all merged to one block");
    h.validate("coalesce done");

    // Reverse order: right, middle, left.
    let a = h.alloc(10_000, 16);
    let b = h.alloc(10_000, 16);
    let c = h.alloc(10_000, 16);
    h.free(c);
    h.free(b);
    check!(h.heap.largest_free() > 20_000, "middle+right merged");
    h.free(a);
    check!(h.heap.largest_free() == total, "reverse all merged");
    h.validate("coalesce reverse");
    println!("coalescing ok");
}

fn test_double_free() {
    let mut h = TestHeap::new(1 << 20);
    let a = h.alloc(1000, 16);
    let b = h.alloc(1000, 16);
    check!(!a.is_null() && !b.is_null(), "double-free setup");
    h.free(a);
    let used = h.heap.used();
    h.free(a); // second free: guarded no-op, no list corruption
    check!(h.heap.used() == used, "double free does not change used");
    h.validate("double free");
    let c = h.alloc(1000, 16);
    check!(!c.is_null() && c != b, "alloc after double free sane");
    fill(b, 1000, 0x33);
    fill(c, 1000, 0x44);
    check!(verify(b, 1000, 0x33) && verify(c, 1000, 0x44), "no aliasing after double free");
    h.free(b);
    h.free(c);
    check!(h.heap.largest_free() == h.heap.total(), "double-free heap recovers fully");
    h.validate("double free done");
    println!("double-free ok");
}

fn test_failure_leaves_heap_usable() {
    let mut h = TestHeap::new(1 << 20);
    let total = h.heap.total();
    check!(h.alloc(total, 16).is_null(), "oversize alloc fails");
    check!(h.alloc(usize::MAX - 100, 16).is_null(), "huge alloc fails, no overflow");
    let a = h.alloc(500_000, 16);
    check!(!a.is_null(), "half-heap alloc");
    check!(h.alloc(600_000, 16).is_null(), "second large alloc fails cleanly");
    let b = h.alloc(1000, 16);
    check!(!b.is_null(), "small alloc still works after failure");
    h.validate("failure usable");
    h.free(a);
    h.free(b);
    check!(h.heap.largest_free() == total, "recovered after failures");
    println!("failure handling ok");
}

/// The regression that matters: mimic per-keystroke churn.
/// Each "keystroke" allocates and frees a working set of varied
/// blocks (DOM/layout/JS strings: many small, some tens of KB,
/// occasional hundreds of KB) totalling ~10 MB at the measured
/// scale, and retains a small leak. The old allocator carved
/// wilderness monotonically and died after ~50 keystrokes at
/// 496 MiB heap with ~37 MiB used; here a 64 MiB heap must
/// survive 1000 keystrokes (churn scaled to ~1.3 MB/keystroke,
/// retained ~8 KB/keystroke) and still serve a 0.7 MB block.
fn test_keystroke_churn() {
    let mut h = TestHeap::new(64 << 20);
    let mut rng = Rng(0x1234_5678_9ABC_DEF0);
    let mut retained: Vec<*mut u8> = Vec::new();
    // Baseline "desktop + loaded page" pinned set.
    let mut pinned = Vec::new();
    for _ in 0..2000 {
        let p = h.alloc(16 + rng.below(4096), 16);
        check!(!p.is_null(), "pinned alloc");
        pinned.push(p);
    }
    let baseline_used = h.heap.used();
    for key in 0..1000 {
        // Churn working set: ~1.3 MB across varied sizes.
        let mut churn: Vec<*mut u8> = Vec::new();
        let mut churn_bytes = 0usize;
        while churn_bytes < 1_300_000 {
            let size = match rng.below(10) {
                0..=5 => 16 + rng.below(512),
                6..=7 => 512 + rng.below(8192),
                8 => 8192 + rng.below(57_344),
                _ => 65_536 + rng.below(262_144),
            };
            let p = h.alloc(size, 16);
            check!(!p.is_null(), "churn alloc must not fail");
            fill(p, size.min(256), (key & 0xFF) as u8);
            churn.push(p);
            churn_bytes += size;
        }
        // Retained leak for this keystroke (~8 KB in small blocks).
        for _ in 0..16 {
            let p = h.alloc(256 + rng.below(512), 16);
            check!(!p.is_null(), "retained alloc");
            retained.push(p);
        }
        // Free the churn in scrambled order (not LIFO).
        for i in (1..churn.len()).rev() {
            let j = rng.below(i + 1);
            churn.swap(i, j);
        }
        for p in churn {
            h.free(p);
        }
        if key % 100 == 99 {
            h.validate("keystroke churn");
            // The allocation that used to panic: ~0.7 MB string.
            let big = h.alloc(700_000, 16);
            check!(!big.is_null(), "0.7 MB alloc after churn");
            h.free(big);
        }
    }
    h.validate("keystroke churn end");
    let growth = h.heap.used() - baseline_used;
    println!(
        "keystroke churn: 1000 keys, baseline used {} KB, retained growth {} KB, largest free {} KB of {} KB",
        baseline_used / 1024,
        growth / 1024,
        h.heap.largest_free() / 1024,
        h.heap.total() / 1024
    );
    check!(h.heap.largest_free() > 8 << 20, "free space reconstitutes");
    for p in retained {
        h.free(p);
    }
    for p in pinned {
        h.free(p);
    }
    check!(h.heap.used() == 0, "churn heap fully freed");
    check!(h.heap.largest_free() == h.heap.total(), "churn heap fully coalesced");
    h.validate("keystroke churn freed");
    println!("keystroke churn ok");
}

/// Honest limit: pinned blocks every other slot genuinely
/// fragment the heap; a too-large alloc must fail cleanly
/// (null), and freeing the pins must restore contiguity.
fn test_pinned_fragmentation() {
    let mut h = TestHeap::new(8 << 20);
    let mut blocks = Vec::new();
    loop {
        let p = h.alloc(65_536, 16);
        if p.is_null() {
            break;
        }
        blocks.push(p);
    }
    check!(blocks.len() > 100, "filled heap with 64 KB blocks");
    // Free every other block: holes of ~64 KB, pins between.
    let mut pins = Vec::new();
    for (i, p) in blocks.into_iter().enumerate() {
        if i % 2 == 0 {
            h.free(p);
        } else {
            pins.push(p);
        }
    }
    h.validate("pinned fragmentation");
    check!(h.alloc(200_000, 16).is_null(), "200 KB cannot fit 64 KB holes: clean failure");
    let fits = h.alloc(60_000, 16);
    check!(!fits.is_null(), "60 KB fits a hole");
    h.free(fits);
    for p in pins {
        h.free(p);
    }
    check!(h.heap.largest_free() == h.heap.total(), "pins freed: fully coalesced");
    let big = h.alloc(4 << 20, 16);
    check!(!big.is_null(), "4 MB alloc after unpinning");
    h.free(big);
    h.validate("pinned fragmentation done");
    println!("pinned fragmentation ok");
}

/// Randomised stress against a shadow model.
fn test_stress() {
    let mut h = TestHeap::new(32 << 20);
    let mut rng = Rng(0xDEAD_BEEF_CAFE_F00D);
    let mut live: Vec<(*mut u8, usize, u8)> = Vec::new();
    let mut failures = 0usize;
    for op in 0..200_000 {
        if live.is_empty() || rng.below(100) < 55 {
            let size = match rng.below(20) {
                0..=11 => 1 + rng.below(1024),
                12..=16 => 1024 + rng.below(32_768),
                17..=18 => 32_768 + rng.below(229_376),
                _ => 262_144 + rng.below(786_432),
            };
            let align = 1usize << rng.below(9); // 1..256
            let p = h.alloc(size, align);
            if p.is_null() {
                failures += 1;
                // Failure must be honest: no free block fits
                // size + header/footer (24) + alignment slack.
                check!(
                    h.heap.largest_free() < size + 24 + align.max(16),
                    "alloc failed despite a fitting free block"
                );
            } else {
                check!(p as usize % align.max(16) == 0, "stress alignment");
                let byte = (op & 0xFF) as u8;
                fill(p, size, byte);
                live.push((p, size, byte));
            }
        } else {
            let i = rng.below(live.len());
            let (p, size, byte) = live.swap_remove(i);
            check!(verify(p, size, byte), "stress contents intact before free");
            h.free(p);
        }
        if op % 20_000 == 19_999 {
            h.validate("stress");
            for &(p, size, byte) in &live {
                check!(verify(p, size, byte), "stress contents intact at checkpoint");
            }
        }
    }
    h.validate("stress end");
    println!(
        "stress: 200k ops, {} live blocks, used {} KB, largest free {} KB, honest failures {}",
        live.len(),
        h.heap.used() / 1024,
        h.heap.largest_free() / 1024,
        failures
    );
    for (p, size, byte) in live {
        check!(verify(p, size, byte), "stress final contents");
        h.free(p);
    }
    check!(h.heap.used() == 0, "stress all freed");
    check!(h.heap.largest_free() == h.heap.total(), "stress fully coalesced");
    h.validate("stress freed");
    println!("stress ok");
}

/// Vec-style growth: alloc-copy-free doubling, many vectors
/// interleaved — the realloc pattern the old allocator also
/// had to survive.
fn test_growth_pattern() {
    let mut h = TestHeap::new(16 << 20);
    let mut vecs: Vec<(*mut u8, usize)> = (0..64).map(|_| (std::ptr::null_mut(), 0)).collect();
    for round in 0..12 {
        for v in vecs.iter_mut() {
            let new_size = if v.1 == 0 { 64 } else { v.1 * 2 };
            let p = h.alloc(new_size, 16);
            check!(!p.is_null(), "growth alloc");
            if !v.0.is_null() {
                unsafe { std::ptr::copy_nonoverlapping(v.0, p, v.1) };
                check!(verify(p, v.1, round as u8), "growth copy intact");
                h.free(v.0);
            }
            fill(p, new_size, (round + 1) as u8);
            *v = (p, new_size);
        }
        h.validate("growth");
    }
    for (p, _) in vecs {
        h.free(p);
    }
    check!(h.heap.largest_free() == h.heap.total(), "growth coalesced");
    println!("growth pattern ok");
}

fn main() {
    test_basic();
    test_alignment();
    test_split_and_remainder();
    test_coalescing();
    test_double_free();
    test_failure_leaves_heap_usable();
    test_keystroke_churn();
    test_pinned_fragmentation();
    test_growth_pattern();
    test_stress();
    println!("PASS: allocator host test ({} checks)", unsafe { CHECKS });
}
