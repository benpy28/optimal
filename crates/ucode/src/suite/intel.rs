use super::make::{fix, intel, put};
use crate::cpu::*;
use crate::intel::{Match, Update};

const SIG: u32 = 0x0003_06C3;

#[test]
fn vendors() {
    // "Genu" "ineI" "ntel"; "Auth" "enti" "cAMD".
    let v = |s: &[u8; 12]| {
        let w = |i: usize| u32::from_le_bytes(s[i..i + 4].try_into().unwrap());
        vendor(w(0), w(8), w(4))
    };
    assert_eq!(v(b"GenuineIntel"), Some(Vendor::Intel));
    assert_eq!(v(b"AuthenticAMD"), Some(Vendor::Amd));
    assert_eq!(v(b"HygonGenuine"), None);
    assert_eq!(
        vendor(0x756E_6547, 0x6C65_746E, 0x4965_6E69),
        Some(Vendor::Intel)
    );
}

#[test]
fn families() {
    // Haswell 06-3C-03; Zen 2 87_0F10h: Fh + 8h = 17h; K8: Fh.
    assert_eq!(family(0x0003_06C3), 6);
    assert_eq!(family(0x0087_0F10), 0x17);
    assert_eq!(family(0x0002_0FB1), 0xF);
    // The extended family only counts when the base family is Fh.
    assert_eq!(family(0x0FF0_0600), 6);
}

#[test]
fn platform_bits() {
    assert_eq!(platform_bit(0), 1);
    assert_eq!(platform_bit(1 << 50), 2);
    assert_eq!(platform_bit(7 << 50), 0x80);
    // Bits 53 and 49 are not part of the field.
    assert_eq!(platform_bit((1 << 53) | (1 << 49) | (4 << 50)), 0x10);
}

#[test]
fn intel_revisions_are_signed_and_amd_ones_are_not() {
    let i = Cpu::Intel {
        signature: SIG,
        platform: 1,
    };
    let a = Cpu::Amd {
        signature: 0x0087_0F10,
    };
    assert!(i.newer(2, 1) && !i.newer(1, 1) && !i.newer(1, 2));
    assert!(i.newer(1, 0x8000_0005) && !i.newer(0x8000_0005, 1));
    assert!(a.newer(2, 1) && !a.newer(1, 1) && a.newer(0x8000_0005, 1));
    assert_eq!((i.alignment(), a.alignment()), (16, 4096));
}

#[test]
fn one_update_field_by_field() {
    let b = intel(0x28, SIG, 0x32, 2000, &[]);
    let u = Update::parse(&b).unwrap();
    assert_eq!((u.size(), u.revision()), (2048, 0x28));
    assert_eq!(u.data(), &b[48..2048]);
    assert_eq!(u.matches(SIG, 0x02), Match::Yes);
    assert_eq!(u.matches(SIG, 0x20), Match::Yes);
    assert_eq!(u.matches(SIG, 0x04), Match::No);
    assert_eq!(u.matches(SIG + 1, 0x02), Match::No);
}

#[test]
fn a_zero_data_size_means_2000_bytes_whatever_the_total_says() {
    let mut b = intel(1, SIG, 1, 2000, &[]);
    put(&mut b, 28, 0);
    put(&mut b, 32, 0);
    fix(&mut b, 0, 2048, 16);
    b.extend([0xAA; 100]);
    let u = Update::parse(&b).unwrap();
    assert_eq!((u.size(), u.data().len()), (2048, 2000));
    assert_eq!(u.matches(SIG, 1), Match::Yes);
}

#[test]
fn sizes_that_make_no_sense_are_refused() {
    let good = intel(1, SIG, 1, 2000, &[]);
    let with = |at, v| {
        let mut b = good.clone();
        put(&mut b, at, v);
        Update::parse(&b).is_some()
    };
    assert!(with(4, 9));
    assert!(!with(0, 2), "header version");
    assert!(!with(28, 1998), "data not whole dwords");
    assert!(!with(28, 2004), "data past the total");
    assert!(!with(28, 0xFFFF_FFFC), "data far past the total");
    assert!(!with(32, 2044), "total not whole KiB");
    assert!(!with(32, 3072), "total past the blob");
    assert!(!with(32, 0), "no total");
    for cut in [0, 3, 31, 35, 47, 2047] {
        assert_eq!(Update::parse(&good[..cut]), None, "cut to {cut}");
    }
}

