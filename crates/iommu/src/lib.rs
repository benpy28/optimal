//! IOMMU logic for the Optimal kernel, for Intel VT-d and AMD-Vi: which
//! remapping unit covers which device ([`cover`]), what a unit's registers
//! say it can do and what firmware left on ([`vtd`], [`amdvi`]), and the
//! tables, commands and fault records it shares with software in memory
//! ([`vtd::table`], [`vtd::remap`], [`vtd::queue`], [`vtd::fault`],
//! [`amdvi::table`], [`amdvi::remap`], [`amdvi::queue`], [`amdvi::event`],
//! [`ring`]).
//!
//! No hardware access: the kernel reads the ACPI tables, enumerates PCI
//! and reads the registers, and hands the values in.
//!
//! Policy for broken firmware: a device no unit clearly covers is reported
//! as not covered, never guessed to be; whatever firmware names that is not
//! there is counted. An address a table or register field can't hold is
//! refused, never cut to fit.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod amdvi;
pub mod cover;
pub mod domain;
pub mod interrupt;
pub mod mem;
pub mod ring;
pub mod space;
pub mod storm;
pub mod vtd;

/// `phys` as the 4 KiB aligned address field (bits 51:12) every root
/// pointer, table pointer and base register of both vendors has. `None` if
/// it is not aligned or does not fit.
fn page_field(phys: u64) -> Option<u64> {
    (phys & !0x000F_FFFF_FFFF_F000 == 0).then_some(phys)
}

#[cfg(kani)]
mod proofs;
#[cfg(test)]
mod suite;
