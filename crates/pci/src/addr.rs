//! Where a configuration register is: bus/device/function numbers, the ECAM
//! offset inside an MCFG entry's range, and the legacy port-0xCF8 address.

use optimal_acpi::mcfg::{BUS_BYTES, Ecam};

/// A function's place on its segment: bus, device (0 to 31) and function
/// (0 to 7). Only [`Bdf::new`] builds one, so the fields are always in range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Bdf {
    bus: u8,
    dev: u8,
    func: u8,
}

impl Bdf {
    pub const fn new(bus: u8, dev: u8, func: u8) -> Option<Bdf> {
        if dev < 32 && func < 8 {
            Some(Bdf { bus, dev, func })
        } else {
            None
        }
    }
    pub const fn bus(self) -> u8 {
        self.bus
    }
    pub const fn dev(self) -> u8 {
        self.dev
    }
    pub const fn func(self) -> u8 {
        self.func
    }
    /// The 16-bit routing ID (bus 15:8, device 7:3, function 2:0): the
    /// requester and source ID IOMMU tables are indexed by.
    pub const fn routing_id(self) -> u16 {
        (self.bus as u16) << 8 | (self.dev as u16) << 3 | self.func as u16
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddrError {
    /// Not a dword boundary: the kernel only makes aligned 32-bit accesses
    /// (ECAM must not be read across a dword, and port 0xCFC is one dword).
    Unaligned,
    /// Past the function's configuration space (4096 bytes through ECAM,
    /// 256 through the legacy ports).
    PastEnd,
    /// The bus is outside the MCFG entry's bus range.
    BusOutsideEntry,
}

/// Bytes of configuration space one function has through ECAM.
pub const ECAM_FUNCTION_BYTES: u16 = 4096;
/// Bytes of configuration space reachable through the legacy ports.
pub const LEGACY_FUNCTION_BYTES: u16 = 256;

fn check(offset: u16, limit: u16) -> Result<(), AddrError> {
    if offset >= limit {
        Err(AddrError::PastEnd)
    } else if !offset.is_multiple_of(4) {
        Err(AddrError::Unaligned)
    } else {
        Ok(())
    }
}

/// The byte offset of `offset` in `bdf`'s configuration space from the
/// start of `entry`'s range ([`Ecam::span`], which begins at the entry's
/// start bus, not at bus 0): bus `b` is at `(b - start_bus) << 20`, device
/// at bits 19:15, function at 14:12 (PCI Express 6.0, table 7-1).
pub fn ecam_offset(entry: &Ecam, bdf: Bdf, offset: u16) -> Result<u64, AddrError> {
    check(offset, ECAM_FUNCTION_BYTES)?;
    if bdf.bus < entry.start_bus || bdf.bus > entry.end_bus {
        return Err(AddrError::BusOutsideEntry);
    }
    Ok((u64::from(bdf.bus - entry.start_bus) * BUS_BYTES)
        | u64::from(bdf.dev) << 15
        | u64::from(bdf.func) << 12
        | u64::from(offset))
}

/// The value to write to port 0xCF8 before reading 0xCFC (configuration
/// mechanism #1): enable bit 31, bus 23:16, device 15:11, function 10:8,
/// register 7:2. Segment 0 only.
pub fn legacy_address(bdf: Bdf, offset: u16) -> Result<u32, AddrError> {
    check(offset, LEGACY_FUNCTION_BYTES)?;
    Ok(1 << 31
        | u32::from(bdf.bus) << 16
        | u32::from(bdf.dev) << 11
        | u32::from(bdf.func) << 8
        | u32::from(offset))
}
