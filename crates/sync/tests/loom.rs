//! What an interrupt handler and the code it interrupts can do to each
//! other through these locks. proofs.toml lists the models;
//! scripts/loom-tests.py runs them.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "tests and models fail by panicking"
)]
#![cfg(loom)]

use loom::sync::Arc;
use optimal_sync::model::{OneCpu, explore, interrupt, reached};
use optimal_sync::{IrqSpinLock, Level, Once, Seq};

const FIRST: Level = Level::new(0);
const SECOND: Level = Level::new(1);

type Lock<T> = IrqSpinLock<T, OneCpu>;

/// Both add to a number under the lock, and the handler never finds the
/// lock taken (OneCpu::wait fails then).
#[test]
fn a_lock_keeps_the_handler_out() {
    explore(
        &["handler first", "handler between", "handler last"],
        || {
            let n = Arc::new(Lock::new(FIRST, Vec::new()));
            let h = {
                let n = n.clone();
                interrupt(move || n.lock().push('h'))
            };
            n.lock().push('a');
            n.lock().push('b');
            h.join().unwrap();
            let order: String = n.lock().iter().collect();
            reached(match order.as_str() {
                "hab" => "handler first",
                "ahb" => "handler between",
                "abh" => "handler last",
                other => panic!("{other}"),
            });
        },
    );
}

/// Unlocking the inner of two locks leaves interrupts off for the outer.
#[test]
fn nested_locks_keep_interrupts_off() {
    explore(&["handler first", "handler last"], || {
        let locks = Arc::new((Lock::new(FIRST, 0), Lock::new(SECOND, 0)));
        let h = {
            let locks = locks.clone();
            interrupt(move || {
                let outer = locks.0.lock();
                assert_eq!(*outer, *locks.1.lock(), "half done");
                reached(if *outer == 0 {
                    "handler first"
                } else {
                    "handler last"
                });
            })
        };
        {
            let mut outer = locks.0.lock();
            *locks.1.lock() += 1;
            *outer += 1;
        }
        h.join().unwrap();
    });
}

/// A handler sees nothing, or the whole value.
#[test]
fn once_is_whole_or_absent() {
    explore(&["not set yet", "set"], || {
        let once = Arc::new(Once::new());
        let h = {
            let once = once.clone();
            interrupt(move || match once.get() {
                None => reached("not set yet"),
                Some(pair) => {
                    assert_eq!(*pair, (1u64, 2u64));
                    reached("set");
                }
            })
        };
        assert_eq!(*once.set((1, 2)), (1, 2));
        h.join().unwrap();
    });
}

/// The handler changes the words while they are being read.
#[test]
fn a_reader_never_sees_half_a_change() {
    explore(&["old", "new", "read again"], || {
        let seq = Arc::new(Seq::<2, OneCpu>::new(FIRST, [1, 10]));
        let h = {
            let seq = seq.clone();
            interrupt(move || assert!(seq.writer().change(|| Some([2, 20]))))
        };
        let tries = core::cell::Cell::new(0);
        let (a, b) = seq.read(|w| {
            tries.set(tries.get() + 1);
            (w.get(0), w.get(1))
        });
        assert_eq!(b, 10 * a, "half a change");
        reached(if a == 1 { "old" } else { "new" });
        if tries.get() > 1 {
            reached("read again");
        }
        h.join().unwrap();
    });
}

/// The handler reads while the words are being changed: never in the middle,
/// where it would wait for good.
#[test]
fn a_handler_never_waits_for_a_change() {
    explore(&["old", "new"], || {
        let seq = Arc::new(Seq::<2, OneCpu>::new(FIRST, [1, 10]));
        let h = {
            let seq = seq.clone();
            interrupt(move || {
                let (a, b) = seq.read(|w| (w.get(0), w.get(1)));
                assert_eq!(b, 10 * a, "half a change");
                reached(if a == 1 { "old" } else { "new" });
            })
        };
        assert!(seq.writer().change(|| Some([2, 20])));
        h.join().unwrap();
    });
}
