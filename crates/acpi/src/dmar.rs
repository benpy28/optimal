//! The DMAR table (Intel VT-d specification 4.1, chapter 8): the header's
//! flags ([`Dmar`]), and the remapping structures after it ([`Units`]):
//! where each remapping unit's registers are, which devices it covers, and
//! the memory ranges firmware reserved for a device's DMA.

use alloc::vec::Vec;

use crate::{Error, HEADER_LEN, Sdt, u8_at, u16_at, u64_at};

/// The header, host address width, flags and 10 reserved bytes.
const STRUCTURES: usize = HEADER_LEN + 12;
const PAGE: u64 = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dmar {
    pub checksum_ok: bool,
    /// Physical address width the remapping hardware supports, in bits
    /// (the table holds this minus one).
    pub host_address_width: u8,
    /// INTR_REMAP: the platform supports interrupt remapping.
    pub interrupt_remapping: bool,
    /// X2APIC_OPT_OUT: firmware asks the OS not to switch the local APICs
    /// to x2APIC mode.
    pub x2apic_opt_out: bool,
    /// DMA_CTRL_PLATFORM_OPT_IN: firmware asks for DMA protection to stay
    /// on across the handover.
    pub dma_ctrl_platform_opt_in: bool,
}

impl Dmar {
    pub fn parse(bytes: &[u8]) -> Result<Dmar, Error> {
        // Header, width (1), flags (1), reserved (10).
        let sdt = Sdt::new(bytes, b"DMAR", STRUCTURES)?;
        let b = sdt.bytes;
        let width = u8_at(b, 36).ok_or(Error::TooShort)?;
        let flags = u8_at(b, 37).ok_or(Error::TooShort)?;
        Ok(Dmar {
            checksum_ok: sdt.checksum_ok,
            // 255 + 1 does not fit a u8, and no address is that wide.
            host_address_width: width.checked_add(1).ok_or(Error::BadField)?,
            interrupt_remapping: flags & 1 != 0,
            x2apic_opt_out: flags & 2 != 0,
            dma_ctrl_platform_opt_in: flags & 4 != 0,
        })
    }
}

/// What a device scope entry names (section 8.3.1, table 8-3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeKind {
    Endpoint,
    /// A bridge and everything below it.
    SubHierarchy,
    IoApic,
    /// An HPET that sends MSIs.
    Hpet,
    /// A device in the ACPI namespace, named by an ANDD structure.
    AcpiDevice,
}

/// One device scope entry: a device named by the bus its path starts on
/// and the (device, function) of each bridge down to it, so it stays right
/// however the buses below were numbered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub kind: ScopeKind,
    /// The I/O APIC's ID, the HPET's number or the ANDD device number.
    pub enumeration_id: u8,
    pub start_bus: u8,
    /// Never empty; every device is below 32 and every function below 8.
    pub path: Vec<(u8, u8)>,
}

/// A remapping unit (DRHD, section 8.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drhd {
    /// Covers every device on the segment no other unit's scope names.
    pub include_all: bool,
    pub segment: u16,
    /// The registers' physical address: non-zero and page aligned.
    pub base: u64,
    /// Bytes of registers: a power of two, 4 KiB at least.
    pub len: u64,
    pub scopes: Vec<Scope>,
}

/// Memory firmware reserved for its devices' DMA (RMRR, section 8.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rmrr {
    pub segment: u16,
    /// First byte (page aligned) and last byte (the end of a page).
    pub base: u64,
    pub limit: u64,
    pub scopes: Vec<Scope>,
}

/// The remapping structures, in table order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Units {
    pub drhds: Vec<Drhd>,
    pub rmrrs: Vec<Rmrr>,
    /// Structures of other kinds (ATSR, RHSA, ANDD, SATC, SIDP and newer):
    /// skipped, since none is needed to block DMA.
    pub other: usize,
    /// Units and reserved ranges left out because a field is invalid: too
    /// short, a zero or misaligned address, registers overlapping an
    /// earlier unit's, or a reserved range that isn't whole pages.
    pub bad: usize,
    /// Device scope entries left out: an unknown kind, or a malformed path.
    pub bad_scopes: usize,
    /// A structure's length is impossible, so the rest was not read.
    pub truncated: bool,
}

