use std::vec::Vec;

use super::make::{intel, patch, put, table};
use crate::blob::{Unreadable, walk};
use crate::cpu::Cpu;
use crate::select::*;
use proptest::prelude::*;

const HSW: Cpu = Cpu::Intel {
    signature: 0x0003_06C3,
    platform: 2,
};
const MILAN: Cpu = Cpu::Amd {
    signature: 0x00A0_0F11,
};

/// Milan's two patches as AMD ships them: the newer needs base 0A0011D9h.
fn milan() -> Vec<u8> {
    let mut b = table(&[(0x00A0_0F11, 0xA011)]);
    b.extend(patch(0x0A00_11E1, 0xA011, 0x0A00_11D9, 32));
    b.extend(patch(0x0A00_11D5, 0xA011, 0, 16));
    b
}

#[test]
fn the_newest_that_the_cpu_accepts() {
    let b = milan();
    // Firmware without the signature fix: the older patch, and say why.
    let s = select(&b, MILAN, 0x0A00_11D1);
    assert_eq!(s.best.unwrap().revision, 0x0A00_11D5);
    assert_eq!(s.best.unwrap().data.len(), 64 + 16);
    let held = Blocked {
        revision: 0x0A00_11E1,
        base: 0x0A00_11D9,
    };
    assert_eq!(s.blocked, Some(held));
    assert_eq!((s.updates, s.matching, s.damaged), (2, 2, 0));
    // Already on the older patch: nothing to load, the newer still held.
    let s = select(&b, MILAN, 0x0A00_11D5);
    assert_eq!((s.best, s.blocked), (None, Some(held)));
    // Exactly the base is enough.
    let s = select(&b, MILAN, 0x0A00_11D9);
    assert_eq!((s.best.unwrap().revision, s.blocked), (0x0A00_11E1, None));
    // On the newest, or newer: nothing.
    for running in [0x0A00_11E1, 0x0A00_11E2] {
        let s = select(&b, MILAN, running);
        assert_eq!((s.best, s.blocked, s.matching), (None, None, 2));
    }
}

#[test]
fn a_held_patch_older_than_the_choice_is_not_reported() {
    let mut b = table(&[(0x00A0_0F11, 0xA011)]);
    b.extend(patch(20, 0xA011, 15, 0));
    b.extend(patch(21, 0xA011, 16, 0));
    b.extend(patch(19, 0xA011, 17, 0));
    assert_eq!(
        select(&b, MILAN, 1).blocked,
        Some(Blocked {
            revision: 21,
            base: 16
        })
    );
    b.extend(patch(30, 0xA011, 0, 0));
    let s = select(&b, MILAN, 1);
    assert_eq!((s.best.unwrap().revision, s.blocked), (30, None));
}

#[test]
fn both_vendors_in_one_blob() {
    let mut b = intel(0x27, 0x0003_06C3, 0x32, 2000, &[]);
    b.extend(intel(0x28, 0x0003_06C3, 0x32, 976, &[]));
    b.extend(intel(0x99, 0x0004_0651, 0x32, 976, &[]));
    b.extend(table(&[]));
    b.extend(milan());
    let s = select(&b, HSW, 0x7);
    assert_eq!(
        (s.best.unwrap().revision, s.updates, s.matching),
        (0x28, 5, 2)
    );
    assert_eq!(s.best.unwrap().data, &b[2048 + 48..3072]);
    assert_eq!(s.unreadable, None);
    assert_eq!(
        select(&b, MILAN, 0x0A00_11D9).best.unwrap().revision,
        0x0A00_11E1
    );
    // An Intel update after a container cannot be read as one.
    let end = b.len();
    b.extend(intel(0x30, 0x0003_06C3, 0x32, 976, &[]));
    let s = select(&b, HSW, 0x7);
    assert_eq!(s.best.unwrap().revision, 0x28);
    assert_eq!(s.unreadable, Some(Unreadable { offset: end }));
}

#[test]
fn a_damaged_update_falls_back_to_a_good_one() {
    let mut b = intel(0x27, 0x0003_06C3, 2, 976, &[]);
    b.extend(intel(0x28, 0x0003_06C3, 2, 976, &[]));
    b[1024 + 500] ^= 1;
    let s = select(&b, HSW, 1);
    assert_eq!(
        (s.best.unwrap().revision, s.matching, s.damaged),
        (0x27, 1, 1)
    );
}

