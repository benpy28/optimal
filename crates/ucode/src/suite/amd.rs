use super::make::{patch, put, table};
use crate::amd::{Patch, Table};
use crate::intel::Match;

const ZEN2: u32 = 0x0087_0F10;
const K10: u32 = 0x0010_0F43;

fn one(pairs: &[(u32, u16)], section: &[u8], sig: u32) -> Match {
    let t = table(pairs);
    let (t, _) = Table::parse(&t).unwrap();
    Patch::parse(section, t).unwrap().0.matches(sig)
}

#[test]
fn table_and_patch_field_by_field() {
    let b = table(&[(ZEN2, 0x8710), (K10, 0x1043)]);
    let (t, len) = Table::parse(&b).unwrap();
    assert_eq!(len, 12 + 48);
    let s = patch(0x0870_1034, 0x8710, 0x0870_1020, 100);
    let (p, plen) = Patch::parse(&s, t).unwrap();
    assert_eq!(plen, 8 + 64 + 100);
    assert_eq!(p.revision(), 0x0870_1034);
    assert_eq!(p.data(), &s[8..]);
    assert_eq!(p.matches(ZEN2), Match::Yes);
    assert_eq!(p.matches(K10), Match::No);
    assert_eq!(p.matches(0x0080_0F12), Match::No);
    // Family 17h on: a base level. Before: a checksum, so no base.
    assert_eq!(p.base(ZEN2), 0x0870_1020);
    assert_eq!(p.base(0x0070_0F01), 0);
}

#[test]
fn the_table_ends_at_an_empty_entry() {
    let pairs = [(K10, 0x1043), (0, 0), (ZEN2, 0x8710)];
    assert_eq!(one(&pairs, &patch(1, 0x8710, 0, 0), ZEN2), Match::No);
    assert_eq!(one(&pairs, &patch(1, 0x1043, 0, 0), K10), Match::Yes);
    assert_eq!(one(&pairs, &patch(1, 0, 0, 0), 0), Match::No);
}

#[test]
fn a_signature_may_be_paired_twice() {
    let pairs = [(ZEN2, 0x8711), (ZEN2, 0x8710)];
    assert_eq!(one(&pairs, &patch(1, 0x8710, 0, 0), ZEN2), Match::Yes);
    assert_eq!(one(&pairs, &patch(1, 0x8711, 0, 0), ZEN2), Match::Yes);
}

#[test]
fn old_families_checksums() {
    let pairs = [(K10, 0x1043), (0x0070_0F01, 0x7001)];
    // Body 0, 5, 10, 15 | 20, 25, 30, 35: 0F0A0500h + 231E1914h.
    let sum = 0x0F0A_0500 + 0x231E_1914;
    assert_eq!(one(&pairs, &patch(1, 0x1043, sum, 8), K10), Match::Yes);
    assert_eq!(one(&pairs, &patch(1, 0x1043, 0, 8), K10), Match::Yes);
    assert_eq!(
        one(&pairs, &patch(1, 0x1043, sum + 1, 8), K10),
        Match::Damaged
    );
    // Family 16h, the last with a checksum.
    assert_eq!(
        one(&pairs, &patch(1, 0x7001, 1, 8), 0x0070_0F01),
        Match::Damaged
    );
}

#[test]
fn chipset_specific_patches_are_refused() {
    for at in [24, 28] {
        let mut s = patch(1, 0x8710, 0, 0);
        put(&mut s, at, 0x1022);
        assert_eq!(one(&[(ZEN2, 0x8710)], &s, ZEN2), Match::Damaged);
    }
}

#[test]
fn sections_that_make_no_sense_are_refused() {
    let good = table(&[(ZEN2, 0x8710)]);
    for (at, v) in [(0, 1), (4, 1), (8, 17), (8, 48)] {
        let mut b = good.clone();
        put(&mut b, at, v);
        assert_eq!(Table::parse(&b), None, "dword {at} = {v}");
    }
    for cut in [0, 7, 11, 43] {
        assert_eq!(Table::parse(&good[..cut]), None);
    }
    let (t, _) = Table::parse(&good).unwrap();
    let s = patch(1, 0x8710, 0, 4);
    for (at, v) in [(0, 0), (0, 2), (4, 63), (4, 69), (4, u32::MAX)] {
        let mut b = s.clone();
        put(&mut b, at, v);
        assert_eq!(Patch::parse(&b, t), None, "dword {at} = {v}");
    }
    for cut in [0, 7, 75] {
        assert_eq!(Patch::parse(&s[..cut], t), None);
    }
    assert!(Patch::parse(&patch(1, 0x8710, 0, 0), t).is_some());
}
