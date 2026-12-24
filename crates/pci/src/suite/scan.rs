use proptest::prelude::*;

use super::model::{Builder, Kind, Model};
use crate::addr::Bdf;
use crate::caps::WalkError;
use crate::header::BusNumbers;
use crate::scan::*;

fn bdf(bus: u8, dev: u8, func: u8) -> Bdf {
    Bdf::new(bus, dev, func).unwrap()
}

fn found(s: &Scan) -> Vec<Bdf> {
    s.functions.iter().map(|f| f.bdf).collect()
}

/// QEMU's q35 with its default VGA and NIC: host bridge 00.0, VGA 01.0,
/// e1000e 02.0, and the ICH9 LPC (multi-function) 1f.0, AHCI 1f.2, SMBus
/// 1f.3.
fn q35() -> Model {
    let mut m = Model::new();
    m.endpoint(bdf(0, 0, 0), 0x8086, 0x29C0, 0x0600_0000, false);
    m.endpoint(bdf(0, 1, 0), 0x1234, 0x1111, 0x0300_0002, false);
    m.endpoint(bdf(0, 2, 0), 0x8086, 0x10D3, 0x0200_0000, false);
    m.endpoint(bdf(0, 0x1F, 0), 0x8086, 0x2918, 0x0601_0002, true);
    m.endpoint(bdf(0, 0x1F, 2), 0x8086, 0x2922, 0x0106_0102, true);
    m.endpoint(bdf(0, 0x1F, 3), 0x8086, 0x2930, 0x0C05_0002, true);
    m
}

#[test]
fn q35_hand_worked() {
    let mut m = q35();
    let s = scan(&mut m);
    assert_eq!(
        found(&s),
        [
            bdf(0, 0, 0),
            bdf(0, 1, 0),
            bdf(0, 2, 0),
            bdf(0, 0x1F, 0),
            bdf(0, 0x1F, 2),
            bdf(0, 0x1F, 3)
        ]
    );
    assert_eq!(s.warnings, []);
    assert_eq!(s.bridges(), 0);
    let ahci = &s.functions[4];
    assert_eq!((ahci.id.vendor, ahci.id.device), (0x8086, 0x2922));
    assert_eq!(
        (ahci.class.class, ahci.class.subclass, ahci.class.prog_if),
        (1, 6, 1)
    );
    assert_eq!(ahci.express, None);
    // Reads: the ID of every device's function 0 (256 buses x 32), the
    // IDs of 1f.1 to 1f.7, and class, header type and status for each of
    // the 6 functions found (no capability lists, no bridges).
    assert_eq!(m.reads, 256 * 32 + 7 + 6 * 3);
}

#[test]
fn functions_1_to_7_only_on_multifunction_devices() {
    // A single-function device whose functions 1 to 7 would answer if
    // asked (some ignore the function number): only function 0 is found.
    let mut m = Model::new();
    for func in 0..8 {
        m.endpoint(bdf(0, 3, func), 0x1AF4, 0x1000, 0x0200_0000, false);
    }
    assert_eq!(found(&scan(m.on(0..=0))), [bdf(0, 3, 0)]);
    // Function 0 missing: nothing on that device is looked at.
    let mut m = Model::new();
    m.endpoint(bdf(0, 3, 1), 0x1AF4, 0x1000, 0x0200_0000, true);
    assert_eq!(found(&scan(m.on(0..=0))), []);
}

#[test]
fn root_port_without_ari_scans_only_device_0() {
    // Root port 00:1c.0 -> bus 1, where an endpoint ignores the device
    // number. Without ARI it is found once; with ARI forwarding the port
    // forwards every device number and it is found 32 times, as it should
    // be (that device is then the bug, not the scan).
    for ari in [false, true] {
        let mut m = Model::new();
        m.bridge(bdf(0, 0x1C, 0), Kind::Port(4, ari), 1, 1, false);
        m.endpoint(bdf(1, 0, 0), 0x8086, 0x1533, 0x0200_0000, false);
        m.aliasing[1] = true;
        let s = scan(&mut m);
        assert_eq!(s.warnings, []);
        assert_eq!(s.bridges(), 1);
        assert_eq!(s.functions.len(), if ari { 33 } else { 2 });
        let port = s.functions[0].express.unwrap();
        assert_eq!((port.port_type, port.ari_forwarding), (4, ari));
    }
    // A conventional bridge and an upstream switch port do not limit it.
    for kind in [Kind::Conventional, Kind::Port(5, false)] {
        let mut m = Model::new();
        m.bridge(bdf(0, 1, 0), kind, 1, 1, false);
        m.endpoint(bdf(1, 0, 0), 0x8086, 0x1533, 0x0200_0000, false);
        m.endpoint(bdf(1, 7, 0), 0x8086, 0x1533, 0x0200_0000, false);
        assert_eq!(scan(&mut m).functions.len(), 3, "{kind:?}");
    }
}

