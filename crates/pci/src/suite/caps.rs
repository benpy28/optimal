use std::collections::HashSet;

use proptest::prelude::*;

use crate::caps::*;

/// A 4 KiB configuration space; unwritten dwords read 0.
fn space(dwords: &[(u16, u32)]) -> Vec<u32> {
    let mut s = vec![0; 1024];
    for &(at, d) in dwords {
        s[usize::from(at / 4)] = d;
    }
    s
}

fn reader(s: &[u32]) -> impl FnMut(u16) -> u32 + '_ {
    |o| s[usize::from(o / 4)]
}

/// A classic capability header: id, next pointer, and 16 bits of body.
fn cap(id: u8, next: u8) -> u32 {
    0xBEEF_0000 | u32::from(next) << 8 | u32::from(id)
}

#[test]
fn classic_hand_worked() {
    // Pointer 40h -> MSI (05h) at 40h -> PCIe (10h) at 50h -> MSI-X (11h)
    // at 9Ch, end.
    let s = space(&[
        (0x34, 0x40),
        (0x40, cap(5, 0x50)),
        (0x50, cap(0x10, 0x9C)),
        (0x9C, cap(0x11, 0)),
    ]);
    let w = walk(reader(&s), 0x34);
    assert_eq!(w.error, None);
    assert_eq!(
        w.caps,
        [
            Cap {
                id: 5,
                offset: 0x40
            },
            Cap {
                id: 0x10,
                offset: 0x50
            },
            Cap {
                id: 0x11,
                offset: 0x9C
            }
        ]
    );
}

#[test]
fn classic_masks_the_low_pointer_bits() {
    // 43h and 53h are 40h and 50h with the reserved low bits set; the rest
    // of the pointer register's dword is not part of the pointer.
    let s = space(&[
        (0x34, 0xFFFF_FF43),
        (0x40, cap(1, 0x53)),
        (0x50, cap(2, 0x03)),
    ]);
    let w = walk(reader(&s), 0x34);
    assert_eq!(
        w.caps,
        [
            Cap {
                id: 1,
                offset: 0x40
            },
            Cap {
                id: 2,
                offset: 0x50
            }
        ]
    );
    // 03h masks to 0: the end, not a pointer into the header.
    assert_eq!(w.error, None);
}

#[test]
fn classic_empty_and_cardbus() {
    assert_eq!(
        walk(reader(&space(&[])), 0x34),
        Walk {
            caps: vec![],
            error: None
        }
    );
    let s = space(&[(0x14, 0x80), (0x80, cap(0x01, 0))]);
    assert_eq!(
        walk(reader(&s), 0x14).caps,
        [Cap {
            id: 1,
            offset: 0x80
        }]
    );
}

#[test]
fn classic_refusals() {
    // Loop: 40h -> 50h -> 40h.
    let s = space(&[(0x34, 0x40), (0x40, cap(1, 0x50)), (0x50, cap(2, 0x40))]);
    let w = walk(reader(&s), 0x34);
    assert_eq!(w.caps.len(), 2);
    assert_eq!(
        w.error,
        Some(WalkError::Loop {
            from: 0x50,
            to: 0x40
        })
    );
    // An entry pointing at itself.
    let s = space(&[(0x34, 0xFC), (0xFC, cap(9, 0xFC))]);
    let w = walk(reader(&s), 0x34);
    assert_eq!(
        w.caps,
        [Cap {
            id: 9,
            offset: 0xFC
        }]
    );
    assert_eq!(
        w.error,
        Some(WalkError::Loop {
            from: 0xFC,
            to: 0xFC
        })
    );
    // Into the header, from the pointer register and from an entry; 3Ch is
    // the last header dword, 40h the first allowed.
    let s = space(&[(0x34, 0x3C)]);
    assert_eq!(
        walk(reader(&s), 0x34).error,
        Some(WalkError::IntoHeader {
            from: 0x34,
            to: 0x3C
        })
    );
    let s = space(&[(0x34, 0x40), (0x40, cap(1, 0x04))]);
    let w = walk(reader(&s), 0x34);
    assert_eq!(w.caps.len(), 1);
    assert_eq!(
        w.error,
        Some(WalkError::IntoHeader {
            from: 0x40,
            to: 0x04
        })
    );
    // The device stops answering.
    let s = space(&[(0x34, 0x40), (0x40, cap(1, 0x60)), (0x60, u32::MAX)]);
    let w = walk(reader(&s), 0x34);
    assert_eq!(w.caps.len(), 1);
    assert_eq!(w.error, Some(WalkError::AllOnes { at: 0x60 }));
}

