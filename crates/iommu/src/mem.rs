//! The memory a unit's tables are built in, and the memory they allow.

use alloc::collections::BTreeSet;
use alloc::vec::Vec;

/// Every ID in the same group as `of`. `requesters` holds, for each device
/// there is, the IDs its requests may carry. Devices that share one can't
/// be told apart by it, so they have to reach the same memory, and so must
/// whatever shares another ID with any of them. In order.
pub fn group(requesters: &[Vec<u16>], of: &[u16]) -> Vec<u16> {
    let mut ids: BTreeSet<u16> = of.iter().copied().collect();
    loop {
        let before = ids.len();
        for device in requesters {
            if device.iter().any(|id| ids.contains(id)) {
                ids.extend(device);
            }
        }
        if ids.len() == before {
            return ids.into_iter().collect();
        }
    }
}

/// Pages the unit can read. It need not see the CPU's caches (Intel's say so
/// in ECAP.C), so every write is flushed to memory at once.
pub trait Memory {
    /// A zeroed 4 KiB page, for good: tables are never freed. `None` when
    /// there is no more memory.
    fn page(&mut self) -> Option<u64>;
    /// The same, 2 MiB long and aligned to that.
    fn large_page(&mut self) -> Option<u64>;
    /// The 8 bytes at `phys`, in a page from this.
    fn read(&self, phys: u64) -> u64;
    fn write(&mut self, phys: u64, value: u64) {
        self.store(phys, value);
        self.flush(phys);
    }
    /// Write the 8 bytes at `phys` as one. The unit may see them at once, or
    /// not before [`Memory::flush`].
    fn store(&mut self, phys: u64, value: u64);
    /// Bring the cache line `phys` is in to memory. It is there before the
    /// next command to the unit.
    fn flush(&mut self, phys: u64);
}

/// Memory a device may reach: bytes `first` to `last`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub first: u64,
    pub last: u64,
    /// May it write there too?
    pub write: bool,
}

/// Why a device could not be given its memory. It is left blocked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// No memory for the tables.
    Memory,
    /// The range is backwards, or beyond what the tables can reach.
    Range,
    /// The unit has no domain ID left.
    Domains,
    /// Something else is mapped there.
    Taken,
}
