//! AMD microcode containers: a magic number, an equivalence table (which
//! CPUID signatures use which patch ID), then patches.

use crate::cpu::family;
use crate::intel::Match;
use crate::{dword, sum};

/// "DMA\0" as a little-endian dword.
pub const MAGIC: u32 = 0x0041_4D44;
const TABLE_SECTION: u32 = 0;
const PATCH_SECTION: u32 = 1;
const TABLE_ENTRY: usize = 16;
/// A section's type and length.
const SECTION: usize = 8;
/// The patch header.
const HEADER: usize = 64;

/// A container's equivalence table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Table<'a>(&'a [u8]);

impl<'a> Table<'a> {
    /// The table of the container at the start of `b`, and the length of
    /// everything up to its first patch.
    pub fn parse(b: &'a [u8]) -> Option<(Table<'a>, usize)> {
        if dword(b, 0)? != MAGIC || dword(b, 4)? != TABLE_SECTION {
            return None;
        }
        let len = dword(b, 8)? as usize;
        if !len.is_multiple_of(TABLE_ENTRY) {
            return None;
        }
        let rest = &b[4 + SECTION..];
        Some((Table(rest.get(..len)?), 4 + SECTION + len))
    }

    /// Does the table say `signature` uses patches marked `id`? An
    /// all-zero entry ends the table.
    fn pairs(&self, signature: u32, id: u16) -> bool {
        self.0
            .chunks(TABLE_ENTRY)
            .map(|e| (dword(e, 0), dword(e, 12)))
            .take_while(|&(s, _)| s != Some(0))
            .any(|(s, i)| s == Some(signature) && i.map(|i| i as u16) == Some(id))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Patch<'a> {
    table: Table<'a>,
    bytes: &'a [u8],
}

impl<'a> Patch<'a> {
    /// The patch section at the start of `b`, in a container with `table`,
    /// and the section's length.
    pub fn parse(b: &'a [u8], table: Table<'a>) -> Option<(Patch<'a>, usize)> {
        if dword(b, 0)? != PATCH_SECTION {
            return None;
        }
        let len = dword(b, 4)? as usize;
        if len < HEADER {
            return None;
        }
        let bytes = b[SECTION..].get(..len)?;
        Some((Patch { table, bytes }, SECTION + len))
    }

    fn field(&self, at: usize) -> u32 {
        dword(self.bytes, at).unwrap_or(0)
    }

    /// The patch level the CPU reports once it runs this patch.
    pub fn revision(&self) -> u32 {
        self.field(4)
    }

    /// What the CPU is given the address of: the patch, header included.
    pub fn data(&self) -> &'a [u8] {
        self.bytes
    }

    /// The lowest patch level a CPU must already run to accept this one
    /// (0: any). Since AMD-SB-7033 newer patches need firmware with the
    /// fixed signature check, so AMD ships two for some processors. In the
    /// patches of family 17h on, the level is in the dword that holds the
    /// data's checksum in older ones; it equals the "minimum base ucode
    /// version" of AMD's README for every patch that has one.
    pub fn base(&self, signature: u32) -> u32 {
        if family(signature) >= 0x17 {
            self.field(12)
        } else {
            0
        }
    }

    pub fn matches(&self, signature: u32) -> Match {
        if !self.table.pairs(signature, self.field(24) as u16) {
            return Match::No;
        }
        // A northbridge or southbridge ID ties the patch to a chipset;
        // none that AMD publishes has one, so it is refused, not guessed.
        let any_chipset = self.field(16) == 0 && self.field(20) == 0;
        // Families 10h to 12h fill in the checksum; 0 means there is none.
        let checksum = self.field(12);
        let sum_good =
            family(signature) >= 0x17 || checksum == 0 || checksum == sum(&self.bytes[HEADER..]);
        if any_chipset && sum_good {
            Match::Yes
        } else {
            Match::Damaged
        }
    }
}
