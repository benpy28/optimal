//! AMD-Vi registers (AMD IOMMU specification 48882, section 3.4).

/// Control register.
pub const CONTROL: u64 = 0x18;
/// Extended feature register.
pub const EXTENDED_FEATURES: u64 = 0x30;
/// Bytes of registers every IOMMU has.
pub const REGISTER_BYTES: u64 = 16 << 10;

/// The control register's enables that firmware may have left on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Control {
    /// IommuEn: requests are looked up in the device table.
    pub enabled: bool,
}

impl Control {
    pub fn decode(v: u64) -> Control {
        Control {
            enabled: v & 1 != 0,
        }
    }
}

/// What the extended feature register says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Features {
    /// XTSup: interrupts can target 32-bit (x2APIC) destinations.
    pub x2apic: bool,
    /// IASup: INVALIDATE_IOMMU_ALL works.
    pub invalidate_all: bool,
    /// HATS: the most page-table levels, 4 to 6; `None` if reserved.
    pub levels: Option<u8>,
}

impl Features {
    pub fn decode(v: u64) -> Features {
        Features {
            x2apic: v & 1 << 2 != 0,
            invalidate_all: v & 1 << 6 != 0,
            levels: match v >> 10 & 3 {
                3 => None,
                n => Some(4 + n as u8),
            },
        }
    }
}
