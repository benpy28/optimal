//! Capability lists: the classic list in the first 256 bytes (PCI 3.0
//! section 6.7) and the extended list from offset 100h (PCI Express 6.0
//! section 7.6).
//!
//! Both are linked lists firmware and devices fill in, so a broken device
//! can point back into its own list, into the header, or stop answering
//! half way. A walk marks every offset it visits and stops at the first of
//! those with a named reason, keeping the capabilities it found before it;
//! a walk can never visit more entries than the space has dwords.

use alloc::vec::Vec;

/// The PCI Express capability's ID.
pub const PCI_EXPRESS: u8 = 0x10;
/// Where the extended list starts.
pub const EXTENDED_START: u16 = 0x100;

/// Classic capabilities start past the 64-byte header.
const FIRST_CLASSIC: u16 = 0x40;

/// One entry of the classic list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cap {
    pub id: u8,
    pub offset: u16,
}

/// One entry of the extended list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtCap {
    pub id: u16,
    pub version: u8,
    pub offset: u16,
}

/// Why a walk stopped early. `from` is the offset holding the bad pointer
/// (for the first classic entry, the capabilities pointer register).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WalkError {
    /// A pointer back to an entry already visited.
    Loop { from: u16, to: u16 },
    /// A pointer into the header: below 40h in the classic list, below 100h
    /// in the extended one.
    IntoHeader { from: u16, to: u16 },
    /// An entry's header read back as all ones: the function stopped
    /// answering (removed, or powered down) part way through.
    AllOnes { at: u16 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Walk<C> {
    pub caps: Vec<C>,
    pub error: Option<WalkError>,
}

/// One bit per dword of a 4 KiB configuration space.
struct Seen([u64; 16]);

impl Seen {
    /// Mark `offset`'s dword; false if it was already marked. Every offset
    /// a walk reaches is below 1000h (a masked 8-bit or 12-bit pointer).
    fn mark(&mut self, offset: u16) -> bool {
        let slot = usize::from(offset >> 2);
        let bit = 1u64 << (slot % 64);
        let fresh = self.0[slot / 64] & bit == 0;
        self.0[slot / 64] |= bit;
        fresh
    }
}

/// Walk the classic list. `read` reads the dword at a byte offset of this
/// function's configuration space; `pointer_at` is from
/// [`crate::header::caps_pointer_at`]. Pointers have their two low bits
/// masked off, as the specification tells software to.
pub fn walk(mut read: impl FnMut(u16) -> u32, pointer_at: u16) -> Walk<Cap> {
    let mut caps = Vec::new();
    let mut seen = Seen([0; 16]);
    let mut from = pointer_at;
    let mut at = (read(pointer_at) & 0xFC) as u16;
    let error = loop {
        if at == 0 {
            break None;
        }
        if at < FIRST_CLASSIC {
            break Some(WalkError::IntoHeader { from, to: at });
        }
        if !seen.mark(at) {
            break Some(WalkError::Loop { from, to: at });
        }
        let d = read(at);
        if d == u32::MAX {
            break Some(WalkError::AllOnes { at });
        }
        caps.push(Cap {
            id: d as u8,
            offset: at,
        });
        from = at;
        at = ((d >> 8) & 0xFC) as u16;
    };
    Walk { caps, error }
}

/// Walk the extended list (ECAM only: the legacy ports cannot reach it).
/// A first header of 0 means no extended capabilities, and all ones means
/// a function with no extended space (conventional PCI); both give an
/// empty list with no error.
pub fn walk_extended(mut read: impl FnMut(u16) -> u32) -> Walk<ExtCap> {
    let mut caps = Vec::new();
    let mut seen = Seen([0; 16]);
    let mut at = EXTENDED_START;
    let mut d = read(at);
    if d == 0 || d == u32::MAX {
        return Walk { caps, error: None };
    }
    seen.mark(at);
    let error = loop {
        caps.push(ExtCap {
            id: d as u16,
            version: ((d >> 16) & 0xF) as u8,
            offset: at,
        });
        let next = ((d >> 20) & 0xFFC) as u16;
        if next == 0 {
            break None;
        }
        if next < EXTENDED_START {
            break Some(WalkError::IntoHeader { from: at, to: next });
        }
        if !seen.mark(next) {
            break Some(WalkError::Loop { from: at, to: next });
        }
        d = read(next);
        if d == u32::MAX {
            break Some(WalkError::AllOnes { at: next });
        }
        at = next;
    };
    Walk { caps, error }
}

/// What the PCI Express capability says about a function's place in the
/// topology.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Express {
    /// Where the capability is.
    pub offset: u16,
    /// Device/port type (PCI Express Capabilities register bits 7:4).
    pub port_type: u8,
    /// Device Control 2 bit 5: a downstream port forwards configuration
    /// requests for device numbers other than 0 (ARI).
    pub ari_forwarding: bool,
}

/// Device/port types (PCI Express 6.0 section 7.5.3.2).
pub mod port_type {
    pub const ENDPOINT: u8 = 0x0;
    pub const ROOT_PORT: u8 = 0x4;
    pub const UPSTREAM: u8 = 0x5;
    pub const DOWNSTREAM: u8 = 0x6;
    pub const PCIE_TO_PCI: u8 = 0x7;
}

impl Express {
    /// Read the capability at `offset`. Device Control 2 exists only from
    /// capability version 2 on, and only when the whole register is inside
    /// the first 256 bytes (where every classic capability must be), so it
    /// is read only then; otherwise ARI forwarding counts as off.
    pub fn read(mut read: impl FnMut(u16) -> u32, offset: u16) -> Express {
        let d = read(offset);
        let version = (d >> 16) & 0xF;
        let ari_forwarding = version >= 2
            && offset
                .checked_add(0x28)
                .filter(|&at| at < 0x100)
                .is_some_and(|at| read(at) & (1 << 5) != 0);
        Express {
            offset,
            port_type: ((d >> 20) & 0xF) as u8,
            ari_forwarding,
        }
    }

    /// Only device 0 can be on the link below this port: a root port or
    /// switch downstream port without ARI forwarding turns configuration
    /// requests for other device numbers into Unsupported Requests (PCI
    /// Express 6.0 section 7.3.1). Scanning only device 0 there also keeps
    /// a device that ignores its device number from being found 32 times.
    pub fn one_device_below(self) -> bool {
        matches!(self.port_type, port_type::ROOT_PORT | port_type::DOWNSTREAM)
            && !self.ari_forwarding
    }
}
