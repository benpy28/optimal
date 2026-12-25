//! The locks as the kernel builds them, on this host's threads, each with
//! interrupts of its own.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "tests and models fail by panicking"
)]
#![cfg(not(loom))]

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use optimal_sync::order::{Held, OutOfOrder};
use optimal_sync::{Interrupts, IrqSpinLock, Level, Once, Seq};

thread_local! {
    static ON: Cell<bool> = const { Cell::new(true) };
    static HELD: Held = const { Held::new() };
}

const FIRST: Level = Level::new(0);
const SECOND: Level = Level::new(1);
const LAST: Level = Level::new(63);

struct Host;

impl Interrupts for Host {
    fn disable() -> bool {
        ON.replace(false)
    }
    fn enable() {
        // (A second panic, while the guards unwind, would abort.)
        if !std::thread::panicking() {
            assert!(HELD.with(Held::none), "interrupts on with a lock held");
        }
        assert!(!ON.replace(true), "interrupts were on already");
    }
    fn wait() {
        std::thread::yield_now();
    }
    fn taking(level: Level) {
        assert!(!ON.get());
        HELD.with(|h| h.taking(level)).unwrap();
    }
    fn released(level: Level) {
        assert!(!ON.get());
        HELD.with(|h| h.released(level));
    }
}

const TURNS: u64 = if cfg!(miri) { 50 } else { 20_000 };

#[test]
fn unlocking_puts_interrupts_back() {
    static A: IrqSpinLock<u32, Host> = IrqSpinLock::new(FIRST, 1);
    static B: IrqSpinLock<u32, Host> = IrqSpinLock::new(SECOND, 2);
    let mut a = A.lock();
    assert!(!ON.get());
    {
        let b = B.lock();
        *a += *b;
        assert!(!ON.get());
    }
    // Still off, for the lock outside.
    assert!(!ON.get());
    drop(a);
    assert!(ON.get());
    assert_eq!(*A.lock(), 3);
}

#[test]
fn one_thread_at_a_time() {
    let n = IrqSpinLock::<(u64, u64), Host>::new(FIRST, (0, 0));
    std::thread::scope(|s| {
        for _ in 0..3 {
            s.spawn(|| {
                for _ in 0..TURNS {
                    let mut g = n.lock();
                    g.0 += 1;
                    g.1 += 1;
                    assert_eq!(g.0, g.1);
                }
            });
        }
    });
    assert_eq!(*n.lock(), (3 * TURNS, 3 * TURNS));
}

#[test]
fn once_gives_what_was_set() {
    // It never drops its value, so a static.
    static O: Once<String> = Once::new();
    let o = &O;
    assert!(o.get().is_none());
    assert_eq!(o.set(String::from("x")), "x");
    assert_eq!(o.get().unwrap(), "x");
}

#[test]
#[should_panic(expected = "Once::set called twice")]
fn once_is_set_once() {
    let o = Once::new();
    o.set(1);
    o.set(2);
}

#[test]
fn a_change_is_whole_or_none() {
    let s = Seq::<3, Host>::new(FIRST, [1, 2, 3]);
    let words = || s.read(|w| [w.get(0), w.get(1), w.get(2)]);
    assert_eq!(words(), [1, 2, 3]);
    let mut w = s.writer();
    assert!(!ON.get());
    assert!(!w.change(|| None));
    assert_eq!(words(), [1, 2, 3]);
    let first = w.words().get(0);
    assert!(w.change(|| Some([first + 3, 5, 6])));
    drop(w);
    assert!(ON.get());
    assert_eq!(words(), [4, 5, 6]);
}

/// A run of the closure that a change overlaps is thrown away.
#[test]
fn read_again_after_a_change() {
    let s = Seq::<1, Host>::new(FIRST, [1]);
    let runs = Rc::new(Cell::new(0));
    let got = s.read(|w| {
        let v = w.get(0);
        runs.set(runs.get() + 1);
        if runs.get() == 1 {
            s.writer().change(|| Some([2]));
        }
        v
    });
    assert_eq!((got, runs.get()), (2, 2));
}

#[test]
fn readers_beside_a_writer() {
    let s = Seq::<2, Host>::new(FIRST, [0, 0]);
    let last = AtomicU64::new(0);
    std::thread::scope(|t| {
        for _ in 0..2 {
            t.spawn(|| {
                while last.load(Ordering::Acquire) == 0 {
                    let (a, b) = s.read(|w| (w.get(0), w.get(1)));
                    assert_eq!(b, a * 7);
                }
            });
        }
        for i in 1..=TURNS {
            s.writer().change(|| Some([i, i * 7]));
        }
        last.store(1, Ordering::Release);
    });
    assert_eq!(s.read(|w| w.get(0)), TURNS);
}

#[test]
fn locks_go_up_the_levels() {
    let a = IrqSpinLock::<u8, Host>::new(FIRST, 0);
    let b = IrqSpinLock::<u8, Host>::new(SECOND, 0);
    let c = IrqSpinLock::<u8, Host>::new(LAST, 0);
    let (first, second, last) = (a.lock(), b.lock(), c.lock());
    // Opened in any order, but for the first, which turns interrupts on.
    drop(second);
    drop(last);
    drop(b.lock());
    drop(first);
    assert!(HELD.with(Held::none));
    drop(b.lock());
    drop(a.lock());
}

#[test]
#[should_panic(expected = "interrupts on with a lock held")]
fn the_first_lock_is_opened_last() {
    let a = IrqSpinLock::<u8, Host>::new(FIRST, 0);
    let b = IrqSpinLock::<u8, Host>::new(SECOND, 0);
    let first = a.lock();
    let _held = b.lock();
    drop(first);
}

/// It fails before it waits, also when nobody else has the lock.
#[test]
#[should_panic(expected = "OutOfOrder { wanted: Level(0), held: Level(1) }")]
fn a_lock_below_one_that_is_held() {
    let a = IrqSpinLock::<u8, Host>::new(FIRST, 0);
    let b = IrqSpinLock::<u8, Host>::new(SECOND, 0);
    let _held = b.lock();
    let _ = a.lock();
}

#[test]
#[should_panic(expected = "OutOfOrder { wanted: Level(1), held: Level(1) }")]
fn two_locks_of_one_level() {
    let a = IrqSpinLock::<u8, Host>::new(SECOND, 0);
    let b = IrqSpinLock::<u8, Host>::new(SECOND, 0);
    let _held = a.lock();
    let _ = b.lock();
}

#[test]
fn the_highest_lock_held_counts() {
    let held = Held::new();
    let level = |n| Level::new(n);
    for n in [3, 7, 40] {
        assert_eq!(held.taking(level(n)), Ok(()));
    }
    let refused = |wanted, held| {
        Err(OutOfOrder {
            wanted: level(wanted),
            held: level(held),
        })
    };
    assert_eq!(held.taking(level(39)), refused(39, 40));
    assert_eq!(held.taking(level(40)), refused(40, 40));
    // Being refused changes nothing.
    held.released(level(40));
    assert_eq!(held.taking(level(5)), refused(5, 7));
    held.released(level(3));
    assert_eq!(held.taking(level(6)), refused(6, 7));
    held.released(level(7));
    assert!(held.none());
    assert_eq!(held.taking(level(0)), Ok(()));
}

#[test]
#[should_panic(expected = "level < 64")]
fn there_are_64_levels() {
    assert_eq!(LAST.number(), 63);
    let _ = Level::new(64);
}