#[test]
fn second_root_bus_is_found() {
    // A host bridge on bus 0 and a PCI expander's root bus 80h that no
    // bridge leads to.
    let mut m = Model::new();
    m.endpoint(bdf(0, 0, 0), 0x8086, 0x29C0, 0x0600_0000, false);
    m.endpoint(bdf(0x80, 0, 0), 0x1B36, 0x000B, 0x0600_0000, false);
    assert_eq!(found(&scan(&mut m)), [bdf(0, 0, 0), bdf(0x80, 0, 0)]);
    // Outside the range given (the MCFG entry's buses): not looked at.
    assert_eq!(found(&scan(m.on(0..=0x7F))), [bdf(0, 0, 0)]);
    assert_eq!(found(&scan(m.on(0x80..=0x80))), [bdf(0x80, 0, 0)]);
}

#[test]
fn bad_bus_numbers_are_reported() {
    let n = |primary, secondary, subordinate| BusNumbers {
        primary,
        secondary,
        subordinate,
    };
    let cases = [
        // Secondary not above the bridge's own bus 2.
        (2u8, n(2, 2, 3), 255u8),
        (2, n(2, 1, 3), 255),
        // Primary not its own bus.
        (2, n(1, 3, 3), 255),
        // Subordinate below secondary.
        (2, n(2, 4, 3), 255),
        // Secondary past the scanned range.
        (2, n(2, 0x41, 0x41), 0x40),
    ];
    for (bus, numbers, last) in cases {
        let mut m = Model::new();
        let at = bdf(bus, 0x10, 0);
        m.bridge(at, Kind::Port(4, false), 0, 0, false);
        m.funcs.get_mut(&at).unwrap()[6] = u32::from(numbers.subordinate) << 16
            | u32::from(numbers.secondary) << 8
            | u32::from(numbers.primary);
        // Two devices on the would-be secondary bus: both are found,
        // because the bad bridge does not limit it.
        let sec = numbers.secondary;
        m.endpoint(bdf(sec, 0, 0), 0x8086, 1, 0, false);
        m.endpoint(bdf(sec, 5, 0), 0x8086, 1, 0, false);
        m.buses = 0..=last;
        let s = scan(&mut m);
        assert_eq!(
            s.warnings,
            [Warning::BusNumbers { bdf: at, numbers }],
            "{numbers:?}"
        );
        let on_sec = s
            .functions
            .iter()
            .filter(|f| f.bdf.bus() == sec && f.bdf != at)
            .count();
        assert_eq!(on_sec, if sec <= last { 2 } else { 0 });
    }
    // Only both 0 means unconfigured; secondary 0 or subordinate 0 alone
    // are bad bus numbers.
    for (secondary, subordinate) in [(0u8, 4u8), (4, 0)] {
        let mut m = Model::new();
        m.bridge(
            bdf(3, 0, 0),
            Kind::Conventional,
            secondary,
            subordinate,
            false,
        );
        let numbers = n(3, secondary, subordinate);
        assert_eq!(
            scan(&mut m).warnings,
            [Warning::BusNumbers {
                bdf: bdf(3, 0, 0),
                numbers
            }]
        );
    }
    // Unconfigured (0, 0): its own warning. Primary 0 alone is fine on bus 0.
    let mut m = Model::new();
    m.bridge(bdf(3, 0, 0), Kind::Conventional, 0, 0, false);
    m.funcs.get_mut(&bdf(3, 0, 0)).unwrap()[6] = 0;
    assert_eq!(
        scan(&mut m).warnings,
        [Warning::Unconfigured { bdf: bdf(3, 0, 0) }]
    );
}