/// An extended capability header.
fn ext(id: u16, version: u8, next: u16) -> u32 {
    u32::from(next) << 20 | u32::from(version) << 16 | u32::from(id)
}

#[test]
fn extended_hand_worked() {
    // AER (0001h v2) at 100h -> ACS (000Dh v1) at 148h -> ARI (000Eh v1) at
    // 200h, end.
    let s = space(&[
        (0x100, ext(1, 2, 0x148)),
        (0x148, ext(0xD, 1, 0x200)),
        (0x200, ext(0xE, 1, 0)),
    ]);
    let w = walk_extended(reader(&s));
    assert_eq!(w.error, None);
    assert_eq!(
        w.caps,
        [
            ExtCap {
                id: 1,
                version: 2,
                offset: 0x100
            },
            ExtCap {
                id: 0xD,
                version: 1,
                offset: 0x148
            },
            ExtCap {
                id: 0xE,
                version: 1,
                offset: 0x200
            }
        ]
    );
    // Header 1A2B_C3D4h: next 1A0h (1A2h with bits 1:0 masked), version 2,
    // ID C3D4h.
    let s = space(&[(0x100, 0x1A2B_C3D4), (0x1A0, ext(7, 1, 0))]);
    let w = walk_extended(reader(&s));
    assert_eq!(
        w.caps[0],
        ExtCap {
            id: 0xC3D4,
            version: 0xB,
            offset: 0x100
        }
    );
    assert_eq!(w.caps[1].offset, 0x1A0);
}

#[test]
fn extended_empty_and_refusals() {
    // No extended space at all (0 or all ones at 100h).
    assert_eq!(
        walk_extended(reader(&space(&[]))),
        Walk {
            caps: vec![],
            error: None
        }
    );
    assert_eq!(
        walk_extended(reader(&space(&[(0x100, u32::MAX)]))),
        Walk {
            caps: vec![],
            error: None
        }
    );
    // Loop back to 100h.
    let s = space(&[(0x100, ext(1, 1, 0x200)), (0x200, ext(2, 1, 0x100))]);
    let w = walk_extended(reader(&s));
    assert_eq!(w.caps.len(), 2);
    assert_eq!(
        w.error,
        Some(WalkError::Loop {
            from: 0x200,
            to: 0x100
        })
    );
    // Into the classic space: FCh is the last dword below 100h.
    let s = space(&[(0x100, ext(1, 1, 0xFC))]);
    assert_eq!(
        walk_extended(reader(&s)).error,
        Some(WalkError::IntoHeader {
            from: 0x100,
            to: 0xFC
        })
    );
    // Stops answering.
    let s = space(&[(0x100, ext(1, 1, 0xFFC)), (0xFFC, u32::MAX)]);
    let w = walk_extended(reader(&s));
    assert_eq!(w.caps.len(), 1);
    assert_eq!(w.error, Some(WalkError::AllOnes { at: 0xFFC }));
    // The last dword is a valid place for a capability.
    let s = space(&[(0x100, ext(1, 1, 0xFFC)), (0xFFC, ext(2, 1, 0))]);
    assert_eq!(walk_extended(reader(&s)).caps.len(), 2);
}

