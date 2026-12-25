//! The memory formats and command values. Bit positions are written out
//! from the specifications, apart from the code's: hand-worked values, and
//! [`field`], which cuts a field out of 128 bits by its highest and lowest
//! bit as the specifications number them.

use proptest::prelude::*;

use crate::amdvi::{self, event, queue as amdq, table as amdt};
use crate::vtd::{self, fault, queue, table};

fn field(v: [u64; 2], high: u32, low: u32) -> u64 {
    let v = u128::from(v[1]) << 64 | u128::from(v[0]);
    (v >> low & ((1 << (high - low + 1)) - 1)) as u64
}

/// The bits of `v` outside the given fields.
fn rest(v: [u64; 2], fields: &[(u32, u32)]) -> u128 {
    fields.iter().fold(
        u128::from(v[1]) << 64 | u128::from(v[0]),
        |v, &(high, low)| v & !(((1u128 << (high - low + 1)) - 1) << low),
    )
}

#[test]
fn vtd_commands_hand_worked() {
    use vtd::Command::*;
    // Everything off: only the command's own bit.
    assert_eq!(vtd::command(0, SetRootTable), 0x4000_0000);
    assert_eq!(vtd::command(0, EnableTranslation), 0x8000_0000);
    assert_eq!(vtd::command(0, FlushWriteBuffer), 0x0800_0000);
    assert_eq!(vtd::command(0, EnableQueue), 0x0400_0000);
    // Every status bit on: TE, EAFL, QIE, IRE and CFI (31, 28, 26, 25, 23)
    // stay, the one-shots RTPS, FLS, WBFS and IRTPS (30, 29, 27, 24) and
    // the reserved bits do not come back.
    assert_eq!(vtd::command(!0, EnableQueue), 0x9680_0000);
    assert_eq!(vtd::command(!0, SetRootTable), 0xD680_0000);
    // Translation on and a root table set once before (RTPS stays 1):
    // turning the queue on neither drops TE nor sets the table again.
    assert_eq!(vtd::command(0xC000_0000, EnableQueue), 0x8400_0000);
    // Turning it off drops QIE alone.
    assert_eq!(vtd::command(!0, DisableQueue), 0x9280_0000);
    // Interrupts: IRE is bit 25, SIRTP 24, CFI 23.
    assert_eq!(vtd::command(0, SetInterruptTable), 0x0100_0000);
    assert_eq!(vtd::command(0, EnableRemapping), 0x0200_0000);
    assert_eq!(vtd::command(!0, DisableRemapping), 0x9480_0000);
    assert_eq!(vtd::command(!0, BlockCompatibility), 0x9600_0000);
}

#[test]
fn vtd_command_done() {
    use vtd::Command::*;
    for (c, bit) in [
        (EnableTranslation, 31),
        (SetRootTable, 30),
        (EnableQueue, 26),
        (EnableRemapping, 25),
        (SetInterruptTable, 24),
    ] {
        assert!(c.done(1 << bit) && !c.done(!(1 << bit)));
    }
    // FECTL.IM is its top bit.
    assert_eq!(vtd::FAULT_INTERRUPT_MASKED, 0x8000_0000);
    // WBFS is 1 while the flush runs.
    assert!(FlushWriteBuffer.done(!(1 << 27)) && !FlushWriteBuffer.done(1 << 27));
    for (c, bit) in [
        (DisableQueue, 26),
        (DisableRemapping, 25),
        (BlockCompatibility, 23),
    ] {
        assert!(c.done(!(1 << bit)) && !c.done(1 << bit));
    }
}

