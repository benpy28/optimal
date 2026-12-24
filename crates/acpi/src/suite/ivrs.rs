use proptest::prelude::*;

use crate::Error;
use crate::build_table;
use crate::ivrs::*;

fn table(info: u32, blocks: &[Vec<u8>]) -> Vec<u8> {
    let mut body = info.to_le_bytes().to_vec();
    body.extend_from_slice(&[0; 8]);
    body.extend(blocks.concat());
    build_table(b"IVRS", 2, &body)
}

fn parse(blocks: &[Vec<u8>]) -> Ivrs {
    Ivrs::parse(&table(0, blocks)).unwrap()
}

fn fix_len(mut b: Vec<u8>) -> Vec<u8> {
    let len = b.len() as u16;
    b[2..4].copy_from_slice(&len.to_le_bytes());
    b
}

fn ivhd(kind: u8, segment: u16, device: u16, base: u64, entries: &[u8]) -> Vec<u8> {
    let mut b = vec![kind, 0xa5, 0, 0];
    b.extend_from_slice(&device.to_le_bytes());
    b.extend_from_slice(&0x40u16.to_le_bytes());
    b.extend_from_slice(&base.to_le_bytes());
    b.extend_from_slice(&segment.to_le_bytes());
    b.extend_from_slice(&[0; 6]);
    if kind != 0x10 {
        b.extend_from_slice(&[0xee; 16]);
    }
    b.extend_from_slice(entries);
    fix_len(b)
}

fn ivmd(kind: u8, segment: u16, first: u16, aux: u16, start: u64, len: u64) -> Vec<u8> {
    let mut b = vec![kind, 7, 0, 0];
    b.extend_from_slice(&first.to_le_bytes());
    b.extend_from_slice(&aux.to_le_bytes());
    b.extend_from_slice(&segment.to_le_bytes());
    b.extend_from_slice(&[0; 6]);
    b.extend_from_slice(&start.to_le_bytes());
    b.extend_from_slice(&len.to_le_bytes());
    fix_len(b)
}

fn one(first: u16, last: u16, alias: Option<u16>, settings: u8) -> Devices {
    Devices {
        first,
        last,
        alias,
        settings,
    }
}

/// A desktop's shape: the IOMMU at 00:00.2 (device ID 0x0002), listed as
/// type 10h and again as type 11h, the entries written out byte by byte.
#[test]
fn hand_worked_desktop() {
    #[rustfmt::skip]
    let entries = [
        3, 0x08, 0x00, 0x00,                    // range from 00:01.0
        4, 0xfe, 0xff, 0x00,                    // to ff:1f.6
        0x43, 0x00, 0x0a, 0x00, 0, 0xa5, 0, 0,  // range from 0a:00.0, sending as 00:14.5
        4, 0xff, 0x0a, 0x00,                    // to 0a:1f.7
        0, 0, 0, 0,                             // padding
        0x48, 0, 0, 0xd7, 33, 0xa0, 0, 1,       // I/O APIC 33 sends as 00:14.0
        0x48, 0, 0, 0, 0, 0xa0, 0, 2,           // HPET 0, the same
        0x42, 0x10, 0x03, 0x30, 0, 0x12, 0x01, 0, // 03:02.0 sending as 01:02.2
        2, 0x34, 0x12, 0x01,                    // 12:06.4 alone
        0x46, 0x35, 0x12, 0x02, 1, 2, 3, 4,     // 12:06.5 alone, extended
        0x47, 0x00, 0x20, 0x03, 0, 0, 0, 0,     // range from 20:00.0, extended
        4, 0x00, 0x20, 0x00,                    // to itself
    ];
    let t = Ivrs::parse(&table(
        2,
        &[
            ivhd(0x10, 0, 2, 0xfeb8_0000, &[1, 0, 0, 0]),
            ivhd(0x11, 0, 2, 0xfeb8_0000, &entries),
            ivmd(0x22, 0, 0x10, 0x18, 0x7d00_0000, 0x1000),
        ],
    ))
    .unwrap();
    assert_eq!(
        t,
        Ivrs {
            checksum_ok: true,
            dma_remap: true,
            units: vec![Ivhd {
                kind: 0x11,
                flags: 0xa5,
                device: 2,
                capability: 0x40,
                base: 0xfeb8_0000,
                segment: 0,
                devices: vec![
                    one(0x0008, 0xfffe, None, 0),
                    one(0x0a00, 0x0aff, Some(0xa5), 0),
                    one(0x0310, 0x0310, Some(0x112), 0x30),
                    one(0x1234, 0x1234, None, 1),
                    one(0x1235, 0x1235, None, 2),
                    one(0x2000, 0x2000, None, 3),
                ],
                special: vec![
                    Special::IoApic {
                        handle: 33,
                        device: 0xa0
                    },
                    Special::Hpet {
                        handle: 0,
                        device: 0xa0
                    },
                ],
                acpi_devices: 0,
            }],
            reserved: vec![Ivmd {
                flags: 7,
                segment: 0,
                first: 0x10,
                last: 0x18,
                start: 0x7d00_0000,
                len: 0x1000,
            }],
            ..Ivrs::default()
        }
    );
    // Every IVinfo bit but bit 1.
    assert!(!Ivrs::parse(&table(!2, &[])).unwrap().dma_remap);
}

