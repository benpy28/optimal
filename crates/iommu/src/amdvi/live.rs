//! Changing device table entries a unit may be reading (design/drivers.md,
//! "Multi-word entries").
//!
//! The unit reads an entry half by half, and remembers it until it is told
//! to forget it. An entry that is not valid lets DMA through, so an entry is
//! never cleared: it blocks until it has its new contents.

/// The half of an entry about DMA, and the one about interrupts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Half {
    Dma,
    Interrupts,
}

/// A table in use, and the unit that uses it.
pub trait InUse {
    type Error;
    /// Write half an entry, which the unit sees whole, old or new.
    fn put(&mut self, id: u64, half: Half, value: [u64; 2]);
    /// Make the unit forget the entries of `ids`, and wait until it has.
    fn forget(&mut self, ids: &[u64]) -> Result<(), Self::Error>;
}

/// Give the entries of `ids` new contents, whatever they held: `new` says
/// what, the DMA half first. In between they hold `blocked`, so that the
/// unit never uses the new DMA half with the old interrupt half, or the
/// other way round.
pub fn replace<U: InUse>(
    unit: &mut U,
    ids: &[u64],
    blocked: [[u64; 2]; 2],
    new: impl Fn(u64) -> [[u64; 2]; 2],
) -> Result<(), U::Error> {
    for id in ids {
        unit.put(*id, Half::Dma, blocked[0]);
        unit.put(*id, Half::Interrupts, blocked[1]);
    }
    unit.forget(ids)?;
    for id in ids {
        unit.put(*id, Half::Interrupts, new(*id)[1]);
    }
    unit.forget(ids)?;
    for id in ids {
        unit.put(*id, Half::Dma, new(*id)[0]);
    }
    unit.forget(ids)
}
