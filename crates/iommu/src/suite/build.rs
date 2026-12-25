//! Tables built in a model memory, read back by a model unit that walks
//! them from the root register the way the specification describes.

use proptest::prelude::*;

use crate::amdvi;
use crate::mem::{Memory, Range, Refused};
use crate::vtd::Caps;
use crate::vtd::build::Tables;

/// `allow` for one source, without the domain it made.
macro_rules! allow {
    ($t:expr, $mem:expr, $source:expr, $ranges:expr) => {
        $t.allow(&mut $mem, &[$source], $ranges).map(|_| ())
    };
}

/// Pages at made-up addresses; at most `left` more.
pub struct Pages {
    /// As far as anything was written; the rest is zero.
    words: Vec<u64>,
    next: u64,
    left: usize,
}

impl Pages {
    pub fn new(left: usize) -> Pages {
        Pages {
            words: Vec::new(),
            next: 0x7_0000_0000,
            left,
        }
    }
    fn get(&self, at: u64) -> u64 {
        assert!(
            at.is_multiple_of(8) && (0x7_0000_0000..self.next).contains(&at),
            "read of {at:#x}"
        );
        let n = (at - 0x7_0000_0000) as usize / 8;
        self.words.get(n).copied().unwrap_or(0)
    }
}

impl Memory for Pages {
    fn page(&mut self) -> Option<u64> {
        self.left = self.left.checked_sub(1)?;
        self.next += 4096;
        Some(self.next - 4096)
    }
    fn large_page(&mut self) -> Option<u64> {
        self.left = self.left.checked_sub(1)?;
        let at = self.next.next_multiple_of(2 << 20);
        self.next = at + (2 << 20);
        Some(at)
    }
    fn read(&self, phys: u64) -> u64 {
        self.get(phys)
    }
    fn flush(&mut self, _: u64) {}
    fn store(&mut self, phys: u64, value: u64) {
        self.get(phys);
        let n = (phys - 0x7_0000_0000) as usize / 8;
        if n >= self.words.len() {
            self.words.resize(n + 1, 0);
        }
        self.words[n] = value;
    }
}

fn bits(v: u64, high: u32, low: u32) -> u64 {
    v >> low & ((1 << (high - low + 1)) - 1)
}

const ADDRESS: u64 = 0x000F_FFFF_FFFF_F000;

/// Where the unit sends a request, and its domain; `None` if it blocks it.
/// Panics on a reserved bit.
pub fn request(
    mem: &Pages,
    root: u64,
    source: u16,
    address: u64,
    write: bool,
) -> Option<(u64, u16)> {
    let (bus, devfn) = (u64::from(source >> 8), u64::from(source & 0xFF));
    let entry = (root & ADDRESS) + bus * 16;
    let (mut table, width, domain);
    match bits(root, 11, 10) {
        0 => {
            let r = mem.get(entry);
            assert_eq!((mem.get(entry + 8), bits(r, 11, 1)), (0, 0));
            if r & 1 == 0 {
                return None;
            }
            let c = (r & ADDRESS) + devfn * 16;
            let (low, high) = (mem.get(c), mem.get(c + 8));
            if low & 1 == 0 {
                return None;
            }
            assert_eq!((bits(low, 11, 1), high >> 24), (0, 0));
            (table, width, domain) = (low & ADDRESS, bits(high, 2, 0), bits(high, 23, 8));
        }
        1 => {
            // Devices 0 to 15 in the low half, 16 to 31 in the high one.
            let r = mem.get(entry + if devfn >= 128 { 8 } else { 0 });
            if r & 1 == 0 {
                return None;
            }
            assert_eq!(bits(r, 11, 1), 0);
            let c = (r & ADDRESS) + (devfn % 128) * 32;
            let low = mem.get(c);
            if low & 1 == 0 {
                return None;
            }
            // PASID 0 for requests without one.
            assert_eq!(
                (
                    bits(low, 11, 1),
                    mem.get(c + 8),
                    mem.get(c + 16),
                    mem.get(c + 24)
                ),
                (0, 0, 0, 0)
            );
            let d = mem.get(low & ADDRESS);
            assert_eq!((d & 1, bits(d, 11, 1)), (1, 0));
            let p = d & ADDRESS;
            let e = mem.get(p);
            // Present, second-stage only (PGTT 2).
            assert_eq!(
                (e & 1, bits(e, 8, 6), bits(e, 11, 9), bits(e, 1, 1)),
                (1, 2, 0, 0)
            );
            assert!((16..64).step_by(8).all(|o| mem.get(p + o) == 0));
            (table, width, domain) = (e & ADDRESS, bits(e, 4, 2), mem.get(p + 8));
        }
        m => panic!("mode {m}"),
    }
    // Width 1 is 39 bits and 3 levels, 2 is 48 and 4, 3 is 57 and 5.
    if address >> (30 + 9 * width) != 0 {
        return None;
    }
    let mut shift = 12 + 9 * (width + 1);
    loop {
        let e = mem.get(table + (address >> shift & 0x1FF) * 8);
        if e & if write { 2 } else { 1 } == 0 {
            return None;
        }
        assert_eq!((bits(e, 11, 2), bits(e, 63, 52)), (0, 0));
        table = e & ADDRESS;
        if shift == 12 {
            return Some((table | (address % 4096), domain as u16));
        }
        shift -= 9;
    }
}

