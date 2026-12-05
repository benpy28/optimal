//! The B2 floor variable `OptimalBootFloor` (DESIGN.md item 2, part 3): the
//! anti-rollback floor on machines without a TPM.
//!
//! It is a non-volatile UEFI variable with boot-services access only, under
//! Optimal Boot's vendor GUID. Without `RUNTIME_ACCESS` the OS can neither
//! read, write nor delete it, and any variable the OS creates under that
//! name must carry `RUNTIME_ACCESS`, so the loader accepts the attributes
//! `NON_VOLATILE | BOOTSERVICE_ACCESS` and nothing else.
//!
//! It is not a UEFI authenticated variable: the loader itself writes it at
//! the second stage of a floor raise, so the signing key would have to sit
//! on the machine, readable by the same pre-`ExitBootServices` code that
//! can already write a boot-services variable. A signature would add
//! nothing that the attribute check doesn't already give.
//!
//! Layout, 20 bytes:
//!
//! | offset | size | field                                          |
//! |--------|------|------------------------------------------------|
//! | 0      | 8    | magic `OPTFLR01`                               |
//! | 8      | 8    | the floor, a little-endian u64                 |
//! | 16     | 4    | CRC-32C of bytes 0..16, little-endian          |
//!
//! The CRC catches a damaged store (a torn write, worn flash), not an
//! attacker: anything that can write the variable can write a good CRC.

use crate::bootstate::crc32c;
use crate::svn::{Authority, NoAuthority};

pub const NAME: &str = "OptimalBootFloor";
pub const MAGIC: [u8; 8] = *b"OPTFLR01";
pub const LEN: usize = 20;
/// `EFI_VARIABLE_NON_VOLATILE | EFI_VARIABLE_BOOTSERVICE_ACCESS`.
pub const ATTRS: u32 = 0x1 | 0x2;

pub fn encode(floor: u64) -> [u8; LEN] {
    let mut b = [0u8; LEN];
    b[0..8].copy_from_slice(&MAGIC);
    b[8..16].copy_from_slice(&floor.to_le_bytes());
    let crc = crc32c(&b[..16]);
    b[16..20].copy_from_slice(&crc.to_le_bytes());
    b
}

/// The floor a stored value holds, if its size, magic and CRC are right.
pub fn decode(b: &[u8]) -> Option<u64> {
    if b.len() != LEN || b[0..8] != MAGIC {
        return None;
    }
    if crc32c(&b[..16]) != u32::from_le_bytes(b[16..20].try_into().unwrap()) {
        return None;
    }
    Some(u64::from_le_bytes(b[8..16].try_into().unwrap()))
}

/// What `GetVariable` gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Read<'a> {
    /// `EFI_NOT_FOUND`.
    Missing,
    /// Read whole, with these attributes.
    Present { attrs: u32, data: &'a [u8] },
    /// Any other failure (too big for the buffer, a device error).
    Failed,
}

