use proptest::prelude::*;

use optimal_acpi::dmar::{Drhd, Rmrr, Scope, ScopeKind, Units};
use optimal_acpi::ivrs::{Devices, Ivhd, Ivmd, Ivrs, Special};
use optimal_pci::addr::Bdf;
use optimal_pci::caps::{Express, port_type};
use optimal_pci::header::{BusNumbers, Class, HeaderType, Id, Layout};
use optimal_pci::scan::Function;

use crate::cover::*;

fn function(bus: u8, dev: u8, func: u8, below: Option<(u8, u8)>) -> Function {
    Function {
        bdf: Bdf::new(bus, dev, func).unwrap(),
        id: Id {
            vendor: 0x8086,
            device: 1,
        },
        class: Class::decode(0),
        header: HeaderType {
            layout: if below.is_some() {
                Layout::Bridge
            } else {
                Layout::General
            },
            multifunction: false,
        },
        bridge: below.map(|(secondary, subordinate)| BusNumbers {
            primary: bus,
            secondary,
            subordinate,
        }),
        express: None,
        acs: None,
    }
}

fn scope(kind: ScopeKind, id: u8, bus: u8, path: &[(u8, u8)]) -> Scope {
    Scope {
        kind,
        enumeration_id: id,
        start_bus: bus,
        path: path.to_vec(),
    }
}

fn unit(include_all: bool, segment: u16, scopes: Vec<Scope>) -> Drhd {
    Drhd {
        include_all,
        segment,
        base: 0xfed9_0000,
        len: 0x1000,
        scopes,
    }
}

fn src(segment: u16, id: u16) -> Source {
    Source { segment, id }
}

/// Graphics at 00:02.0; a root port 00:1c.0 to buses 1-3, holding a
/// switch (01:00.0 to 2-3, 02:01.0 to 3) and an endpoint 03:00.0; another
/// root port 00:1d.0 to bus 4 with 04:00.0 and 04:00.1; 00:1f.0.
fn machine() -> Vec<Function> {
    vec![
        function(0, 2, 0, None),
        function(0, 0x1c, 0, Some((1, 3))),
        function(0, 0x1d, 0, Some((4, 4))),
        function(0, 0x1f, 0, None),
        function(1, 0, 0, Some((2, 3))),
        function(2, 1, 0, Some((3, 3))),
        function(3, 0, 0, None),
        function(4, 0, 0, None),
        function(4, 0, 1, None),
    ]
}

use By::{IsUnit, Unit};
use ScopeKind::{AcpiDevice, Endpoint, Hpet, IoApic, SubHierarchy};

fn by(c: &Cover) -> Vec<By> {
    c.functions.iter().map(|f| f.1).collect()
}