fn new(mem: &mut Pages, caps: &Caps) -> Option<Tables> {
    Tables::new(mem, caps, crate::vtd::build::mode(caps))
}

/// The same for an AMD unit, from its device table base register. An entry
/// with V or TV clear would let the request through, so that panics. So
/// does one that only IR and IW make refuse it: not every unit heeds them.
pub fn amd_request(
    mem: &Pages,
    base: u64,
    source: u16,
    address: u64,
    write: bool,
) -> Option<(u64, u16)> {
    // 512 pages of 32-byte entries hold every source.
    assert_eq!(bits(base, 8, 0), 511);
    let entry = (base & ADDRESS) + u64::from(source) * 32;
    let e = mem.get(entry);
    // V, TV; reserved bits 6:2; no dirty tracking, guest tables or page
    // requests (8:7, 60:52).
    assert_eq!(
        (bits(e, 1, 0), bits(e, 8, 2), bits(e, 60, 52), e >> 63),
        (3, 0, 0, 0)
    );
    // The upper half blocks interrupts: IV alone.
    assert_eq!((mem.get(entry + 16), mem.get(entry + 24)), (1, 0));
    let allowed = |e: u64| bits(e, if write { 62 } else { 61 }, if write { 62 } else { 61 }) == 1;
    let refused = !allowed(e);
    let mut level = bits(e, 11, 9);
    assert!((1..=6).contains(&level));
    let mut table = e & ADDRESS;
    if address >> (12 + 9 * level) != 0 {
        return None;
    }
    while level > 0 {
        let e = mem.get(table + (address >> (3 + 9 * level) & 0x1FF) * 8);
        if e & 1 == 0 || !allowed(e) {
            return None;
        }
        // Bits 8:1 and 58:52 are not used; U and FC (59, 60) stay clear.
        assert_eq!((bits(e, 8, 1), bits(e, 60, 52), e >> 63), (0, 0, 0));
        // Next level 0 is a page; this kernel's tables skip none.
        assert_eq!(bits(e, 11, 9), level - 1);
        table = e & ADDRESS;
        level -= 1;
    }
    assert!(!refused, "only IR and IW keep {source:#x} out");
    Some((table | (address % 4096), mem.get(entry + 8) as u16))
}

pub fn caps(levels: [bool; 3], address_bits: u8, scalable: bool, domain_bits: u8) -> Caps {
    Caps {
        domain_bits,
        address_bits,
        levels3: levels[0],
        levels4: levels[1],
        levels5: levels[2],
        scalable,
        scalable_second_stage: scalable,
        ..Caps::decode(0, 0)
    }
}

fn rw(first: u64, last: u64) -> Range {
    Range {
        first,
        last,
        write: true,
    }
}