impl Units {
    pub fn parse(bytes: &[u8]) -> Result<Units, Error> {
        let sdt = Sdt::new(bytes, b"DMAR", STRUCTURES)?;
        let mut u = Units::default();
        let mut rest = &sdt.bytes[STRUCTURES..];
        while !rest.is_empty() {
            // Type (2), length (2, the whole structure's).
            let (Some(kind), Some(len)) = (u16_at(rest, 0), u16_at(rest, 2)) else {
                u.truncated = true;
                break;
            };
            let len = usize::from(len);
            if len < 4 || len > rest.len() {
                u.truncated = true;
                break;
            }
            let (s, next) = rest.split_at(len);
            rest = next;
            let ok = match kind {
                0 => u.drhd(s),
                1 => u.rmrr(s),
                _ => {
                    u.other += 1;
                    Some(())
                }
            };
            if ok.is_none() {
                u.bad += 1;
            }
        }
        Ok(u)
    }

    /// Flags (1), size (1), segment (2), base (8), then scopes at 16.
    fn drhd(&mut self, s: &[u8]) -> Option<()> {
        let flags = u8_at(s, 4)?;
        // Bits 3:0: 2^N pages of registers (0 before specification 4.0).
        let len = PAGE << (u8_at(s, 5)? & 15);
        let segment = u16_at(s, 6)?;
        let base = u64_at(s, 8)?;
        let end = base.checked_add(len)?;
        if base == 0
            || !base.is_multiple_of(PAGE)
            || self
                .drhds
                .iter()
                .any(|d| d.base < end && base < d.base + d.len)
        {
            return None;
        }
        let scopes = self.scopes(&s[16..]);
        self.drhds.push(Drhd {
            include_all: flags & 1 != 0,
            segment,
            base,
            len,
            scopes,
        });
        Some(())
    }

    /// Reserved (2), segment (2), base (8), limit (8), then scopes at 24.
    fn rmrr(&mut self, s: &[u8]) -> Option<()> {
        let segment = u16_at(s, 6)?;
        let base = u64_at(s, 8)?;
        let limit = u64_at(s, 16)?;
        // Whole pages, one at least.
        if !base.is_multiple_of(PAGE) || limit.checked_sub(base)? % PAGE != PAGE - 1 {
            return None;
        }
        let scopes = self.scopes(&s[24..]);
        self.rmrrs.push(Rmrr {
            segment,
            base,
            limit,
            scopes,
        });
        Some(())
    }

    fn scopes(&mut self, mut rest: &[u8]) -> Vec<Scope> {
        let mut v = Vec::new();
        while !rest.is_empty() {
            // Type (1), length (1), flags and reserved (2), enumeration ID
            // (1), start bus (1), then (device, function) pairs.
            let len = u8_at(rest, 1).map_or(0, usize::from);
            if len < 6 || len > rest.len() {
                self.bad_scopes += 1;
                break;
            }
            let (s, next) = rest.split_at(len);
            rest = next;
            match scope(s) {
                Some(s) => v.push(s),
                None => self.bad_scopes += 1,
            }
        }
        v
    }
}

/// One entry of at least 6 bytes.
fn scope(s: &[u8]) -> Option<Scope> {
    let kind = match s[0] {
        1 => ScopeKind::Endpoint,
        2 => ScopeKind::SubHierarchy,
        3 => ScopeKind::IoApic,
        4 => ScopeKind::Hpet,
        5 => ScopeKind::AcpiDevice,
        _ => return None,
    };
    let (pairs, odd) = s[6..].as_chunks::<2>();
    if pairs.is_empty() || !odd.is_empty() || pairs.iter().any(|&[d, f]| d > 31 || f > 7) {
        return None;
    }
    Some(Scope {
        kind,
        enumeration_id: s[4],
        start_bus: s[5],
        path: pairs.iter().map(|&[d, f]| (d, f)).collect(),
    })
}
