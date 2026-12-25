//! Kernel tests for PCI enumeration (1c4a), against the devices QEMU's
//! q35 and pc (i440FX) machines always have.

use alloc::vec::Vec;

use optimal_mm::paging::{Cache, PageSize};
use optimal_pci::addr::Bdf;
use optimal_pci::caps::{self, Cap};
use optimal_pci::header::{self, Layout};
use optimal_pci::scan::{self, Space};

use super::{EcamSpace, LegacySpace, Mechanism, get, legacy_present, legacy_read, warning_line};
use crate::ktest;
use crate::mm::paging;

fn bdf(bus: u8, dev: u8, func: u8) -> Bdf {
    Bdf::new(bus, dev, func).unwrap()
}

/// (function, vendor, device, class, subclass) for each chipset function
/// QEMU always puts on bus 0.
const Q35: &[(u8, u8, u16, u16, u8, u8)] = &[
    (0x00, 0, 0x8086, 0x29C0, 0x06, 0x00), // MCH host bridge
    (0x1F, 0, 0x8086, 0x2918, 0x06, 0x01), // ICH9 LPC (ISA) bridge
    (0x1F, 2, 0x8086, 0x2922, 0x01, 0x06), // ICH9 AHCI
    (0x1F, 3, 0x8086, 0x2930, 0x0C, 0x05), // ICH9 SMBus
];
/// (The PIIX4 ACPI/PM function 01.3 is not there with acpi=off.)
const I440FX: &[(u8, u8, u16, u16, u8, u8)] = &[
    (0x00, 0, 0x8086, 0x1237, 0x06, 0x00), // i440FX host bridge
    (0x01, 0, 0x8086, 0x7000, 0x06, 0x01), // PIIX3 ISA bridge
    (0x01, 1, 0x8086, 0x7010, 0x01, 0x01), // PIIX3 IDE
];

ktest!(pci_finds_the_chipset_functions, {
    let p = get();
    let host = p.read(0, bdf(0, 0, 0), header::ID);
    // q35 has ECAM, but the kernel can only find it through the MCFG: with
    // none (acpi-mcfg-missing) the legacy ports must be used instead.
    let mcfg = match crate::acpi::get() {
        Ok(a) => a.mcfg.as_ref().is_some_and(|m| !m.entries.is_empty()),
        Err(_) => false,
    };
    let (expect, mechanism) = match host {
        0x29C0_8086 if mcfg => (Q35, Mechanism::Ecam),
        0x29C0_8086 => (Q35, Mechanism::Legacy),
        0x1237_8086 => (I440FX, Mechanism::Legacy),
        other => panic!("unknown host bridge {other:#010x}: not a QEMU q35 or pc machine"),
    };
    assert_eq!(p.mechanism, mechanism);
    for &(dev, func, vendor, device, class, subclass) in expect {
        let f = p
            .functions()
            .find(|(s, f)| *s == 0 && f.bdf == bdf(0, dev, func))
            .unwrap_or_else(|| panic!("00:{dev:02x}.{func} not found"))
            .1;
        assert_eq!((f.id.vendor, f.id.device), (vendor, device));
        assert_eq!((f.class.class, f.class.subclass), (class, subclass));
        assert_eq!(f.header.layout, Layout::General);
    }
    // Both chipsets' south bridges are multi-function devices.
    let south = expect[1];
    assert!(
        p.functions()
            .any(|(_, f)| f.bdf == bdf(0, south.0, 0) && f.header.multifunction)
    );
    assert_eq!(p.warnings(), 0);
});

ktest!(pci_scan_is_repeatable, {
    let p = get();
    for s in &p.segments {
        let again = match p.mechanism {
            Mechanism::Ecam => scan::scan(&mut EcamSpace(&s.windows)),
            _ => scan::scan(&mut LegacySpace),
        };
        assert_eq!(again, s.scan);
    }
});