/// Two pages for 00:14.0 (A0h) on a 39-bit unit, in both modes, and what
/// each table then holds.
#[test]
fn hand_worked() {
    for scalable in [false, true] {
        let mut mem = Pages::new(100);
        let mut t = new(&mut mem, &caps([true, false, false], 39, scalable, 4)).unwrap();
        assert_eq!(
            allow!(t, mem, 0xA0, &[rw(0x8A00_0000, 0x8A00_1FFF)]),
            Ok(())
        );
        let root = t.root_register().unwrap();
        assert_eq!(root, 0x7_0000_0000 | u64::from(scalable) << 10);
        let ask = |s, a| request(&mem, root, s, a, true);
        assert_eq!(ask(0xA0, 0x8A00_0000), Some((0x8A00_0000, 1)));
        assert_eq!(ask(0xA0, 0x8A00_1FFF), Some((0x8A00_1FFF, 1)));
        assert_eq!(
            (ask(0xA0, 0x89FF_FFFF), ask(0xA0, 0x8A00_2000)),
            (None, None)
        );
        // The functions beside it, the same one on bus 1, and 00:04.0,
        // which is A0h - 80h.
        for other in [0x9F, 0xA1, 0x1A0, 0x20] {
            assert_eq!(ask(other, 0x8A00_0000), None);
        }
        // Page tables: 8A000000h is entry 2 of the top (1 GiB each), 50h of
        // the next (2 MiB), 0 and 1 of the last.
        let top = 0x7_0000_1000;
        assert_eq!(mem.get(top + 8 * 2), 0x7_0000_2003);
        assert_eq!(mem.get(0x7_0000_2000 + 8 * 0x50), 0x7_0000_3003);
        assert_eq!(mem.get(0x7_0000_3000), 0x8A00_0003);
        assert_eq!(mem.get(0x7_0000_3008), 0x8A00_1003);
        let context = 0x7_0000_4000;
        if scalable {
            // Root entry's high half; context 20h of it, 32 bytes each.
            assert_eq!(mem.get(0x7_0000_0008), context | 1);
            assert_eq!(mem.get(context + 0x400), 0x7_0000_5001);
            assert_eq!(mem.get(0x7_0000_5000), 0x7_0000_6001);
            // Width 1 << 2, PGTT 2 << 6, present: 85h.
            assert_eq!(
                (mem.get(0x7_0000_6000), mem.get(0x7_0000_6008)),
                (top | 0x85, 1)
            );
        } else {
            assert_eq!(mem.get(0x7_0000_0000), context | 1);
            // Width 1, domain 1 in bits 23:8 of the upper half.
            assert_eq!(
                (mem.get(context + 0xA00), mem.get(context + 0xA08)),
                (top | 1, 0x101)
            );
        }
    }
}

/// A source that is silenced is blocked, was in a domain or not, and says so
/// in the bit the unit looks at before it records a fault.
#[test]
fn silenced() {
    for scalable in [false, true] {
        let mut mem = Pages::new(100);
        let mut t = new(&mut mem, &caps([true, false, false], 39, scalable, 4)).unwrap();
        assert_eq!(
            allow!(t, mem, 0xA0, &[rw(0x8A00_0000, 0x8A00_0FFF)]),
            Ok(())
        );
        assert_eq!(
            allow!(t, mem, 0xA1, &[rw(0x8A00_0000, 0x8A00_0FFF)]),
            Ok(())
        );
        for source in [0xA0, 0x1FF] {
            t.silence(&mut mem, source).unwrap();
        }
        let root = t.root_register().unwrap();
        let ask = |s| request(&mem, root, s, 0x8A00_0000, true);
        assert_eq!((ask(0xA0), ask(0x1FF)), (None, None));
        assert_eq!(ask(0xA1), Some((0x8A00_0000, 2)));
        // Each entry by hand: bus 0, function A0h; bus 1, function FFh.
        for (bus, devfn) in [(0, 0xA0), (1, 0xFF)] {
            let at = if scalable {
                let half = mem.get((root & ADDRESS) + 16 * bus + 8);
                (half & ADDRESS) + 32 * (devfn - 0x80)
            } else {
                (mem.get((root & ADDRESS) + 16 * bus) & ADDRESS) + 16 * devfn
            };
            // Not present, whatever the other word still says.
            assert_eq!(mem.get(at), 2);
        }
    }
}

