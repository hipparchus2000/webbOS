//! Kernel heap core — two-level segregated fit (TLSF) with
//! boundary-tag coalescing. Pure `core`, no crate dependencies,
//! so the host test (`tests/allocator_host_test.rs`) can include
//! this file directly and exercise it without a kernel build.
//! `allocator.rs` wraps it in the `GlobalAlloc` + spin lock.
//!
//! Why this replaced the exact-size-class segregated fit
//! (18 Dec 2026 OOM investigation): that allocator had no
//! coalescing and carved the never-used wilderness monotonically
//! before splitting larger free blocks. Per-keystroke churn in
//! the browser (~10 MB carved per character typed, retained
//! growth only ~62 KB/char) stranded a 496 MiB heap as unusable
//! size-class holes and panicked after ~50 characters with
//! ~37 MiB used. Here the whole heap starts as one free block,
//! every allocation splits the smallest suitable free block
//! (bitmap search, O(1)), and every free coalesces with its
//! physically adjacent neighbours via boundary tags, so churn
//! reuses the same memory indefinitely and free space
//! reconstitutes into large blocks.
//!
//! Block layout: blocks tile `[start, end)` exactly, each a
//! multiple of 16 bytes, minimum 32. Word 0 of a block is
//! `size | allocated_bit`; the last word is the same value
//! (the boundary-tag footer that lets `dealloc` find the
//! previous block). A free block additionally stores intrusive
//! doubly-linked-list pointers at +8 (next) and +16 (prev).
//! The user pointer is `align_up(base + 16, max(align, 16))`
//! and the word before it stores `base`, so `dealloc` needs
//! neither the layout nor a size-class guess. Overhead is
//! 24 bytes (header + footer) plus alignment slack.
//!
//! Size classes: first level is the power of two (32 B to
//! 2 GiB), second level splits each power of two into 8 linear
//! subdivisions, so a block is at most ~12.5% larger than the
//! class a request searches from, and any remainder worth
//! keeping (≥ 32 B) is split off and reinserted. If the bitmap
//! search finds nothing, a best-fit scan of all free lists runs
//! before failing — allocation therefore only fails when no
//! contiguous free block can hold the request, never merely
//! because a fitting block sat in a lower class than the
//! rounded-up search class. That scan is O(free blocks) but
//! only on the path that would otherwise return null.
//!
//! Double free: the old allocator pushed the block onto a free
//! list twice and corrupted the heap. Here the allocated bit
//! is checked and a second free of the same pointer is a no-op
//! (still undefined behaviour for the caller — the memory may
//! have been reused — but it no longer corrupts the lists in
//! the common case).

/// Minimum block size: header + next + prev + footer.
const MIN_BLOCK: usize = 32;
/// Second-level subdivisions per power of two: 2^3 = 8.
const SL_LOG2: usize = 3;
const SL_COUNT: usize = 1 << SL_LOG2;
/// First-level classes: block sizes 2^5 (32 B) to 2^30 (1 GiB);
/// the heap itself is capped at 1280 MiB (x86) / 768 MiB (Pi),
/// so one initial free block always fits the top class.
const FL_COUNT: usize = 26;
/// Allocated bit in the header/footer word (sizes are multiples
/// of 16, so the low 4 bits are spare).
const ALLOCATED: usize = 1;

pub struct Heap {
    start: usize,
    end: usize,
    total: usize,
    used: usize,
    /// Bit fl set when any second-level list in that class is
    /// non-empty.
    /// Cumulative churn counters (OOM slice 2): allocations,
    /// bytes handed out (block sizes), frees. The difference
    /// between bytes allocated and `used` growth over an
    /// interval is the churn the allocator recycled.
    alloc_count: u64,
    alloc_bytes: u64,
    free_count: u64,
    fl_bitmap: u32,
    /// Bit sl set when that free list is non-empty.
    sl_bitmap: [u32; FL_COUNT],
    /// Free-list heads (block base addresses, 0 = empty).
    heads: [[usize; SL_COUNT]; FL_COUNT],
}

impl Heap {
    pub const fn empty() -> Self {
        Self {
            start: 0,
            end: 0,
            total: 0,
            used: 0,
            alloc_count: 0,
            alloc_bytes: 0,
            free_count: 0,
            fl_bitmap: 0,
            sl_bitmap: [0; FL_COUNT],
            heads: [[0; SL_COUNT]; FL_COUNT],
        }
    }

