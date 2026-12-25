//! Domains while a unit uses them: pages mapped and unmapped, and devices
//! put in and taken out, read back by the model units of [`super::build`].

use std::collections::BTreeMap;

use proptest::prelude::*;

use super::build::{Pages, amd_request, caps, request};
use crate::amdvi;
use crate::domain::Domain;
use crate::mem::{Memory, Range, Refused, group};
use crate::vtd::build::{Tables, mode};

/// A unit of either kind, with what both can do.
enum Unit {
    Vtd(Tables),
    AmdVi(amdvi::build::Tables),
}

impl Unit {
    /// Kind 0 is Intel in legacy mode, 1 in scalable mode, 2 AMD.
    fn new(mem: &mut Pages, kind: u8) -> Unit {
        if kind == 2 {
            return Unit::AmdVi(amdvi::build::Tables::new(mem, true).unwrap());
        }
        let c = caps([true, false, false], 39, kind == 1, 8);
        Unit::Vtd(Tables::new(mem, &c, mode(&c)).unwrap())
    }
    fn domain(&mut self, mem: &mut Pages) -> Domain {
        match self {
            Unit::Vtd(t) => t.domain(mem).unwrap(),
            Unit::AmdVi(t) => t.domain(mem).unwrap(),
        }
    }
    fn attach(&self, mem: &mut Pages, source: u16, d: &mut Domain) {
        match self {
            Unit::Vtd(t) => t.attach(mem, source, d).unwrap(),
            Unit::AmdVi(t) => t.attach(mem, source, d),
        }
    }
    fn detach(&self, mem: &mut Pages, source: u16) {
        match self {
            Unit::Vtd(t) => t.detach(mem, source).unwrap(),
            Unit::AmdVi(t) => {
                let entry = (t.base_register().unwrap() & !0xFFF) + 32 * u64::from(source);
                let [low, high] = t.blocked();
                mem.write(entry, low);
                mem.write(entry + 8, high);
            }
        }
    }
    fn ask(&self, mem: &Pages, source: u16, at: u64, write: bool) -> Option<(u64, u16)> {
        match self {
            Unit::Vtd(t) => request(mem, t.root_register().unwrap(), source, at, write),
            Unit::AmdVi(t) => amd_request(mem, t.base_register().unwrap(), source, at, write),
        }
    }
}

#[test]
fn map_and_unmap_hand_worked() {
    for kind in 0..3 {
        let mut mem = Pages::new(100);
        let mut unit = Unit::new(&mut mem, kind);
        let mut d = unit.domain(&mut mem);
        unit.attach(&mut mem, 0xA0, &mut d);
        // In a domain with nothing in it, everything is blocked still.
        assert_eq!(unit.ask(&mem, 0xA0, 0x10_0000, false), None);
        // 100000h leads to 1_2345_6000h, to read only; the next page to
        // 5000h, to write too.
        assert_eq!(d.map(&mut mem, 0x10_0000, 0x1_2345_6000, false), Ok(()));
        assert_eq!(d.map(&mut mem, 0x10_1000, 0x5000, true), Ok(()));
        let ask = |mem: &Pages, at, write| unit.ask(mem, 0xA0, at, write).map(|r| r.0);
        assert_eq!(ask(&mem, 0x10_0ABC, false), Some(0x1_2345_6ABC));
        assert_eq!(ask(&mem, 0x10_0ABC, true), None);
        assert_eq!(ask(&mem, 0x10_1FFF, true), Some(0x5FFF));
        // Not under its own address, nor for another device.
        assert_eq!(ask(&mem, 0x5000, false), None);
        assert_eq!(unit.ask(&mem, 0xA1, 0x10_1000, false), None);
        // What is there stays; bad addresses are refused.
        let refused = |mem: &mut Pages, at, phys| d.map(mem, at, phys, true);
        assert_eq!(refused(&mut mem, 0x10_0000, 0x7000), Err(Refused::Taken));
        assert_eq!(refused(&mut mem, 0x10_2008, 0x7000), Err(Refused::Range));
        assert_eq!(refused(&mut mem, 0x10_2000, 0x7008), Err(Refused::Range));
        assert_eq!(refused(&mut mem, 0x10_2000, 1 << 52), Err(Refused::Range));
        assert_eq!(refused(&mut mem, d.end(), 0x7000), Err(Refused::Range));
        assert_eq!(refused(&mut mem, d.end() - 4096, 0x7000), Ok(()));
        assert_eq!(ask(&mem, 0x10_0000, false), Some(0x1_2345_6000));
        // Unmapped once, and only that page.
        assert_eq!(d.unmap(&mut mem, 0x10_0000), Some(0x1_2345_6000));
        assert_eq!(d.unmap(&mut mem, 0x10_0000), None);
        assert_eq!(d.unmap(&mut mem, 0x7000_0000), None);
        assert_eq!(d.unmap(&mut mem, d.end()), None);
        assert_eq!(ask(&mem, 0x10_0000, false), None);
        assert_eq!(ask(&mem, 0x10_1000, true), Some(0x5000));
        // And free for something else, to write too this time.
        assert_eq!(d.map(&mut mem, 0x10_0000, 0x9000, true), Ok(()));
        assert_eq!(ask(&mem, 0x10_0000, true), Some(0x9000));
    }
}

