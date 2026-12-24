//! Kernel tests for finding the IOMMUs (1c4b1), on QEMU's intel-iommu and
//! amd-iommu, and on machines with neither.

use optimal_acpi::dmar::Units;
use optimal_acpi::ivrs::Ivrs;
use optimal_iommu::cover::By;
use optimal_iommu::vtd;

use super::{Kind, State, get};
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
// units off; the kernel has turned Intel's on since, through its queue.
ktest!(iommu_registers_read_back, {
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
                assert!(!status.translation && !status.interrupt_remapping);
                let now = vtd::Status::decode(r.read32(vtd::GLOBAL_STATUS));
                assert!(now.translation && now.queued_invalidation);
                assert!(!now.interrupt_remapping);
            }
            State::AmdVi { control, .. } => assert!(!control.enabled),
        }
    }
});
