//! The IVRS table (AMD I/O Virtualization Technology (IOMMU) Specification,
//! publication 48882, section 5.2): where each AMD IOMMU is, which device
//! IDs it covers and under which other ID a device may send requests, and
//! the memory ranges firmware reserved for devices' DMA.

use alloc::vec::Vec;

use crate::{Error, HEADER_LEN, Sdt, u8_at, u16_at, u32_at, u64_at};

/// The header, IVinfo (4) and 8 reserved bytes.
const BLOCKS: usize = HEADER_LEN + 12;
/// The IOMMU's registers: 16 KiB aligned.
const REGISTER_ALIGN: u64 = 16 << 10;

/// Device IDs `first..=last` (bus 15:8, device 7:3, function 2:0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Devices {
    pub first: u16,
    pub last: u16,
    /// They send requests under this device ID instead of their own.
    pub alias: Option<u16>,
    /// The data setting byte: which legacy interrupts (INIT, ExtINT, NMI,
    /// LINT0/1) and system management messages firmware needs passed.
    pub settings: u8,
}

/// An interrupt source that is not a PCI function, and the device ID its
/// interrupt messages carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Special {
    /// `handle` is the I/O APIC's ID in the MADT.
    IoApic { handle: u8, device: u16 },
    /// `handle` is the HPET's number.
    Hpet { handle: u8, device: u16 },
}

/// One IOMMU (an IVHD block).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ivhd {
    /// The block type: 10h, 11h or 40h.
    pub kind: u8,
    pub flags: u8,
    /// The IOMMU's own PCI function, on `segment`.
    pub device: u16,
    /// Offset of the IOMMU's capability in its configuration space.
    pub capability: u16,
    /// The registers' physical address: non-zero and 16 KiB aligned.
    pub base: u64,
    pub segment: u16,
    pub devices: Vec<Devices>,
    pub special: Vec<Special>,
    /// Devices named by an ACPI hardware ID (entry type F0h).
    pub acpi_devices: usize,
}

/// Memory reserved for DMA by `first..=last` (an IVMD block).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ivmd {
    pub flags: u8,
    pub segment: u16,
    pub first: u16,
    pub last: u16,
    pub start: u64,
    /// Not zero, and `start + len` does not overflow.
    pub len: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ivrs {
    pub checksum_ok: bool,
    /// IVinfo bit 1: firmware protected memory from DMA before the
    /// handover, and asks the OS to keep it so.
    pub dma_remap: bool,
    /// One block per IOMMU. Firmware lists an IOMMU once per block type so
    /// that old software finds one it knows; the highest type says the
    /// most, and is the one kept.
    pub units: Vec<Ivhd>,
    pub reserved: Vec<Ivmd>,
    /// Blocks of a type this reader does not know.
    pub other: usize,
    /// Known blocks left out: too short, an invalid address or range, or
    /// an IOMMU at an earlier one's address.
    pub bad: usize,
    /// Device entries of the kept blocks left out: an unknown type, a
    /// range with no start or no end, or one that runs backwards.
    pub bad_entries: usize,
    /// A block's length is impossible, so the rest was not read.
    pub truncated: bool,
}

impl Ivrs {
    pub fn parse(bytes: &[u8]) -> Result<Ivrs, Error> {
        let sdt = Sdt::new(bytes, b"IVRS", BLOCKS)?;
        let info = u32_at(sdt.bytes, HEADER_LEN).ok_or(Error::TooShort)?;
        let mut t = Ivrs {
            checksum_ok: sdt.checksum_ok,
            dma_remap: info & 2 != 0,
            ..Ivrs::default()
        };
        // Bad entries of each kept unit.
        let mut bad_entries = Vec::new();
        let mut rest = &sdt.bytes[BLOCKS..];
        while !rest.is_empty() {
            // Type (1), flags (1), length (2, the whole block's).
            let (Some(kind), Some(len)) = (u8_at(rest, 0), u16_at(rest, 2)) else {
                t.truncated = true;
                break;
            };
            let len = usize::from(len);
            if len < 4 || len > rest.len() {
                t.truncated = true;
                break;
            }
            let (b, next) = rest.split_at(len);
            rest = next;
            match kind {
                0x10 | 0x11 | 0x40 => match ivhd(b) {
                    Some((unit, bad)) => {
                        let same = t
                            .units
                            .iter()
                            .position(|u| (u.segment, u.device) == (unit.segment, unit.device));
                        // Two IOMMUs can't share registers: driving both
                        // would undo each other's settings.
                        let clash = |u: &Ivhd| u.base == unit.base;
                        match same {
                            _ if t
                                .units
                                .iter()
                                .enumerate()
                                .any(|(i, u)| Some(i) != same && clash(u)) =>
                            {
                                t.bad += 1;
                            }
                            Some(i) if t.units[i].kind < unit.kind => {
                                t.units[i] = unit;
                                bad_entries[i] = bad;
                            }
                            Some(_) => {}
                            None => {
                                t.units.push(unit);
                                bad_entries.push(bad);
                            }
                        }
                    }
                    None => t.bad += 1,
                },
                0x20..=0x22 => match ivmd(b) {
                    Some(m) => t.reserved.push(m),
                    None => t.bad += 1,
                },
                _ => t.other += 1,
            }
        }
        t.bad_entries = bad_entries.iter().sum();
        Ok(t)
    }
}

