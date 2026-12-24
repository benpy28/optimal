//! A segment's device table: every requester ID blocked, but for the few
//! devices that need memory firmware set aside for them, which reach
//! exactly that memory at its own addresses, and the I/O APICs, whose
//! interrupts go through a table.
//!
//! As in [`crate::vtd::build`], the table is filled in before a unit is
//! pointed at it.

use super::remap;
use super::table::{self, ENTRIES, ENTRY_BYTES};
use crate::mem::{Memory, Range, Refused};

const PAGE: u64 = 4096;
/// Page-table levels: 4, which reach 48 bits and which every unit has.
const LEVELS: u8 = 4;
const END: u64 = 1 << 48;
/// IR and IW, in device table and page table entries alike.
const READ: u64 = 1 << 61;
const WRITE: u64 = 1 << 62;

#[derive(Debug)]
pub struct Tables {
    base: u64,
    next_domain: u32,
}

impl Tables {
    /// A table that blocks the DMA of all 65,536 IDs, and with `interrupts`
    /// their interrupts too. `None` without memory.
    pub fn new(mem: &mut impl Memory, interrupts: bool) -> Option<Tables> {
        let base = mem.large_page()?;
        let blocked = if interrupts {
            table::BLOCKED
        } else {
            table::DMA_BLOCKED
        };
        for id in 0..ENTRIES {
            mem.write(base + id * ENTRY_BYTES, blocked[0]);
            mem.write(base + id * ENTRY_BYTES + 16, blocked[2]);
        }
        Some(Tables {
            base,
            next_domain: 1,
        })
    }

    /// For the device table base register.
    pub fn base_register(&self) -> Option<u64> {
        table::base_register(self.base)
    }

    /// Send the interrupts of `source` through a table, and return its
    /// address: empty, or the one the source already has. With `nmi` its
    /// NMIs pass. `None` without memory.
    pub fn remap(&mut self, mem: &mut impl Memory, source: u16, nmi: bool) -> Option<u64> {
        let half = self.base + u64::from(source) * ENTRY_BYTES + 16;
        let old = [mem.read(half), 0];
        let interrupts = match remap::table_of(old) {
            Some(t) => t,
            None => mem.page()?,
        };
        let new = remap::device_half(interrupts, nmi)?;
        // NMIPass, once given, stays.
        mem.write(half, new[0] | old[0]);
        Some(interrupts)
    }

    /// As [`crate::vtd::build::Tables::allow`].
    pub fn allow(
        &mut self,
        mem: &mut impl Memory,
        source: u16,
        ranges: &[Range],
    ) -> Result<(), Refused> {
        if ranges.iter().any(|r| r.last < r.first || r.last >= END) {
            return Err(Refused::Range);
        }
        let domain = u16::try_from(self.next_domain).map_err(|_| Refused::Domains)?;
        let top = mem.page().ok_or(Refused::Memory)?;
        for r in ranges {
            for page in r.first / PAGE..=r.last / PAGE {
                map(mem, top, page * PAGE, r.write).ok_or(Refused::Memory)?;
            }
        }
        let entry = self.base + u64::from(source) * ENTRY_BYTES;
        mem.write(entry + 8, u64::from(domain));
        // V and TV as in the blocked entry, and the paging mode in bits
        // 11:9.
        let mode = u64::from(LEVELS) << 9;
        mem.write(entry, table::DMA_BLOCKED[0] | mode | top | READ | WRITE);
        self.next_domain += 1;
        Ok(())
    }
}

/// Map one page to itself. Entries hold a present bit (0), the level of the
/// table they point to (bits 11:9, 0 for a page), and IR and IW, which
/// count at every level.
fn map(mem: &mut impl Memory, top: u64, page: u64, write: bool) -> Option<()> {
    let slot = |table: u64, level: u8| table + 8 * (page >> (12 + 9 * u32::from(level)) & 0x1FF);
    let mut table = top;
    for level in (1..LEVELS).rev() {
        let at = slot(table, level);
        let old = mem.read(at);
        table = if old != 0 {
            old & 0x000F_FFFF_FFFF_F000
        } else {
            let new = mem.page()?;
            mem.write(at, new | u64::from(level) << 9 | READ | WRITE | 1);
            new
        };
    }
    let at = slot(table, 0);
    let old = mem.read(at);
    mem.write(at, old | page | READ | if write { WRITE } else { 0 } | 1);
    Some(())
}