#[test]
fn pre_production_updates_never_replace_released_ones() {
    let b = intel(0x8000_0028, 0x0003_06C3, 2, 976, &[]);
    assert_eq!(select(&b, HSW, 0).best, None);
    assert!(select(&b, HSW, 0x8000_0001).best.is_some());
}

#[test]
fn where_the_walk_stops() {
    assert_eq!(walk(&[]).count(), 0);
    assert_eq!(walk(&table(&[])).count(), 0, "a container without patches");
    let bad = |b: &[u8]| select(b, HSW, 0).unreadable.map(|u| u.offset);
    assert_eq!(bad(&[1]), Some(0));
    assert_eq!(bad(&[0; 64]), Some(0));
    let mut b = intel(1, 1, 1, 976, &[]);
    b.extend([0; 5]);
    assert_eq!(bad(&b), Some(1024));
    // After the good container, a bad table.
    let mut b = milan();
    let end = b.len();
    let mut t = table(&[]);
    put(&mut t, 4, 9);
    b.extend(t);
    assert_eq!(bad(&b), Some(end));
}

#[derive(Clone, Debug)]
struct Spec {
    rev: u32,
    which: usize,
    base: u32,
    damaged: bool,
}

fn specs() -> impl Strategy<Value = Vec<Spec>> {
    let one = (0u32..12, 0usize..3, 0u32..12, prop::bool::weighted(0.2));
    prop::collection::vec(
        one.prop_map(|(rev, which, base, damaged)| Spec {
            rev,
            which,
            base,
            damaged,
        }),
        0..8,
    )
}

proptest! {
    /// Random blobs against a plain reading of the rules.
    #[test]
    fn matches_a_reference(i in specs(), a in specs(), running in 0u32..12) {
        const ISIG: [u32; 3] = [0x306C3, 0x40651, 0x306D4];
        const ASIG: [u32; 3] = [0xA00F11, 0x870F10, 0xB40F40];
        let mut b = Vec::new();
        for s in &i {
            let at = b.len();
            b.extend(intel(s.rev, ISIG[s.which], 2, 976, &[]));
            if s.damaged { b[at + 700] ^= 0x40; }
        }
        for s in &a {
            // One container each, so the tables change along the way.
            b.extend(table(&[(ASIG[s.which], 7)]));
            let mut p = patch(s.rev, 7, s.base, 12);
            if s.damaged { put(&mut p, 24, 1); }
            b.extend(p);
        }
        for w in 0..3 {
            for (cpu, list, based) in [
                (Cpu::Intel { signature: ISIG[w], platform: 2 }, &i, false),
                (Cpu::Amd { signature: ASIG[w] }, &a, true),
            ] {
                let good: Vec<_> = list.iter().filter(|s| s.which == w && !s.damaged).collect();
                let ok = |s: &&&Spec| !based || s.base <= running;
                let newer = |s: &&&Spec| s.rev > running;
                let best = good.iter().filter(newer).filter(ok).map(|s| s.rev).max();
                let held = good.iter().filter(newer).filter(|s| !ok(s)).map(|s| s.rev).max();
                let got = select(&b, cpu, running);
                prop_assert_eq!(got.best.map(|c| c.revision), best);
                prop_assert_eq!(got.blocked.map(|c| c.revision), held.filter(|h| Some(*h) > best));
                prop_assert_eq!(got.matching as usize, good.len());
                prop_assert_eq!(
                    got.damaged as usize,
                    list.iter().filter(|s| s.which == w && s.damaged).count()
                );
                prop_assert_eq!(got.updates as usize, i.len() + a.len());
                prop_assert_eq!(got.unreadable, None);
            }
        }
    }

    /// Any bytes at all, and good blobs with random damage: no panic, no
    /// endless walk, and never an update outside the blob's rules.
    #[test]
    fn survives_anything(
        noise in prop::collection::vec(any::<u8>(), 0..300),
        hits in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 0..12),
        cut in any::<prop::sample::Index>(),
        running in any::<u32>(),
    ) {
        let mut b = intel(0x28, 0x306C3, 2, 1956, &[(0x40651, 2), (0x306D4, 2)]);
        b.extend(milan());
        for (at, v) in hits {
            let n = b.len();
            b[at.index(n)] = v;
        }
        let keep = cut.index(b.len() + 1);
        b.truncate(keep);
        for blob in [&b, &noise] {
            for cpu in [HSW, MILAN] {
                let s = select(blob, cpu, running);
                prop_assert!(s.updates as usize <= blob.len() / 64);
                if let Some(c) = s.best {
                    prop_assert!(cpu.newer(c.revision, running));
                }
            }
        }
    }
}
