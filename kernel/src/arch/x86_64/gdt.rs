//! A CPU's Global Descriptor Table and Task State Segment
//! (optimal_cpu::tables has their layout). Faults that can strike when the
//! current stack is broken (double fault, NMI, machine check) each get their
//! own known-good stack from the TSS's Interrupt Stack Table (IST).

use core::arch::asm;
use core::cell::UnsafeCell;

use optimal_cpu::tables::{self, IST_STACKS, KERNEL_CODE, KERNEL_DATA, Pointer, TSS, TaskState};

/// One CPU's.
pub struct Tables {
    gdt: UnsafeCell<[u64; 7]>,
    tss: UnsafeCell<TaskState>,
}

// SAFETY: written only by `load`, once, before the CPU they are for uses them.
unsafe impl Sync for Tables {}

impl Tables {
    pub const fn new() -> Tables {
        Tables {
            gdt: UnsafeCell::new([0; 7]),
            tss: UnsafeCell::new(TaskState::new([0; IST_STACKS])),
        }
    }

    /// Fill them in and load them on this CPU. `ist` is one past the top of
    /// each IST stack.
    ///
    /// # Safety
    /// Once, on the CPU they are for, early, with interrupts disabled. The
    /// stacks are that CPU's alone, and stay.
    pub unsafe fn load(&'static self, ist: [u64; IST_STACKS]) {
        // SAFETY: the caller's: nothing refers to it yet.
        unsafe { self.tss.get().write(TaskState::new(ist)) };
        // SAFETY: as above.
        unsafe { self.gdt.get().write(tables::gdt(self.tss.get() as u64)) };
        let pointer = Pointer::new(self.gdt.get() as u64, size_of::<[u64; 7]>());
        // SAFETY: `pointer` describes the table just filled in, which stays.
        unsafe { asm!("lgdt [{}]", in(reg) &pointer, options(readonly, nostack, preserves_flags)) };

        // Reload CS with a far return, then the data segments.
        // SAFETY: the selectors are those of the table just loaded; the far
        // return goes to the next line.
        unsafe {
            asm!(
                "push {cs}",
                "lea {tmp}, [rip + 2f]",
                "push {tmp}",
                "retfq",
                "2:",
                "mov ds, {ds:x}",
                "mov es, {ds:x}",
                "mov ss, {ds:x}",
                "xor {tmp:e}, {tmp:e}",
                "mov fs, {tmp:x}",
                "mov gs, {tmp:x}",
                cs = in(reg) u64::from(KERNEL_CODE),
                ds = in(reg) u64::from(KERNEL_DATA),
                tmp = out(reg) _,
                options(preserves_flags),
            )
        };

        // SAFETY: that table's TSS, which stays.
        unsafe { asm!("ltr {:x}", in(reg) TSS, options(nostack, preserves_flags)) };
    }
}
