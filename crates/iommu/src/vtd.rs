//! VT-d registers (Intel VT-d specification 4.1, chapter 11), and the
//! structures in memory they point at.

pub mod build;
pub mod fault;
pub mod queue;
pub mod remap;
pub mod table;

/// Version (32 bits).
pub const VERSION: u64 = 0x00;
/// Capabilities (64 bits).
pub const CAPABILITY: u64 = 0x08;
/// Extended capabilities (64 bits).
pub const EXTENDED_CAPABILITY: u64 = 0x10;
/// Global command (32 bits, write only): see [`command`].
pub const GLOBAL_COMMAND: u64 = 0x18;
/// Global status (32 bits).
pub const GLOBAL_STATUS: u64 = 0x1C;
/// Root table address (64 bits): see [`table::root_register`].
pub const ROOT_TABLE: u64 = 0x20;
/// Fault status (32 bits): see [`fault::Status`].
pub const FAULT_STATUS: u64 = 0x34;
/// Fault event control (32 bits).
pub const FAULT_CONTROL: u64 = 0x38;
/// FECTL.IM: fault events raise no interrupt.
pub const FAULT_INTERRUPT_MASKED: u32 = 1 << 31;
/// The message fault events send (32 bits each): data, and address.
pub const FAULT_DATA: u64 = 0x3C;
pub const FAULT_ADDRESS: u64 = 0x40;
pub const FAULT_ADDRESS_UPPER: u64 = 0x44;
/// Protected memory enable (32 bits), on units with [`Caps::pmr`].
pub const PROTECTED_MEMORY: u64 = 0x64;
/// Invalidation queue head and tail (64 bits, byte offsets) and address
/// (64 bits, see [`queue::address_register`]).
pub const QUEUE_HEAD: u64 = 0x80;
pub const QUEUE_TAIL: u64 = 0x88;
pub const QUEUE_ADDRESS: u64 = 0x90;
/// Interrupt remapping table address (64 bits): see
/// [`remap::address_register`].
pub const INTERRUPT_TABLE: u64 = 0xB8;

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
    /// SSTS: with second-stage tables in it.
    pub scalable_second_stage: bool,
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
            scalable_second_stage: bit(ecap, 46),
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

/// What the global command register can be told. Turning translation off is
/// left out on purpose: the kernel never does it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// TE: translate DMA through the root table.
    EnableTranslation,
    /// SRTP: take the root table register's value.
    SetRootTable,
    /// WBF: flush the chipset's write buffer ([`Caps::write_buffer_flush`]).
    FlushWriteBuffer,
    /// QIE: read commands from the invalidation queue.
    EnableQueue,
    /// QIE cleared: the queue firmware left on stops, so that its address
    /// can be changed.
    DisableQueue,
    /// SIRTP: take the interrupt table address register's value.
    SetInterruptTable,
    /// IRE: send interrupts through the table.
    EnableRemapping,
    /// IRE cleared: only for remapping the firmware left on that the kernel
    /// can't take over as it is.
    DisableRemapping,
    /// CFI cleared: with remapping on, interrupts in the old format, which
    /// name no table entry, are blocked.
    BlockCompatibility,
}

impl Command {
    /// The bit, at the same place in the command and status registers.
    fn bit(self) -> u32 {
        match self {
            Command::EnableTranslation => 1 << 31,
            Command::SetRootTable => 1 << 30,
            Command::FlushWriteBuffer => 1 << 27,
            Command::EnableQueue | Command::DisableQueue => 1 << 26,
            Command::EnableRemapping | Command::DisableRemapping => 1 << 25,
            Command::SetInterruptTable => 1 << 24,
            Command::BlockCompatibility => 1 << 23,
        }
    }
    /// Does it turn something off?
    fn clears(self) -> bool {
        matches!(
            self,
            Command::DisableQueue | Command::DisableRemapping | Command::BlockCompatibility
        )
    }
    /// Does the global status register say it is done? The status bit
    /// becomes 1, but 0 for turning something off, and for the write buffer
    /// flush, whose bit is 1 while it runs.
    pub fn done(self, gsts: u32) -> bool {
        (gsts & self.bit() != 0) != (self.clears() || self == Command::FlushWriteBuffer)
    }
}

/// The bits of the global command register that keep something on: TE,
/// EAFL, QIE, IRE, CFI. Every write has to repeat them.
const KEEPS: u32 = 1 << 31 | 1 << 28 | 1 << 26 | 1 << 25 | 1 << 23;

/// The value to write to the global command register for `c`, from the
/// global status: what is on stays on, and exactly one thing changes. The
/// one-shot bits (whose status reads 1 long after they are done) are not
/// repeated. They are left out by naming the bits to keep, not with the
/// specification's mask, which its revision 5.0 changed.
pub fn command(gsts: u32, c: Command) -> u32 {
    if c.clears() {
        gsts & KEEPS & !c.bit()
    } else {
        gsts & KEEPS | c.bit()
    }
}

/// Are the protected memory regions on (PRS)?
pub fn protected_memory_on(pmen: u32) -> bool {
    pmen & 1 != 0
}
