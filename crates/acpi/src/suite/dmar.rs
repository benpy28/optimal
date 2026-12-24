use proptest::prelude::*;

use crate::Error;
use crate::build_table;
use crate::dmar::*;

fn dmar(width: u8, flags: u8, extra: &[u8]) -> Vec<u8> {
    let mut body = vec![width, flags];
    body.extend_from_slice(&[0; 10]);
    body.extend_from_slice(extra);
    build_table(b"DMAR", 1, &body)
}

/// A DMAR with width 39 bits (stored 38 = 0x26) and flags
/// INTR_REMAP | X2APIC_OPT_OUT = 0b011. (QEMU's intel-iommu sets only
/// INTR_REMAP, even with eim=off.)
#[test]
fn hand_worked_qemu_style() {
    let d = Dmar::parse(&dmar(0x26, 0b011, &[])).unwrap();
    assert_eq!(
        d,
        Dmar {
            checksum_ok: true,
            host_address_width: 39,
            interrupt_remapping: true,
            x2apic_opt_out: true,
            dma_ctrl_platform_opt_in: false,
        }
    );
}

/// Each flag bit lands in its own field, and the reserved bits 3 to 7 are
/// ignored: 0b1111_1100 sets only DMA_CTRL_PLATFORM_OPT_IN.
#[test]
fn each_flag_alone() {
    let d = Dmar::parse(&dmar(47, 0b001, &[])).unwrap();
    assert!(d.interrupt_remapping && !d.x2apic_opt_out && !d.dma_ctrl_platform_opt_in);
    let d = Dmar::parse(&dmar(47, 0b010, &[])).unwrap();
    assert!(!d.interrupt_remapping && d.x2apic_opt_out && !d.dma_ctrl_platform_opt_in);
    let d = Dmar::parse(&dmar(47, 0b1111_1100, &[])).unwrap();
    assert!(!d.interrupt_remapping && !d.x2apic_opt_out && d.dma_ctrl_platform_opt_in);
    assert_eq!(d.host_address_width, 48);
}

#[test]
fn too_short_and_bad_width() {
    // 47 bytes: one short of the fixed part.
    let t = dmar(38, 0, &[]);
    let mut short = t.clone();
    short.pop();
    let len = short.len() as u32;
    short[4..8].copy_from_slice(&len.to_le_bytes());
    assert_eq!(Dmar::parse(&short), Err(Error::BadLength));
    // Exactly 48 bytes is fine; remapping structures after it are allowed.
    assert!(Dmar::parse(&t).is_ok());
    assert!(Dmar::parse(&dmar(38, 0, &[0; 24])).is_ok());
    assert_eq!(Dmar::parse(&dmar(255, 0, &[])), Err(Error::BadField));
    assert_eq!(
        Dmar::parse(&dmar(254, 0, &[])).unwrap().host_address_width,
        255
    );
    assert_eq!(
        Dmar::parse(&build_table(b"DMAX", 1, &[0; 12])),
        Err(Error::BadSignature)
    );
    let mut bad = t.clone();
    bad[40] ^= 1;
    assert!(!Dmar::parse(&bad).unwrap().checksum_ok);
}

proptest! {
    #![proptest_config(super::config(3000))]

    #[test]
    fn random_dmar_never_panics(body in proptest::collection::vec(any::<u8>(), 0..40)) {
        let _ = Dmar::parse(&build_table(b"DMAR", 1, &body));
    }

    #[test]
    fn dmar_round_trip(width in 0u8..255, flags: u8) {
        let d = Dmar::parse(&dmar(width, flags, &[])).unwrap();
        prop_assert_eq!(d.host_address_width, width + 1);
        prop_assert_eq!(d.interrupt_remapping, flags & 1 != 0);
        prop_assert_eq!(d.x2apic_opt_out, flags & 2 != 0);
        prop_assert_eq!(d.dma_ctrl_platform_opt_in, flags & 4 != 0);
    }
}

/// A structure: type, length, then the rest.
fn st(kind: u16, rest: &[u8]) -> Vec<u8> {
    let mut v = kind.to_le_bytes().to_vec();
    v.extend_from_slice(&(rest.len() as u16 + 4).to_le_bytes());
    v.extend_from_slice(rest);
    v
}

fn drhd(flags: u8, size: u8, segment: u16, base: u64, scopes: &[u8]) -> Vec<u8> {
    let mut r = vec![flags, size];
    r.extend_from_slice(&segment.to_le_bytes());
    r.extend_from_slice(&base.to_le_bytes());
    r.extend_from_slice(scopes);
    st(0, &r)
}

fn rmrr(segment: u16, base: u64, limit: u64, scopes: &[u8]) -> Vec<u8> {
    let mut r = vec![0, 0];
    r.extend_from_slice(&segment.to_le_bytes());
    r.extend_from_slice(&base.to_le_bytes());
    r.extend_from_slice(&limit.to_le_bytes());
    r.extend_from_slice(scopes);
    st(1, &r)
}