/// The floor authority on a machine without a TPM. `recorded` is whether
/// the loader state records an SRK name (only a system that set a TPM up
/// writes one), so a missing variable on such a machine reads as a removed
/// or disabled TPM, as `tpmnv::authority` does with no TPM.
pub fn authority(read: Read, recorded: bool) -> Authority {
    match read {
        Read::Missing if recorded => Authority::None(NoAuthority::TpmCleared),
        Read::Missing => Authority::None(NoAuthority::NotSetUp),
        Read::Present { attrs, data } if attrs == ATTRS => match decode(data) {
            Some(v) => Authority::Variable(v),
            None => Authority::None(NoAuthority::VariableBad),
        },
        // Other attributes (above all RUNTIME_ACCESS, which anything the OS
        // creates carries) or an unreadable value: not written by the loader.
        Read::Present { .. } | Read::Failed => Authority::None(NoAuthority::VariableBad),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fuzzkit;
    use crate::svn::{self, Rule};

    // Worked by hand: floor 7 is 07 00 00 00 00 00 00 00 after the magic;
    // the CRC-32C of the 16 bytes "OPTFLR01" 07 00.. was computed with
    // scripts/bootstate.py's independent crc32c (`floor 7` writes it).
    const SEVEN: [u8; LEN] = [
        b'O', b'P', b'T', b'F', b'L', b'R', b'0', b'1', 7, 0, 0, 0, 0, 0, 0, 0, 0x37, 0x55, 0xdc,
        0x79,
    ];

    #[test]
    fn hand_worked_encoding() {
        assert_eq!(encode(7), SEVEN);
        assert_eq!(decode(&SEVEN), Some(7));
        assert_eq!(decode(&encode(0)), Some(0));
        assert_eq!(decode(&encode(u64::MAX)), Some(u64::MAX));
    }

    #[test]
    fn every_damaged_byte_and_bit_is_refused() {
        for i in 0..LEN {
            for bit in 0..8 {
                let mut b = SEVEN;
                b[i] ^= 1 << bit;
                assert_eq!(decode(&b), None, "byte {i} bit {bit}");
            }
        }
        assert_eq!(decode(&SEVEN[..LEN - 1]), None);
        let mut long = [0u8; LEN + 1];
        long[..LEN].copy_from_slice(&SEVEN);
        assert_eq!(decode(&long), None);
        assert_eq!(decode(&[]), None);
        // The magic of the loader state record is not this one.
        let mut other = SEVEN;
        other[0..8].copy_from_slice(b"OPTBST01");
        assert_eq!(decode(&other), None);
    }

    #[test]
    fn authority_outcomes() {
        let ok = Read::Present {
            attrs: ATTRS,
            data: &SEVEN,
        };
        assert_eq!(authority(ok, false), Authority::Variable(7));
        // A record of an SRK name never overrides a good variable.
        assert_eq!(authority(ok, true), Authority::Variable(7));
        assert_eq!(
            authority(Read::Missing, false),
            Authority::None(NoAuthority::NotSetUp)
        );
        assert_eq!(
            authority(Read::Missing, true),
            Authority::None(NoAuthority::TpmCleared)
        );
        assert_eq!(
            authority(Read::Failed, false),
            Authority::None(NoAuthority::VariableBad)
        );
        // Each attribute bit other than exactly NV | BS is refused:
        // RUNTIME_ACCESS (0x4), hardware error record (0x8), the
        // authenticated-write kinds (0x10, 0x20), append (0x40), and
        // dropping NV or BS.
        for attrs in [0x7, 0xb, 0x13, 0x23, 0x43, 0x1, 0x2, 0x0, 0x6, 0x83] {
            assert_eq!(
                authority(
                    Read::Present {
                        attrs,
                        data: &SEVEN
                    },
                    false
                ),
                Authority::None(NoAuthority::VariableBad),
                "attrs {attrs:#x}"
            );
        }
        let mut bad = SEVEN;
        bad[19] ^= 1;
        assert_eq!(
            authority(
                Read::Present {
                    attrs: ATTRS,
                    data: &bad
                },
                false
            ),
            Authority::None(NoAuthority::VariableBad)
        );
    }

    #[test]
    fn floors_from_the_variable() {
        // The variable sets the floor whatever the ESP holds; the built-in
        // minimum still wins when larger.
        let v = authority(
            Read::Present {
                attrs: ATTRS,
                data: &SEVEN,
            },
            false,
        );
        let f = svn::floor(1, v, Some(9));
        assert_eq!((f.value, f.rule), (7, Rule::Variable));
        assert!(!svn::admits(f, 6));
        assert!(svn::admits(f, 7));
        let f = svn::floor(8, v, Some(9));
        assert_eq!((f.value, f.rule), (8, Rule::BuiltIn));
        // A damaged variable: the newest config present.
        let f = svn::floor(1, Authority::None(NoAuthority::VariableBad), Some(5));
        assert_eq!(
            (f.value, f.rule),
            (5, Rule::HighestPresent(NoAuthority::VariableBad))
        );
    }

    #[test]
    fn fuzz_round_trip_and_damage() {
        fuzzkit::run("floorvar", 0xf1007, |rng| {
            let v = match rng.below(3) {
                0 => u64::MAX - rng.below(3),
                1 => rng.below(12),
                _ => rng.next(),
            };
            let b = encode(v);
            assert_eq!(decode(&b), Some(v));
            // Model: changing one byte is always refused (CRC-32C detects
            // every burst of up to 32 bits).
            let mut d = b;
            let i = rng.below(LEN as u64) as usize;
            d[i] ^= (rng.below(255) + 1) as u8;
            assert_eq!(decode(&d), None);
            // Random 20-byte values with the magic are refused unless the
            // CRC happens to match, which decode then agrees is well formed.
            let mut r = [0u8; LEN];
            r[0..8].copy_from_slice(&MAGIC);
            for x in &mut r[8..] {
                *x = rng.below(256) as u8;
            }
            let crc_ok = crc32c(&r[..16]).to_le_bytes() == r[16..20];
            assert_eq!(decode(&r).is_some(), crc_ok);
        });
    }
}
