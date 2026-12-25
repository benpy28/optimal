//! Crashes on other CPUs than the boot CPU, and on all at once.

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};

use crate::arch::cpu;
use crate::cpus;
use crate::sync::{IrqSpinLock, order};

/// Crash another CPU, or this one if there is no other, while this one waits
/// with a lock held and interrupts off.
pub fn elsewhere(crash: fn()) {
    static HELD: IrqSpinLock<()> = IrqSpinLock::new(order::TEST, ());
    let Some(other) = cpus::others().next() else {
        return crash();
    };
    cpus::run_on(other, crash);
    let held = HELD.lock();
    let from = cpu::rdtsc();
    while cpu::rdtsc().wrapping_sub(from) < 20_000_000_000 {
        core::hint::spin_loop();
    }
    drop(held);
}

/// Every CPU at the same moment.
pub fn everywhere() {
    static HERE: AtomicU32 = AtomicU32::new(0);
    fn crash() {
        HERE.fetch_add(1, SeqCst);
        while HERE.load(SeqCst) < cpus::online() as u32 {
            core::hint::spin_loop();
        }
        panic!("deliberate panic on every CPU");
    }
    for c in cpus::others() {
        cpus::run_on(c, crash);
    }
    crash();
}
