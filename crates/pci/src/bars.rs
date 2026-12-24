//! Memory BARs (PCI 3.0 section 6.2.5.1), read and never written: a BAR's
//! size can only be found by writing all ones to it, which moves a device
//! that may be in use (the screen's, above all).
//!
//! So only bases are known, and [`Bases::holds`] answers from them. A
//! BAR's base is a multiple of its size, and devices' ranges do not
//! overlap, which bounds each BAR well enough to tell an address in a
//! device from one in RAM: PC chipsets put RAM and devices apart, with
//! devices above RAM on either side of 4 GiB.

use alloc::vec::Vec;

use crate::header::Layout;

/// The first BAR's offset; the rest follow.
const FIRST: u16 = 0x10;

/// The bases of memory BARs, of any number of functions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bases(Vec<u64>);

impl Bases {
    /// Add one function's. `read` reads a dword of its configuration
    /// space. BARs firmware left at 0 are not set up and are left out.
    pub fn add(&mut self, layout: Layout, mut read: impl FnMut(u16) -> u32) {
        let count = match layout {
            Layout::General => 6,
            Layout::Bridge => 2,
            // One, of a CardBus bridge's own registers; and none known.
            Layout::CardBus => 1,
            Layout::Reserved(_) => 0,
        };
        let mut n = 0;
        while n < count {
            let low = read(FIRST + 4 * n);
            n += 1;
            // Bit 0: I/O space. Bits 2:1: 10b is a 64-bit BAR, whose upper
            // half is in the next slot. Bits 3:0 are not address.
            if low & 1 != 0 {
                continue;
            }
            let mut base = u64::from(low & !0xF);
            if low & 0b110 == 0b100 && n < count {
                base |= u64::from(read(FIRST + 4 * n)) << 32;
                n += 1;
            }
            if base != 0 {
                self.0.push(base);
            }
        }
    }

    /// Is `address` in a device's memory? It is if the nearest BAR at or
    /// below it could reach it: a BAR is no larger than the largest power
    /// of two its base is a multiple of.
    pub fn holds(&self, address: u64) -> bool {
        self.0
            .iter()
            .filter(|&&b| b <= address)
            .max()
            .is_some_and(|&b| address - b < 1 << b.trailing_zeros())
    }
}