    /// Hand the allocator the window `[base, base + size)`.
    /// The whole window becomes one free block.
    ///
    /// # Safety
    /// The window must be writable, exclusively owned by the
    /// heap, and outlive every allocation. Called once at boot
    /// (re-init discards all previous allocations).
    pub unsafe fn init(&mut self, base: *mut u8, size: usize) {
        // The class table tops out below 2 GiB; the kernel caps
        // the heap at 1280 MiB, and anything larger is truncated
        // rather than indexed out of bounds.
        let size = size.min((1 << 31) - 16);
        let start = (base as usize + 15) & !15;
        let end = (base as usize + size) & !15;
        self.fl_bitmap = 0;
        self.sl_bitmap = [0; FL_COUNT];
        self.heads = [[0; SL_COUNT]; FL_COUNT];
        self.used = 0;
        self.alloc_count = 0;
        self.alloc_bytes = 0;
        self.free_count = 0;
        if end < start + MIN_BLOCK {
            self.start = start;
            self.end = start;
            self.total = 0;
            return;
        }
        self.start = start;
        self.end = end;
        self.total = end - start;
        self.insert_free(start, self.total);
    }

    pub fn used(&self) -> usize {
        self.used
    }

    pub fn total(&self) -> usize {
        self.total
    }

    /// (allocations, cumulative bytes allocated, frees).
    pub fn churn(&self) -> (u64, u64, u64) {
        (self.alloc_count, self.alloc_bytes, self.free_count)
    }

    /// Size of the largest contiguous free block — the honest
    /// "can a big allocation succeed" number, as opposed to
    /// total-minus-used which counts fragmented holes.
    pub fn largest_free(&self) -> usize {
        let mut best = 0;
        for fl in 0..FL_COUNT {
            for sl in 0..SL_COUNT {
                let mut cur = self.heads[fl][sl];
                while cur != 0 {
                    let size = unsafe { *(cur as *const usize) } & !15;
                    if size > best {
                        best = size;
                    }
                    cur = unsafe { *((cur + 8) as *const usize) };
                }
            }
        }
        best
    }

    /// Class indices for inserting a free block of `size`
    /// (≥ MIN_BLOCK, multiple of 16).
    fn mapping_insert(size: usize) -> (usize, usize) {
        // floor(log2(size)); size ≥ 32 so e ≥ 5.
        let e = 63 - (size as u64).leading_zeros() as usize;
        let fl = e - 5;
        let sl = (size >> (e - SL_LOG2)) & (SL_COUNT - 1);
        (fl, sl)
    }

    /// Class indices to start searching from for a block of at
    /// least `need` bytes: `need` rounded up to the class step,
    /// so every block in the class found is guaranteed to fit.
    fn mapping_search(need: usize) -> (usize, usize) {
        if need <= MIN_BLOCK {
            return (0, 0);
        }
        let e = 63 - (need as u64).leading_zeros() as usize;
        let step = 1usize << (e - SL_LOG2);
        let rounded = (need + step - 1) & !(step - 1);
        Self::mapping_insert(rounded)
    }

    /// Push a free block onto its class list. Caller guarantees
    /// the block is not currently in any list.
    unsafe fn insert_free(&mut self, base: usize, size: usize) {
        debug_assert!(size >= MIN_BLOCK && size % 16 == 0);
        *(base as *mut usize) = size;
        *((base + size - 8) as *mut usize) = size;
        let (fl, sl) = Self::mapping_insert(size);
        let head = self.heads[fl][sl];
        *((base + 8) as *mut usize) = head;
        *((base + 16) as *mut usize) = 0;
        if head != 0 {
            *((head + 16) as *mut usize) = base;
        }
        self.heads[fl][sl] = base;
        self.sl_bitmap[fl] |= 1 << sl;
        self.fl_bitmap |= 1 << fl;
    }

    /// Unlink a free block from its class list.
    unsafe fn remove_free(&mut self, base: usize, size: usize) {
        let next = *((base + 8) as *const usize);
        let prev = *((base + 16) as *const usize);
        if prev != 0 {
            *((prev + 8) as *mut usize) = next;
        } else {
            let (fl, sl) = Self::mapping_insert(size);
            debug_assert_eq!(self.heads[fl][sl], base);
            self.heads[fl][sl] = next;
            if next == 0 {
                self.sl_bitmap[fl] &= !(1 << sl);
                if self.sl_bitmap[fl] == 0 {
                    self.fl_bitmap &= !(1 << fl);
                }
            }
        }
        if next != 0 {
            *((next + 16) as *mut usize) = prev;
        }
    }

