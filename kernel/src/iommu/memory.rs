//! Memory shared with a unit. Units need not see the CPU's caches when
//! they read their tables (Intel's say so in ECAP.C), so every write is
//! flushed to memory at once; tables are written rarely, and by boot only.

use optimal_iommu::mem::Memory;
use optimal_mm::PAGE_SIZE;

use crate::mm::frames::{self, phys_to_virt};

/// Pages from the frame allocator, kept for good.
pub struct Pages;

/// Flush the cache line `virt` is in to memory. It is there before the next
/// register write ([`super::Regs`] waits for it).
pub fn flush(virt: u64) {
    // SAFETY: writes one cache line back; it changes no memory. Every
    // x86-64 CPU has clflush.
    unsafe {
        core::arch::x86_64::_mm_clflush(virt as *const u8);
    }
}

/// A zeroed page, in memory and not only in the cache.
pub fn page() -> Option<u64> {
    zeroed(0)
}

/// 2^order contiguous pages, aligned to their size.
pub fn zeroed(order: usize) -> Option<u64> {
    let phys = frames::alloc(order)?;
    let bytes = PAGE_SIZE << order;
    let virt = phys_to_virt(phys);
    // SAFETY: frames just allocated, in the direct map, and nobody else's.
    unsafe { (virt as *mut u8).write_bytes(0, bytes as usize) };
    for line in (0..bytes).step_by(64) {
        flush(virt + line);
    }
    Some(phys)
}

impl Memory for Pages {
    fn page(&mut self) -> Option<u64> {
        page()
    }
    fn large_page(&mut self) -> Option<u64> {
        zeroed(9)
    }
    fn read(&self, phys: u64) -> u64 {
        // SAFETY: the trait's callers pass addresses inside pages from
        // `page` only, which are never freed.
        unsafe { (phys_to_virt(phys) as *const u64).read_volatile() }
    }
    fn store(&mut self, phys: u64, value: u64) {
        // SAFETY: as in `read`.
        unsafe { (phys_to_virt(phys) as *mut u64).write_volatile(value) };
    }
    fn flush(&mut self, phys: u64) {
        flush(phys_to_virt(phys));
    }
}
