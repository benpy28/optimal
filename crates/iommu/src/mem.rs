//! The memory a unit's tables are built in, and the memory they allow.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// Join what several devices want by the ID their requests carry: devices
/// behind one bridge to conventional PCI share its ID, so each of them
/// reaches what any of them is given. In order of ID.
pub fn by_requester(wanted: &[(&[u16], &[Range])]) -> BTreeMap<u16, Vec<Range>> {
    let mut by: BTreeMap<u16, Vec<Range>> = BTreeMap::new();
    for (ids, ranges) in wanted {
        for id in *ids {
            by.entry(*id).or_default().extend_from_slice(ranges);
        }
    }
    by
}

/// Pages the unit can read. The kernel's makes every write reach memory
/// (units need not see the CPU's caches); the tests' is a map.
pub trait Memory {
    /// A zeroed 4 KiB page, for good: tables are never freed. `None` when
    /// there is no more memory.
    fn page(&mut self) -> Option<u64>;
    /// The same, 2 MiB long and aligned to that.
    fn large_page(&mut self) -> Option<u64>;
    /// Read and write the 8 bytes at `phys`, in a page from this.
    fn read(&self, phys: u64) -> u64;
    fn write(&mut self, phys: u64, value: u64);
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
}