    /// Find (but do not unlink) a free block of at least `need`
    /// bytes via the bitmaps. Returns (base, size).
    fn find_block(&self, need: usize) -> Option<(usize, usize)> {
        let (mut fl, sl) = Self::mapping_search(need);
        if fl >= FL_COUNT {
            return None;
        }
        // Same first-level class, second level ≥ sl.
        let mut sl_bits = self.sl_bitmap[fl] & (!0u32 << sl);
        if sl_bits == 0 {
            // Next non-empty first-level class above fl.
            let fl_bits = self.fl_bitmap & (!0u32 << (fl + 1));
            if fl_bits == 0 {
                return None;
            }
            fl = fl_bits.trailing_zeros() as usize;
            sl_bits = self.sl_bitmap[fl];
        }
        let sl = sl_bits.trailing_zeros() as usize;
        let base = self.heads[fl][sl];
        if base == 0 {
            return None;
        }
        let size = unsafe { *(base as *const usize) } & !15;
        debug_assert!(size >= need);
        Some((base, size))
    }

    /// Best-fit scan of every free list. Only runs when the
    /// bitmap search found nothing, so that a fitting block in
    /// a lower class than the rounded-up search class is not
    /// missed before failing the allocation.
    fn find_block_fallback(&self, need: usize) -> Option<(usize, usize)> {
        let mut best: Option<(usize, usize)> = None;
        for fl in 0..FL_COUNT {
            for sl in 0..SL_COUNT {
                let mut cur = self.heads[fl][sl];
                while cur != 0 {
                    let size = unsafe { *(cur as *const usize) } & !15;
                    if size >= need && best.map_or(true, |(_, bs)| size < bs) {
                        best = Some((cur, size));
                        if size == need {
                            return best;
                        }
                    }
                    cur = unsafe { *((cur + 8) as *const usize) };
                }
            }
        }
        best
    }

    /// Allocate `size` bytes with `align` alignment (the user
    /// pointer is always at least 16-aligned). Returns null on
    /// failure; the heap is left unchanged in that case.
    ///
    /// # Safety
    /// The heap must have been initialised over writable memory.
    pub unsafe fn alloc(&mut self, size: usize, align: usize) -> *mut u8 {
        let align = align.max(16);
        if !align.is_power_of_two() {
            return core::ptr::null_mut();
        }
        // Header (16) + footer (8) + alignment slack. The user
        // pointer sits at align_up(base + 16, align), at most
        // base + align, so size + align + 8 covers user data
        // plus footer; for align ≤ 16 that is size + 24.
        let overhead = 24 + align.saturating_sub(16);
        let Some(need_raw) = size.checked_add(overhead) else {
            return core::ptr::null_mut();
        };
        let need = ((need_raw + 15) & !15).max(MIN_BLOCK);
        if need > self.total {
            return core::ptr::null_mut();
        }
        let Some((base, block_size)) = self
            .find_block(need)
            .or_else(|| self.find_block_fallback(need))
        else {
            return core::ptr::null_mut();
        };
        self.remove_free(base, block_size);
        let alloc_size = if block_size - need >= MIN_BLOCK {
            // Split: remainder stays free.
            self.insert_free(base + need, block_size - need);
            need
        } else {
            block_size
        };
        *(base as *mut usize) = alloc_size | ALLOCATED;
        *((base + alloc_size - 8) as *mut usize) = alloc_size | ALLOCATED;
        self.used += alloc_size;
        self.alloc_count += 1;
        self.alloc_bytes += alloc_size as u64;
        let user = (base + 16 + align - 1) & !(align - 1);
        *((user - 8) as *mut usize) = base;
        user as *mut u8
    }

    /// Free a pointer returned by `alloc`. Null is a no-op; a
    /// double free is detected via the allocated bit and ignored
    /// (see module docs). Adjacent free blocks are coalesced.
    ///
    /// # Safety
    /// `ptr` must be null or a live pointer from this heap.
    pub unsafe fn dealloc(&mut self, ptr: *mut u8) {
        if ptr.is_null() || self.total == 0 {
            return;
        }
        let user = ptr as usize;
        if user < self.start + 16 || user >= self.end {
            return;
        }
        let base = *((user - 8) as *const usize);
        if base < self.start || base >= self.end || base % 16 != 0 {
            return;
        }
        let header = *(base as *const usize);
        if header & ALLOCATED == 0 {
            return; // double free: already on a free list
        }
        let mut size = header & !15;
        if size < MIN_BLOCK || base + size > self.end {
            return;
        }
        self.used -= size;
        self.free_count += 1;
        let mut base = base;
        // Coalesce with the next physical block.
        if base + size < self.end {
            let next_header = *((base + size) as *const usize);
            if next_header & ALLOCATED == 0 {
                let next_size = next_header & !15;
                if next_size >= MIN_BLOCK && base + size + next_size <= self.end {
                    self.remove_free(base + size, next_size);
                    size += next_size;
                }
            }
        }
        // Coalesce with the previous physical block, found via
        // its boundary-tag footer.
        if base > self.start {
            let prev_footer = *((base - 8) as *const usize);
            if prev_footer & ALLOCATED == 0 {
                let prev_size = prev_footer & !15;
                if prev_size >= MIN_BLOCK && prev_size <= base - self.start {
                    let prev_base = base - prev_size;
                    self.remove_free(prev_base, prev_size);
                    base = prev_base;
                    size += prev_size;
                }
            }
        }
        self.insert_free(base, size);
    }