fn scope(kind: u8, id: u8, bus: u8, path: &[(u8, u8)]) -> Vec<u8> {
    let mut v = vec![kind, 6 + 2 * path.len() as u8, 0, 0, id, bus];
    for &(d, f) in path {
        v.extend_from_slice(&[d, f]);
    }
    v
}

fn units(structures: &[Vec<u8>]) -> Units {
    Units::parse(&dmar(38, 1, &structures.concat())).unwrap()
}

/// The table QEMU's intel-iommu makes: one unit at 0xfed90000 for
/// everything on segment 0, whose only scope is I/O APIC 0 with source ID
/// ff:00.0, written out byte by byte.
#[test]
fn hand_worked_qemu_unit() {
    #[rustfmt::skip]
    let raw = [
        0, 0, 24, 0,                    // DRHD, 24 bytes
        1, 0, 0, 0,                     // INCLUDE_PCI_ALL, 2^0 pages, segment 0
        0, 0, 0xd9, 0xfe, 0, 0, 0, 0,   // 0xfed90000
        3, 8, 0, 0, 0, 0xff, 0, 0,      // I/O APIC 0: bus ff, device 0, function 0
    ];
    let u = Units::parse(&dmar(38, 1, &raw)).unwrap();
    assert_eq!(
        u,
        Units {
            drhds: vec![Drhd {
                include_all: true,
                segment: 0,
                base: 0xfed9_0000,
                len: 0x1000,
                scopes: vec![Scope {
                    kind: ScopeKind::IoApic,
                    enumeration_id: 0,
                    start_bus: 0xff,
                    path: vec![(0, 0)],
                }],
            }],
            ..Units::default()
        }
    );
}

/// A laptop's shape: a unit for the graphics alone, one for the rest with
/// an I/O APIC and an HPET, two reserved ranges, and structures that are
/// skipped.
#[test]
fn hand_worked_laptop() {
    let gfx = scope(1, 0, 0, &[(2, 0)]);
    let u = units(&[
        drhd(0, 0, 0, 0xfed9_0000, &gfx),
        // Flags fe: bit 0 clear, so not INCLUDE_PCI_ALL.
        drhd(0xfe, 0, 2, 0xfed9_2000, &[]),
        // Size 0xf1: only bits 3:0 count, 2^1 pages.
        drhd(
            1,
            0xf1,
            0,
            0xfed9_4000,
            &[scope(3, 2, 0xf0, &[(31, 0)]), scope(4, 1, 0, &[(31, 7)])].concat(),
        ),
        rmrr(3, 0x7a00_0000, 0x7a01_ffff, &scope(1, 0, 0, &[(20, 0)])),
        rmrr(0, 0x7b80_0000, 0x7fff_ffff, &gfx),
        st(2, &[0; 4]),
        st(3, &[0; 16]),
        st(4, &[0; 8]),
        st(9, &[]),
    ]);
    assert_eq!(u.drhds.len(), 3);
    assert_eq!(u.drhds[0].scopes[0].kind, ScopeKind::Endpoint);
    assert_eq!(u.drhds[0].scopes[0].path, [(2, 0)]);
    assert!(!u.drhds[1].include_all && u.drhds[1].segment == 2);
    assert!(u.drhds[2].include_all);
    assert_eq!(u.drhds[2].len, 0x2000);
    assert_eq!(u.drhds[2].scopes[0].enumeration_id, 2);
    assert_eq!(u.drhds[2].scopes[1].kind, ScopeKind::Hpet);
    assert_eq!(u.drhds[2].scopes[1].path, [(31, 7)]);
    assert_eq!((u.rmrrs[0].segment, u.rmrrs[0].base), (3, 0x7a00_0000));
    assert_eq!(u.rmrrs[1].limit, 0x7fff_ffff);
    assert_eq!(u.rmrrs[1].scopes[0].path, [(2, 0)]);
    assert_eq!(
        (u.other, u.bad, u.bad_scopes, u.truncated),
        (4, 0, 0, false)
    );
}

#[test]
fn invalid_units_are_left_out() {
    let ok = drhd(1, 1, 0, 0xfed9_0000, &[]);
    for bad in [
        drhd(1, 0, 0, 0, &[]),
        drhd(1, 0, 0, 0xfeda_0800, &[]),
        // Ends past the top of the address space.
        drhd(1, 0, 0, u64::MAX - 0xfff, &[]),
        // The second page of the unit before it.
        drhd(1, 0, 0, 0xfed9_1000, &[]),
        // Two pages, the second of them the unit's first.
        drhd(1, 1, 0, 0xfed8_f000, &[]),
        // One byte short of the fixed part.
        st(0, &[1, 0, 0, 0, 0, 0, 0xda, 0xfe, 0, 0, 0]),
        rmrr(0, 0x1000, 0x1fff, &[])[..23].to_vec(),
        rmrr(0, 0x1800, 0x1fff, &[]),
        rmrr(0, 0x1000, 0x1ffe, &[]),
        rmrr(0, 0x2000, 0x1fff, &[]),
        rmrr(0, 0, 0, &[]),
    ] {
        let mut bad = bad;
        let len = bad.len() as u16;
        bad[2..4].copy_from_slice(&len.to_le_bytes());
        let u = units(&[ok.clone(), bad.clone(), drhd(0, 0, 1, 0xfed9_2000, &[])]);
        assert_eq!((u.drhds.len(), u.rmrrs.len(), u.bad), (2, 0, 1), "{bad:x?}");
        assert!(!u.truncated);
    }
    // Touching the unit before it, on either side, is fine; so is one page
    // of reserved memory.
    let u = units(&[
        ok,
        drhd(0, 0, 0, 0xfed9_2000, &[]),
        drhd(0, 0, 0, 0xfed8_f000, &[]),
        rmrr(0, 0x1000, 0x1fff, &[]),
    ]);
    assert_eq!((u.drhds.len(), u.rmrrs.len(), u.bad), (3, 1, 0));
}

