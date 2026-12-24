//! Fault status and recording registers (VT-d specification 4.1, sections
//! 11.4.7.1 and 11.4.7.6).

/// The fault status register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    /// PFO: every recording register was in use, and faults were lost.
    pub overflow: bool,
    /// PPF: at least one recording register holds a fault.
    pub pending: bool,
    /// IQE, ICE, ITE: the invalidation queue stopped on a descriptor it
    /// can't read, or a device did not answer an invalidation (wrongly, or
    /// in time).
    pub queue_error: bool,
    pub completion_error: bool,
    pub timeout: bool,
    /// FRI: the recording register the oldest fault is in.
    pub first: u8,
}

impl Status {
    /// Written back, clears [`Status::overflow`] and nothing else. Clear
    /// the recording registers first.
    pub const CLEAR_OVERFLOW: u32 = 1;

    pub fn decode(v: u32) -> Status {
        let bit = |n: u32| v >> n & 1 != 0;
        Status {
            overflow: bit(0),
            pending: bit(1),
            queue_error: bit(4),
            completion_error: bit(5),
            timeout: bit(6),
            first: (v >> 8) as u8,
        }
    }
}

/// What a refused request wanted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Write,
    Read,
    /// A page request.
    Page,
    Atomic,
}

/// One recorded fault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fault {
    /// The requester ID it came from.
    pub source: u16,
    pub access: Access,
    /// See [`reason`].
    pub reason: u8,
    /// The page asked for; for an interrupt request ([`Fault::interrupt`])
    /// its index in the remapping table.
    pub address: u64,
    /// The PASID it carried, if any.
    pub pasid: Option<u32>,
    /// Was it an interrupt request, not DMA?
    pub interrupt: bool,
}

impl Fault {
    /// Written to a record's upper half, frees it for the next fault.
    pub const CLEAR: u64 = 1 << 63;

    /// From the lower and upper half of a recording register; `None` if it
    /// holds no fault. The unit sets F last and leaves a record
    /// with F set alone, so read the upper half first.
    pub fn decode([low, high]: [u64; 2]) -> Option<Fault> {
        let bit = |n: u32| high >> n & 1 != 0;
        if !bit(63) {
            return None;
        }
        let reason = (high >> 32) as u8;
        let interrupt = (0x20..=0x26).contains(&reason);
        Some(Fault {
            source: high as u16,
            // T1 is bit 126 of the record, T2 bit 92.
            access: match (bit(62), bit(28)) {
                (false, false) => Access::Write,
                (true, false) => Access::Read,
                (false, true) => Access::Page,
                (true, true) => Access::Atomic,
            },
            reason,
            address: if interrupt { low >> 48 } else { low & !0xFFF },
            pasid: bit(31).then_some((high >> 40 & 0xF_FFFF) as u32),
            interrupt,
        })
    }
}

/// The common fault reasons in words (chapter 7); `None`
/// for one the log should show as a number.
pub fn reason(code: u8) -> Option<&'static str> {
    Some(match code {
        0x01 => "no root entry for its bus",
        0x02 => "no context entry for it",
        0x03 => "context entry invalid",
        0x04 => "address beyond its width",
        0x05 => "write not allowed",
        0x06 => "read not allowed",
        0x07 => "page table not readable",
        0x08 => "root table not readable",
        0x09 => "context table not readable",
        0x0A => "reserved bits set in the root entry",
        0x0B => "reserved bits set in the context entry",
        0x0C => "reserved bits set in a page-table entry",
        0x0D => "translated or translation request blocked",
        0x20 => "reserved bits set in an interrupt request",
        0x21 => "interrupt index beyond the table",
        0x22 => "no interrupt entry for it",
        0x23 => "interrupt table not readable",
        0x24 => "reserved bits set in the interrupt entry",
        0x25 => "compatibility-format interrupt blocked",
        0x26 => "interrupt entry belongs to another source",
        _ => return None,
    })
}
