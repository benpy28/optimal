//! IA32_TSC_ADJUST (MSR 3Bh; Intel SDM Vol. 3B section 18.17.3).
//!
//! The TSC reads as the CPU's internal count plus this register, and a
//! write to the TSC itself moves it too. Firmware sometimes leaves it
//! non-zero: to hide time spent before the hand-off, to line up the TSCs
//! of several sockets, or after a TSC write during resume.
//!
//! Policy for the boot CPU:
//! - 0: nothing to do.
//! - 1 to 2^31 - 1: kept, and reported. A small positive offset is a
//!   correction firmware may have made on purpose (sockets lined up), and
//!   undoing it on one CPU alone would break what it lined up. The other
//!   CPUs' counters are compared with the boot CPU's as they start
//!   (optimal_cpu::step).
//! - Negative, or 2^31 or more: set to 0, with a warning. Negative values
//!   from firmware have been reported to stop TSC-deadline interrupts
//!   (a Dell T7810 BIOS, 2016, found by Linux); values past 2^31 are
//!   refused as a precaution against the same class of fault, and no
//!   legitimate correction is that large (2^31 ticks is over 0.5 s at
//!   4 GHz). The write happens before the TSC is measured or used.

/// CPUID leaf 07h subleaf 0 EBX bit 1: IA32_TSC_ADJUST exists.
pub const fn supported(leaf7_ebx: u32) -> bool {
    leaf7_ebx & (1 << 1) != 0
}

/// The MSR's number.
pub const MSR: u32 = 0x3B;

/// The largest value kept.
pub const KEEP_MAX: i64 = (1 << 31) - 1;

/// What to do with the boot CPU's IA32_TSC_ADJUST.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootAdjust {
    /// It is 0.
    Zero,
    /// Kept as it is (1 to [`KEEP_MAX`]).
    Kept(i64),
    /// Out of range: write 0. The value found.
    Reset(i64),
}

/// The decision for the raw MSR value.
pub const fn boot_cpu(raw: u64) -> BootAdjust {
    match raw as i64 {
        0 => BootAdjust::Zero,
        v @ 1..=KEEP_MAX => BootAdjust::Kept(v),
        v => BootAdjust::Reset(v),
    }
}
