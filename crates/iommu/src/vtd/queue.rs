//! The invalidation queue (VT-d specification 4.1, section 6.5.2):
//! commands that make a unit forget cached table entries. The older
//! register interface is not used: the specification deprecates it, and it
//! must not be mixed with the queue.

use crate::page_field;

/// How large each descriptor is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Width {
    /// 16 bytes, for legacy mode.
    Narrow,
    /// 32 bytes (the second half 0 in every descriptor here), which units
    /// with scalable mode need.
    Wide,
}

impl Width {
    pub fn bytes(self) -> u64 {
        match self {
            Width::Narrow => 16,
            Width::Wide => 32,
        }
    }
}

/// The queue address register's value for a queue of `1 << order` pages
/// (`order` up to 7) at `phys`. `None` if the register can't hold it.
pub fn address_register(phys: u64, order: u8, width: Width) -> Option<u64> {
    if order > 7 {
        return None;
    }
    let dw = u64::from(width == Width::Wide) << 11;
    Some(page_field(phys)? | dw | u64::from(order))
}

/// Which cached entries to forget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    All,
    /// Those of this domain ID.
    Domain(u16),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invalidate {
    /// Cached root and context entries.
    Contexts(Scope),
    /// One requester's cached context entry, tagged with the domain ID it
    /// had (in scalable mode, or with caching mode for an entry that was
    /// not present, 0).
    Context { domain: u16, source: u16 },
    /// Cached PASID table entries (scalable mode only).
    Pasids(Scope),
    /// Cached translations. Reads and writes already under way with an
    /// old translation finish first, on units that can wait for them.
    Translations(Scope),
    /// Every cached interrupt remapping entry.
    Interrupts,
    /// The one with this index.
    Interrupt(u16),
    /// Write `value` to `status` (4-byte aligned) once every descriptor
    /// before this one has completed.
    Wait { status: u64, value: u32 },
}

impl Invalidate {
    /// The descriptor's first 16 bytes; a wide one's other 16 are 0.
    /// `None` if the status address is not aligned.
    pub fn encode(self) -> Option<[u64; 2]> {
        // Context and IOTLB granularity: 1 all, 2 a domain, 3 a device or
        // page. The PASID cache's differ: 3 all, 0 a domain.
        let scope = |s, all: u64, domain: u64| match s {
            Scope::All => all << 4,
            Scope::Domain(d) => domain << 4 | u64::from(d) << 16,
        };
        Some(match self {
            Invalidate::Contexts(s) => [1 | scope(s, 1, 2), 0],
            Invalidate::Context { domain, source } => [
                1 | 3 << 4 | u64::from(domain) << 16 | u64::from(source) << 32,
                0,
            ],
            Invalidate::Pasids(s) => [7 | scope(s, 3, 0), 0],
            // DW and DR (bits 6 and 7): wait for writes and reads.
            Invalidate::Translations(s) => [2 | 1 << 6 | 1 << 7 | scope(s, 1, 2), 0],
            // Granularity (bit 4): 0 all, 1 by index (47:32), of which the
            // mask (31:27) says to ignore no bits.
            Invalidate::Interrupts => [4, 0],
            Invalidate::Interrupt(index) => [4 | 1 << 4 | u64::from(index) << 32, 0],
            Invalidate::Wait { status, value } => {
                if !status.is_multiple_of(4) {
                    return None;
                }
                // SW (bit 5): write the status; FN (bit 6): nothing after
                // this one starts before it is done.
                [5 | 1 << 5 | 1 << 6 | u64::from(value) << 32, status]
            }
        })
    }
}
