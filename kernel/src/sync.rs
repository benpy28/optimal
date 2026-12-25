//! The kernel's locks and one-time initialisation (optimal_sync), with this
//! CPU's interrupts.

use optimal_sync::Level;

use crate::arch::{cpu, percpu};
use crate::crash;

pub use optimal_sync::Once;

/// Every lock's level: a CPU that holds one takes only those below it here
/// (optimal_sync::order).
pub mod order {
    use super::Level;

    macro_rules! levels {
        ($($name:ident)*) => {
            levels!(@ 0, $($name)*);
            const NAMES: &[&str] = &[$(stringify!($name)),*];
        };
        (@ $n:expr, $name:ident $($rest:ident)*) => {
            #[allow(dead_code, reason = "some are only for tests")]
            pub const $name: Level = Level::new($n);
            levels!(@ $n + 1, $($rest)*);
        };
        (@ $n:expr,) => {};
    }
    levels! {
        TEST
        TEST_INNER
        CPU_WORK
        TIMER
        REFINE
        WATCHDOG
        REFINE_STATUS
        WATCHDOG_STATUS
        LEVEL_CLAIM
        CLOCK
        DMA_CLAIMED
        DMA_PORTS
        IOMMU_DOMAINS
        IOMMU_UNIT
        DMA_REGION
        ACPI_WINDOW
        IOAPIC
        PIT
        PCI_LEGACY
        MMIO_SPACE
        HEAP
        RANDOM
        KERNEL_SPACE
        FRAMES
        SHOOTDOWN
        CLOCK_BITS
        CONSOLE
    }

    pub fn name(level: Level) -> &'static str {
        NAMES.get(level.number()).unwrap_or(&"?")
    }
}

/// Test builds check the order of every lock taken. In others the checks
/// aren't there.
const CHECKED: bool = cfg!(any(feature = "ktest", debug_assertions));

pub struct Cpu;

#[expect(clippy::panic, reason = "a check that stops the kernel")]
impl optimal_sync::Interrupts for Cpu {
    #[inline(always)]
    fn disable() -> bool {
        cpu::interrupts_disable()
    }
    #[inline(always)]
    fn enable() {
        if CHECKED {
            assert!(
                percpu::this().locks.none() || crash::begun(),
                "interrupts on with a lock held"
            );
        }
        cpu::interrupts_enable()
    }
    #[inline(always)]
    fn wait() {
        core::hint::spin_loop();
        // Whoever holds what this CPU waits for may be waiting for this CPU.
        crate::cpus::shootdown::answer();
    }
    #[inline(always)]
    fn taking(level: Level) {
        if CHECKED
            && let Err(e) = percpu::this().locks.taking(level)
            && !crash::begun()
        {
            panic!(
                "lock order: {} wanted with {} held (crate::sync::order)",
                order::name(e.wanted),
                order::name(e.held)
            );
        }
    }
    #[inline(always)]
    fn released(level: Level) {
        if CHECKED {
            percpu::this().locks.released(level);
        }
    }
}

pub type IrqSpinLock<T> = optimal_sync::IrqSpinLock<T, Cpu>;