/// The highest type is kept whatever the order, with its own bad entries;
/// another segment's IOMMU at the same device ID is another IOMMU.
#[test]
fn the_highest_type_is_kept() {
    let bad = [0x3f, 0, 0, 0];
    let a = ivhd(0x40, 0, 2, 0x4000, &[&bad[..], &bad].concat());
    let b = ivhd(0x11, 0, 2, 0x4000, &bad);
    let c = ivhd(0x10, 0, 2, 0x4000, &[]);
    for order in [[&a, &b, &c], [&c, &b, &a], [&b, &a, &c], [&b, &c, &a]] {
        let t = parse(&order.map(Clone::clone));
        assert_eq!((t.units.len(), t.units[0].kind), (1, 0x40));
        assert_eq!((t.bad_entries, t.bad), (2, 0));
    }
    // The first of two of one type.
    let t = parse(&[b.clone(), ivhd(0x11, 0, 2, 0x8000, &[])]);
    assert_eq!(
        (t.units.len(), t.units[0].base, t.bad_entries),
        (1, 0x4000, 1)
    );
    let t = parse(&[
        b.clone(),
        ivhd(0x11, 1, 2, 0x8000, &[]),
        ivhd(0x11, 0, 3, 0xc000, &[]),
    ]);
    assert_eq!((t.units.len(), t.bad, t.bad_entries), (3, 0, 1));
    // A different IOMMU at the first one's address.
    let t = parse(&[b, ivhd(0x40, 0, 3, 0x4000, &[])]);
    assert_eq!((t.units.len(), t.units[0].device, t.bad), (1, 2, 1));
}

#[test]
fn invalid_blocks_are_left_out() {
    let ok = ivhd(0x10, 0, 2, 0x4000, &[]);
    for bad in [
        ivhd(0x10, 0, 3, 0, &[]),
        ivhd(0x10, 0, 3, 0x6000, &[]),
        // One byte short of where the entries start.
        fix_len(ivhd(0x10, 0, 3, 0x8000, &[])[..23].to_vec()),
        fix_len(ivhd(0x11, 0, 3, 0x8000, &[])[..39].to_vec()),
        fix_len(ivhd(0x40, 0, 3, 0x8000, &[])[..39].to_vec()),
        ivmd(0x21, 0, 0, 0, 0x1000, 0),
        ivmd(0x21, 0, 0, 0, u64::MAX, 1),
        ivmd(0x22, 0, 5, 4, 0x1000, 0x1000),
        fix_len(ivmd(0x20, 0, 0, 0, 0x1000, 0x1000)[..31].to_vec()),
    ] {
        let t = parse(&[ok.clone(), bad.clone(), ok.clone()]);
        assert_eq!(
            (t.units.len(), t.reserved.len(), t.bad),
            (1, 0, 1),
            "{bad:x?}"
        );
    }
    let t = parse(&[
        ivmd(0x20, 1, 9, 3, 0x1000, 0x1000),
        ivmd(0x21, 2, 9, 3, 0x2000, 1),
        ivmd(0x22, 3, 9, 9, u64::MAX - 1, 1),
        vec![0x23, 0, 4, 0],
        vec![0x12, 0, 4, 0],
    ]);
    let got: Vec<_> = t
        .reserved
        .iter()
        .map(|m| (m.segment, m.first, m.last))
        .collect();
    assert_eq!(got, [(1, 0, 0xffff), (2, 9, 9), (3, 9, 9)]);
    assert_eq!((t.bad, t.other), (0, 2));
}

