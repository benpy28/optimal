//! The running clock: worked by hand, with no interrupts to interrupt it.
//! What they do to it is in tests/loom.rs.

use core::cell::Cell;

use optimal_sync::{Interrupts, Level};

use crate::freq::Freq;
use crate::live::{Live, Now};
use crate::timeline::Timeline;

struct NoInterrupts;

impl Interrupts for NoInterrupts {
    fn disable() -> bool {
        false
    }
    fn enable() {}
    fn wait() {
        panic!("nothing to wait for");
    }
}

fn mhz(n: u64) -> Freq {
    Freq::new(n * 1_000_000, 1).unwrap()
}

/// 500 MHz, 2 ns a tick, 0 at the reading 100.
fn live() -> Live<NoInterrupts> {
    Live::new(Level::new(0), Timeline::new(mhz(500), 100), mhz(500))
}

#[test]
fn starts_on_the_first_counter() {
    let l = live();
    assert!(!l.fallback());
    assert_eq!(
        l.now(),
        Now {
            fallback: false,
            timeline: Timeline::new(mhz(500), 100),
            freq: mhz(500),
        }
    );
    assert_eq!(l.ns(|fallback| (!fallback).then_some(110)), Some(20));
    assert_eq!(l.ns(|_| None), None);
}

#[test]
fn a_rebase_goes_on_from_the_same_time() {
    let l = live();
    // 300 ticks at 2 ns, then 4 ns a tick.
    assert!(l.rebase(mhz(250), || 400));
    assert!(!l.fallback());
    assert_eq!(l.now().freq, mhz(250));
    assert_eq!(l.ns(|_| Some(400)), Some(600));
    assert_eq!(l.ns(|_| Some(410)), Some(640));
}

#[test]
fn the_fallback_is_for_good() {
    let l = live();
    // No reading: nothing changes, and it can be tried again.
    assert_eq!(l.switch(|_| None), None);
    assert!(!l.fallback());
    assert_eq!(l.ns(|_| Some(110)), Some(20));

    let start = |old: Timeline| {
        let timeline = Timeline {
            base_ticks: 7,
            base_ns: old.ns(150),
            scale: mhz(10).scale(),
        };
        Some((timeline, mhz(10)))
    };
    assert_eq!(l.switch(start), Some(100));
    assert!(l.fallback() && l.now().fallback);
    assert_eq!(l.now().freq, mhz(10));
    // 100 ns a tick.
    assert_eq!(l.ns(|fallback| fallback.then_some(9)), Some(300));

    let asked = Cell::new(false);
    assert_eq!(
        l.switch(|_| {
            asked.set(true);
            None
        }),
        None
    );
    assert!(!l.rebase(mhz(500), || {
        asked.set(true);
        0
    }));
    assert!(!asked.get());
    assert_eq!(l.ns(|_| Some(9)), Some(300));
}
