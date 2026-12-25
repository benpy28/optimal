//! Event log entries (AMD IOMMU specification 48882, section 2.5).

/// What happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A device table entry with reserved bits set.
    IllegalEntry,
    /// A request the tables do not allow.
    PageFault {
        /// The device table entry's domain ID (or, with a guest address,
        /// the low half of the PASID).
        domain: u16,
        write: bool,
        /// It was an interrupt request, not DMA.
        interrupt: bool,
    },
    /// The unit could not read the device table, or a page table.
    DeviceTableError,
    PageTableError,
    /// The command buffer stopped on a command it can't read, or could not
    /// be read.
    IllegalCommand,
    CommandError,
    /// A device did not answer an invalidation in time.
    InvalidationTimeout,
    /// A request of a kind this device may not make.
    InvalidRequest,
    /// Any other code.
    Other(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    pub kind: Kind,
    /// The requester ID, for the kinds that come from a device's request.
    pub source: Option<u16>,
    /// The address asked for; for errors of the unit's own, the address of
    /// the table or command.
    pub address: u64,
}

impl Event {
    /// `None` if the entry has not been written yet: no event has code 0,
    /// so software zeroes each entry before it gives the slot back.
    pub fn decode([first, address]: [u64; 2]) -> Option<Event> {
        let kind = match (first >> 60) as u8 {
            0 => return None,
            1 => Kind::IllegalEntry,
            2 => Kind::PageFault {
                domain: (first >> 32) as u16,
                write: first & 1 << 53 != 0,
                interrupt: first & 1 << 51 != 0,
            },
            3 => Kind::DeviceTableError,
            4 => Kind::PageTableError,
            5 => Kind::IllegalCommand,
            6 => Kind::CommandError,
            7 => Kind::InvalidationTimeout,
            8 => Kind::InvalidRequest,
            n => Kind::Other(n),
        };
        let from_device = !matches!(
            kind,
            Kind::IllegalCommand | Kind::CommandError | Kind::InvalidationTimeout | Kind::Other(_)
        );
        Some(Event {
            kind,
            source: from_device.then_some(first as u16),
            address,
        })
    }
}
