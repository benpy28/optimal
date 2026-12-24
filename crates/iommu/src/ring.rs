//! The memory rings software and a unit pass entries through: commands
//! (software writes at the tail, the unit reads at the head) and event
//! logs (the other way round). Both vendors' head and tail registers hold
//! byte offsets from the ring's start, and a ring whose head and tail are
//! equal is empty, so one slot always stays unused.
//!
//! The unit's own offset comes out of a register, so it is checked: one
//! that is not a slot of the ring is refused, never used as an address.

/// The unit's register does not hold the offset of a slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadOffset(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ring {
    bytes: u64,
    entry: u64,
    /// The offset software owns.
    own: u64,
}

impl Ring {
    fn new(bytes: u64, entry: u64) -> Option<Ring> {
        (bytes.is_power_of_two() && entry.is_power_of_two() && bytes >= 2 * entry).then_some(Ring {
            bytes,
            entry,
            own: 0,
        })
    }
    fn check(&self, offset: u64) -> Result<u64, BadOffset> {
        if offset < self.bytes && offset.is_multiple_of(self.entry) {
            Ok(offset)
        } else {
            Err(BadOffset(offset))
        }
    }
    fn next(&self) -> u64 {
        (self.own + self.entry) % self.bytes
    }
}

/// A ring software writes: commands to a unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Commands(Ring);

impl Commands {
    /// An empty ring of `bytes`, with entries of `entry` bytes, whose head
    /// and tail registers are both 0. `None` unless both are powers of two
    /// with room for two entries.
    pub fn new(bytes: u64, entry: u64) -> Option<Commands> {
        Ring::new(bytes, entry).map(Commands)
    }
    /// Take the next slot, given the unit's head register: the offset to
    /// write the entry at, or `None` if the ring is full. The unit sees the
    /// entry only once its tail register is set to [`Commands::tail`].
    pub fn push(&mut self, head: u64) -> Result<Option<u64>, BadOffset> {
        let head = self.0.check(head)?;
        let next = self.0.next();
        if next == head {
            return Ok(None);
        }
        Ok(Some(core::mem::replace(&mut self.0.own, next)))
    }
    /// The value for the tail register.
    pub fn tail(&self) -> u64 {
        self.0.own
    }
}

/// A ring the unit writes: its event log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Log(Ring);

impl Log {
    /// As [`Commands::new`].
    pub fn new(bytes: u64, entry: u64) -> Option<Log> {
        Ring::new(bytes, entry).map(Log)
    }
    /// The offset of the oldest unread entry, given the unit's tail
    /// register, or `None` if there is none.
    pub fn unread(&self, tail: u64) -> Result<Option<u64>, BadOffset> {
        let tail = self.0.check(tail)?;
        Ok((tail != self.0.own).then_some(self.0.own))
    }
    /// Give the slot [`Log::unread`] named back to the unit, once its
    /// contents are copied out: returns the value for the head register.
    pub fn release(&mut self) -> u64 {
        self.0.own = self.0.next();
        self.0.own
    }
}
