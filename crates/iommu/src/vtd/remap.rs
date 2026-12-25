//! The interrupt remapping table (VT-d specification 4.1, chapters 5
//! and 9): 16-byte entries, which interrupt messages in the
//! remappable format name by their index.
//!
//! An entry that is not present blocks the messages that name it, so a
//! zeroed table blocks every interrupt. Each entry also says which
//! requester IDs may use it, so that a device can't raise an interrupt of
//! another one by naming its entry.

use crate::interrupt::Interrupt;
use crate::mem::Memory;
use crate::page_field;

pub const ENTRY_BYTES: u64 = 16;

/// The table address register's value for a table of `1 << order` entries
/// (`order` 1 to 16) at `phys`. `extended` (EIME) makes destinations 32-bit
/// x2APIC IDs, for units that have that. `None` if the register can't hold
/// it.
pub fn address_register(phys: u64, order: u8, extended: bool) -> Option<u64> {
    if !(1..=16).contains(&order) {
        return None;
    }
    Some(page_field(phys)? | u64::from(extended) << 11 | u64::from(order - 1))
}

/// Does a table address register's value have EIME set?
pub fn extended(register: u64) -> bool {
    register >> 11 & 1 != 0
}

/// Who may use an entry: the source ID its messages have to carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sender {
    /// Exactly this requester ID.
    Id(u16),
    /// Any function on these buses, first to last: what is behind a bridge
    /// that changes the IDs.
    Buses(u8, u8),
}

/// An entry that lets `sender` raise `i`. `None` if the destination does
/// not fit the table's format or the vector is a CPU exception's.
pub fn entry(i: Interrupt, sender: Sender, extended: bool) -> Option<[u64; 2]> {
    let (vector, nmi) = i.vector()?;
    let destination = if extended {
        // FFFFFFFFh would be every CPU.
        (i.apic_id != u32::MAX).then_some(i.apic_id)?
    } else {
        // An 8-bit ID goes in bits 47:40.
        u32::from(i.short_id()?) << 8
    };
    // Physical destination (DM, bit 2) and no redirection hint (bit 3):
    // exactly this CPU. Delivery mode (bits 7:5) is 0 fixed, 4 NMI.
    let mode = if nmi { 4 << 5 } else { 0 };
    let low =
        1 | u64::from(i.level) << 4 | mode | u64::from(vector) << 16 | u64::from(destination) << 32;
    // SVT (bits 83:82) 1 compares the whole ID (SQ, bits 81:80, 0); 2 its
    // bus with the range in the ID field.
    let high = match sender {
        Sender::Id(id) => 1 << 18 | u64::from(id),
        Sender::Buses(first, last) => 2 << 18 | u64::from(first) << 8 | u64::from(last),
    };
    Some([low, high])
}

/// A unit's table.
#[derive(Debug)]
pub struct Table {
    phys: u64,
    order: u8,
    extended: bool,
    /// Entries before this one belong to I/O APIC pins, one each.
    pins: u32,
}

impl Table {
    /// Of `1 << order` entries in zeroed memory at `phys`, the first `pins`
    /// kept for I/O APIC pins. `None` if the unit can't use that, or the
    /// pins don't fit.
    pub fn new(phys: u64, order: u8, extended: bool, pins: u32) -> Option<Table> {
        address_register(phys, order, extended)?;
        (pins <= 1 << order).then_some(Table {
            phys,
            order,
            extended,
            pins,
        })
    }

    /// For the table address register.
    pub fn register(&self) -> Option<u64> {
        address_register(self.phys, self.order, self.extended)
    }

    pub fn extended(&self) -> bool {
        self.extended
    }

    fn at(&self, index: u16) -> u64 {
        assert!(u32::from(index) < 1 << self.order);
        self.phys + ENTRY_BYTES * u64::from(index)
    }

    pub fn get(&self, mem: &impl Memory, index: u16) -> [u64; 2] {
        let at = self.at(index);
        [mem.read(at), mem.read(at + 8)]
    }

    /// Block an entry. The unit must be told to forget it before
    /// [`Table::fill`] gives it new contents. The other word stays till then:
    /// it says who may use the entry, and the unit may have read the old
    /// first word already.
    pub fn block(&self, mem: &mut impl Memory, index: u16) {
        mem.write(self.at(index), 0);
    }

    /// Fill in a blocked entry. The half with the present bit is written
    /// last, so the unit never sees half an entry that counts.
    pub fn fill(&self, mem: &mut impl Memory, index: u16, entry: [u64; 2]) {
        let at = self.at(index);
        mem.write(at + 8, entry[1]);
        mem.write(at, entry[0]);
    }

    /// A blocked entry that belongs to no I/O APIC pin.
    pub fn free(&self, mem: &impl Memory) -> Option<u16> {
        (self.pins..1 << self.order)
            .map(|n| n as u16)
            .find(|n| self.get(mem, *n)[0] == 0)
    }
}
