//! AMD-Vi registers (AMD IOMMU specification 48882, section 3.4), and the
//! structures in memory they point at.

pub mod build;
pub mod event;
pub mod live;
pub mod queue;
pub mod remap;
pub mod table;

/// Device table base: see [`table::base_register`].
pub const DEVICE_TABLE: u64 = 0x00;
/// Command buffer and event log base: see [`queue::base_register`].
pub const COMMAND_BUFFER: u64 = 0x08;
pub const EVENT_LOG: u64 = 0x10;

/// Control register.
pub const CONTROL: u64 = 0x18;
/// Extended feature register.
pub const EXTENDED_FEATURES: u64 = 0x30;
/// Heads and tails (byte offsets) of the command buffer and event log.
pub const COMMAND_HEAD: u64 = 0x2000;
pub const COMMAND_TAIL: u64 = 0x2008;
pub const EVENT_HEAD: u64 = 0x2010;
pub const EVENT_TAIL: u64 = 0x2018;
/// Status register: see [`Status`].
pub const STATUS: u64 = 0x2020;
/// Bytes of registers every IOMMU has.
pub const REGISTER_BYTES: u64 = 16 << 10;

/// What the control register can be told to turn on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Enable {
    /// IommuEn: look every request up in the device table.
    Translation,
    /// EventLogEn: write the event log.
    EventLog,
    /// CmdBufEn: read commands from the command buffer.
    Commands,
}

impl Enable {
    /// The control register's value with this on as well.
    pub fn with(self, control: u64) -> u64 {
        control
            | match self {
                Enable::Translation => 1,
                Enable::EventLog => 1 << 2,
                Enable::Commands => 1 << 12,
            }
    }
}

/// The control register to set a unit up from: neither queue on, so that
/// their base registers can be changed, and all else as it is.
pub fn queues_off(control: u64) -> u64 {
    control & !(1 << 2 | 1 << 12)
}

/// The control register to start a unit afresh from: what firmware asks for
/// ([`control_from_flags`]) and nothing else, so that nothing firmware
/// turned on that this kernel does not know (such as device tables in
/// several parts) stays on. IommuEn is clear: for a unit that is on, that
/// lets all DMA through until it is on again, so only for one whose device
/// table can't be kept.
pub fn fresh(flags: u8) -> u64 {
    control_from_flags(flags)
}

/// The control register with the event log off: a log that overflowed only
/// starts again that way.
pub fn event_log_off(control: u64) -> u64 {
    control & !(1 << 2)
}

/// The control bits firmware asks software to set for a unit, from the
/// flags of its IVHD block (section 5.2.2.1): how its own requests are to
/// travel (HtTunEn, PassPW, ResPassPW, Isoc, Coherent).
pub fn control_from_flags(flags: u8) -> u64 {
    [(0, 1), (1, 8), (2, 9), (3, 11), (5, 10)]
        .into_iter()
        .filter(|(flag, _)| flags >> flag & 1 != 0)
        .map(|(_, control)| 1 << control)
        .sum()
}

/// What the status register says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    /// EventOverflow: the event log was full, and events were lost. The
    /// log stops until this is cleared.
    pub overflow: bool,
    /// EventLogRun and CmdBufRun.
    pub event_log_running: bool,
    pub commands_running: bool,
}

impl Status {
    /// Written back, clears [`Status::overflow`] and nothing else.
    pub const CLEAR_OVERFLOW: u64 = 1;

    pub fn decode(v: u64) -> Status {
        Status {
            overflow: v & Status::CLEAR_OVERFLOW != 0,
            event_log_running: v & 1 << 3 != 0,
            commands_running: v & 1 << 4 != 0,
        }
    }
}

/// The control register's enables that firmware may have left on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Control {
    /// IommuEn: requests are looked up in the device table.
    pub enabled: bool,
    /// Anything past the bits the first units had (12:0) is on. One of the
    /// later ones splits the device table into parts, which a kernel that
    /// takes it for whole would leave letting DMA through. That is
    /// DevTblSegEn, bits 36:34, but UNCONFIRMED: not checked against the
    /// text of section 3.4 of specification 48882. So which bit it is does
    /// not matter here: a unit with any of them on is not taken for one
    /// with a whole table.
    pub unknown: bool,
}

impl Control {
    pub fn decode(v: u64) -> Control {
        Control {
            enabled: v & 1 != 0,
            unknown: v >> 13 != 0,
        }
    }
}

/// What the extended feature register says, for the boot log only. The first
/// units had no such register, and these bits are UNCONFIRMED: not checked
/// against the text of section 3.4 of specification 48882. Nothing may
/// depend on them until they are. Tables have 4 levels, which every unit
/// has, and caches are emptied entry by entry, not with
/// INVALIDATE_IOMMU_ALL, whose support (IASup) is one of these bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Features {
    /// XTSup: interrupts can target 32-bit (x2APIC) destinations.
    pub x2apic: bool,
    /// HATS: the most page-table levels, 4 to 6; `None` if reserved.
    pub levels: Option<u8>,
}

impl Features {
    pub fn decode(v: u64) -> Features {
        Features {
            x2apic: v & 1 << 2 != 0,
            levels: match v >> 10 & 3 {
                3 => None,
                n => Some(4 + n as u8),
            },
        }
    }
}