// The capability lists of every function, through both mechanisms where
// the machine has both: ECAM and the legacy ports must agree on the
// first 256 bytes of every function on segment 0 (for the registers that
// do not change by themselves), and every list must walk cleanly.
ktest!(pci_ecam_and_legacy_ports_agree, {
    let p = get();
    for (seg, f) in p.functions() {
        let read = |o| p.read(seg, f.bdf, o);
        let status = read(header::COMMAND_STATUS);
        if let Some(at) = header::caps_pointer_at(f.header.layout, status) {
            assert_eq!(caps::walk(read, at).error, None, "{:?}", f.bdf);
        }
        if p.mechanism == Mechanism::Ecam {
            assert_eq!(caps::walk_extended(read).error, None, "{:?}", f.bdf);
        }
    }
    if p.mechanism != Mechanism::Ecam || !legacy_present() {
        return;
    }
    let mut legacy = LegacySpace;
    let mut checked = 0;
    for (seg, f) in p.functions().filter(|(s, _)| *s == 0) {
        for o in [
            header::ID,
            header::CLASS,
            header::HEADER_TYPE,
            0x2C,
            header::CAPS_POINTER,
        ] {
            assert_eq!(
                p.read(seg, f.bdf, o),
                legacy.read(f.bdf, o),
                "{:?} {o:#x}",
                f.bdf
            );
        }
        let ecam: Vec<Cap> =
            header::caps_pointer_at(f.header.layout, p.read(seg, f.bdf, header::COMMAND_STATUS))
                .map(|at| caps::walk(|o| p.read(seg, f.bdf, o), at).caps)
                .unwrap_or_default();
        let ports: Vec<Cap> =
            header::caps_pointer_at(f.header.layout, legacy_read(f.bdf, header::COMMAND_STATUS))
                .map(|at| caps::walk(|o| legacy_read(f.bdf, o), at).caps)
                .unwrap_or_default();
        assert_eq!(ecam, ports, "{:?}", f.bdf);
        checked += 1;
    }
    assert!(checked >= 3);
    // The legacy ports cannot reach past 256 bytes or another segment.
    assert_eq!(legacy_read(bdf(0, 0, 0), 0x100), u32::MAX);
    assert_eq!(p.read(1, bdf(0, 0, 0), 0), u32::MAX);
});

ktest!(pci_ecam_is_mapped_uncached_in_2mib_pages, {
    let p = get();
    if p.mechanism != Mechanism::Ecam {
        return;
    }
    for w in p.segments.iter().flat_map(|s| s.windows.iter()) {
        let span = w.entry.span().unwrap();
        let len = span.end - span.start;
        // First and last byte of the range, and one in the middle.
        for off in [0, len / 2, len - 4] {
            let t = paging::translate(w.regs.address() + off).expect("ECAM not mapped");
            assert_eq!(t.phys, span.start + off);
            assert_eq!(t.flags.cache, Cache::Uncached);
            // Without NX every page is executable (the CPU cannot say otherwise).
            assert!(
                t.flags.writable && (!t.flags.executable || !paging::layout().nx) && !t.flags.user
            );
            // QEMU's ECAM is 256 MiB aligned: every page can be 2 MiB.
            if span.start % (2 << 20) == 0 {
                assert_eq!(t.size, PageSize::Size2M);
            }
        }
        // Nothing mapped right after it.
        assert!(paging::translate(w.regs.address() + len).is_none());
    }
});

/// One function, 00:00.0, whose capability list loops: 40h points to 50h,
/// which points back to 40h (seen on real devices with broken firmware;
/// QEMU's devices cannot be made to do it). Everything else reads as
/// nothing there.
struct LoopingCaps;

impl Space for LoopingCaps {
    fn read(&mut self, b: Bdf, offset: u16) -> u32 {
        if b != bdf(0, 0, 0) {
            return u32::MAX;
        }
        match offset {
            0x00 => 0x1234_8086,
            // Status bit 4: there is a capability list.
            0x04 => 0x0010_0000,
            // Class ff (unassigned), header type 0, single function.
            0x08 => 0xFF00_0000,
            0x34 => 0x40,
            // ID 05h (MSI), next 50h; ID 09h (vendor), next 40h.
            0x40 => 0x0000_5005,
            0x50 => 0x0000_4009,
            _ => 0,
        }
    }
    fn has_bus(&self, bus: u8) -> bool {
        bus == 0
    }
}

// The scan keeps the two capabilities it found, stops at the loop with a
// warning, and the warning reads as the boot log prints it.
ktest!(pci_looping_capability_list_is_cut_and_reported, {
    let s = scan::scan(&mut LoopingCaps);
    assert_eq!(s.functions.len(), 1);
    assert_eq!(s.warnings.len(), 1);
    assert_eq!(
        warning_line(2, &s.warnings[0]),
        "pci: warning: 0002:00:00.0 capability list cut short: 0x50 loops back to 0x40"
    );
});

// Every function with ACS kept what was asked for, and reads so now.
ktest!(pci_access_control_stays_on, {
    let p = get();
    let i = super::acs::get();
    let with = p.functions().filter(|(_, f)| f.acs.is_some()).count();
    assert_eq!(i.set.len(), with);
    for s in &i.set {
        let now = super::acs::control(p, s.segment, s.bdf, s.acs);
        assert_eq!(now, s.control);
        // All it can do, without Egress Control and Direct Translated P2P.
        assert_eq!(now & 0x7F, s.acs.supported & 0x1F);
    }
    // The chipset's functions have no ACS, so they can't be told apart from
    // the outside; the q35 machine's are 1f.0, 1f.2 and 1f.3.
    if p.read(0, bdf(0, 0, 0), header::ID) == 0x29C0_8086 {
        let chipset = [bdf(0, 0x1F, 0), bdf(0, 0x1F, 2), bdf(0, 0x1F, 3)];
        assert!(i.joined.iter().any(|(s, set)| *s == 0 && set == &chipset));
    }
});