#[test]
fn vtd_root_table_hand_worked() {
    use table::Mode::*;
    let at = 0x0000_0012_3456_7000;
    assert_eq!(table::root_register(at, Legacy), Some(0x12_3456_7000));
    assert_eq!(table::root_register(at, Scalable), Some(0x12_3456_7400));
    assert_eq!(
        table::read_root_register(0x12_3456_7000),
        Some((at, Legacy))
    );
    assert_eq!(
        table::read_root_register(0x12_3456_7400),
        Some((at, Scalable))
    );
    assert_eq!(table::read_root_register(0x12_3456_7800), None);
    assert_eq!(table::read_root_register(0x12_3456_7C00), None);
    assert_eq!(table::ROOT_BLOCKED, [0, 0]);
    assert_eq!(table::root_legacy(at), Some([0x12_3456_7001, 0]));
    assert_eq!(table::root_scalable(None, None), Some(table::ROOT_BLOCKED));
    assert_eq!(table::root_scalable(Some(at), None), Some([at | 1, 0]));
    assert_eq!(table::root_scalable(None, Some(at)), Some([0, at | 1]));
    // A table at 0 is present, not left out.
    assert_eq!(table::root_scalable(Some(0), None), Some([1, 0]));
    assert_eq!(table::root_scalable(Some(8), None), None);
    assert_eq!(table::root_scalable(None, Some(8)), None);
}

#[test]
fn vtd_queue_address_hand_worked() {
    use queue::Width::*;
    // One page of 256 descriptors; then 2^7 pages of wide ones.
    assert_eq!(queue::address_register(0x5000, 0, Narrow), Some(0x5000));
    assert_eq!(queue::address_register(0x8_0000, 7, Wide), Some(0x8_0807));
    assert_eq!(queue::address_register(0x5000, 8, Narrow), None);
    assert_eq!((Narrow.bytes(), Wide.bytes()), (16, 32));
}

/// Types: context 1, IOTLB 2, wait 5, PASID cache 7 (bits 3:0).
#[test]
fn vtd_descriptors_hand_worked() {
    use queue::{Invalidate::*, Scope::*};
    let e = |i: queue::Invalidate| i.encode();
    // Granularity 1 (bits 5:4) is global.
    assert_eq!(e(Contexts(All)), Some([0x11, 0]));
    assert_eq!(e(Contexts(Domain(0xABCD))), Some([0xABCD_0021, 0]));
    let c = Context {
        domain: 0xABCD,
        source: 0x1234,
    };
    assert_eq!(e(c), Some([0x1234_ABCD_0031, 0]));
    assert_eq!(e(Pasids(All)), Some([0x37, 0]));
    assert_eq!(e(Pasids(Domain(0xABCD))), Some([0xABCD_0007, 0]));
    // Interrupt entries, type 4: all, and by index in bits 47:32.
    assert_eq!(e(Interrupts), Some([0x04, 0]));
    assert_eq!(e(Interrupt(0xABCD)), Some([0xABCD_0000_0014, 0]));
    // With DW and DR, C0h.
    assert_eq!(e(Translations(All)), Some([0xD2, 0]));
    assert_eq!(e(Translations(Domain(0xABCD))), Some([0xABCD_00E2, 0]));
    // SW and FN, 60h.
    let w = |status| Wait {
        status,
        value: 0x8765_4321,
    };
    assert_eq!(
        e(w(0x1_0000_0004)),
        Some([0x8765_4321_0000_0065, 0x1_0000_0004])
    );
    assert_eq!(e(w(0x1_0000_0002)), None);
    assert_eq!(e(w(0x1_0000_0001)), None);
}

#[test]
fn vtd_fault_status_each_bit() {
    let on = |v| {
        let s = fault::Status::decode(v);
        [
            s.overflow,
            s.pending,
            s.queue_error,
            s.completion_error,
            s.timeout,
        ]
    };
    for (n, bit) in [0, 1, 4, 5, 6].into_iter().enumerate() {
        let mut want = [false; 5];
        want[n] = true;
        assert_eq!(on(1 << bit), want);
        assert_eq!(on(!(1 << bit)), want.map(|w| !w));
    }
    assert_eq!(fault::Status::decode(0xFFFF_12FF).first, 0x12);
    assert_eq!(
        fault::Status::decode(fault::Status::CLEAR_OVERFLOW).first,
        0
    );
    assert_eq!(
        on(fault::Status::CLEAR_OVERFLOW),
        [true, false, false, false, false]
    );
}

