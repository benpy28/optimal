//! Whether every CPU gives physical memory the same types (Intel SDM Vol. 3A
//! 12.11.8: in a multiprocessor system the MTRRs of all CPUs must agree, and
//! firmware sees to that; the AMD64 APM Vol. 2 7.7 asks for the same).
//!
//! The kernel reads the boot CPU's, compares each other CPU's as it starts,
//! and copies the boot CPU's over any that differ.

use alloc::vec::Vec;

/// IA32_MTRRCAP; exists if CPUID leaf 01h EDX bit 12 is set.
pub const CAP: u32 = 0xFE;
/// IA32_MTRR_DEF_TYPE: the enable bits and the type of the rest of memory.
pub const DEF_TYPE: u32 = 0x2FF;
const PHYS_BASE0: u32 = 0x200;
const VALID: u64 = 1 << 11;
const FIXED: [u32; 11] = [
    0x250, 0x258, 0x259, 0x268, 0x269, 0x26A, 0x26B, 0x26C, 0x26D, 0x26E, 0x26F,
];

/// Every MTRR a CPU with this IA32_MTRRCAP has besides [`DEF_TYPE`]: the
/// variable ones, a base and a mask each, then the fixed ones.
pub fn registers(cap: u64) -> Vec<u32> {
    // The MSR numbers leave room for 40 pairs.
    let pairs = (cap as u32 & 0xFF).min(40);
    let fixed = cap & (1 << 8) != 0;
    (PHYS_BASE0..PHYS_BASE0 + 2 * pairs)
        .chain(FIXED.into_iter().filter(|_| fixed))
        .collect()
}

/// One CPU's MTRRs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mtrrs {
    pub def_type: u64,
    /// (MSR, value), in the order of [`registers`].
    pub rest: Vec<(u32, u64)>,
}

impl Mtrrs {
    pub fn read(mut msr: impl FnMut(u32) -> u64) -> Mtrrs {
        let rest = registers(msr(CAP));
        Mtrrs {
            def_type: msr(DEF_TYPE),
            rest: rest.into_iter().map(|r| (r, msr(r))).collect(),
        }
    }

    /// Whether both CPUs have the same registers, so that one's values can be
    /// written to the other.
    pub fn same_shape(&self, other: &Mtrrs) -> bool {
        self.rest.len() == other.rest.len()
            && self.rest.iter().zip(&other.rest).all(|(a, b)| a.0 == b.0)
    }

    /// Whether they give all memory the same types. A pair that isn't valid
    /// does nothing, whatever else is in it.
    pub fn agrees(&self, other: &Mtrrs) -> bool {
        self.def_type == other.def_type && self.effective() == other.effective()
    }

    fn effective(&self) -> Vec<(u32, u64)> {
        let off = |at: u32| {
            let mask = at | 1;
            !FIXED.contains(&at) && self.rest.iter().any(|&(r, v)| r == mask && v & VALID == 0)
        };
        self.rest
            .iter()
            .copied()
            .filter(|&(r, _)| !off(r))
            .collect()
    }
}
