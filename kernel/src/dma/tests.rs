//! Kernel tests for clearing Bus Master Enable (1c4b2), on whatever
//! machine the scenario has.

use optimal_iommu::cover::By;
use optimal_pci::header::{COMMAND_STATUS, command};

use super::buffer::Device;
use super::ports::refused;
use super::{Keep, get};
use crate::ktest;

// Read back through config space: BME is off on every function but those
// kept, and nothing else in any command register has changed.
ktest!(dma_bus_mastering_is_off_but_where_kept, {
    let pci = crate::pci::get();
    let mut seen = 0;
    for s in &get().segments {
        let now = |bdf| pci.read(s.number, bdf, COMMAND_STATUS) as u16;
        for c in &s.cleared {
            assert_eq!(now(c.bdf), c.before & !command::BUS_MASTER, "{:?}", c.bdf);
            assert_eq!(c.after, now(c.bdf));
        }
        for (bdf, why) in &s.plan.kept {
            if *why != Keep::Iommu {
                assert_ne!(now(*bdf) & command::BUS_MASTER, 0, "{bdf:?}");
            }
        }
        seen += s.cleared.len() + s.plan.kept.len() + s.plan.kept_bridges.len();
    }
    assert_eq!(seen, pci.functions().count());
});

// Whatever is kept is there for its own reason, and the IOMMU's function
// always is.
ktest!(dma_keeps_only_what_it_must, {
    let pci = crate::pci::get();
    let d = get();
    let mut units = 0;
    for s in &d.segments {
        for (bdf, why) in &s.plan.kept {
            let (_, f) = pci
                .functions()
                .find(|(n, f)| *n == s.number && f.bdf == *bdf)
                .unwrap();
            match why {
                Keep::Iommu => units += 1,
                Keep::Usb => assert!(f.class.is_usb_host()),
                Keep::Display => {
                    assert!(f.class.is_display() && (d.screen_in_ram || f.scans_out_of_ram()))
                }
            }
        }
        if s.plan.kept.is_empty() {
            assert!(s.plan.kept_bridges.is_empty() && s.plan.exposed.is_empty());
        }
    }
    let own = |f: &&(_, By)| matches!(f.1, By::IsUnit(_));
    assert_eq!(
        units,
        crate::iommu::get()
            .cover
            .functions
            .iter()
            .filter(own)
            .count()
    );
});

// The write path itself: turn BME on and off again on chipset functions
// with nothing to do DMA for (host and ISA bridges; another device might
// still have work firmware gave it), changing only that bit each time. A
// segment that is not there reads as gone.
ktest!(pci_command_writes_change_only_what_they_say, {
    let pci = crate::pci::get();
    let mut toggled = 0;
    for (segment, f) in pci.functions() {
        if f.class.class != 0x06 || f.bridge.is_some() {
            continue;
        }
        let off = pci.read(segment, f.bdf, COMMAND_STATUS) as u16;
        assert_eq!(off & command::BUS_MASTER, 0);
        let on = off | command::BUS_MASTER;
        let got = pci.set_command(segment, f.bdf, on);
        assert!(got == on || got == off, "{:?}", f.bdf);
        toggled += usize::from(got == on);
        assert_eq!(pci.set_command(segment, f.bdf, off), off);
        assert_eq!(pci.set_command(0xFFFF, f.bdf, on), u16::MAX);
        assert_eq!(pci.read(segment, f.bdf, COMMAND_STATUS) as u16, off);
    }
    assert!(toggled >= 1);
});

// Below a closed port nothing gets bus mastering, and neither does the port.
ktest!(dma_closed_ports_stay_closed, {
    let pci = crate::pci::get();
    for (segment, f) in pci.functions() {
        if refused(segment, f.bdf).is_none() {
            continue;
        }
        assert!(Device::claim(segment, f, 64).is_err());
        for (s, above) in pci.functions() {
            let on = pci.read(s, above.bdf, COMMAND_STATUS) as u16 & command::BUS_MASTER != 0;
            assert!(s != segment || !above.leads_to(f.bdf.bus()) || !on);
        }
    }
});
