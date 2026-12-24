//! A segment's device table: every requester ID blocked, but for the few
//! devices that need memory firmware set aside for them, which reach
//! exactly that memory at its own addresses, and the I/O APICs, whose
//! interrupts go through a table.
//!
//! As in [`crate::vtd::build`], those are filled in before a unit is
//! pointed at the table, and drivers' devices get their domains later.

use super::remap;
use super::table::{self, ENTRIES, ENTRY_BYTES};
use crate::domain::{Domain, Format};
use crate::mem::{Memory, Range, Refused};

/// Page-table levels: 4, which reach 48 bits and which every unit has.
const LEVELS: u8 = 4;
const END: u64 = 1 << 48;
/// IR and IW, in device table and page table entries alike.
const READ: u64 = 1 << 61;
const WRITE: u64 = 1 << 62;

#[derive(Clone, Copy, Debug)]
pub struct Tables {
    base: u64,
    /// What a blocked source's DMA half holds.
    blocked: [u64; 2],
    next_domain: u32,
}

impl Tables {
    /// A table that blocks the DMA of all 65,536 IDs, and with `interrupts`
    /// their interrupts too. `None` without memory.
    pub fn new(mem: &mut impl Memory, interrupts: bool) -> Option<Tables> {
        let base = mem.large_page()?;
        let blocked = table::blocked(mem.page()?)?;
        let interrupts = Tables::other_half(interrupts);
        for id in 0..ENTRIES {
            mem.write(base + id * ENTRY_BYTES, blocked[0]);
            mem.write(base + id * ENTRY_BYTES + 16, interrupts[0]);
        }
        Some(Tables {
            base,
            blocked,
            next_domain: 1,
        })
    }

    /// The DMA half of a source that may do nothing.
    pub fn blocked(&self) -> [u64; 2] {
        self.blocked
    }

    /// The interrupt half of one that has no interrupts: with `blocked`
    /// clear those pass.
    pub fn other_half(blocked: bool) -> [u64; 2] {
        if blocked {
            table::INTERRUPTS_BLOCKED
        } else {
            table::INTERRUPTS_PASS
        }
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

    /// A new domain, with nothing mapped and no device in it.
    pub fn domain(&mut self, mem: &mut impl Memory) -> Result<Domain, Refused> {
        let id = u16::try_from(self.next_domain).map_err(|_| Refused::Domains)?;
        let domain = Domain::new(mem, id, Format::AmdVi, LEVELS, END)?;
        self.next_domain += 1;
        Ok(domain)
    }

    /// As [`crate::vtd::build::Tables::allow`].
    pub fn allow(
        &mut self,
        mem: &mut impl Memory,
        sources: &[u16],
        ranges: &[Range],
    ) -> Result<Domain, Refused> {
        Domain::holds(END, ranges)?;
        let domain = self.domain(mem)?;
        for r in ranges {
            domain.map_same(mem, *r)?;
        }
        for source in sources {
            self.attach(mem, *source, &domain);
        }
        Ok(domain)
    }

    /// Put a source in a domain, before a unit is pointed at the table. In
    /// one in use, [`dma_half`] has to be written as a whole.
    pub fn attach(&self, mem: &mut impl Memory, source: u16, domain: &Domain) {
        let entry = self.base + u64::from(source) * ENTRY_BYTES;
        let [low, high] = dma_half(domain);
        mem.write(entry + 8, high);
        mem.write(entry, low);
    }
}

/// The DMA half of the device table entry (bits 127:0) that puts a source in
/// a domain: V and TV as in the blocked entry, the paging mode in bits 11:9,
/// and the domain ID.
pub fn dma_half(domain: &Domain) -> [u64; 2] {
    let mode = u64::from(domain.levels()) << 9;
    let low = 0b11 | mode | domain.top() | READ | WRITE;
    [low, u64::from(domain.id)]
}