    /// Live blocks by size class (power-of-two upper bound):
    /// (count, bytes) per class index 0..26 for bounds
    /// 32 B..1 GiB. OOM retained-growth hunting: the delta
    /// between two snapshots says what shape of allocation
    /// is being retained.
    pub fn live_histogram(&self) -> [(u64, u64); 26] {
        let mut out = [(0u64, 0u64); 26];
        if self.total == 0 {
            return out;
        }
        let mut addr = self.start;
        while addr < self.end {
            let header = unsafe { *(addr as *const usize) };
            let size = header & !15;
            if size < MIN_BLOCK || addr + size > self.end {
                break;
            }
            if header & ALLOCATED != 0 {
                let e = 63 - (size as u64).leading_zeros() as usize;
                let idx = if size.is_power_of_two() {
                    e.saturating_sub(5)
                } else {
                    e - 4
                };
                let idx = idx.min(25);
                out[idx].0 += 1;
                out[idx].1 += size as u64;
            }
            addr += size;
        }
        out
    }

    /// Structural self-check for the host tests: blocks tile the
    /// window exactly, header equals footer everywhere, `used`
    /// matches the allocated blocks, every free block is in the
    /// correct list exactly once, and the bitmaps match the
    /// lists. O(blocks).
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.total == 0 {
            return if self.used == 0 { Ok(()) } else { Err("used in empty heap") };
        }
        let mut addr = self.start;
        let mut used_sum = 0usize;
        let mut free_count = 0usize;
        while addr < self.end {
            let header = unsafe { *(addr as *const usize) };
            let size = header & !15;
            if size < MIN_BLOCK || size % 16 != 0 {
                return Err("bad block size in tiling walk");
            }
            if addr + size > self.end {
                return Err("block overruns heap end");
            }
            let footer = unsafe { *((addr + size - 8) as *const usize) };
            if footer != header {
                return Err("header/footer mismatch");
            }
            if header & ALLOCATED != 0 {
                used_sum += size;
            } else {
                free_count += 1;
                // No two adjacent free blocks: coalescing must
                // have merged them.
                if addr + size < self.end {
                    let next = unsafe { *((addr + size) as *const usize) };
                    if next & ALLOCATED == 0 {
                        return Err("adjacent free blocks not coalesced");
                    }
                }
            }
            addr += size;
        }
        if addr != self.end {
            return Err("tiling does not end at heap end");
        }
        if used_sum != self.used {
            return Err("used does not match allocated blocks");
        }
        let mut list_count = 0usize;
        for fl in 0..FL_COUNT {
            let mut any = false;
            for sl in 0..SL_COUNT {
                let mut cur = self.heads[fl][sl];
                let mut prev = 0usize;
                while cur != 0 {
                    any = true;
                    list_count += 1;
                    if cur < self.start || cur >= self.end || cur % 16 != 0 {
                        return Err("free-list node outside heap");
                    }
                    let header = unsafe { *(cur as *const usize) };
                    if header & ALLOCATED != 0 {
                        return Err("allocated block on free list");
                    }
                    if Self::mapping_insert(header & !15) != (fl, sl) {
                        return Err("free block in wrong class list");
                    }
                    if unsafe { *((cur + 16) as *const usize) } != prev {
                        return Err("free-list prev pointer broken");
                    }
                    prev = cur;
                    cur = unsafe { *((cur + 8) as *const usize) };
                    if list_count > free_count {
                        return Err("free list longer than tiling free count (cycle?)");
                    }
                }
                let bit = self.sl_bitmap[fl] >> sl & 1 != 0;
                if bit != (self.heads[fl][sl] != 0) {
                    return Err("sl_bitmap does not match lists");
                }
            }
            let bit = self.fl_bitmap >> fl & 1 != 0;
            if bit != any {
                return Err("fl_bitmap does not match lists");
            }
        }
        if list_count != free_count {
            return Err("free-list count does not match tiling");
        }
        Ok(())
    }
}
