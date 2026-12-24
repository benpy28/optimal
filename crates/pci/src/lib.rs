//! PCI configuration-space logic for the Optimal kernel.
//!
//! Everything here is pure: addresses, header layouts, capability walks and
//! the enumeration order, with no hardware access. The kernel supplies a
//! [`scan::Space`] that reads configuration dwords (through ECAM or the
//! legacy 0xCF8/0xCFC ports) and this crate decides what to read and what it
//! means, so every decision is tested on the host against model topologies.
//! Sources: PCI Local Bus Specification 3.0 (chapter 6, configuration
//! space; section 3.2.2.3.2, configuration mechanism #1), PCI-to-PCI Bridge
//! Architecture Specification 1.2 (chapter 3), PCI Express Base
//! Specification 6.0 (sections 7.2.2, ECAM; 7.5.3, the PCI Express
//! capability; 7.6, extended capabilities; 7.7.11, access control) and PCI Firmware Specification
//! 3.3 (section 4.1.2, the MCFG).
//!
//! Policy, as in optimal-acpi: never guess. A capability list that loops,
//! points into the header or reads back as all ones is cut where it goes
//! wrong and reported with a named reason; bus numbers that contradict the
//! topology are reported, and everything else is still enumerated.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod acs;
pub mod addr;
pub mod bars;
pub mod caps;
pub mod header;
pub mod quiesce;
pub mod scan;
pub mod slot;

#[cfg(test)]
mod suite;
