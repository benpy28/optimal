use std::collections::BTreeMap;

use crate::mtrr::*;

/// QEMU's CPUs: 8 pairs, fixed ranges (bit 8), write-combining (bit 10).
const QEMU_CAP: u64 = 0x508;

fn cpu(cap: u64) -> BTreeMap<u32, u64> {
    let mut m: BTreeMap<u32, u64> = registers(cap).into_iter().map(|r| (r, 0)).collect();
    m.insert(CAP, cap);
    m.insert(DEF_TYPE, 0xC06);
    m
}

fn read(m: &BTreeMap<u32, u64>) -> Mtrrs {
    Mtrrs::read(|r| m[&r])
}

#[test]
fn registers_by_hand() {
    assert_eq!(registers(2), [0x200, 0x201, 0x202, 0x203]);
    assert_eq!(
        registers(1 | 1 << 8),
        [
            0x200, 0x201, 0x250, 0x258, 0x259, 0x268, 0x269, 0x26A, 0x26B, 0x26C, 0x26D, 0x26E,
            0x26F
        ]
    );
    assert_eq!(registers(0), [0u32; 0]);
    // A count no CPU has stops short of the fixed ranges' numbers.
    assert_eq!(registers(0xFF).last(), Some(&0x24F));
}

#[test]
fn reads_what_is_there() {
    let mut c = cpu(QEMU_CAP);
    c.insert(0x201, 0xF_8000_0800);
    let m = read(&c);
    assert_eq!(m.def_type, 0xC06);
    assert_eq!(m.rest.len(), 16 + 11);
    assert_eq!(m.rest[1], (0x201, 0xF_8000_0800));
}

#[test]
fn any_difference_that_counts_is_seen() {
    let mut a = cpu(QEMU_CAP);
    a.insert(0x200, 0x8000_0000);
    a.insert(0x201, 0xF_8000_0800); // valid
    a.insert(0x202, 0x1000); // its mask, 0x203, is not valid
    let a = a;
    assert!(read(&a).agrees(&read(&a)));
    for (at, seen) in [
        (DEF_TYPE, true),
        (0x200, true),
        (0x201, true),
        (0x202, false),
        (0x203, false),
        (0x258, true),
        (0x259, true),
        (0x26E, true),
    ] {
        let mut b = a.clone();
        *b.get_mut(&at).unwrap() ^= 0x10_0000;
        assert_eq!(read(&a).agrees(&read(&b)), !seen, "{at:#x}");
        assert_eq!(read(&b).agrees(&read(&a)), !seen, "{at:#x}");
    }
    // Valid on one of them only.
    let mut b = a.clone();
    b.insert(0x203, 1 << 11);
    assert!(!read(&a).agrees(&read(&b)));
}

#[test]
fn shapes() {
    let (a, b, c) = (read(&cpu(8)), read(&cpu(0x108)), read(&cpu(10)));
    assert!(a.same_shape(&a));
    assert!(!a.same_shape(&b));
    assert!(!a.same_shape(&c));
    // As many registers, but others: 11 fixed and none against 5 pairs and
    // one more can't happen, so made by hand.
    let mut d = a.clone();
    d.rest[3].0 = 0x250;
    assert!(!a.same_shape(&d));
}