#[test]
fn invalid_entries_are_left_out() {
    let select = [2u8, 1, 0, 0];
    let count = |entries: &[&[u8]]| {
        let t = parse(&[ivhd(0x10, 0, 2, 0x4000, &entries.concat())]);
        (
            t.units[0].devices.len() + t.units[0].special.len(),
            t.bad_entries,
        )
    };
    assert_eq!(count(&[&select, &select]), (2, 0));
    // Unknown types of each length are stepped over.
    for (kind, len) in [
        (5u8, 4usize),
        (0x3f, 4),
        (0x40, 8),
        (0x7f, 8),
        (0x80, 16),
        (0xbf, 16),
        (0xc0, 32),
        (0xef, 32),
    ] {
        let mut e = vec![0; len];
        e[0] = kind;
        assert_eq!(count(&[&select, &e, &select]), (2, 1), "{kind:#x}");
    }
    // Every device, whatever ID the entry holds.
    let t = parse(&[ivhd(0x10, 0, 2, 0x4000, &[1, 5, 0, 9])]);
    assert_eq!(t.units[0].devices, [one(0, 0xffff, None, 9)]);
    // F0h has its string's length in byte 21; F1h is stepped over alike.
    let mut hid = [0u8; 25];
    (hid[0], hid[21]) = (0xf0, 3);
    let t = parse(&[ivhd(0x40, 0, 2, 0x4000, &[&hid[..], &select].concat())]);
    assert_eq!(
        (
            t.units[0].acpi_devices,
            t.units[0].devices.len(),
            t.bad_entries
        ),
        (1, 1, 0)
    );
    hid[0] = 0xf1;
    assert_eq!(count(&[&hid, &select]), (1, 1));
    // Entries cut short end the list.
    for cut in [
        &[2u8, 1, 0][..],
        &[0x42, 0, 0, 0, 0, 0, 0],
        &[0xf0; 21],
        &hid[..24],
    ] {
        assert_eq!(count(&[&select, cut]), (1, 1));
    }
    // Ranges: no start, no end, backwards, two starts, something between.
    let (start, end) = ([3u8, 8, 0, 0], [4u8, 9, 0, 0]);
    let before = [4u8, 7, 0, 0];
    assert_eq!(count(&[&start, &end]), (1, 0));
    assert_eq!(count(&[&start, &[0; 4], &end]), (1, 0));
    assert_eq!(count(&[&end]), (0, 1));
    assert_eq!(count(&[&start]), (0, 1));
    assert_eq!(count(&[&start, &before]), (0, 1));
    assert_eq!(count(&[&start, &start, &end]), (1, 1));
    assert_eq!(count(&[&start, &select, &end]), (1, 2));
    // A special device that is neither an I/O APIC nor an HPET.
    assert_eq!(count(&[&[0x48, 0, 0, 0, 0, 0, 0, 3]]), (0, 1));
}

#[test]
fn impossible_lengths_end_the_table() {
    let ok = ivhd(0x10, 0, 2, 0x4000, &[]);
    for tail in [
        vec![0x10, 0, 3, 0],
        vec![0x10, 0, 5, 0],
        vec![0x10, 0, 4],
        vec![0x20],
    ] {
        let t = parse(&[ok.clone(), tail]);
        assert_eq!((t.units.len(), t.truncated, t.bad), (1, true, 0));
    }
    assert!(!parse(&[ok]).truncated);
    assert_eq!(
        Ivrs::parse(&build_table(b"IVRS", 2, &[0; 11])),
        Err(Error::BadLength)
    );
    assert_eq!(
        Ivrs::parse(&build_table(b"IVRX", 2, &[0; 12])),
        Err(Error::BadSignature)
    );
    let mut t = table(0, &[]);
    t[40] ^= 1;
    assert!(!Ivrs::parse(&t).unwrap().checksum_ok);
}

proptest! {
    #![proptest_config(super::config(3000))]

    #[test]
    fn random_blocks_never_panic(kind in prop_oneof![Just(0x10u8), Just(0x11), Just(0x40), 0x1fu8..0x24], base in 1u64..8, body in proptest::collection::vec(prop_oneof![0u8..5, 0x40u8..0x49, any::<u8>()], 0..100)) {
        let t = parse(&[ivhd(kind, 0, 2, base << 14, &body)]);
        for d in t.units.iter().flat_map(|u| &u.devices) {
            prop_assert!(d.first <= d.last);
        }
    }

    #[test]
    fn random_bytes_never_panic(body in proptest::collection::vec(any::<u8>(), 0..120)) {
        let _ = Ivrs::parse(&build_table(b"IVRS", 2, &body));
    }

    /// Ranges, with and without aliases, come back as written.
    #[test]
    fn ranges_round_trip(list in proptest::collection::vec((any::<u16>(), any::<u16>(), any::<Option<u16>>(), any::<u8>()), 0..8)) {
        let mut raw = Vec::new();
        let mut want = Vec::new();
        for (a, b, alias, set) in list {
            let (first, last) = (a.min(b), a.max(b));
            let f = first.to_le_bytes();
            match alias {
                None => raw.extend_from_slice(&[3, f[0], f[1], set]),
                Some(x) => {
                    let x = x.to_le_bytes();
                    raw.extend_from_slice(&[0x43, f[0], f[1], set, 0, x[0], x[1], 0]);
                }
            }
            let l = last.to_le_bytes();
            raw.extend_from_slice(&[4, l[0], l[1], 0]);
            want.push(one(first, last, alias, set));
        }
        let t = parse(&[ivhd(0x11, 0, 2, 0x4000, &raw)]);
        prop_assert_eq!(&t.units[0].devices, &want);
        prop_assert_eq!(t.bad_entries, 0);
    }
}
