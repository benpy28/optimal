//! Memory shared with a unit. Units need not see the CPU's caches when
//! they read their tables (Intel's say so in ECAP.C), so every write is
//! flushed to memory at once; tables are written rarely, and by boot only.

use optimal_iommu::mem::Memory;
use optimal_mm::PAGE_SIZE;

use crate::mm::frames::{self, phys_to_virt};

/// Pages from the frame allocator, kept for good.
pub struct Pages;

/// Flush the cache line `virt` is in to memory, before anything after.
pub fn flush(virt: u64) {
    // SAFETY: writes one cache line back; it changes no memory. Every
    // x86-64 CPU has clflush, and `mfence` orders it before later writes.
    unsafe {
        core::arch::x86_64::_mm_clflush(virt as *const u8);
        core::arch::x86_64::_mm_mfence();
    }
}

/// A zeroed page, in memory and not only in the cache.
pub fn page() -> Option<u64> {
    let phys = frames::alloc(0)?;
    let virt = phys_to_virt(phys);
    // SAFETY: a frame just allocated, in the direct map, and nobody else's.
    unsafe { (virt as *mut u8).write_bytes(0, PAGE_SIZE as usize) };
    for line in (0..PAGE_SIZE).step_by(64) {
        flush(virt + line);
    }
    Some(phys)
}

impl Memory for Pages {
    fn page(&mut self) -> Option<u64> {
        page()
    }
    fn read(&self, phys: u64) -> u64 {
        // SAFETY: the trait's callers pass addresses inside pages from
        // `page` only, which are never freed.
        unsafe { (phys_to_virt(phys) as *const u64).read_volatile() }
    }
    fn write(&mut self, phys: u64, value: u64) {
        let virt = phys_to_virt(phys);
        // SAFETY: as in `read`.
        unsafe { (virt as *mut u64).write_volatile(value) };
        flush(virt);
    }
}
