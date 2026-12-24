use optimal_acpi::mcfg::Ecam;
use proptest::prelude::*;

use crate::addr::*;

fn entry(start_bus: u8, end_bus: u8) -> Ecam {
    Ecam {
        base: 0xB000_0000,
        segment: 0,
        start_bus,
        end_bus,
    }
}

fn bdf(bus: u8, dev: u8, func: u8) -> Bdf {
    Bdf::new(bus, dev, func).unwrap()
}

#[test]
fn bdf_refuses_out_of_range_numbers() {
    assert!(Bdf::new(0, 31, 7).is_some());
    assert!(Bdf::new(255, 0, 0).is_some());
    assert_eq!(Bdf::new(0, 32, 0), None);
    assert_eq!(Bdf::new(0, 0, 8), None);
    let b = bdf(3, 4, 5);
    assert_eq!((b.bus(), b.dev(), b.func()), (3, 4, 5));
}

#[test]
fn routing_id_hand_worked() {
    // 00:1f.2: device 1Fh << 3 = F8h, | 2 = FAh.
    assert_eq!(bdf(0, 0x1F, 2).routing_id(), 0x00FA);
    // 05:00.0 = 0500h; ff:1f.7 = FFFFh.
    assert_eq!(bdf(5, 0, 0).routing_id(), 0x0500);
    assert_eq!(bdf(0xFF, 0x1F, 7).routing_id(), 0xFFFF);
}

#[test]
fn ecam_offset_hand_worked() {
    // 00:1f.3 register 40h: 1Fh << 15 = F8000h, 3 << 12 = 3000h, + 40h.
    assert_eq!(
        ecam_offset(&entry(0, 255), bdf(0, 0x1F, 3), 0x40),
        Ok(0xFB040)
    );
    // An entry starting at bus 10h: bus 12h is 2 MiB into its range.
    assert_eq!(
        ecam_offset(&entry(0x10, 0x1F), bdf(0x12, 0, 0), 0),
        Ok(0x20_0000)
    );
    // Last dword of the last function of bus 255.
    assert_eq!(
        ecam_offset(&entry(0, 255), bdf(255, 31, 7), 0xFFC),
        Ok(0x0FFF_FFFC)
    );
}

#[test]
fn ecam_offset_refusals() {
    let e = entry(0x10, 0x1F);
    assert_eq!(
        ecam_offset(&e, bdf(0x0F, 0, 0), 0),
        Err(AddrError::BusOutsideEntry)
    );
    assert_eq!(
        ecam_offset(&e, bdf(0x20, 0, 0), 0),
        Err(AddrError::BusOutsideEntry)
    );
    assert!(ecam_offset(&e, bdf(0x10, 0, 0), 0).is_ok());
    assert!(ecam_offset(&e, bdf(0x1F, 0, 0), 0).is_ok());
    assert_eq!(
        ecam_offset(&e, bdf(0x10, 0, 0), 0x1000),
        Err(AddrError::PastEnd)
    );
    assert_eq!(
        ecam_offset(&e, bdf(0x10, 0, 0), 0x102),
        Err(AddrError::Unaligned)
    );
    assert_eq!(
        ecam_offset(&e, bdf(0x10, 0, 0), 1),
        Err(AddrError::Unaligned)
    );
}

#[test]
fn legacy_address_hand_worked() {
    // 00:1f.2 register 10h: 8000_0000h | 1Fh << 11 (F800h) | 2 << 8 | 10h.
    assert_eq!(legacy_address(bdf(0, 0x1F, 2), 0x10), Ok(0x8000_FA10));
    assert_eq!(legacy_address(bdf(0xAB, 0, 0), 0xFC), Ok(0x80AB_00FC));
    assert_eq!(legacy_address(bdf(0, 0, 0), 0x100), Err(AddrError::PastEnd));
    assert_eq!(
        legacy_address(bdf(0, 0, 0), 0x0E),
        Err(AddrError::Unaligned)
    );
}

proptest! {
    // Every register of every function in the entry gets its own offset
    // inside the entry's span, and the fields come back out of it.
    #[test]
    fn ecam_offset_decodes(start in any::<u8>(), len in any::<u8>(), b in any::<u8>(),
                           dev in 0u8..32, func in 0u8..8, dw in 0u16..1024) {
        let end = start.saturating_add(len);
        let e = entry(start, end);
        let r = ecam_offset(&e, bdf(b, dev, func), dw * 4);
        if b < start || b > end {
            prop_assert_eq!(r, Err(AddrError::BusOutsideEntry));
        } else {
            let o = r.unwrap();
            let span = e.span().unwrap();
            prop_assert!(o < span.end - span.start);
            prop_assert_eq!(o >> 20, u64::from(b - start));
            prop_assert_eq!((o >> 15) & 31, u64::from(dev));
            prop_assert_eq!((o >> 12) & 7, u64::from(func));
            prop_assert_eq!(o & 0xFFF, u64::from(dw * 4));
        }
    }

    #[test]
    fn legacy_address_decodes(b in any::<u8>(), dev in 0u8..32, func in 0u8..8, off in any::<u16>()) {
        let r = legacy_address(bdf(b, dev, func), off);
        if off >= 256 {
            prop_assert_eq!(r, Err(AddrError::PastEnd));
        } else if off % 4 != 0 {
            prop_assert_eq!(r, Err(AddrError::Unaligned));
        } else {
            let a = r.unwrap();
            prop_assert_eq!(a >> 31, 1);
            prop_assert_eq!((a >> 24) & 0x7F, 0);
            prop_assert_eq!((a >> 16) & 0xFF, u32::from(b));
            prop_assert_eq!((a >> 11) & 31, u32::from(dev));
            prop_assert_eq!((a >> 8) & 7, u32::from(func));
            prop_assert_eq!(a & 0xFF, u32::from(off));
        }
    }

    #[test]
    fn routing_id_decodes(b in any::<u8>(), dev in 0u8..32, func in 0u8..8) {
        let r = bdf(b, dev, func).routing_id();
        prop_assert_eq!((r >> 8, (r >> 3) & 31, r & 7), (u16::from(b), u16::from(dev), u16::from(func)));
    }
}
