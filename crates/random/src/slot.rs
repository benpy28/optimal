//! Where the kernel's image goes.
//!
//! The image moves by whole 2 MiB, inside one 512 GiB slot of the top-level
//! page table, and never across a 1 GiB line, so that one page directory
//! reaches all of it.

use crate::Generator;

const MIB2: u64 = 2 << 20;
/// Entries of a page table, and so the 2 MiB steps in 1 GiB and the 1 GiB
/// steps in the slot.
const ENTRIES: u64 = 512;

/// A place in the slot: entry `gib` of its page directory pointer table, and
/// from entry `first` of that one's page directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub gib: u64,
    pub first: u64,
}

impl Place {
    /// How far into the slot that is.
    pub fn offset(&self) -> u64 {
        (self.gib * ENTRIES + self.first) * MIB2
    }
}

/// How many places there are for an image that touches `steps` pieces of
/// 2 MiB.
pub fn places(steps: u64) -> u64 {
    if steps == 0 || steps > ENTRIES {
        return 0;
    }
    ENTRIES * (ENTRIES - steps + 1)
}

/// One of them, each equally likely. None if the image is too big for any.
pub fn pick(random: &mut Generator, steps: u64) -> Option<Place> {
    let n = places(steps);
    if n == 0 {
        return None;
    }
    let place = random.below(n);
    let in_gib = n / ENTRIES;
    Some(Place {
        gib: place / in_gib,
        first: place % in_gib,
    })
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn how_many_places() {
        assert_eq!(places(0), 0);
        assert_eq!(places(1), 512 * 512);
        assert_eq!(places(2), 512 * 511);
        assert_eq!(places(512), 512);
        assert_eq!(places(513), 0);
        // What design/boot.md promises, up to an image of 768 MiB.
        assert!(places(384) >= 1 << 16);
    }

    #[test]
    fn offsets() {
        let at = |gib, first| Place { gib, first }.offset();
        assert_eq!(at(0, 0), 0);
        assert_eq!(at(0, 3), 6 << 20);
        assert_eq!(at(5, 1), (5 << 30) + (2 << 20));
        assert_eq!(at(511, 511), (512 << 30) - (2 << 20));
    }

    /// Few enough places to see every one, and no other.
    #[test]
    fn every_place_is_picked_and_fits() {
        let mut g = Generator::fixed([3; 32]);
        let mut seen = BTreeSet::new();
        for _ in 0..30_000 {
            let p = pick(&mut g, 510).unwrap();
            assert!(p.gib < 512 && p.first + 510 <= 512, "{p:?}");
            seen.insert((p.gib, p.first));
        }
        assert_eq!(seen.len(), 512 * 3);
        assert_eq!(pick(&mut g, 0), None);
        assert_eq!(pick(&mut g, 513), None);
    }
}
