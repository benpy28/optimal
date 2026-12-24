//! What an interrupt message a unit lets through becomes, for both
//! vendors.

/// An interrupt for one CPU, by its APIC ID (physical destination).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interrupt {
    pub deliver: Deliver,
    /// Level-triggered: only I/O APIC pins are.
    pub level: bool,
    pub apic_id: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Deliver {
    /// On this vector.
    Fixed(u8),
    Nmi,
}

impl Interrupt {
    /// The vector field and whether it is an NMI (which has none). `None`
    /// for the vectors of CPU exceptions, which no device may raise.
    pub(crate) fn vector(self) -> Option<(u8, bool)> {
        match self.deliver {
            Deliver::Fixed(v) => (v >= 0x20).then_some((v, false)),
            Deliver::Nmi => Some((0, true)),
        }
    }
    /// The destination as an 8-bit APIC ID. FFh would be every CPU.
    pub(crate) fn short_id(self) -> Option<u8> {
        u8::try_from(self.apic_id).ok().filter(|id| *id != 0xFF)
    }
}
