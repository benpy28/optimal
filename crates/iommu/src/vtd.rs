//! VT-d registers (Intel VT-d specification 4.1, chapter 11).

/// Version (32 bits).
pub const VERSION: u64 = 0x00;
/// Capabilities (64 bits).
pub const CAPABILITY: u64 = 0x08;
/// Extended capabilities (64 bits).
pub const EXTENDED_CAPABILITY: u64 = 0x10;
/// Global status (32 bits).
pub const GLOBAL_STATUS: u64 = 0x1C;
/// Protected memory enable (32 bits), on units with [`Caps::pmr`].
pub const PROTECTED_MEMORY: u64 = 0x64;

fn bit(v: u64, n: u32) -> bool {
    v >> n & 1 != 0
}

/// What the capability and extended capability registers say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caps {
    /// ND: how many bits a domain ID has (4 to 16).
    pub domain_bits: u8,
    /// RWBF: software must flush the chipset's write buffer after changing
    /// tables in memory.
    pub write_buffer_flush: bool,
    /// PLMR or PHMR: the unit has protected memory regions.
    pub pmr: bool,
    /// CM: not-present entries may be cached too, so making one present
    /// needs an invalidation (emulated units).
    pub caching_mode: bool,
    /// SAGAW: second-stage tables may have 3, 4, 5 levels.
    pub levels3: bool,
    pub levels4: bool,
    pub levels5: bool,
    /// MGAW: the widest DMA address, in bits.
    pub address_bits: u8,
    /// Where the fault recording registers are, and how many.
    pub fault_offset: u64,
    pub fault_records: u16,
    /// C: the unit's table reads see the CPU's caches.
    pub coherent: bool,
    /// QI: the queued invalidation interface.
    pub queued_invalidation: bool,
    /// IR: interrupt remapping; EIM: with 32-bit x2APIC destinations.
    pub interrupt_remapping: bool,
    pub x2apic: bool,
    /// Where the IOTLB registers are.
    pub iotlb_offset: u64,
    /// SMTS: scalable-mode translation.
    pub scalable: bool,
}

impl Caps {
    pub fn decode(cap: u64, ecap: u64) -> Caps {
        Caps {
            // ND 7 is reserved; taking it as 6 never uses an ID the unit
            // might not have.
            domain_bits: 4 + 2 * (cap & 7).min(6) as u8,
            write_buffer_flush: bit(cap, 4),
            pmr: bit(cap, 5) || bit(cap, 6),
            caching_mode: bit(cap, 7),
            levels3: bit(cap, 9),
            levels4: bit(cap, 10),
            levels5: bit(cap, 11),
            address_bits: 1 + (cap >> 16 & 0x3F) as u8,
            fault_offset: 16 * (cap >> 24 & 0x3FF),
            fault_records: 1 + (cap >> 40 & 0xFF) as u16,
            coherent: bit(ecap, 0),
            queued_invalidation: bit(ecap, 1),
            interrupt_remapping: bit(ecap, 3),
            x2apic: bit(ecap, 3) && bit(ecap, 4),
            iotlb_offset: 16 * (ecap >> 8 & 0x3FF),
            scalable: bit(ecap, 43),
        }
    }

    /// How many bytes of registers the unit has: past its last fault
    /// record and its two IOTLB registers. More than the DMAR gave it
    /// means one of them is wrong.
    pub fn register_bytes(&self) -> u64 {
        let faults = self.fault_offset + 16 * u64::from(self.fault_records);
        faults.max(self.iotlb_offset + 16)
    }
}

/// What the global status register says is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    /// TES: DMA translation.
    pub translation: bool,
    /// QIES: queued invalidation.
    pub queued_invalidation: bool,
    /// IRES: interrupt remapping.
    pub interrupt_remapping: bool,
    /// CFIS: compatibility-format interrupts pass unremapped.
    pub compatibility_interrupts: bool,
}

impl Status {
    pub fn decode(gsts: u32) -> Status {
        let bit = |n| bit(u64::from(gsts), n);
        Status {
            translation: bit(31),
            queued_invalidation: bit(26),
            interrupt_remapping: bit(25),
            compatibility_interrupts: bit(23),
        }
    }
}

/// Are the protected memory regions on (PRS)?
pub fn protected_memory_on(pmen: u32) -> bool {
    pmen & 1 != 0
}