#[test]
fn vtd_fault_hand_worked() {
    use fault::{Access, Fault};
    // F, type read (T1), reason 2 (no context entry), from 00:02.0 (10h).
    let high = 1 << 63 | 1 << 62 | 2 << 32 | 0x10;
    let f = Fault {
        source: 0x10,
        access: Access::Read,
        reason: 2,
        address: 0x1234_5000,
        pasid: None,
        interrupt: false,
    };
    assert_eq!(Fault::decode([0x1234_5678, high]), Some(f));
    assert_eq!(fault::reason(f.reason), Some("no context entry for it"));
    // Without F there is no fault, whatever else is there.
    assert_eq!(Fault::decode([!0, !(1 << 63)]), None);
    assert_eq!(Fault::CLEAR, 1 << 63);
    // An interrupt request with index 18h, refused for its source (26h).
    let f = Fault::decode([0x18 << 48, 1 << 63 | 0x26 << 32 | 0xFA]).unwrap();
    assert_eq!((f.interrupt, f.address, f.source), (true, 0x18, 0xFA));
    // 20h to 26h are the interrupt remapping reasons.
    for r in 0..=255 {
        let f = Fault::decode([0, 1 << 63 | r << 32]).unwrap();
        assert_eq!(f.interrupt, (0x20..0x27).contains(&r), "{r:#x}");
        let named = matches!(r, 1..=0xD | 0x20..=0x26);
        assert_eq!(fault::reason(r as u8).is_some(), named, "{r:#x}");
    }
}

#[test]
fn amdvi_control_and_status_hand_worked() {
    use amdvi::{Enable, Status};
    assert_eq!(Enable::Translation.with(0), 0x1);
    assert_eq!(Enable::EventLog.with(0), 0x4);
    assert_eq!(Enable::Commands.with(0), 0x1000);
    for e in [Enable::Translation, Enable::EventLog, Enable::Commands] {
        assert_eq!(e.with(!0), !0);
        assert_eq!(e.with(1 << 40), 1 << 40 | e.with(0));
    }
    assert_eq!(amdvi::event_log_off(!0), !4);
    // Bits 2 and 12.
    assert_eq!(amdvi::queues_off(!0), !0x1004);
    // PassPW (8) asked for.
    assert_eq!((amdvi::fresh(0), amdvi::fresh(2)), (0, 0x100));
    assert!((13..64).all(|b| amdvi::Control::decode(1 << b).unknown));
    assert!(!amdvi::Control::decode(0x1FFF).unknown);
    // IVHD flags: HtTunEn 0, PassPW 1, ResPassPW 2, Isoc 3, Coherent 5 are
    // control bits 1, 8, 9, 11, 10. IotlbSup, PrefSup and PPRSup (4, 6, 7)
    // say what the unit has, and set nothing.
    let from = |f| amdvi::control_from_flags(f);
    assert_eq!(
        [0, 1, 2, 3, 5].map(|f| from(1 << f)),
        [2, 0x100, 0x200, 0x800, 0x400]
    );
    assert_eq!((from(0xD0), from(0xFF)), (0, 0xF02));
    assert!(amdvi::Control::decode(Enable::Translation.with(0)).enabled);
    let on = |v| {
        let s = Status::decode(v);
        [s.overflow, s.event_log_running, s.commands_running]
    };
    assert_eq!(on(1), [true, false, false]);
    assert_eq!(on(1 << 3), [false, true, false]);
    assert_eq!(on(1 << 4), [false, false, true]);
    assert_eq!(on(!(1 | 1 << 3 | 1 << 4)), [false; 3]);
    assert_eq!(on(Status::CLEAR_OVERFLOW), [true, false, false]);
}