#[test]
fn vtd_hand_worked() {
    let f = machine();
    let other = [function(0, 0, 0, None)];
    let segments = [
        Segment {
            number: 0,
            functions: &f,
        },
        Segment {
            number: 1,
            functions: &other,
        },
    ];
    let units = Units {
        drhds: vec![
            // Unit 0: the graphics.
            unit(false, 0, vec![scope(Endpoint, 0, 0, &[(2, 0)])]),
            // Unit 1: the switch's downstream port, by its path from the
            // root port, and so 03:00.0.
            unit(
                false,
                0,
                vec![scope(SubHierarchy, 0, 0, &[(0x1c, 0), (0, 0), (1, 0)])],
            ),
            // Unit 2: 04:00.1 alone; a device that is not there (00:14.0);
            // a path through an endpoint; an ACPI device (ignored).
            unit(
                false,
                0,
                vec![
                    scope(Endpoint, 0, 0, &[(0x1d, 0), (0, 1)]),
                    scope(Endpoint, 0, 0, &[(0x14, 0)]),
                    scope(Endpoint, 0, 0, &[(2, 0), (0, 0)]),
                    scope(AcpiDevice, 1, 0, &[(9, 0)]),
                ],
            ),
            // Unit 3: the rest; I/O APIC 8 as f0:1f.0 (no such function,
            // as usual), HPET 0 behind the second root port.
            unit(
                true,
                0,
                vec![
                    scope(IoApic, 8, 0xf0, &[(0x1f, 0)]),
                    scope(Hpet, 0, 0, &[(0x1d, 0), (3, 2)]),
                    scope(Hpet, 1, 0, &[(0x1e, 0), (0, 0)]),
                ],
            ),
        ],
        rmrrs: vec![
            Rmrr {
                segment: 0,
                base: 0x1000,
                limit: 0x2fff,
                scopes: vec![
                    scope(Endpoint, 0, 0, &[(2, 0)]),
                    scope(Endpoint, 0, 4, &[(0, 0)]),
                ],
            },
            Rmrr {
                segment: 0,
                base: 0x8000,
                limit: 0x8fff,
                scopes: vec![scope(Endpoint, 0, 0, &[(0x14, 0)])],
            },
            // A bridge named as an endpoint: what is below it too.
            Rmrr {
                segment: 0,
                base: 0x9000,
                limit: 0x9fff,
                scopes: vec![scope(Endpoint, 0, 0, &[(0x1d, 0)])],
            },
        ],
        ..Units::default()
    };
    let c = vtd(&units, &segments);
    assert_eq!(
        by(&c),
        [
            Unit(0),
            Unit(3),
            Unit(3),
            Unit(3),
            Unit(3),
            Unit(1),
            Unit(1),
            Unit(3),
            Unit(2),
            By::None, // segment 1 has no unit
        ]
    );
    assert_eq!(c.functions[6].0, src(0, 0x300));
    assert_eq!(c.functions[9].0, src(1, 0));
    assert_eq!(c.covered(), (9, 10));
    let irq = |handle, id| Interrupter {
        handle,
        unit: 3,
        source: src(0, id),
    };
    assert_eq!(c.ioapics, [irq(8, 0xf0f8)]);
    // 04:03.2: bus 4, device 3 << 3, function 2.
    assert_eq!(c.hpets, [irq(0, 0x041a)]);
    // 00:14.0 twice, the path through an endpoint, and HPET 1.
    assert_eq!(c.absent, 4);
    assert_eq!(c.conflicts, []);
    let res = |id, first, last| Reserved {
        source: src(0, id),
        first,
        last,
    };
    assert_eq!(
        c.reserved,
        [
            res(0x0010, 0x1000, 0x2fff),
            res(0x0400, 0x1000, 0x2fff),
            res(0x00e8, 0x9000, 0x9fff),
            res(0x0400, 0x9000, 0x9fff),
            res(0x0401, 0x9000, 0x9fff),
        ]
    );
}

#[test]
fn vtd_conflicts_and_strange_bridges() {
    let mut f = machine();
    // A bridge firmware left at 0/0, one leading to its own bus, and one
    // whose secondary is above its subordinate: they name only themselves.
    f.push(function(5, 0, 0, Some((0, 0))));
    f.push(function(5, 1, 0, Some((5, 255))));
    f.push(function(5, 2, 0, Some((9, 8))));
    f.push(function(5, 3, 0, None));
    let segments = [Segment {
        number: 0,
        functions: &f,
    }];
    let units = Units {
        drhds: vec![
            unit(false, 0, vec![scope(SubHierarchy, 0, 0, &[(0x1c, 0)])]),
            unit(
                false,
                0,
                vec![
                    scope(Endpoint, 0, 3, &[(0, 0)]),
                    scope(IoApic, 2, 0, &[(1, 0)]),
                    scope(IoApic, 2, 0, &[(1, 0)]),
                    scope(IoApic, 2, 0, &[(1, 1)]),
                    scope(IoApic, 3, 0, &[(1, 1)]),
                ],
            ),
            unit(
                false,
                0,
                vec![
                    scope(SubHierarchy, 0, 5, &[(0, 0)]),
                    scope(SubHierarchy, 0, 5, &[(1, 0)]),
                    scope(SubHierarchy, 0, 5, &[(2, 0)]),
                    // Naming one function twice is not a conflict.
                    scope(Endpoint, 0, 5, &[(2, 0)]),
                ],
            ),
        ],
        ..Units::default()
    };
    let c = vtd(&units, &segments);
    let got = by(&c);
    assert_eq!(got[..4], [By::None, Unit(0), By::None, By::None]);
    // 03:00.0 is named by both: the first unit's.
    assert_eq!(got[6], Unit(0));
    assert_eq!(got[9..], [Unit(2), Unit(2), Unit(2), By::None]);
    assert_eq!(got[7], By::None);
    assert_eq!(c.conflicts, [src(0, 0x0300), src(0, 0x0009)]);
    assert_eq!(
        c.ioapics
            .iter()
            .map(|i| (i.handle, i.source.id))
            .collect::<Vec<_>>(),
        [(2, 8), (3, 9)]
    );
}

