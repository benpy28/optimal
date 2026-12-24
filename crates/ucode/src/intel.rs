//! One Intel microcode update (SDM Vol. 3A, "Microcode Update").

use crate::{dword, sum};

/// Header size; the update data follows it.
pub const HEADER: usize = 48;
/// Header version and loader revision this code knows.
const VERSION: u32 = 1;
/// The extended signature table's header and entry sizes.
const EXT_HEADER: usize = 20;
const EXT_ENTRY: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Update<'a> {
    /// The whole update: header, data and any extended signature table.
    bytes: &'a [u8],
    data_size: usize,
}

/// What an update says about one processor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Match {
    No,
    Yes,
    /// It names the processor but cannot be used: a wrong checksum, or it
    /// needs a loader sequence this code does not know.
    Damaged,
}

impl<'a> Update<'a> {
    /// The update at the start of `b`, or None if its sizes make no sense
    /// or run past the end. Only the header is read.
    pub fn parse(b: &'a [u8]) -> Option<Update<'a>> {
        if dword(b, 0)? != VERSION {
            return None;
        }
        // A data size of 0 means 2000 bytes, 2048 in all.
        let (data, total) = match dword(b, 28)? {
            0 => (2000, 2048),
            d => (d as usize, dword(b, 32)? as usize),
        };
        if !data.is_multiple_of(4) || !total.is_multiple_of(1024) || total < data + HEADER {
            return None;
        }
        Some(Update {
            bytes: b.get(..total)?,
            data_size: data,
        })
    }

    pub fn size(&self) -> usize {
        self.bytes.len()
    }

    fn field(&self, at: usize) -> u32 {
        dword(self.bytes, at).unwrap_or(0)
    }

    pub fn revision(&self) -> u32 {
        self.field(4)
    }

    /// What the CPU is given the address of.
    pub fn data(&self) -> &'a [u8] {
        &self.bytes[HEADER..HEADER + self.data_size]
    }

    /// Is this update for that processor? The checksums are only worked
    /// out for one that names it, so a big blob is walked quickly.
    pub fn matches(&self, signature: u32, platform: u8) -> Match {
        let wanted = |sig, flags| sig == signature && flags & u32::from(platform) != 0;
        let (sig, flags) = (self.field(12), self.field(24));
        let own = wanted(sig, flags);

        let table = &self.bytes[HEADER + self.data_size..];
        let count = dword(table, 0).unwrap_or(0) as usize;
        let len = count
            .saturating_mul(EXT_ENTRY)
            .saturating_add(EXT_HEADER)
            .min(table.len());
        // An entry's checksum is the header's with the entry's signature
        // and flags in place of the header's own.
        let header_sum = sig.wrapping_add(flags).wrapping_add(self.field(16));
        let mut listed = false;
        let mut entries_good = true;
        for e in table[..len]
            .get(EXT_HEADER..)
            .unwrap_or(&[])
            .chunks(EXT_ENTRY)
        {
            if let (Some(s), Some(f)) = (dword(e, 0), dword(e, 4))
                && wanted(s, f)
            {
                listed = true;
                entries_good &= sum(e) == header_sum;
            }
        }
        if !own && !listed {
            return Match::No;
        }
        let good = self.field(20) == VERSION && sum(self.bytes) == 0 && sum(&table[..len]) == 0;
        if good && entries_good {
            Match::Yes
        } else {
            Match::Damaged
        }
    }
}
