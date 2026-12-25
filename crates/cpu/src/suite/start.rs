use optimal_acpi::madt::Cpu;

use crate::start::*;

fn cpu(apic_id: u32, uid: u32, enabled: bool) -> Cpu {
    Cpu {
        apic_id,
        uid,
        enabled,
        online_capable: !enabled,
        x2apic: false,
    }
}

fn ids(c: &Choice) -> Vec<(u32, u32)> {
    c.start.iter().map(|c| (c.apic_id, c.uid)).collect()
}

#[test]
fn every_enabled_cpu_but_the_boot_cpu() {
    let madt = [
        cpu(0, 1, true),
        cpu(2, 2, true),
        cpu(1, 3, false),
        cpu(3, 4, true),
    ];
    let c = choose(&madt, 0, false);
    assert_eq!(ids(&c), [(2, 2), (3, 4)]);
    assert!(c.unreachable.is_empty());
    // The boot CPU isn't always the first.
    assert_eq!(ids(&choose(&madt, 3, false)), [(0, 1), (2, 2)]);
    assert_eq!(choose(&[], 0, true), Choice::default());
}

/// Firmware may list one CPU in both forms, or a slot that is off with the ID
/// of one that is on.
#[test]
fn a_cpu_listed_twice_starts_once() {
    let madt = [
        cpu(0, 0, true),
        cpu(1, 1, false),
        cpu(1, 1, true),
        cpu(1, 9, true),
        cpu(0, 0, true),
    ];
    assert_eq!(ids(&choose(&madt, 0, true)), [(1, 1)]);
}

#[test]
fn ids_the_mode_cannot_name() {
    let madt = [
        cpu(0, 0, true),
        cpu(254, 1, true),
        cpu(255, 2, true),
        cpu(256, 3, true),
        cpu(256, 3, true),
        cpu(u32::MAX, 4, true),
        cpu(300, 5, false),
    ];
    let c = choose(&madt, 0, false);
    assert_eq!(ids(&c), [(254, 1)]);
    assert_eq!(c.unreachable, [255, 256, u32::MAX]);
    let c = choose(&madt, 0, true);
    assert_eq!(ids(&c), [(254, 1), (255, 2), (256, 3)]);
    assert_eq!(c.unreachable, [u32::MAX]);
}

#[test]
fn low_pages_prefer_64k_up() {
    let within = |from: u64, to: u64| move |s: u64, e: u64| from <= s && e <= to;
    assert_eq!(low_pages(within(0, 0x9_F000)), Some([0x1_0000, 0x1_1000]));
    // Nothing from 640 KiB on, even if the map calls it usable.
    assert_eq!(
        low_pages(within(0x9_E000, 0x10_0000)),
        Some([0x9_E000, 0x9_F000])
    );
    assert_eq!(low_pages(within(0x9_F000, 0x10_0000)), None);
    // Below 64 KiB if need be, but never page 0.
    assert_eq!(low_pages(within(0, 0x3000)), Some([0x1000, 0x2000]));
    assert_eq!(low_pages(within(0, 0x2000)), None);
    assert_eq!(
        low_pages(|s, _| s == 0x1000 || s == 0x5_0000),
        Some([0x5_0000, 0x1000])
    );
}

#[test]
fn vectors() {
    assert_eq!(vector(0x1000), 1);
    assert_eq!(vector(0x9_F000), 0x9F);
}

const ALL: [Stage; 6] = [
    Stage::Off,
    Stage::Called,
    Stage::Entered,
    Stage::Online,
    Stage::GivenUp,
    Stage::Refused,
];

#[test]
fn a_stage_moves_only_from_where_it_is() {
    for from in ALL {
        for to in ALL {
            for at in ALL {
                let p = Progress::new(at);
                assert_eq!(p.stage(), at);
                assert_eq!(p.go(from, to), at == from);
                assert_eq!(p.stage(), if at == from { to } else { at });
            }
        }
        assert_eq!(
            Progress::new(from).running(),
            from == Stage::Entered || from == Stage::Online
        );
    }
}