#[test]
fn amdvi_hand_worked() {
    let mut f = machine();
    f.insert(0, function(0, 0, 2, None));
    let other = [function(0, 0, 2, None), function(0, 1, 0, None)];
    let segments = [
        Segment {
            number: 0,
            functions: &f,
        },
        Segment {
            number: 1,
            functions: &other,
        },
    ];
    let devices = |first, last| Devices {
        first,
        last,
        alias: None,
        settings: 0,
    };
    let unit = |segment, device, d: Vec<Devices>, special| Ivhd {
        kind: 0x11,
        flags: 0,
        device,
        capability: 0x40,
        base: 0xfeb8_0000,
        segment,
        devices: d,
        special,
        acpi_devices: 0,
    };
    let ivmd = |segment, first, last, start, len| Ivmd {
        flags: 0,
        segment,
        first,
        last,
        start,
        len,
    };
    let ivrs = Ivrs {
        units: vec![
            // 00:00.2, covering buses 0 to 3 (itself included).
            unit(
                0,
                2,
                vec![devices(0, 0x02ff), devices(0x0300, 0x0300)],
                vec![
                    Special::IoApic {
                        handle: 33,
                        device: 0xa0,
                    },
                    Special::Hpet {
                        handle: 0,
                        device: 0xa0,
                    },
                ],
            ),
            // Another on segment 0 at 40:00.2, covering 03:00.0 as well
            // and 04:00.0.
            unit(
                0,
                0x4002,
                vec![devices(0x0300, 0x0400)],
                vec![Special::IoApic {
                    handle: 33,
                    device: 0xa1,
                }],
            ),
        ],
        reserved: vec![
            ivmd(0, 0x0010, 0x00e0, 0x1000, 0x1000),
            ivmd(1, 0, 0xffff, 0x5000, 1),
            ivmd(2, 0, 0xffff, 0x5000, 1),
        ],
        ..Ivrs::default()
    };
    let c = amdvi(&ivrs, &segments);
    assert_eq!(
        by(&c),
        [
            IsUnit(0),
            Unit(0),
            Unit(0),
            Unit(0),
            Unit(0),
            Unit(0),
            Unit(0),
            Unit(0),
            Unit(1),
            By::None, // 04:00.1
            By::None, // segment 1: the same IDs, but no unit
            By::None,
        ]
    );
    assert_eq!(c.covered(), (8, 11));
    assert_eq!(c.conflicts, [src(0, 0x0300), src(0, 0xa1)]);
    assert_eq!(c.absent, 0);
    let irq = Interrupter {
        handle: 33,
        unit: 0,
        source: src(0, 0xa0),
    };
    assert_eq!(c.ioapics, [irq]);
    assert_eq!(c.hpets, [Interrupter { handle: 0, ..irq }]);
    let res = |segment, id, first, last| Reserved {
        source: src(segment, id),
        first,
        last,
    };
    assert_eq!(
        c.reserved,
        [
            res(0, 0x10, 0x1000, 0x1fff),
            res(0, 0xe0, 0x1000, 0x1fff),
            res(1, 2, 0x5000, 0x5000),
            res(1, 8, 0x5000, 0x5000),
        ]
    );
}

