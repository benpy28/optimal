//! The clock read in ordinary code while the timer's interrupt handler
//! refines its frequency or drops its counter (optimal_time::live).
//! proofs.toml lists the models; scripts/loom-tests.py runs them.
#![cfg(loom)]

use core::cell::Cell;

use loom::sync::Arc;
use loom::sync::atomic::{AtomicU64, Ordering};
use optimal_sync::Level;
use optimal_sync::model::{OneCpu, explore, interrupt, reached};
use optimal_time::freq::Freq;
use optimal_time::live::Live;
use optimal_time::timeline::Timeline;

/// The TSC, 1000 ticks further at each read, and never the same twice. All
/// reads are in one order, as on one CPU.
struct Tsc(AtomicU64);

impl Tsc {
    fn read(&self) -> u64 {
        self.0.fetch_add(1000, Ordering::SeqCst)
    }
}

struct Machine {
    tsc: Tsc,
    live: Live<OneCpu>,
}

/// A 1 GHz TSC: a tick is a nanosecond.
fn machine() -> Arc<Machine> {
    let ghz = Freq::new(1_000_000_000, 1).unwrap();
    Arc::new(Machine {
        tsc: Tsc(AtomicU64::new(5000)),
        live: Live::new(Level::new(0), Timeline::new(ghz, 5000), ghz),
    })
}

/// The time never goes back when the TSC turns out to run at four times the
/// frequency, and so gives a quarter of the time for the same ticks.
#[test]
fn time_never_goes_back_over_a_rebase() {
    explore(
        &["both before", "between", "both after", "read again"],
        || {
            let m = machine();
            let h = {
                let m = m.clone();
                interrupt(move || {
                    let f = Freq::new(4_000_000_000, 1).unwrap();
                    assert!(m.live.rebase(f, || m.tsc.read()));
                })
            };
            let read = || {
                let (tries, raw) = (Cell::new(0), Cell::new(0));
                let ns = m.live.ns(|fallback| {
                    assert!(!fallback);
                    tries.set(tries.get() + 1);
                    raw.set(m.tsc.read());
                    Some(raw.get())
                });
                if tries.get() > 1 {
                    reached("read again");
                }
                // At 1 GHz from the start, or less since the rebase.
                let ns = ns.unwrap();
                (ns, ns < raw.get() - 5000)
            };
            let (first, first_after) = read();
            let (second, second_after) = read();
            assert!(second >= first, "from {first} back to {second}");
            reached(match (first_after, second_after) {
                (false, false) => "both before",
                (false, true) => "between",
                (true, true) => "both after",
                (true, false) => panic!("the old Timeline came back"),
            });
            h.join().unwrap();
        },
    );
}

/// The fallback counts from another number at another rate. No reading of one
/// counter is converted with the other's Timeline, and time does not go back.
#[test]
fn a_reading_belongs_to_its_counter() {
    explore(&["tsc", "fallback", "moved between"], || {
        let m = machine();
        let h = {
            let m = m.clone();
            interrupt(move || {
                let khz = Freq::new(1_000_000, 1).unwrap();
                let base = m.live.switch(|old| {
                    let base_ns = old.ns(m.tsc.read());
                    let timeline = Timeline {
                        base_ticks: 70,
                        base_ns,
                        scale: khz.scale(),
                    };
                    Some((timeline, khz))
                });
                assert!(base.is_some_and(|b| b < 10_000));
                // For good.
                assert!(!m.live.rebase(khz, || unreachable!()));
                assert!(m.live.switch(|_| unreachable!()).is_none());
            })
        };
        let from = Cell::new(false);
        let read = || {
            let ns = m.live.ns(|fallback| {
                from.set(fallback);
                // The fallback stands still at 71: 1 us after the switch.
                Some(if fallback { 71 } else { m.tsc.read() })
            });
            let ns = ns.unwrap();
            assert!(ns < 11_000, "converted with the other's: {ns}");
            (ns, from.get())
        };
        let (first, first_from) = read();
        let (second, second_from) = read();
        assert!(second >= first, "from {first} back to {second}");
        reached(match (first_from, second_from) {
            (false, false) => "tsc",
            (true, true) => "fallback",
            (false, true) => "moved between",
            (true, false) => panic!("moved back"),
        });
        h.join().unwrap();
    });
}

/// One read gives a counter with its own frequency and Timeline.
#[test]
fn a_frequency_belongs_to_its_counter() {
    explore(&["tsc", "fallback"], || {
        let m = machine();
        let h = {
            let m = m.clone();
            interrupt(move || {
                let khz = Freq::new(1_000_000, 1).unwrap();
                let timeline = Timeline::new(khz, 70);
                assert_eq!(m.live.switch(|_| Some((timeline, khz))), Some(0));
            })
        };
        let now = m.live.now();
        let (hz, base) = if now.fallback {
            reached("fallback");
            (1_000_000, 70)
        } else {
            reached("tsc");
            (1_000_000_000, 5000)
        };
        assert_eq!((now.freq.num(), now.timeline.base_ticks), (hz, base));
        h.join().unwrap();
    });
}
