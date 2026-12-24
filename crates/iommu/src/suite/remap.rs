//! Interrupt remapping tables: hand-worked entries, and tables read back by
//! model units that look messages up the way the specifications describe.

use std::collections::BTreeMap;

use proptest::prelude::*;

use super::build::Pages;
use crate::amdvi::{build::Tables, remap as amd};
use crate::interrupt::{Deliver, Interrupt};
use crate::mem::Memory;
use crate::vtd::remap::{self as vtd, Sender, Table};

fn fixed(vector: u8, level: bool, apic_id: u32) -> Interrupt {
    Interrupt {
        deliver: Deliver::Fixed(vector),
        level,
        apic_id,
    }
}

const NMI: Interrupt = Interrupt {
    deliver: Deliver::Nmi,
    level: false,
    apic_id: 3,
};

#[test]
fn vtd_address_register_hand_worked() {
    // 2 entries are size 0; 65,536 are size 15; EIME is bit 11.
    assert_eq!(vtd::address_register(0x5000, 1, false), Some(0x5000));
    assert_eq!(vtd::address_register(0x5000, 12, true), Some(0x580B));
    assert_eq!(vtd::address_register(0x5000, 16, false), Some(0x500F));
    assert_eq!(vtd::address_register(0x5000, 0, false), None);
    assert_eq!(vtd::address_register(0x5000, 17, false), None);
    assert_eq!(vtd::address_register(0x5008, 8, false), None);
    assert!(vtd::extended(0x580B) && !vtd::extended(!0x800));
}

/// Low: P 1, TM bit 4, DLM 7:5, vector 23:16, destination 63:32 (an 8-bit
/// one in 47:40). High: ID 15:0, SVT 19:18.
#[test]
fn vtd_entry_hand_worked() {
    let id = Sender::Id(0xF8A0);
    let e = |i, s, x| vtd::entry(i, s, x);
    assert_eq!(
        e(fixed(0x31, false, 3), id, false),
        Some([0x0000_0300_0031_0001, 0x4_F8A0])
    );
    assert_eq!(
        e(fixed(0x31, true, 3), id, true),
        Some([0x0000_0003_0031_0011, 0x4_F8A0])
    );
    assert_eq!(
        e(NMI, Sender::Buses(2, 3), false),
        Some([0x0000_0300_0000_0081, 0x8_0203])
    );
    // 8-bit IDs up to FEh, 32-bit ones up to FFFFFFFEh: all ones is every
    // CPU.
    assert!(e(fixed(0x20, false, 0xFE), id, false).is_some());
    assert_eq!(e(fixed(0x20, false, 0xFF), id, false), None);
    assert_eq!(e(fixed(0x20, false, 0x100), id, false), None);
    assert_eq!(
        e(fixed(0x20, false, 0xFFFF_FFFE), id, true),
        Some([0xFFFF_FFFE_0020_0001, 0x4_F8A0])
    );
    assert_eq!(e(fixed(0x20, false, u32::MAX), id, true), None);
    // CPU exceptions.
    assert_eq!(e(fixed(0x1F, false, 0), id, true), None);
}

#[test]
fn vtd_table_limits() {
    let mut mem = Pages::new(1);
    let at = mem.page().unwrap();
    assert!(Table::new(at + 8, 4, false, 0).is_none());
    assert!(Table::new(at, 4, false, 17).is_none());
    // Every entry a pin's: none is free.
    let t = Table::new(at, 4, false, 16).unwrap();
    assert!(!t.extended());
    assert_eq!(t.free(&mem), None);
    // 24 pins of 256 entries: 24 is the first free one, and is again once
    // blocked. The last one is used too.
    let t = Table::new(at, 8, true, 24).unwrap();
    assert_eq!(t.register(), Some(at | 0x807));
    assert!(t.extended());
    let e = vtd::entry(fixed(0x40, false, 0), Sender::Id(1), true).unwrap();
    for n in 24..256 {
        assert_eq!(t.free(&mem), Some(n));
        t.fill(&mut mem, n, e);
        assert_eq!(t.get(&mem, n), e);
    }
    assert_eq!(t.free(&mem), None);
    t.block(&mut mem, 77);
    assert_eq!((t.free(&mem), t.get(&mem, 77)), (Some(77), [0, 0]));
    // The pins' were never touched.
    assert_eq!(t.get(&mem, 23), [0, 0]);
}