#[test]
fn refusals() {
    let c = caps([true, false, false], 39, false, 4);
    let mut mem = Pages::new(1000);
    let mut t = new(&mut mem, &c).unwrap();
    // Backwards; beyond 39 bits; and the last page below it.
    assert_eq!(
        allow!(t, mem, 1, &[rw(0x2000, 0x1000)]),
        Err(Refused::Range)
    );
    assert_eq!(
        allow!(t, mem, 1, &[rw(0, 0xFFF), rw(1 << 39, 1 << 39)]),
        Err(Refused::Range)
    );
    assert_eq!(
        allow!(t, mem, 1, &[rw((1 << 39) - 1, (1 << 39) - 1)]),
        Ok(())
    );
    // 16 domain IDs, less 0: 14 more.
    for s in 2..16 {
        assert_eq!(allow!(t, mem, s, &[]), Ok(()));
    }
    assert_eq!(allow!(t, mem, 16, &[]), Err(Refused::Domains));
    // The unit's own address width can be less than its tables'.
    let mut t = new(&mut mem, &caps([false, true, false], 40, false, 4)).unwrap();
    assert_eq!(
        allow!(t, mem, 1, &[rw(1 << 40, 1 << 40)]),
        Err(Refused::Range)
    );
    // No table depth at all: still blocks, gives nothing.
    let mut t = new(&mut mem, &caps([false; 3], 39, false, 4)).unwrap();
    assert_eq!(allow!(t, mem, 1, &[rw(0, 1)]), Err(Refused::Range));
    // Scalable mode without second-stage tables is not used.
    let mut only = caps([true, false, false], 39, true, 4);
    only.scalable_second_stage = false;
    let t = new(&mut mem, &only).unwrap();
    assert_eq!(t.mode(), crate::vtd::table::Mode::Legacy);
}

/// One page for 00:14.0 (A0h) on AMD, and what each table then holds.
#[test]
fn amdvi_hand_worked() {
    let mut mem = Pages::new(100);
    let mut t = amdvi::build::Tables::new(&mut mem, true).unwrap();
    assert_eq!(
        allow!(t, mem, 0xA0, &[rw(0x8A00_0000, 0x8A00_0FFF)]),
        Ok(())
    );
    // The table is at 7_0000_0000h, the pages from 2 MiB after it.
    let base = 0x7_0000_0000;
    assert_eq!(t.base_register(), Some(base | 0x1FF));
    // The first is empty, and where every blocked source leads.
    for blocked in [0, 0x9F, 0xA1, 0xFFFF] {
        assert_eq!(mem.get(base + blocked * 32), 0x7_0020_0803);
        assert_eq!(mem.get(base + blocked * 32 + 8), 0);
    }
    // IR and IW are 6 in the top digit; mode 4 in bits 11:9 is 800h.
    let top = base + 0x20_1000;
    assert_eq!(mem.get(base + 0xA0 * 32), 0x6000_0000_0000_0803 | top);
    assert_eq!(mem.get(base + 0xA0 * 32 + 8), 1);
    // 8A000000h: entry 0 (512 GiB each), 2, 50h, 0. Next levels 3, 2, 1
    // and 0 are 600h, 400h, 200h and 0.
    let next = |n: u64| 0x6000_0000_0000_0001 | (top + n * 0x1000);
    assert_eq!(mem.get(top), next(1) | 0x600);
    assert_eq!(mem.get(top + 0x1000 + 8 * 2), next(2) | 0x400);
    assert_eq!(mem.get(top + 0x2000 + 8 * 0x50), next(3) | 0x200);
    assert_eq!(mem.get(top + 0x3000), 0x6000_0000_8A00_0001);
}

#[test]
fn amdvi_refusals() {
    let mut mem = Pages::new(100);
    let mut t = amdvi::build::Tables::new(&mut mem, true).unwrap();
    assert_eq!(
        allow!(t, mem, 1, &[rw(0x2000, 0x1000)]),
        Err(Refused::Range)
    );
    assert_eq!(
        allow!(t, mem, 1, &[rw(1 << 48, 1 << 48)]),
        Err(Refused::Range)
    );
    assert_eq!(
        allow!(t, mem, 1, &[rw((1 << 48) - 1, (1 << 48) - 1)]),
        Ok(())
    );
    assert!(amdvi::build::Tables::new(&mut Pages::new(1), true).is_none());
    // Out of memory at any point: the source stays blocked.
    for left in 2..9 {
        let mut mem = Pages::new(left);
        let mut t = amdvi::build::Tables::new(&mut mem, true).unwrap();
        let got = allow!(t, mem, 7, &[rw(0x5000, 0x5FFF)]);
        let reach = amd_request(&mem, t.base_register().unwrap(), 7, 0x5000, true);
        assert_eq!(
            got,
            if left < 6 {
                Err(Refused::Memory)
            } else {
                Ok(())
            }
        );
        assert_eq!(reach.is_some(), got.is_ok());
    }
    // 65,535 domains, 1 to FFFFh.
    let mut mem = Pages::new(1 << 17);
    let mut t = amdvi::build::Tables::new(&mut mem, true).unwrap();
    for s in 1..=0xFFFF {
        assert_eq!(allow!(t, mem, s, &[]), Ok(()));
    }
    assert_eq!(allow!(t, mem, 0, &[]), Err(Refused::Domains));
}

