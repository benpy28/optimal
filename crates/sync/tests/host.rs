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

use optimal_sync::{Interrupts, IrqSpinLock, Once, Seq};

thread_local! {
    static ON: Cell<bool> = const { Cell::new(true) };
}

struct Host;

impl Interrupts for Host {
    fn disable() -> bool {
        ON.replace(false)
    }
    fn enable() {
        assert!(!ON.replace(true), "interrupts were on already");
    }
    fn wait() {
        std::thread::yield_now();
    }
}

const TURNS: u64 = if cfg!(miri) { 50 } else { 20_000 };

#[test]
fn unlocking_puts_interrupts_back() {
    static A: IrqSpinLock<u32, Host> = IrqSpinLock::new(1);
    static B: IrqSpinLock<u32, Host> = IrqSpinLock::new(2);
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
    let n = IrqSpinLock::<(u64, u64), Host>::new((0, 0));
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
    let s = Seq::<3, Host>::new([1, 2, 3]);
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
    let s = Seq::<1, Host>::new([1]);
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
    let s = Seq::<2, Host>::new([0, 0]);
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
