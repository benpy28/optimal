//! The kernel's locks and one-time initialisation (optimal_sync), with this
//! CPU's interrupts.

use crate::arch::cpu;

pub use optimal_sync::Once;

pub struct Cpu;

impl optimal_sync::Interrupts for Cpu {
    #[inline(always)]
    fn disable() -> bool {
        cpu::interrupts_disable()
    }
    #[inline(always)]
    fn enable() {
        cpu::interrupts_enable()
    }
    #[inline(always)]
    fn wait() {
        core::hint::spin_loop()
    }
}

pub type IrqSpinLock<T> = optimal_sync::IrqSpinLock<T, Cpu>;
