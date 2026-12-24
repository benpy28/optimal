use proptest::prelude::*;

use crate::header::*;

#[test]
fn id_hand_worked() {
    // QEMU q35's host bridge: vendor 8086h, device 29C0h.
    assert_eq!(
        Id::decode(0x29C0_8086),
        Some(Id {
            vendor: 0x8086,
            device: 0x29C0
        })
    );
    // Nothing there: all ones, and the halves Linux also treats as absent.
    assert_eq!(Id::decode(0xFFFF_FFFF), None);
    assert_eq!(Id::decode(0x0000_0000), None);
    assert_eq!(Id::decode(0xFFFF_0000), None);
    assert_eq!(Id::decode(0x0000_FFFF), None);
    assert_eq!(Id::decode(0x1234_FFFF), None);
    // A device ID of 0 or FFFFh with a real vendor is still a function.
    assert!(Id::decode(0x0000_8086).is_some());
    assert!(Id::decode(0xFFFF_1AF4).is_some());
    assert!(Id::decode(0x0000_0001).is_some());
    assert!(Id::decode(0x0000_FFFE).is_some());
}

#[test]
fn class_hand_worked() {
    // q35 AHCI controller 00:1f.2: class 01h, subclass 06h, prog-if 01h, rev 02h.
    assert_eq!(
        Class::decode(0x0106_0102),
        Class {
            class: 1,
            subclass: 6,
            prog_if: 1,
            revision: 2
        }
    );
}

#[test]
fn header_type_hand_worked() {
    // Header type is byte 2 of dword 0Ch.
    let t = |b: u32| HeaderType::decode(b << 16 | 0xAA00_00BB);
    assert_eq!(t(0x00).layout, Layout::General);
    assert!(!t(0x00).multifunction);
    assert_eq!(t(0x80).layout, Layout::General);
    assert!(t(0x80).multifunction);
    assert_eq!(t(0x01).layout, Layout::Bridge);
    assert_eq!(t(0x81).layout, Layout::Bridge);
    assert_eq!(t(0x02).layout, Layout::CardBus);
    assert_eq!(t(0x03).layout, Layout::Reserved(3));
    assert_eq!(t(0xFF).layout, Layout::Reserved(0x7F));
    assert!(t(0xFF).multifunction);
}

#[test]
fn caps_pointer_hand_worked() {
    let caps = 1 << 20; // status bit 4
    assert_eq!(caps_pointer_at(Layout::General, caps), Some(0x34));
    assert_eq!(caps_pointer_at(Layout::Bridge, caps | 0x0007), Some(0x34));
    assert_eq!(caps_pointer_at(Layout::CardBus, caps), Some(0x14));
    assert_eq!(caps_pointer_at(Layout::Reserved(5), caps), None);
    // Status bit 4 clear (every other bit set): no list.
    assert_eq!(caps_pointer_at(Layout::General, !caps), None);
}

#[test]
fn bus_numbers_hand_worked() {
    // A root port on bus 0 leading to buses 1 to 3, latency timer 0 in byte 3.
    assert_eq!(
        BusNumbers::decode(0x0003_0100),
        BusNumbers {
            primary: 0,
            secondary: 1,
            subordinate: 3
        }
    );
}

proptest! {
    #[test]
    fn decodes_take_the_right_bytes(d in any::<u32>()) {
        let c = Class::decode(d);
        prop_assert_eq!(u32::from_be_bytes([c.class, c.subclass, c.prog_if, c.revision]), d);
        let n = BusNumbers::decode(d);
        prop_assert_eq!(u32::from_le_bytes([n.primary, n.secondary, n.subordinate, 0]), d & 0xFF_FFFF);
        let t = HeaderType::decode(d);
        let raw = (d >> 16) as u8;
        prop_assert_eq!(t.multifunction, raw >= 0x80);
        let back = match t.layout {
            Layout::General => 0,
            Layout::Bridge => 1,
            Layout::CardBus => 2,
            Layout::Reserved(n) => { prop_assert!(n > 2); n }
        };
        prop_assert_eq!(back, raw & 0x7F);
        match Id::decode(d) {
            None => prop_assert!(d as u16 == 0 || d as u16 == 0xFFFF),
            Some(id) => prop_assert_eq!(u32::from(id.device) << 16 | u32::from(id.vendor), d),
        }
    }
}

#[test]
fn usb_hosts_and_displays() {
    let c = |class: u32| Class::decode(class << 8);
    // UHCI, OHCI, EHCI, xHCI.
    for i in [0x00, 0x10, 0x20, 0x30] {
        assert!(c(0x0C_0300 | i).is_usb_host());
    }
    // A USB4 host router, an unspecified interface, a USB device; then
    // SMBus and a wireless controller.
    for other in [0x0C_0340, 0x0C_0380, 0x0C_03FE, 0x0C_0500, 0x0D_0300] {
        assert!(!c(other).is_usb_host());
    }
    assert!(c(0x03_0000).is_display() && c(0x03_8000).is_display());
    assert!(!c(0x04_0300).is_display() && !c(0x0C_0300).is_display());
}

#[test]
fn command_bits() {
    // 7h, what firmware leaves in a running device: I/O, memory, BME.
    assert_eq!(1 | command::MEMORY | command::BUS_MASTER, 7);
    assert_eq!((command::MEMORY, command::BUS_MASTER), (2, 4));
}
