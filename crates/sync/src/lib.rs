//! The kernel's locks and one-time initialisation, for data shared with
//! interrupt handlers and, later, between CPUs.
//!
//! How interrupts are turned off is the kernel's business ([`Interrupts`]).
//!
//! With `--cfg loom` the atomics and cells are loom's, which follow every
//! access. The models in tests/loom.rs and in the crates that use this one
//! run on [`model::OneCpu`]. They check these sources, but built with other
//! atomic and cell types than the kernel's.

#![cfg_attr(not(any(test, loom)), no_std)]
#![deny(unsafe_op_in_unsafe_fn)]
#![cfg_attr(
    any(test, loom),
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        reason = "tests and models fail by panicking"
    )
)]

mod cell;
#[cfg(loom)]
pub mod model;
mod once;
pub mod order;
mod seq;
mod spin;

pub use once::Once;
pub use order::Level;
pub use seq::{Seq, Words, Writer};
pub use spin::{IrqSpinGuard, IrqSpinLock};

#[cfg(not(loom))]
use core::sync::atomic;
#[cfg(loom)]
use loom::sync::atomic;

/// This CPU's interrupts, and what it keeps of the locks it holds.
pub trait Interrupts {
    /// Turns them off. Were they on?
    fn disable() -> bool;
    /// Turns them on, after a [`Interrupts::disable`] that found them on.
    fn enable();
    /// Once per turn of a loop that waits for another CPU.
    fn wait();
    /// A lock of this level is about to be waited for, with interrupts off:
    /// the place to check the order ([`order`]).
    #[inline(always)]
    fn taking(_level: Level) {}
    /// It is open again; interrupts are still off.
    #[inline(always)]
    fn released(_level: Level) {}
}

/// loom's atomics and cells can't be made in a constant.
macro_rules! const_unless_loom {
    ($(#[$doc:meta])* pub const fn $($rest:tt)*) => {
        #[cfg(not(loom))]
        $(#[$doc])* pub const fn $($rest)*
        #[cfg(loom)]
        $(#[$doc])* pub fn $($rest)*
    };
}
use const_unless_loom;
