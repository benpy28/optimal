//! Everything specific to x86_64. Other architectures get a sibling module.

pub mod apic;
pub mod cpu;
pub mod gdt;
pub mod idt;
mod mmio;
pub mod percpu;
pub mod port;
pub mod start_up;

use optimal_cpu::tables::IST_STACKS;

use crate::mm::paging;
pub use mmio::{Mmio, read_bytes};

const IST_STACK_SIZE: usize = 16 * 1024;

#[repr(C, align(16))]
struct Stack([u8; IST_STACK_SIZE]);

/// The boot CPU's, for before there is an allocator. The other CPUs' come
/// with guard pages (crate::mm::paging::Stacks).
static mut BOOT_IST: [Stack; IST_STACKS] = [const { Stack([0; IST_STACK_SIZE]) }; IST_STACKS];

/// One past the top of each.
pub fn boot_ist() -> [u64; IST_STACKS] {
    let bottom = &raw const BOOT_IST as u64;
    core::array::from_fn(|n| bottom + ((n + 1) * IST_STACK_SIZE) as u64)
}

/// Bring the boot CPU from "Limine handed us control" to "safe to run kernel
/// code": descriptor tables, exception handling and hardware protections.
///
/// # Safety
/// Once, first thing on the boot CPU, with interrupts disabled.
pub unsafe fn init_boot_cpu() -> cpu::Hardening {
    let this = percpu::boot();
    // SAFETY: the caller's; nothing else uses those stacks.
    unsafe { this.tables.load(boot_ist()) };
    // SAFETY: the caller's, and its GDT is loaded.
    unsafe { this.install() };
    // SAFETY: as above.
    unsafe { idt::init() };
    cpu::enable_hardening()
}

/// The same for any other CPU, which has just come from the start-up page:
/// it also moves to the kernel's page tables, and off the start-up ones.
///
/// # Safety
/// Once, first thing on the CPU `this` is for, on its stack, with interrupts
/// disabled.
pub unsafe fn init_other_cpu(this: &'static percpu::PerCpu, ist: [u64; IST_STACKS]) {
    paging::set_cache_types();
    // SAFETY: the kernel's half is the same in both, and nothing else is in
    // use.
    unsafe { cpu::load_page_tables(paging::layout().root) };
    // SAFETY: the caller's; `ist` is that CPU's own.
    unsafe { this.tables.load(ist) };
    // SAFETY: the caller's, and its GDT is loaded.
    unsafe { this.install() };
    // SAFETY: the boot CPU built it long ago, and the GDT is loaded.
    unsafe { idt::load() };
    cpu::enable_hardening();
}
