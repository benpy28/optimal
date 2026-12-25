//! Runs the seed's real input path on this machine, for
//! scripts/entropy-test.py, which judges what comes out.
//!
//!     host raw <n>      n jitter samples one after another, a byte each
//!     host slots <n>    n places for the kernel, each from a pool of its own
//!                       filled with jitter alone: a u32 each, little endian

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a test program"
)]

use std::io::Write;

use optimal_random::{Pool, jitter, slot};

/// 2 MiB pieces the kernel's image touches; the same in the script.
const STEPS: u64 = 2;

fn now() -> u64 {
    // SAFETY: every x86-64 CPU has a timestamp counter, and Linux lets
    // programs read it.
    unsafe { core::arch::x86_64::_rdtsc() }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let n: usize = args[2].parse().expect("a number");
    let out: Vec<u8> = match args[1].as_str() {
        "raw" => {
            let mut work = jitter::Work::new(now());
            (0..n).map(|_| jitter::raw(work.sample(now))).collect()
        }
        "slots" => {
            let threads = std::thread::available_parallelism().unwrap().get();
            let one = |count: usize| {
                let mut out = Vec::new();
                for _ in 0..count {
                    let mut pool = Pool::new();
                    let mut work = jitter::Work::new(now());
                    while pool.add_sample(work.sample(now)) {}
                    let (mut random, credit) = pool.finish();
                    assert!(credit.enough(), "{credit:?}");
                    let place = slot::pick(&mut random, STEPS).unwrap();
                    let index = place.offset() >> 21;
                    out.extend(u32::try_from(index).unwrap().to_le_bytes());
                }
                out
            };
            std::thread::scope(|s| {
                let parts: Vec<_> = (0..threads)
                    .map(|t| s.spawn(move || one(n / threads + usize::from(t < n % threads))))
                    .collect();
                parts.into_iter().flat_map(|p| p.join().unwrap()).collect()
            })
        }
        other => panic!("{other}?"),
    };
    std::io::stdout().write_all(&out).unwrap();
}