#[test]
fn amdvi_device_table_hand_worked() {
    // 65,536 entries of 32 bytes: 2 MiB, 512 pages, size field 1FFh.
    assert_eq!(amdt::TABLE_BYTES, 2 << 20);
    assert_eq!(amdt::base_register(0x4020_0000), Some(0x4020_01FF));
    assert_eq!(amdt::read_base_register(0x4020_01FF), (0x4020_0000, 65536));
    // The injector's empty table: one page, 128 entries.
    assert_eq!(amdt::read_base_register(0x5000), (0x5000, 128));
    // Bits outside the two fields are not address or size.
    let all = amdt::read_base_register(!0);
    assert_eq!(all, (0x000F_FFFF_FFFF_F000, 65536));
}

/// Field by field, in the specification's numbering of the 256 bits.
#[test]
fn amdvi_blocked_entry() {
    let empty = 0x000F_FFFF_FFFF_F000;
    let dma = amdt::blocked(empty).unwrap();
    let interrupts = amdt::INTERRUPTS_BLOCKED;
    // V and TV set, paging mode (11:9) 4, the table, IR and IW (61, 62)
    // clear.
    assert_eq!((field(dma, 0, 0), field(dma, 1, 1)), (1, 1));
    assert_eq!((field(dma, 11, 9), field(dma, 62, 61)), (4, 0));
    assert_eq!(field(dma, 51, 12) << 12, empty);
    // Nothing else in the DMA half: no PPR, GV, I (52, 55, 96), domain 0.
    assert_eq!(rest(dma, &[(1, 0), (11, 9), (51, 12)]), 0);
    // Not a page.
    assert_eq!(amdt::blocked(0x1008), None);
    // Interrupts that pass differ by IV alone.
    assert_eq!(amdt::INTERRUPTS_PASS, [0, 0]);
    // IV (128) set, IntCtl (189:188) 0, no pass-through (184 to 186, 190,
    // 191), no table.
    assert_eq!(field(interrupts, 0, 0), 1);
    assert_eq!(rest(interrupts, &[(0, 0)]), 0);
}

#[test]
fn amdvi_ring_base_hand_worked() {
    // 256 entries, 4 KiB: length code 8 in 59:56. 32,768: code 15.
    assert_eq!(amdq::base_register(0x5000, 8), Some(0x0800_0000_0000_5000));
    assert_eq!(
        amdq::base_register(0x8_0000, 15),
        Some(0x0F00_0000_0008_0000)
    );
    assert_eq!(amdq::base_register(0x5000, 7), None);
    assert_eq!(amdq::base_register(0x5000, 16), None);
    assert_eq!(amdq::ENTRY_BYTES << 8, 4096);
}

/// Opcodes in bits 63:60: 1 wait, 2 device entry, 3 pages, 8 all.
#[test]
fn amdvi_commands_hand_worked() {
    use amdq::Command::*;
    let w = |store| {
        Wait {
            store,
            value: 0x0123_4567_89AB_CDEF,
        }
        .encode()
    };
    assert_eq!(
        w(0x1_0000_0008),
        Some([0x1000_0001_0000_0009, 0x0123_4567_89AB_CDEF])
    );
    assert_eq!(w(0x1_0000_0004), None);
    assert_eq!(w(0x1_0000_0001), None);
    assert_eq!(w(1 << 52), None);
    assert!(w(0x000F_FFFF_FFFF_FFF8).is_some());
    assert_eq!(
        DeviceEntry(0xFFFE).encode(),
        Some([0x2000_0000_0000_FFFE, 0])
    );
    assert_eq!(
        Interrupts(0xFFFE).encode(),
        Some([0x5000_0000_0000_FFFE, 0])
    );
    assert_eq!(
        Domain(0xABCD).encode(),
        Some([0x3000_ABCD_0000_0000, 0x7FFF_FFFF_FFFF_F003])
    );
}

