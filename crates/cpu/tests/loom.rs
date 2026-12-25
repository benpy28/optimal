//! CPUs that start, and CPUs that flush their TLBs, in every order.
//! proofs.toml lists the models; scripts/loom-tests.py runs them.
#![cfg(loom)]

use loom::cell::UnsafeCell;
use loom::sync::Arc;
use loom::sync::atomic::{AtomicU64, Ordering};
use optimal_cpu::shootdown::{Answered, Request};
use optimal_cpu::start::{Progress, Stage};
use optimal_sync::model::{explore, reached};

/// Two CPUs and one page. The other CPU has the page's translation in its
/// TLB, or gets it while the page is being unmapped, and uses it until it has
/// flushed it. Once the shootdown is over the memory is somebody else's.
#[test]
fn nobody_uses_a_page_after_its_shootdown() {
    struct Machine {
        entry: AtomicU64,
        request: Request,
        answered: Answered,
        memory: UnsafeCell<u64>,
    }
    explore(&["cached before", "never cached"], || {
        let m = Arc::new(Machine {
            entry: AtomicU64::new(1),
            request: Request::new(),
            answered: Answered::new(),
            memory: UnsafeCell::new(0),
        });
        let other = {
            let m = m.clone();
            loom::thread::spawn(move || {
                // A walk that fills the TLB, and a use through it.
                let walk = || m.entry.load(Ordering::Relaxed) == 1;
                let use_it = || {
                    // SAFETY: loom reports it if the page has a new owner.
                    m.memory.with(|p| unsafe { p.read() })
                };
                let cached = walk();
                let mut flushed = false;
                while !flushed {
                    if cached {
                        use_it();
                    }
                    m.request.answer(&m.answered, |start, pages| {
                        assert_eq!((start, pages), (0x1000, 1));
                        reached(if cached {
                            "cached before"
                        } else {
                            "never cached"
                        });
                        if cached {
                            // It may still be using it up to here.
                            use_it();
                        }
                        flushed = true;
                    });
                    loom::thread::yield_now();
                }
                assert!(!walk(), "the old translation after the flush");
            })
        };
        m.entry.store(0, Ordering::Relaxed);
        let n = m.request.ask(0x1000, 1);
        while !m.request.answered(&m.answered, n) {
            loom::thread::yield_now();
        }
        // SAFETY: as above.
        m.memory.with_mut(|p| unsafe { p.write(7) });
        other.join().unwrap();
    });
}

/// A CPU that comes late and the boot CPU that gives it up: either it is in,
/// and the start-up page is no longer in use, or it stops. Never both, never
/// neither.
#[test]
fn a_late_cpu_is_in_or_out() {
    explore(&["given up", "in"], || {
        let shared = Arc::new((Progress::new(Stage::Called), UnsafeCell::new(0)));
        let late = {
            let shared = shared.clone();
            loom::thread::spawn(move || {
                // SAFETY: loom reports it if the page is reused meanwhile.
                shared.1.with(|p| unsafe { p.read() });
                shared.0.go(Stage::Called, Stage::Entered)
            })
        };
        if shared.0.go(Stage::Called, Stage::GivenUp) {
            // An INIT stops it before the page is reused.
            assert!(!late.join().unwrap(), "in, and given up");
            reached("given up");
        } else {
            assert!(shared.0.running());
            // SAFETY: as above.
            shared.1.with_mut(|p| unsafe { p.write(1) });
            assert!(late.join().unwrap(), "neither in nor given up");
            reached("in");
        }
    });
}
