//! The random numbers early boot needs: where the kernel, its stacks and its
//! map of memory go, and the heap's check values (optimal-random). Seeded once
//! before anything else, from timing jitter and, uncredited, RDRAND.

use optimal_random::{Credit, Generator, Pool, jitter};

use crate::arch::cpu;
use crate::sync::{IrqSpinLock, Once, order};

static GENERATOR: IrqSpinLock<Generator> =
    IrqSpinLock::new(order::RANDOM, Generator::fixed([0; 32]));
static CREDIT: Once<Credit> = Once::new();

/// Gathers the seed. Once, before the first number is drawn.
pub fn init() {
    let mut pool = Pool::new();
    for _ in 0..4 {
        pool.add_uncredited(cpu::rdrand().unwrap_or(0));
    }
    let mut work = jitter::Work::new(cpu::rdtsc());
    while pool.add_sample(work.sample(cpu::rdtsc)) {}
    let (generator, credit) = pool.finish();
    *GENERATOR.lock() = generator;
    CREDIT.set(credit);
}

/// A number in 0..n, each equally likely.
pub fn below(n: u64) -> u64 {
    GENERATOR.lock().below(n)
}

/// Any number.
pub fn number() -> u64 {
    GENERATOR.lock().next_u64()
}

/// A place for a kernel image that touches `steps` pieces of 2 MiB.
pub fn place(steps: u64) -> Option<optimal_random::slot::Place> {
    optimal_random::slot::pick(&mut GENERATOR.lock(), steps)
}

pub fn report() {
    let Some(c) = CREDIT.get() else {
        return;
    };
    let rdrand = if cpu::features().rdrand {
        ", RDRAND mixed in"
    } else {
        ""
    };
    if c.enough() {
        crate::println!(
            "kaslr: on; {} bits credited from {} timing samples{rdrand}",
            c.bits,
            c.samples
        );
    } else {
        crate::println!(
            "kaslr: on, WEAK: the timestamp counter failed its health tests {} times in {} samples{rdrand}",
            c.failures,
            c.samples
        );
    }
}

/// `jitter=<n>`: writes n raw samples to the serial port, 64 to a line, for
/// scripts/entropy-test.py.
#[cfg(feature = "ktest")]
pub fn dump(count: &str) {
    let count: usize = count.parse().expect("jitter=<number>");
    let mut work = jitter::Work::new(cpu::rdtsc());
    for _ in 0..count.div_ceil(64) {
        // All 64 first, so that the port's timing isn't what is measured.
        let line: [u8; 64] = core::array::from_fn(|_| jitter::raw(work.sample(cpu::rdtsc)));
        crate::print!("jitter: ");
        for byte in line {
            crate::print!("{byte:02x}");
        }
        crate::println!("");
        // And the time printing took isn't a sample.
        work = jitter::Work::new(cpu::rdtsc());
    }
    crate::println!("jitter: done");
}
