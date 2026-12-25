//! What the Optimal kernel decides about the machine's CPUs.
//!
//! Everything here is safe and has no hardware access: the layouts of the
//! tables a CPU needs ([`tables`]), which CPUs to start, with what, and how
//! far each has got ([`start`]), whether the memory types agree ([`mtrr`]),
//! whether the time-stamp counters are in step ([`step`]), and the hand-shake
//! of a TLB shootdown ([`shootdown`]). The kernel supplies the registers and
//! the interrupts, so every decision is tested on the host. Sources: the
//! Intel SDM Vol. 3A and the AMD64 APM Vol. 2; each module names its sections.
//!
//! With `--cfg loom` the atomics are loom's, for the models in tests/loom.rs.

#![cfg_attr(not(any(test, loom)), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod mtrr;
pub mod shootdown;
pub mod start;
pub mod step;
pub mod tables;

#[cfg(not(loom))]
use core::sync::atomic;
#[cfg(loom)]
use loom::sync::atomic;

/// loom's atomics can't be made in a constant.
macro_rules! const_unless_loom {
    ($(#[$doc:meta])* pub const fn $($rest:tt)*) => {
        #[cfg(not(loom))]
        $(#[$doc])* pub const fn $($rest)*
        #[cfg(loom)]
        $(#[$doc])* pub fn $($rest)*
    };
}
use const_unless_loom;

/// Property-test case count: `PROPTEST_CASES` if set (CI runs far more),
/// otherwise the given default.
#[cfg(test)]
pub(crate) fn test_cases(default: u32) -> u32 {
    std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

#[cfg(test)]
mod suite;
