//! The command buffer (AMD IOMMU specification 48882, section 2.4), and
//! the form its base register shares with the event log's.

use crate::page_field;

/// Bytes of a command, and of an event log entry.
pub const ENTRY_BYTES: u64 = 16;

/// The command buffer or event log base register's value for a ring of
/// `1 << order` entries (`order` 8 to 15: 4 to 512 KiB) at `phys`. `None`
/// if the register can't hold it.
pub fn base_register(phys: u64, order: u8) -> Option<u64> {
    if !(8..=15).contains(&order) {
        return None;
    }
    Some(page_field(phys)? | u64::from(order) << 56)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// COMPLETION_WAIT: write `value` to `store` (8-byte aligned) once
    /// every command before this one has completed.
    Wait { store: u64, value: u64 },
    /// INVALIDATE_DEVTAB_ENTRY: forget the entry of this requester ID.
    DeviceEntry(u16),
    /// INVALIDATE_IOMMU_PAGES: forget every translation of a domain, and
    /// the page-table pointers it came through.
    Domain(u16),
    /// INVALIDATE_INTERRUPT_TABLE: forget the interrupt remapping entries
    /// of this requester ID.
    Interrupts(u16),
}

impl Command {
    /// `None` if the store address is not aligned or does not fit.
    pub fn encode(self) -> Option<[u64; 2]> {
        let op = |n: u64| n << 60;
        Some(match self {
            Command::Wait { store, value } => {
                if store & !0x000F_FFFF_FFFF_FFF8 != 0 {
                    return None;
                }
                // s (bit 0): store the value.
                [op(1) | store | 1, value]
            }
            Command::DeviceEntry(id) => [op(2) | u64::from(id), 0],
            Command::Interrupts(id) => [op(5) | u64::from(id), 0],
            // S (bit 0) with address bits 62:12 all ones and bit 63 clear
            // is the whole address space; PDE (bit 1) adds the pointers.
            Command::Domain(d) => [op(3) | u64::from(d) << 32, 0x7FFF_FFFF_FFFF_F003],
        })
    }
}