#[test]
fn shared_secondary_is_reported_and_first_wins() {
    let mut m = Model::new();
    m.bridge(bdf(0, 1, 0), Kind::Conventional, 5, 5, false);
    m.bridge(bdf(0, 2, 0), Kind::Port(4, false), 5, 5, false);
    m.endpoint(bdf(5, 0, 0), 0x8086, 1, 0, false);
    m.endpoint(bdf(5, 9, 0), 0x8086, 1, 0, false);
    let s = scan(&mut m);
    assert_eq!(
        s.warnings,
        [Warning::SharedSecondary {
            first: bdf(0, 1, 0),
            second: bdf(0, 2, 0),
            bus: 5
        }]
    );
    // The first (conventional) bridge's rule applies: all device numbers.
    assert_eq!(s.functions.len(), 4);
}

#[test]
fn looping_capability_list_is_reported_and_scan_goes_on() {
    let mut m = q35();
    // Give the AHCI controller a list 40h -> 50h -> 40h.
    let ahci = m.funcs.get_mut(&bdf(0, 0x1F, 2)).unwrap();
    ahci[1] = 1 << 20;
    ahci[13] = 0x40;
    ahci[16] = 0x5005;
    ahci[20] = 0x4012;
    let s = scan(&mut m);
    assert_eq!(
        s.warnings,
        [Warning::Caps {
            bdf: bdf(0, 0x1F, 2),
            error: WalkError::Loop {
                from: 0x50,
                to: 0x40
            }
        }]
    );
    assert_eq!(s.functions.len(), 6);
}

#[test]
fn reserved_header_layout_reads_nothing_past_the_common_header() {
    let mut m = Model::new();
    m.endpoint(bdf(0, 0, 0), 0x8086, 1, 0, false);
    let f = m.funcs.get_mut(&bdf(0, 0, 0)).unwrap();
    f[3] = 0x05 << 16; // layout 5
    f[1] = 1 << 20; // claims a capability list
    f[13] = 0x3C; // that would be refused if walked
    f[6] = 0x0001_0100; // and bus numbers that would be read for a bridge
    let s = scan(m.on(0..=0));
    assert_eq!(s.warnings, []);
    assert_eq!(s.functions[0].bridge, None);
}

proptest! {
    /// Random firmware-numbered topologies: the scan finds exactly the
    /// functions there, once each, in order, with their bridges' bus
    /// numbers, and nothing to warn about.
    #[test]
    fn finds_exactly_every_function(seed in any::<u64>()) {
        let mut m = Builder::segment(seed);
        let want: Vec<Bdf> = m.funcs.keys().copied().collect();
        let bridges: Vec<(Bdf, u32)> = m.funcs.iter().filter(|(_, s)| s[3] & (0x7F << 16) == 1 << 16).map(|(b, s)| (*b, s[6])).collect();
        let s = scan(&mut m);
        prop_assert_eq!(&s.warnings, &vec![]);
        prop_assert_eq!(found(&s), want);
        let got: Vec<(Bdf, u32)> = s.functions.iter().filter_map(|f| f.bridge.map(|n| (f.bdf, u32::from(n.subordinate) << 16 | u32::from(n.secondary) << 8 | u32::from(n.primary)))).collect();
        prop_assert_eq!(got, bridges);
        for f in &s.functions {
            let raw = m.funcs[&f.bdf][0];
            prop_assert_eq!(u32::from(f.id.device) << 16 | u32::from(f.id.vendor), raw);
        }
    }

    /// The same topologies with random dwords of random functions
    /// overwritten: the scan never panics, never reports a function twice,
    /// stays in order, and every warning names a function it found.
    #[test]
    fn corrupted_topologies_stay_sane(seed in any::<u64>(), hits in proptest::collection::vec((any::<u32>(), 0usize..64, any::<u32>()), 1..40)) {
        let mut m = Builder::segment(seed);
        let keys: Vec<Bdf> = m.funcs.keys().copied().collect();
        if keys.is_empty() { return Ok(()); }
        for (which, dw, value) in hits {
            let k = keys[which as usize % keys.len()];
            m.funcs.get_mut(&k).unwrap()[dw] = value;
        }
        let s = scan(&mut m);
        let f = found(&s);
        prop_assert!(f.windows(2).all(|w| w[0] < w[1]));
        for w in &s.warnings {
            let b = match *w {
                Warning::BusNumbers { bdf, .. } | Warning::Unconfigured { bdf } | Warning::Caps { bdf, .. } => bdf,
                Warning::SharedSecondary { second, .. } => second,
            };
            prop_assert!(f.contains(&b));
        }
    }
}

