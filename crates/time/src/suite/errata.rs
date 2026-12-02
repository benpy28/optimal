use crate::errata::*;

fn sig(family: u16, model: u8, stepping: u8) -> Signature {
    Signature {
        family,
        model,
        stepping,
    }
}

#[test]
fn signature_hand_worked() {
    // Core i7-4770 (Haswell): 000306C3h. Ext model 3, family 6, model C,
    // stepping 3: model 3Ch.
    assert_eq!(Signature::decode(0x0003_06C3), sig(6, 0x3C, 3));
    // Xeon Skylake-SP stepping 4: 00050654h, model 55h.
    assert_eq!(Signature::decode(0x0005_0654), sig(6, 0x55, 4));
    // Kaby Lake desktop: 000906E9h, model 9Eh stepping 9.
    assert_eq!(Signature::decode(0x0009_06E9), sig(6, 0x9E, 9));
    // Zen 3: 00A20F10h. Base family F plus ext family A is 19h; family
    // 0Fh also takes the extended model: 21h.
    assert_eq!(Signature::decode(0x00A2_0F10), sig(0x19, 0x21, 0));
    // Pentium 4: 00000F29h.
    assert_eq!(Signature::decode(0x0000_0F29), sig(0xF, 2, 9));
    // Family 5 ignores the extended model; family 6 ignores the extended
    // family; bits 31:28 and 15:12 (reserved, processor type) mean nothing.
    assert_eq!(Signature::decode(0x0001_0543), sig(5, 4, 3));
    assert_eq!(Signature::decode(0xFFF0_F6C3), sig(6, 0x0C, 3));
    assert_eq!(Signature::decode(0xF00F_F6C3), sig(6, 0xFC, 3));
    // Every extended field at its maximum on family 0Fh.
    assert_eq!(Signature::decode(0x0FFF_0FFF), sig(0xF + 0xFF, 0xFF, 0xF));
}

#[test]
fn intel_is_genuineintel_only() {
    let (b, c, d) = (0x756E_6547, 0x6C65_746E, 0x4965_6E69);
    assert!(intel(b, c, d));
    assert!(!intel(b ^ 1, c, d));
    assert!(!intel(b, c ^ 1, d));
    assert!(!intel(b, c, d ^ 1));
    // The words in the wrong registers (EBX, ECX, EDX order) are not it.
    assert!(!intel(b, d, c));
    // "AuthenticAMD".
    assert!(!intel(0x6874_7541, 0x444D_4163, 0x6974_6E65));
}

#[test]
fn microcode_revision_is_the_high_half() {
    assert_eq!(microcode_revision(0x0000_0022_0000_0000), 0x22);
    assert_eq!(microcode_revision(0x0000_0001_FFFF_FFFF), 1);
    assert_eq!(microcode_revision(0xFFFF_FFFF_0000_0000), u32::MAX);
    assert_eq!(microcode_revision(0x0000_0000_FFFF_FFFF), 0);
}

/// The table written out again by hand, one line per (model, steppings).
fn expected(model: u8, stepping: u8) -> Fix {
    use Fix::*;
    match (model, stepping) {
        (0x3C, _) => Microcode(0x22),
        (0x45, _) => Microcode(0x20),
        (0x46, _) => Microcode(0x17),
        (0x3F, 2) => Microcode(0x3A),
        (0x3F, 4) => Microcode(0x0F),
        (0x3F, _) => Unknown,
        (0x3D, _) => Microcode(0x25),
        (0x47, _) => Microcode(0x17),
        (0x4F, _) => Microcode(0x0B00_0020),
        (0x56, 2) => Microcode(0x11),
        (0x56, 3) => Microcode(0x0700_000E),
        (0x56, 4) => Microcode(0x0F00_000C),
        (0x56, 5) => Microcode(0x0E00_0003),
        (0x56, _) => Unknown,
        (0x55, 3) => Microcode(0x0100_0136),
        (0x55, 4) => Microcode(0x0200_0014),
        (0x55, 5..) => NotNeeded,
        (0x55, _) => Unknown,
        (0x4E | 0x5E, _) => Microcode(0xB2),
        (0x8E | 0x9E, _) => Microcode(0x52),
        _ => NotNeeded,
    }
}

#[test]
fn fix_matches_the_table_for_every_family_6_signature() {
    for model in 0..=u8::MAX {
        for stepping in 0..=0xF {
            assert_eq!(
                fix(sig(6, model, stepping)),
                expected(model, stepping),
                "model {model:#x} stepping {stepping}"
            );
        }
    }
}

#[test]
fn other_families_are_not_affected() {
    for family in [0, 5, 7, 0xF, 0x19, 0x10E] {
        for model in [0x3C, 0x55, 0x56, 0x9E] {
            for stepping in 0..=0xF {
                assert_eq!(fix(sig(family, model, stepping)), Fix::NotNeeded);
            }
        }
    }
}

fn never() -> u32 {
    panic!("the microcode revision must not be read here")
}

#[test]
fn deadline_hand_worked() {
    let haswell = sig(6, 0x3C, 3);
    let skx4 = sig(6, 0x55, 4);
    let hsx3 = sig(6, 0x3F, 3);
    // Not Intel: never read MSR 8Bh, whatever the signature says.
    assert_eq!(deadline(false, false, haswell, never), Deadline::Usable);
    assert_eq!(deadline(false, true, haswell, never), Deadline::Usable);
    // A hypervisor's timer: not judged, MSR 8Bh not read.
    assert_eq!(deadline(true, true, haswell, never), Deadline::Emulated);
    assert_eq!(deadline(true, true, hsx3, never), Deadline::Emulated);
    // Unaffected models and silicon-fixed steppings: MSR 8Bh not read.
    assert_eq!(
        deadline(true, false, sig(6, 0x3A, 9), never),
        Deadline::Usable
    );
    assert_eq!(
        deadline(true, false, sig(6, 0x55, 7), never),
        Deadline::Usable
    );
    // At the fixed revision and past it: usable. One below: not.
    assert_eq!(deadline(true, false, haswell, || 0x22), Deadline::Usable);
    assert_eq!(deadline(true, false, haswell, || 0x23), Deadline::Usable);
    assert_eq!(
        deadline(true, false, haswell, || 0x21),
        Deadline::Erratum {
            sig: haswell,
            fix: Fix::Microcode(0x22),
            running: 0x21
        }
    );
    // QEMU's default revision is 1.
    assert_eq!(
        deadline(true, false, skx4, || 1),
        Deadline::Erratum {
            sig: skx4,
            fix: Fix::Microcode(0x0200_0014),
            running: 1
        }
    );
    assert_eq!(
        deadline(true, false, skx4, || 0x0200_0014),
        Deadline::Usable
    );
    // No known fix: refused even at the highest revision.
    assert_eq!(
        deadline(true, false, hsx3, || u32::MAX),
        Deadline::Erratum {
            sig: hsx3,
            fix: Fix::Unknown,
            running: u32::MAX
        }
    );
}
