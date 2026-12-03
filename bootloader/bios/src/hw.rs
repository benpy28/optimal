//! Direct CPU and chipset access: the shared set (handoff/src/hw.rs), plus
//! the BIOS stage's reset.

use core::arch::asm;
pub use optimal_boot_handoff::hw::*;

/// Resets the machine through the keyboard controller, then by a triple
/// fault if that did nothing.
pub fn reboot() -> ! {
    for _ in 0..100_000 {
        if inb(0x64) & 2 == 0 {
            break;
        }
    }
    outb(0x64, 0xfe);
    // SAFETY: loading an empty IDT and faulting resets the CPU.
    unsafe {
        let zero = [0u8; 10];
        asm!("lidt [{}]", "int3", in(reg) zero.as_ptr(), options(noreturn));
    }
}