/// Two MCFG entries on one segment with a gap (buses 0 to 3 and 8 to 15):
/// a bridge into the second entry is followed, one into the gap reported,
/// and the gap is never read.
#[test]
fn segment_with_a_bus_gap() {
    struct Gap(Model);
    impl Space for Gap {
        fn read(&mut self, bdf: Bdf, offset: u16) -> u32 {
            assert!(self.has_bus(bdf.bus()), "read bus {}", bdf.bus());
            self.0.read(bdf, offset)
        }
        fn has_bus(&self, bus: u8) -> bool {
            bus <= 3 || (8..=15).contains(&bus)
        }
    }
    let mut m = Model::new();
    m.bridge(bdf(0, 1, 0), Kind::Port(4, false), 9, 9, false);
    m.bridge(bdf(0, 2, 0), Kind::Port(4, false), 5, 5, false);
    m.endpoint(bdf(9, 0, 0), 0x8086, 1, 0, false);
    m.endpoint(bdf(5, 0, 0), 0x8086, 1, 0, false);
    let mut g = Gap(m);
    let s = scan(&mut g);
    assert_eq!(found(&s), [bdf(0, 1, 0), bdf(0, 2, 0), bdf(9, 0, 0)]);
    assert_eq!(
        s.warnings,
        [Warning::BusNumbers {
            bdf: bdf(0, 2, 0),
            numbers: BusNumbers {
                primary: 0,
                secondary: 5,
                subordinate: 5
            }
        }]
    );
    // 11 buses x 32 device IDs and 1 on bus 9 (below a root port); for each bridge class, header type, bus
    // numbers, status, the pointer register, the capability, then the
    // PCI Express capability and Device Control 2 again to read them, and the
    // first extended capability; and
    // class, header type and status for the endpoint.
    assert_eq!(g.0.reads, 11 * 32 + 1 + 2 * 9 + 3);
}

#[test]
fn leads_to_hand_worked() {
    let mut m = Model::new();
    m.bridge(bdf(2, 0, 0), Kind::Conventional, 3, 5, false);
    // Left at 0, and leading back to its own bus and above.
    m.bridge(bdf(6, 0, 0), Kind::Conventional, 0, 0, false);
    m.bridge(bdf(7, 0, 0), Kind::Conventional, 7, 9, false);
    m.endpoint(bdf(8, 0, 0), 1, 1, 0, false);
    let s = scan(&mut m);
    let below = |n: usize| {
        (0..=255)
            .filter(|&b| s.functions[n].leads_to(b))
            .collect::<Vec<_>>()
    };
    assert_eq!(below(0), [3, 4, 5]);
    assert_eq!((below(1), below(2), below(3)), (vec![], vec![], vec![]));
}

#[test]
fn intel_integrated_graphics() {
    let mut m = Model::new();
    m.endpoint(bdf(0, 1, 0), 0x1234, 0x1111, 0x0300_0000, false);
    m.endpoint(bdf(0, 2, 0), 0x8086, 0x46A6, 0x0300_0000, false);
    m.endpoint(bdf(0, 3, 0), 0x8086, 0x10D3, 0x0200_0000, false);
    // A discrete Intel card, behind a port.
    m.endpoint(bdf(3, 0, 0), 0x8086, 0x56A0, 0x0300_0000, false);
    let s = scan(&mut m);
    let on: Vec<Bdf> = s
        .functions
        .iter()
        .filter(|f| f.scans_out_of_ram())
        .map(|f| f.bdf)
        .collect();
    assert_eq!(on, [bdf(0, 2, 0)]);
}
