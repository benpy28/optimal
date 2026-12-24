//! A domain: the page tables that say what memory the devices in it reach,
//! under which addresses, and the ID caches tag its translations with.
//!
//! Tables may be in use while a page is mapped or unmapped: each change is
//! one write of one entry, and a table is entered only once it is zeroed.
//! What a unit has cached from before is the caller's to invalidate, before
//! it reuses the memory or the address.

use crate::mem::{Memory, Range, Refused};

const PAGE: u64 = 4096;
const ADDRESS: u64 = 0x000F_FFFF_FFFF_F000;

/// Whose page tables they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// Intel's second-stage tables: bits 0 and 1 allow reads and writes, at
    /// every level.
    Vtd,
    /// AMD's: a present bit (0), the level of the table an entry points to
    /// (bits 11:9, 0 for a page), and IR and IW (61 and 62), which count at
    /// every level.
    AmdVi,
}

impl Format {
    /// Of an entry that points to the table one level down, itself at
    /// `level` (0 is the last).
    fn table(self, level: u8) -> u64 {
        match self {
            Format::Vtd => 0b11,
            Format::AmdVi => u64::from(level) << 9 | 0b11 << 61 | 1,
        }
    }
    /// Of a page's entry.
    fn page(self, write: bool) -> u64 {
        match self {
            Format::Vtd => 1 | u64::from(write) << 1,
            Format::AmdVi => 1 | 1 << 61 | u64::from(write) << 62,
        }
    }
}

#[derive(Debug)]
pub struct Domain {
    pub id: u16,
    top: u64,
    levels: u8,
    /// Addresses below this can be mapped.
    end: u64,
    format: Format,
    /// Intel in scalable mode: its PASID directory, once a device is in it.
    pub(crate) directory: Option<u64>,
}

impl Domain {
    /// Nothing mapped. `levels` deep, for addresses below `end`.
    pub(crate) fn new(
        mem: &mut impl Memory,
        id: u16,
        format: Format,
        levels: u8,
        end: u64,
    ) -> Result<Domain, Refused> {
        Ok(Domain {
            id,
            top: mem.page().ok_or(Refused::Memory)?,
            levels,
            end,
            format,
            directory: None,
        })
    }

    pub fn top(&self) -> u64 {
        self.top
    }

    pub fn levels(&self) -> u8 {
        self.levels
    }

    /// Addresses from here on can't be mapped.
    pub fn end(&self) -> u64 {
        self.end
    }

    fn slot(table: u64, at: u64, level: u8) -> u64 {
        table + 8 * (at >> (12 + 9 * u32::from(level)) & 0x1FF)
    }

    /// The last-level entry for `at`, with the tables above it made.
    fn entry(&self, mem: &mut impl Memory, at: u64) -> Result<u64, Refused> {
        let mut table = self.top;
        for level in (1..self.levels).rev() {
            let slot = Self::slot(table, at, level);
            let old = mem.read(slot);
            table = if old != 0 {
                old & ADDRESS
            } else {
                let new = mem.page().ok_or(Refused::Memory)?;
                mem.write(slot, new | self.format.table(level));
                new
            };
        }
        Ok(Self::slot(table, at, 0))
    }

    /// Let devices reach the page at `phys` under the address `at`. Refused
    /// if something is mapped there already.
    pub fn map(
        &self,
        mem: &mut impl Memory,
        at: u64,
        phys: u64,
        write: bool,
    ) -> Result<(), Refused> {
        if !at.is_multiple_of(PAGE) || at >= self.end || phys & !ADDRESS != 0 {
            return Err(Refused::Range);
        }
        let entry = self.entry(mem, at)?;
        if mem.read(entry) != 0 {
            return Err(Refused::Taken);
        }
        mem.write(entry, phys | self.format.page(write));
        Ok(())
    }

    /// Map whole pages to themselves. Ranges may overlap: a page can be
    /// written if any range with it can.
    pub(crate) fn map_same(&self, mem: &mut impl Memory, r: Range) -> Result<(), Refused> {
        for page in r.first / PAGE..=r.last / PAGE {
            let entry = self.entry(mem, page * PAGE)?;
            let old = mem.read(entry);
            mem.write(entry, old | (page * PAGE) | self.format.page(r.write));
        }
        Ok(())
    }

    /// Can ranges be mapped to themselves here?
    pub(crate) fn holds(end: u64, ranges: &[Range]) -> Result<(), Refused> {
        if ranges.iter().any(|r| r.last < r.first || r.last >= end) {
            return Err(Refused::Range);
        }
        Ok(())
    }

    /// Nothing is under `at` any more, for requests that look it up from now
    /// on. The page that was there, if any.
    pub fn unmap(&self, mem: &mut impl Memory, at: u64) -> Option<u64> {
        if at >= self.end {
            return None;
        }
        let mut table = self.top;
        for level in (1..self.levels).rev() {
            table = mem.read(Self::slot(table, at, level)) & ADDRESS;
            if table == 0 {
                return None;
            }
        }
        let entry = Self::slot(table, at, 0);
        let old = mem.read(entry);
        mem.write(entry, 0);
        (old != 0).then_some(old & ADDRESS)
    }
}