/// Memory that notes the order of writes.
struct Noted(Pages, Vec<(u64, u64)>);

impl Memory for Noted {
    fn page(&mut self) -> Option<u64> {
        self.0.page()
    }
    fn large_page(&mut self) -> Option<u64> {
        self.0.large_page()
    }
    fn read(&self, phys: u64) -> u64 {
        self.0.read(phys)
    }
    fn write(&mut self, phys: u64, value: u64) {
        self.1.push((phys, value));
        self.0.write(phys, value);
    }
}

/// The unit may read an entry between any two writes: it must never find
/// it present with the other half not yet, or no longer, right.
#[test]
fn vtd_half_an_entry_never_counts() {
    let mut mem = Noted(Pages::new(1), vec![]);
    let at = mem.page().unwrap();
    let t = Table::new(at, 8, true, 0).unwrap();
    let e = vtd::entry(fixed(0x40, false, 0), Sender::Id(1), true).unwrap();
    t.fill(&mut mem, 5, e);
    t.block(&mut mem, 5);
    assert_eq!(
        mem.1,
        [(at + 88, e[1]), (at + 80, e[0]), (at + 80, 0), (at + 88, 0)]
    );
}

#[test]
fn amd_hand_worked() {
    // IV (0), length 8 (4:1), address, NMIPass (58), IntCtl 2 (61:60).
    assert_eq!(
        amd::device_half(0x12_3456_7080, false),
        Some([0x2000_0012_3456_7091, 0])
    );
    assert_eq!(
        amd::device_half(0x5000, true),
        Some([0x2400_0000_0000_5011, 0])
    );
    assert_eq!(amd::device_half(0x5040, false), None);
    assert_eq!(amd::device_half(1 << 52, false), None);
    assert_eq!(
        amd::table_of([0x2400_0012_3456_7091, 0]),
        Some(0x12_3456_7080)
    );
    // Not valid; blocked; passed on unmapped.
    assert_eq!(amd::table_of([0x2000_0000_0000_5010, 0]), None);
    assert_eq!(amd::table_of([0x0000_0000_0000_5011, 0]), None);
    assert_eq!(amd::table_of([0x1000_0000_0000_5011, 0]), None);
    // RemapEn, destination 15:8, vector 23:16; RqEoi (5) for level.
    assert_eq!(amd::entry(fixed(0x31, false, 3)), Some((0x31, 0x31_0301)));
    assert_eq!(amd::entry(fixed(0x31, true, 3)), Some((0x31, 0x31_0321)));
    assert_eq!(amd::entry(fixed(0x1F, false, 3)), None);
    assert_eq!(amd::entry(fixed(0x31, false, 0xFF)), None);
    assert_eq!(amd::entry(NMI), None);
}

/// 00:14.0's table, made once; its DMA half and the entries beside it stay
/// blocked, and a later NMI permission is kept.
#[test]
fn amd_device_table() {
    let mut mem = Pages::new(4);
    let mut t = Tables::new(&mut mem, true).unwrap();
    let base = t.base_register().unwrap() & !0xFFF;
    let table = t.remap(&mut mem, 0xA0, false).unwrap();
    let half = |mem: &Pages, id: u64| mem.read(base + id * 32 + 16);
    assert_eq!(half(&mem, 0xA0), 0x2000_0000_0000_0011 | table);
    assert_eq!(t.remap(&mut mem, 0xA0, true), Some(table));
    assert_eq!(t.remap(&mut mem, 0xA0, false), Some(table));
    assert_eq!(half(&mem, 0xA0), 0x2400_0000_0000_0011 | table);
    assert_eq!((half(&mem, 0x9F), half(&mem, 0xA1)), (1, 1));
    assert_eq!(mem.read(base + 0xA0 * 32), t.blocked()[0]);
    // Another one gets its own; then memory is out, and the third stays
    // blocked.
    let other = t.remap(&mut mem, 0xA8, false).unwrap();
    assert_ne!(other, table);
    assert_eq!(t.remap(&mut mem, 0xB0, false), None);
    assert_eq!(half(&mem, 0xB0), 1);
    // Without remapping, interrupts pass (IV clear).
    let mut mem = Pages::new(2);
    let t = Tables::new(&mut mem, false).unwrap();
    let base = t.base_register().unwrap() & !0xFFF;
    assert_eq!((mem.read(base), mem.read(base + 16)), (t.blocked()[0], 0));
}