// 48 + 1956 + 20 + 2 * 12 = 2048.
const EXT: &[(u32, u32)] = &[(0x0004_0651, 0x72), (0x0003_06F2, 0x6F)];

#[test]
fn extended_signatures_match_too() {
    let b = intel(5, SIG, 1, 1956, EXT);
    let u = Update::parse(&b).unwrap();
    assert_eq!(u.data().len(), 1956);
    assert_eq!(u.matches(SIG, 1), Match::Yes);
    assert_eq!(u.matches(0x0004_0651, 2), Match::Yes);
    assert_eq!(u.matches(0x0003_06F2, 0x40), Match::Yes);
    // Right signature, wrong platform; and flags from another entry.
    assert_eq!(u.matches(0x0004_0651, 1), Match::No);
    assert_eq!(u.matches(0x0003_06F2, 0x10), Match::No);
}

#[test]
fn damage_is_caught_for_a_match_and_ignored_otherwise() {
    let good = intel(5, SIG, 1, 1956, EXT);
    // Every kind of byte: header, data, table header, table entry.
    for at in [4, 9, 16, 20, 36, 48, 1000, 2003, 2004 + 4, 2004 + 8, 2047] {
        let mut b = good.clone();
        b[at] ^= 0x10;
        let u = Update::parse(&b).unwrap();
        assert_eq!(u.matches(SIG, 1), Match::Damaged, "byte {at}");
        assert_eq!(u.matches(0xF00, 1), Match::No, "byte {at}");
    }
}

#[test]
fn an_unknown_loader_revision_is_refused_with_good_sums() {
    let mut b = intel(5, SIG, 1, 2000, &[]);
    put(&mut b, 20, 2);
    fix(&mut b, 0, 2048, 16);
    assert_eq!(Update::parse(&b).unwrap().matches(SIG, 1), Match::Damaged);
}

#[test]
fn a_table_that_does_not_sum_is_refused_when_the_whole_does() {
    let mut b = intel(5, SIG, 1, 1956, EXT);
    put(&mut b, 2004 + 8, 7);
    fix(&mut b, 0, 2048, 48);
    assert_eq!(Update::parse(&b).unwrap().matches(SIG, 1), Match::Damaged);
}

#[test]
fn an_entry_whose_own_checksum_is_wrong_is_refused() {
    // Entry 0's checksum off by one, made up for in the table's.
    let mut b = intel(5, SIG, 1, 1956, EXT);
    b[2004 + 20 + 8] ^= 1;
    fix(&mut b, 2004, 2048, 2004 + 4);
    let u = Update::parse(&b).unwrap();
    assert_eq!(u.matches(0x0004_0651, 2), Match::Damaged);
    assert_eq!(u.matches(0x0003_06F2, 0x40), Match::Yes);
    assert_eq!(u.matches(SIG, 1), Match::Yes);
}

#[test]
fn a_table_count_past_the_end_reads_only_what_is_there() {
    for count in [3, u32::MAX] {
        let mut b = intel(5, SIG, 1, 1956, EXT);
        put(&mut b, 2004, count);
        fix(&mut b, 2004, 2048, 2004 + 4);
        let u = Update::parse(&b).unwrap();
        assert_eq!(u.matches(0x0003_06F2, 0x40), Match::Yes);
        assert_eq!(u.matches(0xF00, 1), Match::No);
    }
}

#[test]
fn padding_after_the_table_is_not_an_entry() {
    // Count 1: the second entry is padding. It still counts in the
    // whole's sum but not in the table's.
    let mut b = intel(5, SIG, 1, 1956, EXT);
    put(&mut b, 2004, 1);
    fix(&mut b, 2004, 2004 + 32, 2004 + 4);
    fix(&mut b, 0, 2048, 48);
    let u = Update::parse(&b).unwrap();
    assert_eq!(u.matches(0x0004_0651, 2), Match::Yes);
    assert_eq!(u.matches(0x0003_06F2, 0x40), Match::No);
}
