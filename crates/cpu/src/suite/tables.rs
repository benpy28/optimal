use proptest::prelude::*;

use crate::tables::*;

/// Worked by hand from SDM Figures 3-8 and 5-1: present (47), type system 0
/// is code or data (44), writable or readable (41), accessed (40); code adds
/// executable (43) and 64-bit (53); DPL in 46:45.
#[test]
fn segments_by_hand() {
    assert_eq!(segment(true, 0), 0x0020_9B00_0000_0000);
    assert_eq!(segment(false, 0), 0x0000_9300_0000_0000);
    assert_eq!(segment(false, 3), 0x0000_F300_0000_0000);
    assert_eq!(segment(true, 3), 0x0020_FB00_0000_0000);
}

/// Base 0, limit 4 GiB, 32-bit: the well-known 0xCF9A and 0xCF92 descriptors,
/// with the accessed bit set.
#[test]
fn start_up_segments_by_hand() {
    assert_eq!(
        start_up_gdt(),
        [
            0,
            0x0020_9B00_0000_0000,
            0x00CF_9300_0000_FFFF,
            0x00CF_9B00_0000_FFFF
        ]
    );
    assert_eq!(START_DATA32, 2 * 8);
    assert_eq!(START_CODE32, 3 * 8);
}

/// SDM Figure 8-4: limit 103 (0x67), base 0xFFFF_FFFF_8123_4560 split over
/// 39:16, 63:56 and the second half, type 9.
#[test]
fn tss_descriptor_by_hand() {
    assert_eq!(
        tss_descriptor(0xFFFF_FFFF_8123_4560),
        [0x8100_8923_4560_0067, 0xFFFF_FFFF]
    );
}

#[test]
fn selectors_name_the_right_entries() {
    let g = gdt(0x1000);
    let at = |s: u16| g[usize::from(s >> 3)];
    assert_eq!(g[0], 0);
    assert_eq!(at(KERNEL_CODE), segment(true, 0));
    assert_eq!(at(KERNEL_DATA), segment(false, 0));
    assert_eq!(at(USER_CODE), segment(true, 3));
    assert_eq!(at(USER_DATA), segment(false, 3));
    assert_eq!(
        [at(TSS), g[usize::from(TSS >> 3) + 1]],
        tss_descriptor(0x1000)
    );
    // SYSRET: SS from STAR + 8, CS from STAR + 16.
    assert_eq!(USER_CODE - USER_DATA, 8);
}

/// Offsets from SDM Figure 8-11: IST1 at 36, the I/O map base at 102.
#[test]
fn task_state_layout() {
    let t = TaskState::new([0x1111, 0x2222, 0x3333]);
    // The fields are packed and private; Debug shows them.
    let s = format!("{t:?}");
    assert!(s.contains("ist: [4369, 8738, 13107, 0, 0, 0, 0]"), "{s}");
    assert!(s.contains("iomap_base: 104"), "{s}");
    assert_eq!(size_of::<TaskState>(), 104);
    assert_eq!(size_of::<Pointer>(), 10);
}

#[test]
fn pointer_limit_is_the_last_byte() {
    let s = format!("{:?}", Pointer::new(0x1234, 56));
    assert!(s.contains("limit: 55") && s.contains("base: 4660"), "{s}");
}

/// SDM Figure 6-8, by hand: offset 0xFFFF_8000_1234_5678, selector 8, IST 2,
/// present, type 0xE.
#[test]
fn gate_by_hand() {
    assert_eq!(
        Gate::interrupt(0xFFFF_8000_1234_5678, 2),
        Gate([0x1234_8E02_0008_5678, 0xFFFF_8000])
    );
    assert_eq!(size_of::<Gate>(), 16);
}

#[test]
fn only_the_faults_of_a_broken_stack_have_their_own() {
    let own: Vec<_> = (0..=255).filter(|&v| ist_of(v) != 0).collect();
    assert_eq!(own, [2, 8, 18]);
    let mut slots: Vec<_> = own.iter().map(|&v| ist_of(v)).collect();
    slots.sort_unstable();
    assert_eq!(slots, [1, 2, 3]);
    assert_eq!(ist_of(8), IST_DOUBLE_FAULT);
    assert_eq!(ist_of(2), IST_NMI);
    assert_eq!(slots.len(), IST_STACKS);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(crate::test_cases(256)))]

    /// Putting the pieces back together, as the CPU does.
    #[test]
    fn addresses_survive(base: u64, ist in 0u8..8) {
        let [lo, hi] = tss_descriptor(base);
        prop_assert_eq!((lo >> 16) & 0xFF_FFFF | (lo >> 56) << 24 | hi << 32, base);
        prop_assert_eq!((lo & 0xFFFF) | (lo >> 48 & 0xF) << 16, 103);
        let Gate([lo, hi]) = Gate::interrupt(base, ist);
        prop_assert_eq!((lo & 0xFFFF) | (lo >> 48) << 16 | hi << 32, base);
        prop_assert_eq!(lo >> 32 & 0xFF, u64::from(ist));
        prop_assert_eq!(lo >> 16 & 0xFFFF, u64::from(KERNEL_CODE));
    }
}
