//! Kernel tests for finding the IOMMUs (1c4b1), on QEMU's intel-iommu and
//! amd-iommu, and on machines with neither.

use optimal_acpi::dmar::Units;
use optimal_acpi::ivrs::Ivrs;
use optimal_iommu::cover::By;
use optimal_iommu::{amdvi, vtd};

use super::{BLOCKING, Kind, Live, State, get, poll_faults};
use crate::ktest;

ktest!(iommu_matches_the_tables, {
    let i = get();
    let mut want = Kind::None;
    let mut listed = 0;
    if let Ok(a) = crate::acpi::get() {
        // A table that lists no unit is no IOMMU.
        if let Some(t) = a.table(b"DMAR") {
            listed = Units::parse(&t.bytes).unwrap().drhds.len();
            want = Kind::Vtd;
        } else if let Some(t) = a.table(b"IVRS") {
            listed = Ivrs::parse(&t.bytes).unwrap().units.len();
            want = Kind::AmdVi;
        }
    }
    if listed == 0 {
        want = Kind::None;
    }
    assert_eq!(i.kind, want);
    assert_eq!(i.warnings.len(), 0);
    assert_eq!(i.units.len(), listed);
    for u in &i.units {
        let (_, state) = u.state.as_ref().expect("unit unusable");
        assert_eq!(matches!(state, State::Vtd { .. }), want == Kind::Vtd);
    }
});

// QEMU's units cover the whole machine: every function enumerated is
// handled by unit 0, except an AMD IOMMU's own.
ktest!(iommu_covers_every_function_and_io_apic, {
    let i = get();
    let pci = crate::pci::get();
    if i.kind == Kind::None {
        assert!(i.cover.functions.is_empty());
        return;
    }
    assert_eq!(i.cover.functions.len(), pci.functions().count());
    for ((segment, f), (source, by)) in pci.functions().zip(&i.cover.functions) {
        assert_eq!((source.segment, source.id), (segment, f.bdf.routing_id()));
        // Base system peripheral, IOMMU (class 08h, subclass 06h).
        let own = (f.class.class, f.class.subclass) == (8, 6);
        assert_eq!(*by, if own { By::IsUnit(0) } else { By::Unit(0) });
    }
    assert_eq!(i.ioapics, (1, 1));
});

// Reading the registers again gives what boot saw. The firmware left the
// units off (unless the test had them left on, `super::dirt`); the kernel has turned them on since.
ktest!(iommu_registers_read_back, {
    let left = crate::boot::arg(crate::bootinfo::get().cmdline(), "iommudirt");
    let (left, remapped) = (left.is_some(), left == Some("remap"));
    for u in &get().units {
        let (r, state) = u.state.as_ref().unwrap();
        match state {
            State::Vtd { caps, status, .. } => {
                let again = vtd::Caps::decode(
                    r.read64(vtd::CAPABILITY),
                    r.read64(vtd::EXTENDED_CAPABILITY),
                );
                assert_eq!(*caps, again);
                assert!(caps.levels3 || caps.levels4 || caps.levels5);
                assert!(caps.queued_invalidation);
                assert_eq!(
                    (status.translation, status.interrupt_remapping),
                    (left, remapped)
                );
                let now = vtd::Status::decode(r.read32(vtd::GLOBAL_STATUS));
                assert!(now.translation && now.queued_invalidation);
                assert_eq!(now.interrupt_remapping, caps.interrupt_remapping);
                assert!(!now.compatibility_interrupts);
            }
            State::AmdVi { control, .. } => {
                assert_eq!(control.enabled, left);
                let now = amdvi::Control::decode(r.read64(amdvi::CONTROL));
                assert!(now.enabled);
                let s = amdvi::Status::decode(r.read64(amdvi::STATUS));
                assert!(s.commands_running && s.event_log_running && !s.overflow);
            }
        }
    }
});

// QEMU's AMD unit records nothing it blocks, so the log is filled by hand:
// more events than it has slots, across its end, and over a restart as
// after an overflow.
ktest!(iommu_amd_event_log_is_read, {
    let i = get();
    if i.kind != Kind::AmdVi {
        return;
    }
    let unit = BLOCKING.get().unwrap().units[0].as_ref().unwrap();
    for n in 0..300u64 {
        poll_faults();
        let before = {
            let mut u = unit.lock();
            let Live::Amd(live) = &mut u.live else {
                panic!("not an AMD unit");
            };
            // IO_PAGE_FAULT (2), RW (bit 53) for odd n, from 00:1f.2.
            let first = 2 << 60 | (n & 1) << 53 | 0xFA;
            live.forge([first, n << 12], n == 100);
            u.faults
        };
        poll_faults();
        let u = unit.lock();
        assert_eq!(u.faults, before + 1);
        assert_eq!(u.last.unwrap().dma(), Some((0xFA, n << 12, n & 1 == 1)));
        assert_eq!(u.overflows, 0);
    }
});