#[test]
fn express_hand_worked() {
    // PCIe capability at 40h: capabilities register 0042h (version 2, root
    // port), Device Control 2 at 68h with bit 5 (ARI forwarding).
    let root = |ari: u32| space(&[(0x40, 0x0042_0010), (0x68, ari << 5)]);
    let e = Express::read(reader(&root(0)), 0x40);
    assert_eq!(
        e,
        Express {
            offset: 0x40,
            port_type: port_type::ROOT_PORT,
            ari_forwarding: false
        }
    );
    assert!(e.one_device_below());
    let e = Express::read(reader(&root(1)), 0x40);
    assert!(e.ari_forwarding);
    assert!(!e.one_device_below());
    // Version 1 has no Device Control 2: 68h is not read even if set.
    let s = space(&[(0x40, 0x0061_0010), (0x68, 1 << 5)]);
    let e = Express::read(reader(&s), 0x40);
    assert_eq!(
        e,
        Express {
            offset: 0x40,
            port_type: port_type::DOWNSTREAM,
            ari_forwarding: false
        }
    );
    assert!(e.one_device_below());
    // Device Control 2 would be past FFh: not read.
    let s = space(&[(0xD8, 0x0062_0010), (0x100, 1 << 5)]);
    assert!(!Express::read(reader(&s), 0xD8).ari_forwarding);
    // D4h + 28h = FCh is still inside.
    let s = space(&[(0xD4, 0x0062_0010), (0xFC, 1 << 5)]);
    assert!(Express::read(reader(&s), 0xD4).ari_forwarding);
    // Other port types never limit the bus below.
    for t in [0u32, 1, 5, 7, 8, 9, 0xA, 0xF] {
        let s = space(&[(0x40, (2 | t << 4) << 16 | 0x10)]);
        assert!(
            !Express::read(reader(&s), 0x40).one_device_below(),
            "type {t}"
        );
    }
}

/// Reference walk: the rules written out plainly, with a set of visited
/// offsets.
fn reference(s: &[u32], extended: bool) -> (Vec<u16>, Option<WalkError>) {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let (mut from, mut at, low) = if extended {
        let d = s[64];
        if d == 0 || d == u32::MAX {
            return (out, None);
        }
        (0, 0x100u16, 0x100u16)
    } else {
        (0x34, (s[13] & 0xFC) as u16, 0x40)
    };
    loop {
        if at == 0 {
            return (out, None);
        }
        if at < low {
            return (out, Some(WalkError::IntoHeader { from, to: at }));
        }
        if !seen.insert(at) {
            return (out, Some(WalkError::Loop { from, to: at }));
        }
        let d = s[usize::from(at / 4)];
        if d == u32::MAX {
            return (out, Some(WalkError::AllOnes { at }));
        }
        out.push(at);
        from = at;
        at = if extended {
            ((d >> 20) as u16) & !3
        } else {
            ((d >> 8) as u16) & 0xFC
        };
    }
}

/// Random pointer chains: dwords drawn from a few that make lists (mostly
/// pointers forward, some backward, into the header, all ones, end).
fn chain_space(extended: bool) -> impl Strategy<Value = Vec<u32>> {
    let lo = if extended { 0x100u32 } else { 0x40 };
    let hi = if extended { 0x1000u32 } else { 0x100 };
    let next = prop_oneof![
        6 => (lo..hi).prop_map(|p| p),
        1 => Just(0u32),
        1 => 0u32..lo,
        1 => Just(u32::MAX),
    ];
    let dword = (next, any::<u16>(), 0u8..4).prop_map(move |(n, body, low)| {
        if n == u32::MAX {
            u32::MAX
        } else if extended {
            (n | u32::from(low)) << 20 | u32::from(body)
        } else {
            u32::from(body) << 16 | (n | u32::from(low)) << 8 | 0x05
        }
    });
    proptest::collection::vec(dword, 1024)
}

proptest! {
    #[test]
    fn classic_walk_matches_reference(mut s in chain_space(false)) {
        // Restrict the classic list to its 256 bytes.
        // and put a pointer in the pointer register's low byte.
        for d in &mut s[64..] { *d = 0; }
        s[13] >>= 8;
        let w = walk(reader(&s), 0x34);
        let (offsets, error) = reference(&s, false);
        prop_assert_eq!(w.caps.iter().map(|c| c.offset).collect::<Vec<_>>(), offsets);
        prop_assert_eq!(w.error, error);
        prop_assert!(w.caps.len() <= 48);
        for c in &w.caps {
            prop_assert_eq!(c.id, s[usize::from(c.offset / 4)] as u8);
        }
    }

    #[test]
    fn extended_walk_matches_reference(s in chain_space(true)) {
        let w = walk_extended(reader(&s));
        let (offsets, error) = reference(&s, true);
        prop_assert_eq!(w.caps.iter().map(|c| c.offset).collect::<Vec<_>>(), offsets);
        prop_assert_eq!(w.error, error);
        prop_assert!(w.caps.len() <= 960);
        for c in &w.caps {
            let d = s[usize::from(c.offset / 4)];
            prop_assert_eq!((c.id, c.version), (d as u16, ((d >> 16) & 0xF) as u8));
        }
    }
}
