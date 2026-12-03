use crate::adjust::*;

#[test]
fn supported_is_leaf7_ebx_bit1_only() {
    assert!(supported(1 << 1));
    assert!(supported(u32::MAX));
    assert!(!supported(0));
    assert!(!supported(!(1 << 1)));
    assert!(!supported(1));
}

#[test]
fn boot_cpu_hand_worked() {
    assert_eq!(MSR, 0x3B);
    assert_eq!(KEEP_MAX, 0x7FFF_FFFF);
    assert_eq!(boot_cpu(0), BootAdjust::Zero);
    // Kept: 1 up to 2^31 - 1.
    assert_eq!(boot_cpu(1), BootAdjust::Kept(1));
    assert_eq!(boot_cpu(123_456_789), BootAdjust::Kept(123_456_789));
    assert_eq!(boot_cpu(0x7FFF_FFFF), BootAdjust::Kept(0x7FFF_FFFF));
    // Reset: 2^31 and up, and every negative value (two's complement).
    assert_eq!(boot_cpu(0x8000_0000), BootAdjust::Reset(0x8000_0000));
    assert_eq!(boot_cpu(u64::MAX), BootAdjust::Reset(-1));
    assert_eq!(
        boot_cpu(0xFFFF_FFFF_8000_0000),
        BootAdjust::Reset(-0x8000_0000)
    );
    assert_eq!(boot_cpu(1 << 63), BootAdjust::Reset(i64::MIN));
    assert_eq!(boot_cpu(i64::MAX as u64), BootAdjust::Reset(i64::MAX));
}

proptest::proptest! {
    #![proptest_config(super::config(10_000))]

    /// Kept exactly on 1..=2^31-1, zero only at 0, reset elsewhere, and
    /// the value carried is the raw one read as signed.
    #[test]
    fn boot_cpu_partitions_every_value(raw: u64) {
        let v = raw as i64;
        let want = if v == 0 {
            BootAdjust::Zero
        } else if (1..=0x7FFF_FFFF).contains(&v) {
            BootAdjust::Kept(v)
        } else {
            BootAdjust::Reset(v)
        };
        proptest::prop_assert_eq!(boot_cpu(raw), want);
    }
}
