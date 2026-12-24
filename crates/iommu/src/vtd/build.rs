//! A unit's tables: everything blocked, but for the few devices that need
//! memory firmware set aside for them, which reach exactly that memory at
//! its own addresses.
//!
//! Tables are filled in before the unit is pointed at them, so the order
//! of the writes does not matter here. Changing an entry of a table in use
//! needs the order in design/drivers.md, "Multi-word entries".

use super::Caps;
use super::table::{self, Mode};
use crate::mem::{Memory, Range, Refused};

const PAGE: u64 = 4096;

/// The format a unit's tables get: scalable where it has that and can use
/// second-stage tables in it, else legacy.
pub fn mode(caps: &Caps) -> Mode {
    if caps.scalable && caps.scalable_second_stage {
        Mode::Scalable
    } else {
        Mode::Legacy
    }
}

#[derive(Debug)]
pub struct Tables {
    root: u64,
    mode: Mode,
    /// Of the second-stage page tables; `None` if the unit has no depth
    /// the kernel knows, so no device can be given memory.
    levels: Option<u8>,
    /// Addresses below this can be mapped.
    end: u64,
    /// The next domain ID, and how many the unit has. 0 is never used:
    /// units that cache blocked entries tag them with it.
    next_domain: u32,
    domains: u32,
}

impl Tables {
    /// A root table that blocks everything, in the format [`mode`] picks, or
    /// the one a unit that is already on has. `None` without memory.
    pub fn new(mem: &mut impl Memory, caps: &Caps, mode: Mode) -> Option<Tables> {
        // The shallowest that reaches all RAM of nearly every PC, 4 levels
        // (48 bits); else what there is.
        let levels = [(4, caps.levels4), (5, caps.levels5), (3, caps.levels3)]
            .into_iter()
            .find(|l| l.1 && (mode == Mode::Legacy || caps.scalable_second_stage))
            .map(|l| l.0);
        let bits = levels.map_or(0, |l| {
            (12 + 9 * u32::from(l)).min(u32::from(caps.address_bits))
        });
        Some(Tables {
            root: mem.page()?,
            mode,
            levels,
            // No table entry holds an address of 2^52 or more.
            end: 1 << bits.min(52),
            next_domain: 1,
            domains: 1 << caps.domain_bits,
        })
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// For the root table address register.
    pub fn root_register(&self) -> Option<u64> {
        table::root_register(self.root, self.mode)
    }

    /// Let requests from `source` reach `ranges`, and nothing else, in a
    /// domain of its own. Whole pages are mapped. On a refusal the source
    /// stays blocked. Once per source.
    pub fn allow(
        &mut self,
        mem: &mut impl Memory,
        source: u16,
        ranges: &[Range],
    ) -> Result<(), Refused> {
        let levels = self.levels.ok_or(Refused::Range)?;
        if ranges
            .iter()
            .any(|r| r.last < r.first || r.last >= self.end)
        {
            return Err(Refused::Range);
        }
        if self.next_domain >= self.domains {
            return Err(Refused::Domains);
        }
        let domain = self.next_domain as u16;
        let top = mem.page().ok_or(Refused::Memory)?;
        for r in ranges {
            for page in r.first / PAGE..=r.last / PAGE {
                map(mem, top, levels, page * PAGE, r.write).ok_or(Refused::Memory)?;
            }
        }
        let width = u64::from(levels) - 2;
        let (bus, devfn) = (u64::from(source >> 8), u64::from(source & 0xFF));
        let root = self.root + 16 * bus;
        match self.mode {
            Mode::Legacy => {
                let context = child(mem, root, 1).ok_or(Refused::Memory)? + 16 * devfn;
                mem.write(context + 8, width | u64::from(domain) << 8);
                // Translation type (bits 3:2) 0: translated requests from
                // the device are blocked.
                mem.write(context, top | 1);
            }
            Mode::Scalable => {
                let half = root + 8 * (devfn >> 7);
                let context = child(mem, half, 1).ok_or(Refused::Memory)? + 32 * (devfn & 0x7F);
                let directory = mem.page().ok_or(Refused::Memory)?;
                let entry = child(mem, directory, 1).ok_or(Refused::Memory)?;
                // The PASID entry, for PASID 0, which requests without one
                // use (RID_PASID, left 0 in the context entry): address
                // width in bits 4:2, second-stage only (2) in bits 8:6.
                mem.write(entry + 8, u64::from(domain));
                mem.write(entry, top | 2 << 6 | width << 2 | 1);
                // No device TLB, PASIDs or page requests (bits 2 to 4),
                // and the smallest directory (bits 11:9).
                mem.write(context, directory | 1);
            }
        }
        self.next_domain += 1;
        Ok(())
    }
}

/// The table the entry at `at` points to, made and entered with `flags` if
/// there is none.
fn child(mem: &mut impl Memory, at: u64, flags: u64) -> Option<u64> {
    let entry = mem.read(at);
    if entry != 0 {
        return Some(entry & 0x000F_FFFF_FFFF_F000);
    }
    let page = mem.page()?;
    mem.write(at, page | flags);
    Some(page)
}

/// Map one page to itself. Bits 0 and 1 allow reads and writes, at every
/// level.
fn map(mem: &mut impl Memory, top: u64, levels: u8, page: u64, write: bool) -> Option<()> {
    let slot = |table: u64, level: u8| table + 8 * (page >> (12 + 9 * u32::from(level)) & 0x1FF);
    let mut table = top;
    for level in (1..levels).rev() {
        table = child(mem, slot(table, level), 0b11)?;
    }
    let at = slot(table, 0);
    let old = mem.read(at);
    mem.write(at, old | page | if write { 0b11 } else { 0b01 });
    Some(())
}