/// What an AMD unit makes of a fixed interrupt with this data from
/// `source`: the vector and APIC ID, or `None` if it blocks it.
fn amd_message(mem: &Pages, base: u64, source: u16, data: u32) -> Option<(u8, u8)> {
    let half = mem.read(base + u64::from(source) * 32 + 16);
    assert_eq!(half & 1, 1, "passed unmapped");
    if half >> 60 & 3 == 0 {
        return None;
    }
    assert_eq!(half >> 60 & 3, 2);
    let offset = u64::from(data & 0x7FF);
    if offset >= 1 << (half >> 1 & 0xF) {
        return None;
    }
    let at = (half & 0x000F_FFFF_FFFF_FFC0) + 4 * offset;
    let e = (mem.read(at & !7) >> (8 * (at & 4))) as u32;
    // Fixed, physical, nothing reserved set.
    assert_eq!(e & 0xFF00_00FE, 0);
    (e & 1 != 0).then_some(((e >> 16) as u8, (e >> 8) as u8))
}

proptest! {
    #![proptest_config(super::config(300))]

    /// Any grants and withdrawals to any sources: each source raises what
    /// it was given and nothing else, whatever the message says.
    #[test]
    fn amd_sources_raise_their_own_only(
        steps in prop::collection::vec((0u16..4, any::<u8>(), 0u32..0xFF, any::<bool>()), 1..40),
        data in prop::collection::vec(any::<u16>(), 20),
    ) {
        let mut mem = Pages::new(20);
        let mut t = Tables::new(&mut mem, true).unwrap();
        let base = t.base_register().unwrap() & !0xFFF;
        let mut model: BTreeMap<(u16, u8), u8> = BTreeMap::new();
        for (source, vector, apic_id, give) in steps {
            let table = t.remap(&mut mem, source, false).unwrap();
            let entry = amd::entry(fixed(vector, false, apic_id));
            prop_assert_eq!(entry.is_some(), vector >= 0x20);
            let Some((at, entry)) = entry else { continue };
            prop_assert_eq!(at, vector);
            if give {
                amd::set(&mut mem, table, vector, entry);
                model.insert((source, vector), apic_id as u8);
                prop_assert_eq!(amd::get(&mem, table, vector), entry);
            } else {
                amd::set(&mut mem, table, vector, 0);
                model.remove(&(source, vector));
            }
        }
        for source in 0..5 {
            for d in (0..0x100).chain(data.iter().copied()) {
                let vector = u8::try_from(d & 0x7FF).ok();
                let want = vector.and_then(|v| model.get(&(source, v)).map(|id| (v, *id)));
                prop_assert_eq!(amd_message(&mem, base, source, u32::from(d)), want);
            }
        }
    }

    /// Each field of an Intel entry is where the specification has it.
    #[test]
    fn vtd_entry_field_by_field(vector in 0x20u8.., level: bool, apic_id in 0u32..0xFF, id: u16, buses: bool, extended: bool) {
        let sender = if buses { Sender::Buses((id >> 8) as u8, id as u8) } else { Sender::Id(id) };
        let [low, high] = vtd::entry(fixed(vector, level, apic_id), sender, extended).unwrap();
        let destination = if extended { apic_id } else { apic_id << 8 };
        prop_assert_eq!((low >> 32) as u32, destination);
        prop_assert_eq!((low >> 16) as u16, u16::from(vector));
        prop_assert_eq!(low as u16, 1 | u16::from(level) << 4);
        prop_assert_eq!((high as u16, high >> 16), (id, if buses { 8 } else { 4 }));
    }
}
