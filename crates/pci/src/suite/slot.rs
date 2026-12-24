use super::model::{Kind, Model};
use crate::addr::Bdf;
use crate::scan::scan;
use crate::slot::*;

const PORT: Bdf = Bdf::new(0, 1, 0).unwrap();

/// `hotplug` for a port of `kind`, with these PCI Express Capabilities and
/// Slot Capabilities bits added (the model's capability is at 40h).
fn find(kind: Kind, capabilities: u32, slot: u32) -> Option<u16> {
    let mut m = Model::new();
    m.bridge(PORT, kind, 1, 1, false);
    let s = m.funcs.get_mut(&PORT).unwrap();
    s[0x40 / 4] |= capabilities << 16;
    s[0x54 / 4] = slot;
    let f = scan(&mut m).functions[0];
    hotplug(&f, |o| m.funcs[&PORT][usize::from(o / 4)])
}

#[test]
fn hotplug_ports() {
    const SLOT: u32 = 1 << 8;
    const CAPABLE: u32 = 1 << 6;
    for t in [4, 6] {
        // Slot control at 40h + 18h.
        assert_eq!(find(Kind::Port(t, false), SLOT, CAPABLE), Some(0x58));
        assert_eq!(find(Kind::Port(t, false), SLOT, 0x7F), Some(0x58));
        assert_eq!(find(Kind::Port(t, false), SLOT, !CAPABLE), None);
        assert_eq!(find(Kind::Port(t, false), 0, CAPABLE), None);
        assert_eq!(find(Kind::Port(t, false), SLOT, u32::MAX), None);
    }
    assert_eq!(find(Kind::Port(5, false), SLOT, CAPABLE), None);
    assert_eq!(find(Kind::Conventional, SLOT, CAPABLE), None);
}

#[test]
fn hotplug_registers_stay_in_the_classic_space() {
    let mut m = Model::new();
    m.bridge(PORT, Kind::Port(4, false), 1, 1, false);
    let mut f = scan(&mut m).functions[0];
    for (offset, found) in [(0xE4, Some(0xFC)), (0xE8, None), (0xFFFC, None)] {
        f.express.as_mut().unwrap().offset = offset;
        // Everything set but all ones.
        assert_eq!(hotplug(&f, |_| u32::MAX - 1), found, "{offset:#x}");
    }
    f.express.as_mut().unwrap().offset = 0x40;
    assert_eq!(hotplug(&f, |_| u32::MAX), None);
    // Gone between the two reads.
    let gone = |o| if o == 0x40 { u32::MAX } else { 1 << 6 };
    assert_eq!(hotplug(&f, gone), None);
}

#[test]
fn changes() {
    // Presence Detect State (bit 6) and the control register say nothing
    // about a change.
    assert_eq!(changed(0x0040_FFFF), Some(false));
    assert_eq!(changed(0x0048_0000), Some(true));
    assert_eq!(changed(0x0008_0000), Some(true));
    assert_eq!(changed(0x0100_0000), Some(true));
    assert_eq!(changed(0xFEF7_FFFF), Some(false));
    assert_eq!(changed(u32::MAX), None);
}