#[test]
fn two_devices_in_one_domain() {
    for kind in 0..3 {
        let mut mem = Pages::new(100);
        let mut unit = Unit::new(&mut mem, kind);
        let mut d = unit.domain(&mut mem);
        let mut other = unit.domain(&mut mem);
        assert_ne!(d.id, other.id);
        d.map(&mut mem, 0x10_0000, 0x5000, true).unwrap();
        other.map(&mut mem, 0x10_0000, 0x6000, true).unwrap();
        for s in [0x218, 0x2F8] {
            unit.attach(&mut mem, s, &mut d);
        }
        unit.attach(&mut mem, 0x300, &mut other);
        let ask = |mem: &Pages, s| unit.ask(mem, s, 0x10_0000, true);
        assert_eq!(ask(&mem, 0x218), Some((0x5000, d.id)));
        assert_eq!(ask(&mem, 0x2F8), Some((0x5000, d.id)));
        assert_eq!(ask(&mem, 0x300), Some((0x6000, other.id)));
        // One leaves, and comes back; the others notice nothing.
        unit.detach(&mut mem, 0x218);
        assert_eq!(ask(&mem, 0x218), None);
        assert_eq!(ask(&mem, 0x2F8), Some((0x5000, d.id)));
        unit.attach(&mut mem, 0x218, &mut other);
        assert_eq!(ask(&mem, 0x218), Some((0x6000, other.id)));
    }
}

/// A source that can't be put in leaves those before it blocked too.
#[test]
fn all_sources_or_none() {
    let c = caps([true, false, false], 39, false, 8);
    let range = Range {
        first: 0x5000,
        last: 0x5FFF,
        write: true,
    };
    // The root, 3 levels of tables, and bus 2's contexts; not bus 3's.
    let mut mem = Pages::new(5);
    let mut t = Tables::new(&mut mem, &c, mode(&c)).unwrap();
    let got = t.allow(&mut mem, &[0x200, 0x300], &[range]);
    assert_eq!(got.err(), Some(Refused::Memory));
    let root = t.root_register().unwrap();
    assert_eq!(request(&mem, root, 0x200, 0x5000, false), None);
    // With one more both are in.
    let mut mem = Pages::new(6);
    let mut t = Tables::new(&mut mem, &c, mode(&c)).unwrap();
    let id = t.allow(&mut mem, &[0x200, 0x300], &[range]).unwrap().id;
    let root = t.root_register().unwrap();
    for s in [0x200, 0x300] {
        assert_eq!(request(&mem, root, s, 0x5000, true), Some((0x5000, id)));
    }
}

