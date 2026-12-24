//! Which processor an update must be for.

/// A processor this crate can choose an update for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cpu {
    Intel {
        /// CPUID leaf 01h EAX.
        signature: u32,
        /// One bit, `1 << IA32_PLATFORM_ID[52:50]`.
        platform: u8,
    },
    Amd {
        /// CPUID leaf 01h EAX.
        signature: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vendor {
    Intel,
    Amd,
}

/// The vendor from CPUID leaf 00h, or None for any other.
pub fn vendor(ebx: u32, ecx: u32, edx: u32) -> Option<Vendor> {
    let mut name = [0; 12];
    name[..4].copy_from_slice(&ebx.to_le_bytes());
    name[4..8].copy_from_slice(&edx.to_le_bytes());
    name[8..].copy_from_slice(&ecx.to_le_bytes());
    match &name {
        b"GenuineIntel" => Some(Vendor::Intel),
        b"AuthenticAMD" => Some(Vendor::Amd),
        _ => None,
    }
}

/// The family a CPUID leaf 01h EAX value encodes: the base family, plus
/// the extended family when the base is 0Fh.
pub fn family(signature: u32) -> u32 {
    let base = (signature >> 8) & 0xF;
    if base == 0xF {
        base + ((signature >> 20) & 0xFF)
    } else {
        base
    }
}

/// The platform bit from IA32_PLATFORM_ID (17h): bits 52:50 are a number,
/// and an update's processor flags have one bit per number.
pub fn platform_bit(platform_id: u64) -> u8 {
    1 << ((platform_id >> 50) & 7)
}

impl Cpu {
    /// What the address of the data given to the CPU must be a multiple
    /// of. Intel: 16 (SDM). AMD publishes no figure, so a page.
    pub fn alignment(self) -> usize {
        match self {
            Cpu::Intel { .. } => 16,
            Cpu::Amd { .. } => 4096,
        }
    }

    /// Is revision `a` newer than `b`? Intel's are signed: a negative one
    /// marks a pre-production update, older than every released one.
    pub fn newer(self, a: u32, b: u32) -> bool {
        match self {
            Cpu::Intel { .. } => a.cast_signed() > b.cast_signed(),
            Cpu::Amd { .. } => a > b,
        }
    }
}
