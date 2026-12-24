//! IOMMU logic for the Optimal kernel, for Intel VT-d and AMD-Vi: which
//! remapping unit covers which device ([`cover`]), and what a unit's
//! registers say it can do and what firmware left on ([`vtd`], [`amdvi`]).
//!
//! No hardware access: the kernel reads the ACPI tables, enumerates PCI
//! and reads the registers, and hands the values in.
//!
//! Policy for broken firmware: a device no unit clearly covers is reported
//! as not covered, never guessed to be; whatever firmware names that is not
//! there is counted.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod amdvi;
pub mod cover;
pub mod vtd;

#[cfg(test)]
mod suite;