/// Running out of memory at any point leaves the source blocked, and
/// those before it as they were.
#[test]
fn out_of_memory_blocks() {
    for scalable in [false, true] {
        let c = caps([false, true, false], 48, scalable, 8);
        for left in 0..20 {
            let mut mem = Pages::new(left);
            let Some(mut t) = new(&mut mem, &c) else {
                assert_eq!(left, 0);
                continue;
            };
            let first = allow!(t, mem, 0x10, &[rw(0x5000, 0x5FFF)]);
            let second = allow!(t, mem, 0x18, &[rw(0x6000, 0x6FFF)]);
            let root = t.root_register().unwrap();
            for (s, a, got) in [(0x10, 0x5000, first), (0x18, 0x6000, second)] {
                let reach = request(&mem, root, s, a, true).is_some();
                assert_eq!(reach, got.is_ok(), "{left} pages");
                assert!(got.is_ok() || got == Err(Refused::Memory));
            }
            assert!(left < 14 || second.is_ok());
        }
    }
}

proptest! {
    #![proptest_config(super::config(500))]

    /// The same on AMD, in one table for all 65,536 sources.
    #[test]
    fn amdvi_devices_reach_their_ranges_only(
        devices in prop::collection::btree_map(any::<u16>(), prop::collection::vec((0u64..40, 0u64..5, any::<bool>()), 0..4), 0..6),
        base in 0u64..1 << 26,
        others in prop::collection::vec(any::<u16>(), 4),
    ) {
        let mut mem = Pages::new(10_000);
        let mut t = amdvi::build::Tables::new(&mut mem, true).unwrap();
        for (&source, ranges) in &devices {
            let r: Vec<Range> = ranges.iter().map(|&(p, n, write)| Range {
                first: (base + p) * 4096 + 7,
                last: (base + p + n) * 4096 + 9,
                write,
            }).collect();
            prop_assert_eq!(allow!(t, mem, source, &r), Ok(()));
        }
        let table = t.base_register().unwrap();
        for source in devices.keys().copied().chain(others) {
            for page in 0..48 {
                let a = (base + page) * 4096 + 0x123;
                for write in [false, true] {
                    let want = devices.get(&source).is_some_and(|r| {
                        r.iter().any(|&(p, n, w)| (p..=p + n).contains(&page) && (w || !write))
                    });
                    let got = amd_request(&mem, table, source, a, write);
                    let domain = devices.keys().position(|k| *k == source);
                    prop_assert_eq!(got, want.then(|| (a, domain.unwrap() as u16 + 1)));
                }
            }
        }
    }

    /// Any devices and ranges, overlapping or not: each device reaches the
    /// pages it was given, at their own addresses, for what it was given
    /// them for, and nothing else; every other source is blocked.
    #[test]
    fn devices_reach_their_ranges_only(
        scalable: bool,
        depth in 0usize..3,
        devices in prop::collection::btree_map(any::<u16>(), prop::collection::vec((0u64..40, 0u64..5, any::<bool>()), 0..4), 0..6),
        base in 0u64..1 << 26,
        others in prop::collection::vec(any::<u16>(), 4),
    ) {
        let mut levels = [false; 3];
        levels[depth] = true;
        let address_bits = [39, 48, 57][depth];
        let mut mem = Pages::new(10_000);
        let mut t = new(&mut mem, &caps(levels, address_bits, scalable, 8)).unwrap();
        for (&source, ranges) in &devices {
            let r: Vec<Range> = ranges.iter().map(|&(p, n, write)| Range {
                first: (base + p) * 4096 + 7,
                last: (base + p + n) * 4096 + 9,
                write,
            }).collect();
            prop_assert_eq!(allow!(t, mem, source, &r), Ok(()));
        }
        let root = t.root_register().unwrap();
        for source in devices.keys().copied().chain(others) {
            for page in 0..48 {
                let a = (base + page) * 4096 + 0x123;
                for write in [false, true] {
                    let want = devices.get(&source).is_some_and(|r| {
                        r.iter().any(|&(p, n, w)| (p..=p + n).contains(&page) && (w || !write))
                    });
                    let got = request(&mem, root, source, a, write);
                    let domain = devices.keys().position(|k| *k == source);
                    prop_assert_eq!(got, want.then(|| (a, domain.unwrap() as u16 + 1)));
                }
            }
        }
    }
}