/// The order of the writes that put a source in a domain, on Intel: the
/// half that makes the entry count comes last, and goes first.
#[test]
fn half_a_context_never_counts() {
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
        fn flush(&mut self, _: u64) {}
        fn store(&mut self, phys: u64, value: u64) {
            self.1.push((phys, value));
            self.0.store(phys, value);
        }
    }
    let c = caps([true, false, false], 39, false, 8);
    let mut mem = Noted(Pages::new(10), vec![]);
    let mut t = Tables::new(&mut mem, &c, mode(&c)).unwrap();
    let mut d = t.domain(&mut mem).unwrap();
    // The first time makes bus 0's table.
    t.attach(&mut mem, 0, &mut d).unwrap();
    mem.1.clear();
    t.attach(&mut mem, 1, &mut d).unwrap();
    t.detach(&mut mem, 1).unwrap();
    // Context 1 is 16 bytes into the third page, after the root and the
    // domain's top table.
    let at = 0x7_0000_2010;
    let high = 1 | u64::from(d.id) << 8;
    assert_eq!(mem.1, [(at + 8, high), (at, d.top() | 1), (at, 0)]);
}

#[test]
fn groups_hand_worked() {
    // 02:03.0 and 02:04.0 behind a bridge that uses 200h or 100h; 00:1f.0
    // alone; 00:1a.0 which firmware says also sends as 02:04.0.
    let all = [
        vec![0x100, 0x200, 0x218],
        vec![0x100, 0x200, 0x220],
        vec![0xF8],
        vec![0xD0, 0x220],
    ];
    assert_eq!(group(&all, &[0xF8]), [0xF8]);
    let behind = [0xD0, 0x100, 0x200, 0x218, 0x220];
    for one in behind {
        assert_eq!(group(&all, &[one]), behind);
    }
    // One nobody has is alone.
    assert_eq!(group(&all, &[0x300]), [0x300]);
}

proptest! {
    #![proptest_config(super::config(300))]

    /// Any maps and unmaps in any order: devices reach what is mapped now,
    /// as allowed, and nothing else.
    #[test]
    fn devices_reach_what_is_mapped_now(
        kind in 0u8..3,
        steps in prop::collection::vec((0u64..40, 0u64..1000, any::<bool>(), any::<bool>()), 1..60),
    ) {
        let mut mem = Pages::new(200);
        let mut unit = Unit::new(&mut mem, kind);
        let mut d = unit.domain(&mut mem);
        unit.attach(&mut mem, 0x35, &mut d);
        // Around the borders of two last-level tables, and of two of the
        // level above.
        let place = |n: u64| (if n < 20 { 0x1F6 } else { 0x3_FFE2 } + n) * 4096;
        let mut model: BTreeMap<u64, (u64, bool)> = BTreeMap::new();
        for (n, phys, write, map) in steps {
            let (at, phys) = (place(n), phys * 4096);
            if map {
                let got = d.map(&mut mem, at, phys, write);
                if let std::collections::btree_map::Entry::Vacant(e) = model.entry(at) {
                    e.insert((phys, write));
                    prop_assert_eq!(got, Ok(()));
                } else {
                    prop_assert_eq!(got, Err(Refused::Taken));
                }
            } else {
                prop_assert_eq!(d.unmap(&mut mem, at), model.remove(&at).map(|m| m.0));
            }
        }
        for n in 0..40 {
            let at = place(n);
            let want = model.get(&at);
            for write in [false, true] {
                let want = want.filter(|m| m.1 || !write).map(|m| (m.0 + 8, d.id));
                prop_assert_eq!(unit.ask(&mem, 0x35, at + 8, write), want);
            }
        }
    }

    /// Against the definition: two IDs are in one group if a chain of
    /// devices leads from one to the other.
    #[test]
    fn groups_are_what_is_connected(
        all in prop::collection::vec(prop::collection::vec(0u16..12, 1..4), 0..8),
        of in 0u16..12,
    ) {
        let n = 12;
        let mut linked = vec![vec![false; n]; n];
        for (i, row) in linked.iter_mut().enumerate() {
            row[i] = true;
        }
        for d in &all {
            for a in d {
                for b in d {
                    linked[usize::from(*a)][usize::from(*b)] = true;
                }
            }
        }
        for k in 0..n {
            for a in 0..n {
                for b in 0..n {
                    linked[a][b] |= linked[a][k] && linked[k][b];
                }
            }
        }
        let want: Vec<u16> = (0..12).filter(|b| linked[usize::from(of)][usize::from(*b)]).collect();
        prop_assert_eq!(group(&all, &[of]), want);
    }
}