/// A random tree numbered the way firmware does it (depth first), as
/// functions and each one's parent. `shape[i]` picks what new function `i`
/// hangs from and whether it is a bridge.
fn tree(shape: &[(usize, bool)]) -> (Vec<Function>, Vec<Option<usize>>) {
    let mut parent = Vec::new();
    let mut is_bridge = Vec::new();
    for &(pick, bridge) in shape {
        let bridges: Vec<usize> = (0..parent.len()).filter(|&i| is_bridge[i]).collect();
        let p = pick % (bridges.len() + 1);
        parent.push(bridges.get(p).copied());
        is_bridge.push(bridge);
    }
    fn number(
        at: Option<usize>,
        bus: u8,
        next: &mut u8,
        parent: &[Option<usize>],
        is_bridge: &[bool],
        out: &mut [Option<Function>],
    ) {
        let children = (0..parent.len()).filter(|&i| parent[i] == at);
        for (slot, i) in children.enumerate() {
            let below = is_bridge[i].then(|| {
                *next += 1;
                let secondary = *next;
                number(Some(i), secondary, next, parent, is_bridge, out);
                (secondary, *next)
            });
            out[i] = Some(function(bus, slot as u8, 0, below));
        }
    }
    let mut out = vec![None; parent.len()];
    let mut next = 0;
    number(None, 0, &mut next, &parent, &is_bridge, &mut out);
    (out.into_iter().map(Option::unwrap).collect(), parent)
}

proptest! {
    #![proptest_config(super::config(2000))]

    /// Random trees, each unit naming random functions by their real path
    /// from bus 0: a function's unit is the first whose names include it
    /// or an ancestor, by walking up the parents (the code instead walks
    /// paths down and compares bus ranges).
    #[test]
    fn vtd_matches_the_tree(
        shape in proptest::collection::vec((any::<usize>(), any::<bool>()), 1..20),
        picks in proptest::collection::vec(proptest::collection::vec(any::<usize>(), 0..3), 1..5),
        all: bool,
    ) {
        let (f, parent) = tree(&shape);
        let path = |mut i: usize| {
            let mut p = vec![(f[i].bdf.dev(), f[i].bdf.func())];
            while let Some(up) = parent[i] {
                p.insert(0, (f[up].bdf.dev(), f[up].bdf.func()));
                i = up;
            }
            p
        };
        let names: Vec<Vec<usize>> = picks.iter().map(|v| v.iter().map(|p| p % f.len()).collect()).collect();
        let mut drhds: Vec<Drhd> = names.iter()
            .map(|v| unit(false, 0, v.iter().map(|&i| scope(Endpoint, 0, 0, &path(i))).collect()))
            .collect();
        if all {
            drhds.push(unit(true, 0, vec![]));
        }
        let c = vtd(&Units { drhds, ..Units::default() }, &[Segment { number: 0, functions: &f }]);
        prop_assert_eq!(c.absent, 0);
        let mut conflicts = Vec::new();
        for i in 0..f.len() {
            let mut up = vec![i];
            while let Some(p) = parent[*up.last().unwrap()] {
                up.push(p);
            }
            let units: Vec<usize> = (0..names.len()).filter(|&u| names[u].iter().any(|n| up.contains(n))).collect();
            let want = match units.first() {
                Some(&u) => Unit(u),
                None if all => Unit(names.len()),
                None => By::None,
            };
            let id = src(0, f[i].bdf.routing_id());
            prop_assert_eq!(c.functions[i], (id, want));
            if units.len() > 1 {
                conflicts.push(id);
            }
        }
        prop_assert_eq!(c.conflicts, conflicts);
    }
}

