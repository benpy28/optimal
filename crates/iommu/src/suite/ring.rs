use std::collections::VecDeque;

use proptest::prelude::*;

use crate::ring::{BadOffset, Commands, Log};

/// Four 16-byte slots: three commands fit, at 0, 10h and 20h; the unit
/// reading one makes room for the fourth, at 30h, and the tail wraps to 0.
#[test]
fn commands_hand_worked() {
    let mut c = Commands::new(64, 16).unwrap();
    assert_eq!(c.tail(), 0);
    assert_eq!(c.push(0), Ok(Some(0)));
    assert_eq!(c.push(0), Ok(Some(0x10)));
    assert_eq!(c.push(0), Ok(Some(0x20)));
    assert_eq!((c.push(0), c.tail()), (Ok(None), 0x30));
    assert_eq!((c.push(0x10), c.tail()), (Ok(Some(0x30)), 0));
    assert_eq!((c.push(0x10), c.tail()), (Ok(None), 0));
}

#[test]
fn log_hand_worked() {
    let mut l = Log::new(64, 16).unwrap();
    assert_eq!(l.unread(0), Ok(None));
    assert_eq!(l.unread(0x20), Ok(Some(0)));
    assert_eq!(l.release(), 0x10);
    assert_eq!(l.unread(0x20), Ok(Some(0x10)));
    assert_eq!(l.release(), 0x20);
    assert_eq!(l.unread(0x20), Ok(None));
    // The unit wrapped: 20h and 30h are unread, then 0.
    assert_eq!(l.unread(0x10), Ok(Some(0x20)));
    assert_eq!((l.release(), l.release()), (0x30, 0));
    assert_eq!(l.unread(0x10), Ok(Some(0)));
}

#[test]
fn refusals() {
    for (bytes, entry) in [(0, 16), (16, 16), (48, 16), (64, 24), (64, 0)] {
        assert_eq!(Commands::new(bytes, entry), None);
        assert_eq!(Log::new(bytes, entry), None);
    }
    assert!(Commands::new(32, 16).is_some());
    // Past the end, between slots, and all ones (the unit is gone).
    for bad in [64, 8, 0x11, u64::MAX] {
        let mut c = Commands::new(64, 16).unwrap();
        assert_eq!(c.push(bad), Err(BadOffset(bad)));
        assert_eq!(c.tail(), 0);
        assert_eq!(Log::new(64, 16).unwrap().unread(bad), Err(BadOffset(bad)));
    }
}

proptest! {
    #![proptest_config(super::config(1000))]

    /// Both ends against a queue: what one side writes into memory at the
    /// offsets it is given, the other reads back, in order, none lost or
    /// overwritten, and the ring is full with exactly one slot unused.
    #[test]
    fn rings_against_a_queue(
        order in 1u32..5,
        wide: bool,
        steps in prop::collection::vec(any::<bool>(), 0..200),
    ) {
        let entry = if wide { 32 } else { 16 };
        let slots = 1usize << order;
        let bytes = entry * slots as u64;
        let mut memory = vec![0; slots];
        let mut model = VecDeque::new();
        // The two ends face each other: one's own register is what the
        // other is given.
        let mut write = Commands::new(bytes, entry).unwrap();
        let mut read = Log::new(bytes, entry).unwrap();
        let mut head = 0;
        for (n, push) in steps.into_iter().enumerate() {
            if push {
                let at = write.push(head).unwrap();
                prop_assert_eq!(at.is_none(), model.len() == slots - 1);
                if let Some(at) = at {
                    memory[(at / entry) as usize] = n;
                    model.push_back(n);
                }
            } else {
                let at = read.unread(write.tail()).unwrap();
                let got = at.map(|at| memory[(at / entry) as usize]);
                prop_assert_eq!(got, model.pop_front());
                if at.is_some() {
                    head = read.release();
                }
            }
        }
    }
}