#[test]
fn amdvi_events_hand_worked() {
    use event::{Event, Kind};
    let decode = |first: u64| Event::decode([first, 0xFEED_F00D]);
    assert_eq!(decode(!(0xF << 60)), None);
    // A refused write (RW, bit 53) by 00:02.0 in domain 7.
    let e = decode(2 << 60 | 1 << 53 | 7 << 32 | 0x10).unwrap();
    let fault = |domain, write, interrupt| Kind::PageFault {
        domain,
        write,
        interrupt,
    };
    assert_eq!(
        e,
        Event {
            kind: fault(7, true, false),
            source: Some(0x10),
            address: 0xFEED_F00D
        }
    );
    // A refused interrupt (I, bit 51); then every other flag set.
    assert_eq!(
        decode(2 << 60 | 1 << 51).unwrap().kind,
        fault(0, false, true)
    );
    let others = 0xF_FFFF << 48 & !(1 << 53 | 1 << 51);
    assert_eq!(
        decode(2 << 60 | (others & !(0xF << 60))).unwrap().kind,
        fault(0, false, false)
    );
    let from_device = [
        (1, Kind::IllegalEntry),
        (3, Kind::DeviceTableError),
        (4, Kind::PageTableError),
        (8, Kind::InvalidRequest),
    ];
    for (code, kind) in from_device {
        let e = decode(code << 60 | 0xABCD).unwrap();
        assert_eq!((e.kind, e.source), (kind, Some(0xABCD)));
    }
    let own = [
        (5, Kind::IllegalCommand),
        (6, Kind::CommandError),
        (7, Kind::InvalidationTimeout),
        (9, Kind::Other(9)),
        (15, Kind::Other(15)),
    ];
    for (code, kind) in own {
        let e = decode(code << 60 | 0xABCD).unwrap();
        assert_eq!((e.kind, e.source, e.address), (kind, None, 0xFEED_F00D));
    }
}

/// Mostly aligned, sometimes not, sometimes too high.
fn address() -> impl Strategy<Value = u64> {
    prop_oneof![
        (0u64..1 << 40).prop_map(|p| p << 12),
        any::<u64>(),
        (0u32..64).prop_map(|b| 1 << b),
    ]
}