/// 00:1c.0 root port to 1-3; 01:00.0 PCIe-to-PCI bridge to 2-3 with
/// 02:03.0 and a conventional bridge 02:04.0 to 3 with 03:01.0; 00:1e.0, a
/// conventional bridge on the root bus, to 4 with 04:05.0.
#[test]
fn requesters_hand_worked() {
    let port = |mut f: Function, port_type| {
        f.express = Some(Express {
            port_type,
            offset: 0x40,
            ari_forwarding: false,
        });
        f
    };
    let m = [
        port(function(0, 0x1c, 0, Some((1, 3))), port_type::ROOT_PORT),
        function(0, 0x1e, 0, Some((4, 4))),
        port(function(1, 0, 0, Some((2, 3))), port_type::PCIE_TO_PCI),
        function(2, 3, 0, None),
        function(2, 4, 0, Some((3, 3))),
        function(3, 1, 0, None),
        function(4, 5, 0, None),
    ];
    // Nothing between the first bridges and the unit but the port.
    assert_eq!(requesters(&m, 0x00E0), [0xE0]);
    assert_eq!(requesters(&m, 0x0100), [0x100]);
    // 02:03.0 is 218h: also as 01:00.0, and as 02:00.0.
    assert_eq!(requesters(&m, 0x0218), [0x100, 0x200, 0x218]);
    // 03:01.0 (308h) crosses 02:04.0 (220h) too.
    assert_eq!(requesters(&m, 0x0308), [0x100, 0x200, 0x220, 0x308]);
    // 04:05.0 (428h) or its bridge (F0h).
    assert_eq!(requesters(&m, 0x0428), [0xF0, 0x428]);
    // A device that already is the alias is listed once.
    assert_eq!(requesters(&m, 0x0200), [0x100, 0x200]);
}

/// The same machine's interrupt messages: the PCI Express to PCI bridge
/// 01:00.0 decides for all behind it, on buses 2 to 3, the conventional
/// bridge 02:04.0 below it for nothing; 00:1e.0 puts its own ID.
#[test]
fn sender_hand_worked() {
    use crate::vtd::remap::Sender::*;
    let port = |mut f: Function, port_type| {
        f.express = Some(Express {
            port_type,
            offset: 0x40,
            ari_forwarding: false,
        });
        f
    };
    let mut m = [
        port(function(0, 0x1c, 0, Some((1, 3))), port_type::ROOT_PORT),
        function(0, 0x1e, 0, Some((4, 4))),
        port(function(1, 0, 0, Some((2, 3))), port_type::PCIE_TO_PCI),
        function(2, 3, 0, None),
        function(2, 4, 0, Some((3, 3))),
        function(3, 1, 0, None),
        function(4, 5, 0, None),
    ];
    for _ in 0..2 {
        assert_eq!(sender(&m, 0x00E0), Id(0xE0));
        assert_eq!(sender(&m, 0x0100), Id(0x100));
        assert_eq!(sender(&m, 0x0218), Buses(2, 3));
        assert_eq!(sender(&m, 0x0308), Buses(2, 3));
        assert_eq!(sender(&m, 0x0428), Id(0xF0));
        // In whatever order they were found.
        m.reverse();
    }
}

/// 03:00.0 and what is beside it send requests as 01:00.0; an alias on
/// another segment, or for IDs with no function, says nothing.
#[test]
fn amdvi_aliases() {
    let f = machine();
    let entry = |first, last, alias| Devices {
        first,
        last,
        alias,
        settings: 0,
    };
    let unit = |segment, devices| Ivhd {
        kind: 0x11,
        flags: 0,
        device: 2,
        capability: 0x40,
        base: 0xfeb8_0000,
        segment,
        devices,
        special: vec![],
        acpi_devices: 0,
    };
    let ivrs = Ivrs {
        units: vec![
            unit(
                0,
                vec![
                    entry(0, 0x2FF, None),
                    entry(0x300, 0x3FF, Some(0x100)),
                    entry(0x500, 0x500, Some(1)),
                ],
            ),
            unit(1, vec![entry(0, 0xFFFF, Some(9))]),
        ],
        ..Ivrs::default()
    };
    let c = amdvi(
        &ivrs,
        &[Segment {
            number: 0,
            functions: &f,
        }],
    );
    assert_eq!(c.aliases, [(src(0, 0x300), 0x100)]);
}
