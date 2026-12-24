//! Pages in use, against a model with one flag for each page.

use proptest::prelude::*;

use crate::space::Space;

const ANY: u64 = u64::MAX;

#[test]
fn hand_worked() {
    // 1800h to 9FFFh has the whole pages 2 to 9.
    let mut s = Space::new(0x1800, 0xA000);
    s.reserve(0x4FFF, 0x5000);
    // 2 and 3 are free before 4 and 5; 3 pages fit only after them.
    assert_eq!(s.take(3, ANY), Some(0x6000));
    assert_eq!(s.take(2, ANY), Some(0x2000));
    assert_eq!(s.take(2, ANY), None);
    // Page 9 ends at A000h.
    assert_eq!(s.take(1, 0x9FFF), None);
    assert_eq!(s.take(1, 0xA000), Some(0x9000));
    assert_eq!(s.take(1, ANY), None);
    assert_eq!(s.take(0, ANY), None);
    assert_eq!(s.take(u64::MAX, ANY), None);
    // Given back once, whole, by its first page only.
    assert_eq!(s.give_back(0x7000), None);
    assert_eq!(s.give_back(0x6008), None);
    assert_eq!(s.give_back(0x6000), Some(3));
    assert_eq!(s.give_back(0x6000), None);
    assert_eq!(s.take(1, ANY), Some(0x6000));
}

#[test]
fn reserved_ranges_join() {
    let mut s = Space::new(0, 0x10_0000);
    s.reserve(0x3000, 0x3FFF);
    s.reserve(0x8000, 0x8FFF);
    // Backwards: nothing.
    s.reserve(0x5000, 0x4FFF);
    // Over both, and one inside.
    s.reserve(0x2000, 0x9FFF);
    s.reserve(0x4000, 0x4FFF);
    assert_eq!(s.take(3, ANY), Some(0xA000));
    assert_eq!(s.take(2, ANY), Some(0));
}

#[test]
fn one_byte_reserves_its_page_and_backwards_none() {
    let mut s = Space::new(0, 0x10_0000);
    s.reserve(0x5000, 0x5000);
    assert_eq!(s.take(6, ANY), Some(0x6000));
    let mut s = Space::new(0x1000, 0x10_0000);
    s.reserve(0x8000, 0x1000);
    assert_eq!(s.take(10, ANY), Some(0x1000));
}

proptest! {
    #![proptest_config(super::config(500))]

    #[test]
    fn like_a_flag_for_each_page(
        reserved in prop::collection::vec((0u64..32 * 4096, 0u64..20_000), 0..4),
        steps in prop::collection::vec((any::<bool>(), 1u64..6, 0u64..40), 1..60),
    ) {
        const PAGES: usize = 32;
        let mut s = Space::new(0, PAGES as u64 * 4096);
        let mut used = [false; PAGES + 8];
        for (first, bytes) in reserved {
            s.reserve(first, first + bytes);
            for page in first / 4096..=(first + bytes) / 4096 {
                used[page as usize] = true;
            }
        }
        let mut held: Vec<(u64, u64)> = vec![];
        for (take, pages, n) in steps {
            if take {
                let end = PAGES.min(n as usize);
                let free = |at: &usize| (*at..at + pages as usize).all(|p| p < end && !used[p]);
                let want = (0..PAGES).find(free).map(|at| at as u64 * 4096);
                let got = s.take(pages, n * 4096);
                prop_assert_eq!(got, want);
                if let Some(at) = got {
                    let first = at as usize / 4096;
                    used[first..first + pages as usize].fill(true);
                    held.push((at, pages));
                }
            } else if !held.is_empty() {
                let (at, pages) = held.swap_remove(n as usize % held.len());
                prop_assert_eq!(s.give_back(at), Some(pages));
                let first = at as usize / 4096;
                used[first..first + pages as usize].fill(false);
            }
        }
    }
}