proptest! {
    #![proptest_config(super::config(3000))]

    /// Every address field holds the address it was given, or refuses it;
    /// and refuses only what is not a 4 KiB page below 2^52.
    #[test]
    fn addresses_are_kept_or_refused(phys in address(), order in 0u8..20) {
        use queue::Width::*;
        use table::Mode::*;
        let good = phys % 4096 == 0 && phys < 1 << 52;
        for mode in [Legacy, Scalable] {
            let r = table::root_register(phys, mode);
            prop_assert_eq!(r.and_then(table::read_root_register), good.then_some((phys, mode)));
        }
        let r = amdt::base_register(phys).map(amdt::read_base_register);
        prop_assert_eq!(r, good.then_some((phys, amdt::ENTRIES)));
        let entry = table::root_legacy(phys);
        prop_assert_eq!(entry.map(|e| field(e, 63, 12) << 12), good.then_some(phys));
        prop_assert_eq!(table::root_scalable(Some(phys), Some(phys)).is_some(), good);
        for (width, dw) in [(Narrow, 0), (Wide, 1)] {
            let r = queue::address_register(phys, order, width);
            prop_assert_eq!(r.is_some(), good && order <= 7);
            if let Some(r) = r {
                let r = [r, 0];
                prop_assert_eq!(field(r, 63, 12) << 12, phys);
                prop_assert_eq!((field(r, 11, 11), field(r, 2, 0)), (dw, u64::from(order)));
                prop_assert_eq!(rest(r, &[(63, 11), (2, 0)]), 0);
            }
        }
        let r = amdq::base_register(phys, order);
        prop_assert_eq!(r.is_some(), good && (8..16).contains(&order));
        if let Some(r) = r {
            prop_assert_eq!(field([r, 0], 51, 12) << 12, phys);
            prop_assert_eq!(field([r, 0], 59, 56), u64::from(order));
        }
    }

    /// A command changes nothing that was on, whatever the status.
    #[test]
    fn vtd_commands_change_one_thing(gsts: u32) {
        use vtd::Command::*;
        for (c, own) in [(DisableQueue, 26), (DisableRemapping, 25), (BlockCompatibility, 23)] {
            let keeps = [31, 28, 26, 25, 23].iter().filter(|b| **b != own).map(|b| 1 << b).sum::<u32>();
            prop_assert_eq!(vtd::command(gsts, c), gsts & keeps);
        }
        for (c, own) in [(EnableTranslation, 31), (SetRootTable, 30), (FlushWriteBuffer, 27), (EnableQueue, 26), (EnableRemapping, 25), (SetInterruptTable, 24)] {
            let v = vtd::command(gsts, c);
            prop_assert_ne!(v & 1 << own, 0);
            for keep in [31, 28, 26, 25, 23] {
                if keep != own {
                    prop_assert_eq!(v & 1 << keep, gsts & 1 << keep);
                }
            }
            for one_shot in [30, 29, 27, 24] {
                if one_shot != own {
                    prop_assert_eq!(v & 1 << one_shot, 0);
                }
            }
            prop_assert_eq!(v & 0x007F_FFFF, 0);
        }
    }

    /// Each field of a fault record comes from its own bits.
    #[test]
    fn vtd_faults_decode_field_by_field(low: u64, high: u64) {
        use fault::Access;
        let r = [low, high];
        let f = fault::Fault::decode(r);
        prop_assert_eq!(f.is_some(), field(r, 127, 127) == 1);
        let Some(f) = f else { return Ok(()) };
        prop_assert_eq!(u64::from(f.source), field(r, 79, 64));
        prop_assert_eq!(u64::from(f.reason), field(r, 103, 96));
        let access = match (field(r, 126, 126), field(r, 92, 92)) {
            (0, 0) => Access::Write,
            (0, _) => Access::Page,
            (_, 0) => Access::Read,
            _ => Access::Atomic,
        };
        prop_assert_eq!(f.access, access);
        let pasid = (field(r, 95, 95) == 1).then_some(field(r, 123, 104) as u32);
        prop_assert_eq!(f.pasid, pasid);
        let address = if f.interrupt { field(r, 63, 48) } else { field(r, 63, 12) << 12 };
        prop_assert_eq!(f.address, address);
    }

    /// Every descriptor's fields are where the specification has them, and
    /// its reserved bits are 0.
    #[test]
    fn vtd_descriptors_field_by_field(domain: u16, source: u16, value: u32, status in address()) {
        use queue::{Invalidate::*, Scope::*};
        let d = Context { domain, source }.encode().unwrap();
        prop_assert_eq!(field(d, 31, 16), u64::from(domain));
        prop_assert_eq!(field(d, 47, 32), u64::from(source));
        prop_assert_eq!(rest(d, &[(47, 16)]), 0x31);
        for (i, low) in [(Contexts(Domain(domain)), 0x21), (Pasids(Domain(domain)), 0x07), (Translations(Domain(domain)), 0xE2)] {
            let d = i.encode().unwrap();
            prop_assert_eq!(field(d, 31, 16), u64::from(domain));
            prop_assert_eq!(rest(d, &[(31, 16)]), low);
        }
        let w = Wait { status, value }.encode();
        prop_assert_eq!(w.is_some(), status % 4 == 0);
        if let Some(w) = w {
            prop_assert_eq!(field(w, 63, 32), u64::from(value));
            prop_assert_eq!(field(w, 127, 66) << 2, status);
        }
    }
}

#[test]
fn amdvi_silent_entry() {
    use crate::amdvi::table::{DMA_SILENT, INTERRUPTS_SILENT};
    // SA, bit 98, is bit 34 of the second word.
    assert_eq!(DMA_SILENT, 0x4_0000_0000);
    // IG, bit 133: bit 5 of the third word.
    assert_eq!(INTERRUPTS_SILENT, 0x20);
}
