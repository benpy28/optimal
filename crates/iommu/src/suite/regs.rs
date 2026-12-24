use proptest::prelude::*;

use crate::{amdvi, vtd};

/// Every field at once, from a value put together bit by bit.
#[test]
fn vtd_hand_worked() {
    // ND 2 (8-bit domain IDs), RWBF, PHMR, SAGAW 4-level (bit 10), MGAW 47
    // (48 bits), FRO 0x40 (0x400 bytes), NFR 7 (8 records).
    let cap = 2 | 1 << 4 | 1 << 6 | 1 << 10 | 47 << 16 | 0x40 << 24 | 7 << 40;
    // C, IR, IRO 0x50 (0x500 bytes), SMTS.
    let ecap = 1 | 1 << 3 | 0x50 << 8 | 1 << 43;
    let c = vtd::Caps::decode(cap, ecap);
    assert_eq!(
        c,
        vtd::Caps {
            domain_bits: 8,
            write_buffer_flush: true,
            pmr: true,
            caching_mode: false,
            levels3: false,
            levels4: true,
            levels5: false,
            address_bits: 48,
            fault_offset: 0x400,
            fault_records: 8,
            coherent: true,
            queued_invalidation: false,
            interrupt_remapping: true,
            x2apic: false,
            iotlb_offset: 0x500,
            scalable: true,
            scalable_second_stage: false,
        }
    );
    // The IOTLB registers end at 0x510, the 8 records at 0x480.
    assert_eq!(c.register_bytes(), 0x510);
    // With 32 records they end at 0x600.
    let c = vtd::Caps::decode(cap | 31 << 40, ecap);
    assert_eq!(c.register_bytes(), 0x600);
}

/// Each flag bit alone sets only its own field.
#[test]
fn vtd_each_bit_alone() {
    let flags = |cap, ecap| {
        let c = vtd::Caps::decode(cap, ecap);
        [
            c.write_buffer_flush,
            c.pmr,
            c.caching_mode,
            c.levels3,
            c.levels4,
            c.levels5,
            c.coherent,
            c.queued_invalidation,
            c.interrupt_remapping,
            c.x2apic,
            c.scalable,
            c.scalable_second_stage,
        ]
        .iter()
        .enumerate()
        .filter(|(_, on)| **on)
        .map(|(i, _)| i)
        .collect::<Vec<_>>()
    };
    for (bit, field) in [(4, 0), (5, 1), (6, 1), (7, 2), (9, 3), (10, 4), (11, 5)] {
        assert_eq!(flags(1 << bit, 0), [field]);
        assert_eq!(flags(!(1u64 << bit), 0).contains(&field), field == 1);
    }
    for (bit, field) in [(0, 6), (1, 7), (3, 8), (43, 10), (46, 11)] {
        assert_eq!(flags(0, 1 << bit), [field]);
    }
    // EIM means nothing without IR.
    assert_eq!(flags(0, 1 << 4), [0usize; 0]);
    assert_eq!(flags(0, 1 << 4 | 1 << 3), [8, 9]);
    // ND: 4 bits up to 16; 7 is reserved.
    let nd: Vec<u8> = (0..8)
        .map(|n| vtd::Caps::decode(n, 0).domain_bits)
        .collect();
    assert_eq!(nd, [4, 6, 8, 10, 12, 14, 16, 16]);
    // The widest fields stay in their own bits.
    let c = vtd::Caps::decode(!0, !0);
    assert_eq!(
        (c.address_bits, c.fault_offset, c.fault_records),
        (64, 0x3FF0, 256)
    );
    assert_eq!((c.iotlb_offset, c.register_bytes()), (0x3FF0, 0x4FF0));
}

#[test]
fn vtd_status() {
    let on = |g| {
        let s = vtd::Status::decode(g);
        [
            s.translation,
            s.queued_invalidation,
            s.interrupt_remapping,
            s.compatibility_interrupts,
        ]
    };
    assert_eq!(on(1 << 31), [true, false, false, false]);
    assert_eq!(on(1 << 26), [false, true, false, false]);
    assert_eq!(on(1 << 25), [false, false, true, false]);
    assert_eq!(on(1 << 23), [false, false, false, true]);
    assert_eq!(on(!(1 << 31 | 1 << 26 | 1 << 25 | 1 << 23)), [false; 4]);
    // EPM (bit 31) is the request; PRS (bit 0) is what is so.
    assert!(vtd::protected_memory_on(1) && !vtd::protected_memory_on(1 << 31));
}

#[test]
fn amdvi_registers() {
    assert_eq!(amdvi::REGISTER_BYTES, 0x4000);
    assert!(amdvi::Control::decode(1).enabled);
    assert!(!amdvi::Control::decode(!1).enabled);
    let f = |v| {
        let f = amdvi::Features::decode(v);
        (f.x2apic, f.invalidate_all, f.levels)
    };
    assert_eq!(f(0), (false, false, Some(4)));
    assert_eq!(f(1 << 2), (true, false, Some(4)));
    assert_eq!(f(1 << 6 | 1 << 10), (false, true, Some(5)));
    assert_eq!(f(2 << 10), (false, false, Some(6)));
    assert_eq!(f(3 << 10), (false, false, None));
    assert_eq!(f(!(1 << 2 | 1 << 6 | 3 << 10)), (false, false, Some(4)));
}

proptest! {
    #![proptest_config(super::config(3000))]

    #[test]
    fn vtd_offsets_are_in_the_register_bytes(cap: u64, ecap: u64) {
        let c = vtd::Caps::decode(cap, ecap);
        prop_assert!(c.iotlb_offset + 16 <= c.register_bytes());
        prop_assert!(c.fault_offset + 16 * u64::from(c.fault_records) <= c.register_bytes());
        prop_assert!(c.register_bytes() <= 0x4FF0);
    }
}
