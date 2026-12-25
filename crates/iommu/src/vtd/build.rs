//! A unit's tables: everything blocked, but for the few devices that need
//! memory firmware set aside for them, which reach exactly that memory at
//! its own addresses.
//!
//! Those are filled in before the unit is pointed at them. Drivers' devices
//! get their domains later, in a table in use, by the order in
//! design/drivers.md, "Multi-word entries".

use super::Caps;
use super::table::{self, Mode};
use crate::domain::{Domain, Format};
use crate::mem::{Memory, Range, Refused};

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

    /// A new domain, with nothing mapped and no device in it.
    pub fn domain(&mut self, mem: &mut impl Memory) -> Result<Domain, Refused> {
        let levels = self.levels.ok_or(Refused::Range)?;
        if self.next_domain >= self.domains {
            return Err(Refused::Domains);
        }
        let id = self.next_domain as u16;
        let domain = Domain::new(mem, id, Format::Vtd, levels, self.end)?;
        self.next_domain += 1;
        Ok(domain)
    }

    /// Let requests from `sources` reach `ranges`, and nothing else, in a new
    /// domain. Whole pages are mapped. On a refusal they stay blocked. Once
    /// per source.
    pub fn allow(
        &mut self,
        mem: &mut impl Memory,
        sources: &[u16],
        ranges: &[Range],
    ) -> Result<Domain, Refused> {
        if self.levels.is_none() {
            return Err(Refused::Range);
        }
        Domain::holds(self.end, ranges)?;
        let mut domain = self.domain(mem)?;
        for r in ranges {
            domain.map_same(mem, *r)?;
        }
        for (n, source) in sources.iter().enumerate() {
            if let Err(why) = self.attach(mem, *source, &mut domain) {
                for attached in &sources[..n] {
                    self.detach(mem, *attached)?;
                }
                return Err(why);
            }
        }
        Ok(domain)
    }

    /// Put a source that is blocked in a domain. The unit may be on: the
    /// entry counts from the last write, and the unit has to be told to
    /// forget that it was blocked. On a refusal it stays blocked.
    pub fn attach(
        &self,
        mem: &mut impl Memory,
        source: u16,
        domain: &mut Domain,
    ) -> Result<(), Refused> {
        let (top, id) = (domain.top(), u64::from(domain.id));
        let width = u64::from(domain.levels()) - 2;
        match self.mode {
            Mode::Legacy => {
                let context = self.context(mem, source)?;
                mem.write(context + 8, width | id << 8);
                // Translation type (bits 3:2) 0: translated requests from
                // the device are blocked.
                mem.write(context, top | 1);
            }
            Mode::Scalable => {
                let context = self.context(mem, source)?;
                let directory = match domain.directory {
                    Some(d) => d,
                    None => {
                        let directory = mem.page().ok_or(Refused::Memory)?;
                        let entry = child(mem, directory, 1).ok_or(Refused::Memory)?;
                        // The PASID entry, for PASID 0, which requests
                        // without one use (RID_PASID, left 0 in the context
                        // entry): address width in bits 4:2, second-stage
                        // only (2) in bits 8:6.
                        mem.write(entry + 8, id);
                        mem.write(entry, top | 2 << 6 | width << 2 | 1);
                        *domain.directory.insert(directory)
                    }
                };
                // No device TLB, PASIDs or page requests (bits 2 to 4),
                // and the smallest directory (bits 11:9).
                mem.write(context, directory | 1);
            }
        }
        Ok(())
    }

    /// Block a source again. The unit has to be told to forget its entry
    /// before anything else is put there. Until then it may still be reading
    /// the old one, so the other word stays: a present entry with that word
    /// gone would name another domain and depth of tables.
    pub fn detach(&self, mem: &mut impl Memory, source: u16) -> Result<(), Refused> {
        let context = self.context(mem, source)?;
        mem.write(context, 0);
        Ok(())
    }

    /// [`Tables::detach`], and the unit no longer records this source's DMA
    /// faults: Fault Processing Disable (bit 1), which counts whether or not
    /// the entry is present (specification rev 1.0, table 6-2). Interrupt
    /// faults are still recorded.
    pub fn silence(&self, mem: &mut impl Memory, source: u16) -> Result<(), Refused> {
        let context = self.context(mem, source)?;
        mem.write(context, 1 << 1);
        Ok(())
    }

    /// Where a source's context entry is, with its table made.
    fn context(&self, mem: &mut impl Memory, source: u16) -> Result<u64, Refused> {
        let (bus, devfn) = (u64::from(source >> 8), u64::from(source & 0xFF));
        let root = self.root + 16 * bus;
        let (at, offset) = match self.mode {
            Mode::Legacy => (root, 16 * devfn),
            Mode::Scalable => (root + 8 * (devfn >> 7), 32 * (devfn & 0x7F)),
        };
        Ok(child(mem, at, 1).ok_or(Refused::Memory)? + offset)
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
