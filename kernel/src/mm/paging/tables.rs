//! The memory-access backend of the page tables (design/verification.md): the
//! only code that touches their memory, and the switch to the kernel's own.

use core::sync::atomic::{AtomicU64, Ordering};

use optimal_mm::PAGE_SIZE;
use optimal_mm::paging::TableMemory;

use crate::mm::frames;

/// The address of one entry of the table at `table`, through the direct map.
fn entry(table: u64, index: usize) -> u64 {
    assert!(index < 512);
    frames::phys_to_virt(table) + 8 * index as u64
}

/// Page-table memory, reached through whatever direct map is current.
pub struct KernelTables;

impl TableMemory for KernelTables {
    fn read(&self, table: u64, index: usize) -> u64 {
        // SAFETY: `table` is a page-table frame this kernel allocated, and
        // the direct map covers all RAM.
        unsafe { (entry(table, index) as *const u64).read_volatile() }
    }

    fn write(&mut self, table: u64, index: usize, value: u64) {
        // SAFETY: as in read; the frame belongs to the page tables.
        unsafe { (entry(table, index) as *mut u64).write_volatile(value) }
    }

    fn swap(&mut self, table: u64, index: usize, value: u64) -> u64 {
        // SAFETY: as in read; an entry is 8 bytes and aligned, and the CPU's
        // own updates of it are atomic too.
        let entry = unsafe { AtomicU64::from_ptr(entry(table, index) as *mut u64) };
        entry.swap(value, Ordering::AcqRel)
    }

    fn alloc_table(&mut self) -> Option<u64> {
        let f = frames::alloc(0)?;
        // SAFETY: a fresh frame we own, mapped by the direct map.
        unsafe {
            core::ptr::write_bytes(frames::phys_to_virt(f) as *mut u8, 0, PAGE_SIZE as usize)
        };
        Some(f)
    }
}

/// Go on in `next`, on the page tables at `root` and the stack that ends at
/// `top`.
///
/// # Safety
/// The tables map this code where it is, `next`, and an unused stack below
/// `top`.
pub unsafe fn switch(root: u64, top: u64, next: extern "C" fn() -> !) -> ! {
    // SAFETY: the old stack is abandoned in the same instruction sequence, so
    // nothing uses it once CR3 changes; the caller vouches for the rest.
    unsafe {
        core::arch::asm!(
            "mov cr3, {root}",
            "mov rsp, {top}",
            "xor ebp, ebp",
            "call {next}",
            "ud2",
            root = in(reg) root,
            top = in(reg) top,
            next = in(reg) next,
            options(noreturn),
        )
    }
}