/// Type (1), flags (1), length (2), device ID (2), capability offset (2),
/// base (8), segment (2), IOMMU info (2), features (4); types 11h and 40h
/// add the extended feature image (8) and 8 reserved bytes. Then the
/// device entries. Gives the unit and how many entries were left out.
fn ivhd(b: &[u8]) -> Option<(Ivhd, usize)> {
    let kind = u8_at(b, 0)?;
    let entries = b.get(if kind == 0x10 { 24 } else { 40 }..)?;
    let mut u = Ivhd {
        kind,
        flags: u8_at(b, 1)?,
        device: u16_at(b, 4)?,
        capability: u16_at(b, 6)?,
        base: u64_at(b, 8)?,
        segment: u16_at(b, 16)?,
        devices: Vec::new(),
        special: Vec::new(),
        acpi_devices: 0,
    };
    if u.base == 0 || !u.base.is_multiple_of(REGISTER_ALIGN) {
        return None;
    }
    let bad = device_entries(&mut u, entries);
    Some((u, bad))
}

/// The length of the device entry at the start of `rest`. Bits 7:6 of the
/// type give it (4, 8, 16 or 32 bytes), except types F0h and up, which end
/// in a string whose length is their byte 21.
fn entry_len(rest: &[u8]) -> Option<usize> {
    let kind = u8_at(rest, 0)?;
    Some(if kind < 0xF0 {
        4 << (kind >> 6)
    } else {
        22 + usize::from(u8_at(rest, 21)?)
    })
}

fn device_entries(u: &mut Ivhd, mut rest: &[u8]) -> usize {
    let mut bad = 0;
    // A range whose end has not come yet.
    let mut open: Option<Devices> = None;
    while !rest.is_empty() {
        let Some(e) = entry_len(rest).and_then(|n| rest.get(..n)) else {
            bad += 1;
            break;
        };
        rest = &rest[e.len()..];
        // Every entry has these four bytes.
        let id = u16::from_le_bytes([e[1], e[2]]);
        let one = Devices {
            first: id,
            last: id,
            alias: None,
            settings: e[3],
        };
        // The end of a range is its start's very next entry (padding
        // aside).
        if e[0] != 0 && e[0] != 4 && open.take().is_some() {
            bad += 1;
        }
        match e[0] {
            // Padding.
            0 => {}
            1 => u.devices.push(Devices {
                first: 0,
                last: u16::MAX,
                ..one
            }),
            // Select, and extended select.
            2 | 0x46 => u.devices.push(one),
            // Start of range, and extended start of range.
            3 | 0x47 => open = Some(one),
            4 => match open.take() {
                Some(s) if s.first <= id => u.devices.push(Devices { last: id, ..s }),
                _ => bad += 1,
            },
            // Alias select, and alias start of range: the ID used is in
            // bytes 5 and 6.
            0x42 | 0x43 => {
                let d = Devices {
                    alias: Some(u16::from_le_bytes([e[5], e[6]])),
                    ..one
                };
                if e[0] == 0x42 {
                    u.devices.push(d);
                } else {
                    open = Some(d);
                }
            }
            // Special device: handle, device ID, variety.
            0x48 => {
                let (handle, device) = (e[4], u16::from_le_bytes([e[5], e[6]]));
                match e[7] {
                    1 => u.special.push(Special::IoApic { handle, device }),
                    2 => u.special.push(Special::Hpet { handle, device }),
                    _ => bad += 1,
                }
            }
            0xF0 => u.acpi_devices += 1,
            _ => bad += 1,
        }
    }
    bad + usize::from(open.is_some())
}

/// Type (1), flags (1), length (2), device ID (2), last device ID (2),
/// segment (2), reserved (6), start (8), length (8).
fn ivmd(b: &[u8]) -> Option<Ivmd> {
    let id = u16_at(b, 4)?;
    let (first, last) = match u8_at(b, 0)? {
        0x20 => (0, u16::MAX),
        0x21 => (id, id),
        _ => (id, u16_at(b, 6)?),
    };
    let start = u64_at(b, 16)?;
    let len = u64_at(b, 24)?;
    start.checked_add(len)?;
    if len == 0 || last < first {
        return None;
    }
    Some(Ivmd {
        flags: u8_at(b, 1)?,
        segment: u16_at(b, 8)?,
        first,
        last,
        start,
        len,
    })
}
