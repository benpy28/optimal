use proptest::prelude::*;

use crate::bars::Bases;
use crate::header::Layout;

fn bases(functions: &[(Layout, &[u32])]) -> Bases {
    let mut b = Bases::default();
    for &(layout, bars) in functions {
        b.add(layout, |o| {
            let n = usize::from(o - 0x10) / 4;
            assert!(o.is_multiple_of(4) && n < 6);
            bars.get(n).copied().unwrap_or(0)
        });
    }
    b
}

#[test]
fn one_function_hand_worked() {
    // QEMU's VGA: a 16 MiB prefetchable framebuffer at FD000000h (bit 3),
    // nothing, a 4 KiB register BAR at FEBD4000h.
    let b = bases(&[(Layout::General, &[0xFD00_0008, 0, 0xFEBD_4000])]);
    // FD000000h is a multiple of 2^24 and no more.
    assert!(b.holds(0xFD00_0000) && b.holds(0xFDFF_FFFF));
    assert!(!b.holds(0xFCFF_FFFF) && !b.holds(0xFE00_0000));
    // FEBD4000h is a multiple of 2^14.
    assert!(!b.holds(0xFEBD_3FFF) && b.holds(0xFEBD_7FFF) && !b.holds(0xFEBD_8000));
    // RAM is below.
    assert!(!b.holds(0) && !b.holds(0x7F00_0000));
}

#[test]
fn bar_kinds_hand_worked() {
    // A 64-bit BAR at 40_0000_0000h; an I/O BAR at 80000000h | 1, which is
    // no memory; a 32-bit BAR below 1 MiB (type 01b, bits 2:1).
    let general = [0x0000_000C, 0x40, 0x8000_0001, 0x000A_0002];
    let b = bases(&[(Layout::General, &general)]);
    assert!(b.holds(0x40_0000_0000) && !b.holds(0x8000_0000));
    assert!(b.holds(0x000A_0000) && !b.holds(0x40));
    // The upper half's low bits are address, not flags: 1_0000_0000h.
    let b = bases(&[(Layout::General, &[0x4, 0x1])]);
    assert!(b.holds(0x1_0000_0000));
    // The same in slots 2 and 3.
    let b = bases(&[(Layout::General, &[0, 0, 0xC000_0004, 0x5])]);
    assert!(b.holds(0x5_C000_0000) && !b.holds(0xC000_0000));
    // A 64-bit BAR in the last slot has no upper half to read.
    let b = bases(&[(Layout::General, &[0, 0, 0, 0, 0, 0xE000_0004])]);
    assert!(b.holds(0xE000_0000));
    // A bridge has two; what follows is bus numbers and windows.
    let two = [0xE000_0000, 0xD000_0000, 0xC000_0000];
    let b = bases(&[(Layout::Bridge, &two)]);
    assert!(b.holds(0xE000_0000) && b.holds(0xD000_0000) && !b.holds(0xC000_0000));
    let b = bases(&[(Layout::CardBus, &two)]);
    assert!(b.holds(0xE000_0000) && !b.holds(0xD000_0000));
    assert_eq!(bases(&[(Layout::Reserved(3), &two)]), Bases::default());
}

/// The nearest BAR decides: one with a round base below does not claim
/// what is past the next BAR.
#[test]
fn nearest_bar_decides() {
    let b = bases(&[
        (Layout::General, &[0x8000_0000]),
        (Layout::General, &[0x9000_1000]),
    ]);
    assert!(b.holds(0x8FFF_FFFF) && b.holds(0x9000_1FFF) && !b.holds(0x9000_2000));
}

proptest! {
    /// Devices with real sizes, laid out above RAM on both sides of 4 GiB
    /// as firmware does (largest first, each aligned to its size): every
    /// address in a BAR is held, and none in RAM is.
    #[test]
    fn layouts_with_known_sizes(
        low in prop::collection::vec(12u32..28, 0..12),
        high in prop::collection::vec(12u32..36, 0..6),
        below_4g in 1u64..0x800,
        above_4g in 0u64..0x4000,
        at: prop::sample::Index,
        ram: prop::sample::Index,
    ) {
        const MIB: u64 = 1 << 20;
        let place = |start: u64, mut sizes: Vec<u32>| {
            sizes.sort_unstable_by(|a, b| b.cmp(a));
            let mut next = start;
            sizes.into_iter().map(|s| {
                let base = next.next_multiple_of(1 << s);
                next = base + (1 << s);
                (base, 1u64 << s)
            }).collect::<Vec<_>>()
        };
        let mut all = place(2048 * MIB, low);
        // The chipset puts these above all RAM, on a boundary of its size.
        let top = (1u64 << 32) + above_4g * MIB;
        all.extend(place(top.next_power_of_two(), high));
        let mut b = Bases::default();
        for &(base, _) in &all {
            let wide = base >> 32 != 0;
            b.add(Layout::General, |o| match o {
                0x10 => base as u32 | u32::from(wide) << 2,
                0x14 if wide => (base >> 32) as u32,
                _ => 0,
            });
        }
        for &(base, size) in &all {
            prop_assert!(b.holds(base) && b.holds(base + size - 1));
            prop_assert!(b.holds(base + at.index(size as usize) as u64));
        }
        prop_assert!(!b.holds(ram.index((below_4g * MIB) as usize) as u64));
    }
}