#[test]
fn invalid_scopes_are_left_out() {
    let good = scope(5, 7, 1, &[(31, 7), (0, 0)]);
    for bad in [
        scope(0, 0, 0, &[(1, 0)]),
        scope(6, 0, 0, &[(1, 0)]),
        scope(1, 0, 0, &[]),
        scope(1, 0, 0, &[(32, 0)]),
        scope(1, 0, 0, &[(1, 0), (0, 8)]),
        vec![1, 9, 0, 0, 0, 0, 1, 0, 0],
    ] {
        let u = units(&[drhd(
            0,
            0,
            0,
            0x1000,
            &[good.clone(), bad, good.clone()].concat(),
        )]);
        assert_eq!((u.drhds[0].scopes.len(), u.bad_scopes), (2, 1));
        assert_eq!(u.drhds[0].scopes[0].kind, ScopeKind::AcpiDevice);
        assert_eq!(u.drhds[0].scopes[1].path, [(31, 7), (0, 0)]);
    }
    // A length that can't be stepped over ends the unit's list, not the
    // unit.
    for bad in [
        vec![1, 5, 0, 0, 0],
        vec![1, 0, 0],
        vec![1, 10, 0, 0, 0, 0, 1, 0],
        vec![1],
    ] {
        let u = units(&[
            drhd(0, 0, 0, 0x1000, &[good.clone(), bad].concat()),
            drhd(0, 0, 0, 0x2000, &good),
        ]);
        assert_eq!((u.drhds.len(), u.bad_scopes), (2, 1));
        assert_eq!(u.drhds[0].scopes.len(), 1);
    }
}

#[test]
fn impossible_lengths_end_the_table() {
    let ok = drhd(0, 0, 0, 0x1000, &[]);
    for tail in [vec![0, 0, 3, 0], vec![0, 0, 5, 0], vec![0, 0, 4], vec![2]] {
        let u = units(&[ok.clone(), tail]);
        assert_eq!((u.drhds.len(), u.truncated), (1, true));
    }
    // Four bytes is a whole structure, if a useless one.
    let u = units(&[st(7, &[]), ok]);
    assert_eq!((u.drhds.len(), u.other, u.truncated), (1, 1, false));
    assert_eq!(
        Units::parse(&build_table(b"DMAR", 1, &[0; 11])),
        Err(Error::BadLength)
    );
}

proptest! {
    #![proptest_config(super::config(3000))]

    #[test]
    fn random_structures_never_panic(body in proptest::collection::vec(prop_oneof![0u8..12, any::<u8>()], 0..120)) {
        if let Ok(u) = Units::parse(&dmar(38, 0, &body)) {
            for d in &u.drhds {
                prop_assert!(d.base != 0 && d.base % 4096 == 0 && d.base.checked_add(d.len).is_some());
            }
            for r in &u.rmrrs {
                prop_assert!(r.base < r.limit && r.base % 4096 == 0);
            }
        }
    }

    #[test]
    fn units_round_trip(list in proptest::collection::vec(
        (any::<bool>(), 0u8..4, any::<u16>(), proptest::collection::vec(
            (1u8..=5, any::<u8>(), any::<u8>(), proptest::collection::vec((0u8..32, 0u8..8), 1..4)), 0..4)),
        0..5,
    )) {
        // Units 1 MiB apart never overlap.
        let raw: Vec<Vec<u8>> = list.iter().enumerate().map(|(i, (all, size, seg, scopes))| {
            let s: Vec<u8> = scopes.iter().flat_map(|(k, id, bus, path)| scope(*k, *id, *bus, path)).collect();
            drhd(u8::from(*all), *size, *seg, (i as u64 + 1) << 20, &s)
        }).collect();
        let u = units(&raw);
        prop_assert_eq!(u.drhds.len(), list.len());
        prop_assert_eq!((u.bad, u.bad_scopes, u.truncated), (0, 0, false));
        for (d, (all, size, seg, scopes)) in u.drhds.iter().zip(&list) {
            prop_assert_eq!((d.include_all, d.len, d.segment), (*all, 4096 << size, *seg));
            prop_assert_eq!(d.scopes.len(), scopes.len());
            for (s, (_, id, bus, path)) in d.scopes.iter().zip(scopes) {
                prop_assert_eq!((s.enumeration_id, s.start_bus, &s.path), (*id, *bus, path));
            }
        }
    }
}
