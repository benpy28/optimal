use std::sync::atomic::{AtomicU64, Ordering::SeqCst};

use proptest::prelude::*;

use crate::step::*;

/// Two threads that share one count, which is what order there is: each read
/// moves it on. The other one's counter is `ahead` of it.
fn meet(ahead: i64, step: u64) -> (Bounds, u64) {
    let (m, count) = (Meeting::new(), AtomicU64::new(1 << 40));
    let tick = || count.fetch_add(step, SeqCst);
    let mut reads = 0;
    let (a, b) = std::thread::scope(|s| {
        let other = s.spawn(|| {
            m.other(
                || tick().wrapping_add_signed(ahead),
                || {
                    std::thread::yield_now();
                    true
                },
            )
        });
        let a = m.boot(
            || {
                reads += 1;
                tick()
            },
            |n, _| n >= ROUNDS,
            || {
                std::thread::yield_now();
                true
            },
        );
        (a, other.join().unwrap())
    });
    assert_eq!(a, b, "both know the same");
    (a.unwrap(), reads)
}

/// In step, every read is one step after the one handed over: 10 ticks. With
/// the other 1000 ahead, it reads 1010 more than it was handed, and the boot
/// CPU 990 less.
#[test]
fn bounds_by_hand() {
    assert_eq!(
        meet(0, 10),
        (
            Bounds {
                forth: 10,
                back: 10
            },
            2 * ROUNDS
        )
    );
    assert_eq!(
        meet(1000, 10).0,
        Bounds {
            forth: 1010,
            back: -990
        }
    );
    assert_eq!(meet(-7, 10).0, Bounds { forth: 3, back: 17 });
}

#[test]
fn verdicts_by_hand() {
    let b = |forth, back| Bounds { forth, back };
    assert!(b(0, 0).in_step());
    assert!(!b(-1, 5).in_step());
    assert!(!b(5, -1).in_step());
    assert_eq!(b(3, 17).off_by(), 17);
    assert_eq!(b(30, 17).off_by(), 30);
    // -(-990) ..= 1010: 1000 ahead, so 1000 is taken off.
    assert_eq!(b(1010, -990).correction(), -1000);
    assert_eq!(b(-990, 1010).correction(), 1000);
    assert_eq!(b(10, 10).correction(), 0);
    assert_eq!(b(i64::MAX, i64::MIN).correction(), i64::MIN + 1);
}

/// Out of time, the fewest rounds are made and no more.
#[test]
fn a_slow_meeting_stops_early() {
    let m = Meeting::new();
    let count = AtomicU64::new(0);
    let mut reads = 0;
    std::thread::scope(|s| {
        s.spawn(|| m.other(|| count.fetch_add(1, SeqCst), || true));
        m.boot(
            || {
                reads += 1;
                count.fetch_add(1, SeqCst)
            },
            |n, _| n >= ROUNDS_MIN,
            || true,
        )
        .unwrap();
    });
    assert_eq!(reads, 2 * ROUNDS_MIN);
}

#[test]
fn nobody_there() {
    let mut turns = 0;
    let mut wait = || {
        turns += 1;
        turns < 5
    };
    assert_eq!(Meeting::new().boot(|| 0, |_, _| false, &mut wait), None);
    assert_eq!(turns, 5);
    assert_eq!(Meeting::new().other(|| 0, || false), None);
}

/// The other one goes away after three turns, in the middle.
#[test]
fn left_alone_half_way() {
    let m = Meeting::new();
    let count = AtomicU64::new(0);
    let gone = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            let turns = std::cell::Cell::new(0);
            let r = m.other(
                || {
                    turns.set(turns.get() + 1);
                    count.fetch_add(1, SeqCst)
                },
                || turns.get() < 3,
            );
            assert_eq!(r, None);
            gone.store(true, SeqCst);
        });
        // One more look after it has gone: its last turn may just have ended.
        let r = m.boot(
            || count.fetch_add(1, SeqCst),
            |_, _| false,
            || !gone.load(SeqCst),
        );
        assert_eq!(r, None);
    });
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(crate::test_cases(64).min(2000)))]

    /// The true offset is always within the bounds, also when the counter
    /// wraps, and the correction brings the two into step.
    #[test]
    fn the_offset_is_within_the_bounds(ahead in -(1i64 << 41)..1 << 41, step in 1u64..5000) {
        let (b, _) = meet(ahead, step);
        prop_assert!(-b.back <= ahead && ahead <= b.forth, "{b:?}");
        prop_assert_eq!(b.in_step(), ahead.unsigned_abs() <= step);
        let after = ahead + b.correction();
        prop_assert!(meet(after, step).0.in_step(), "{b:?} then {after}");
    }
}

#[test]
fn how_long_a_meeting_goes_on() {
    let tight = LOOSE_NS;
    // Never fewer than the fewest, however long they took.
    assert!(!enough(ROUNDS_MIN - 1, u64::MAX, tight));
    // Quick rounds: all of them, or as many as the time allows.
    assert!(!enough(ROUNDS - 1, BUDGET_NS - 1, tight));
    assert!(enough(ROUNDS, 0, tight));
    assert!(enough(ROUNDS_MIN, BUDGET_NS, tight));
    // Still loose: on, whatever the number, until the longer time is up.
    assert!(!enough(ROUNDS * 9, LOOSE_BUDGET_NS - 1, tight + 1));
    assert!(enough(ROUNDS_MIN, LOOSE_BUDGET_NS, tight + 1));
    assert!(!enough(ROUNDS_MIN - 1, LOOSE_BUDGET_NS, tight + 1));
}
