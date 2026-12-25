//! TLB shootdown (optimal_cpu::shootdown), by interrupt.

use core::sync::atomic::{AtomicU64, Ordering};

use optimal_apic::lapic::Ipi;
use optimal_apic::vectors;
use optimal_cpu::shootdown::{MOST_PAGES, Request};
use optimal_mm::PAGE_SIZE;

use crate::arch::{cpu, percpu};
use crate::sync::{IrqSpinLock, order};

static REQUEST: Request = Request::new();
/// Held by the CPU that asks, until all have answered.
static ASKING: IrqSpinLock<()> = IrqSpinLock::new(order::SHOOTDOWN, ());
/// Requests other CPUs had to answer.
pub static ASKED: AtomicU64 = AtomicU64::new(0);

/// A CPU that takes longer than this many ticks to answer is taken to be dead:
/// 10 s at 4 GHz. A virtual CPU may have to wait for a busy host.
const PATIENCE: u64 = 40_000_000_000;

fn flush_here(start: u64, pages: u64) {
    if pages > MOST_PAGES {
        cpu::flush_all();
    } else {
        (0..pages).for_each(|n| cpu::flush_page(start + n * PAGE_SIZE));
    }
}

/// Flush `pages` kernel pages from `start` on from every CPU's TLB, after
/// changing the page tables. When this returns, no CPU uses what was there.
/// Safe to call with locks held: a CPU that waits for one answers meanwhile.
pub fn flush(start: u64, pages: u64) {
    flush_here(start, pages);
    if super::others().next().is_none() {
        return;
    }
    let asking = ASKING.lock();
    let number = REQUEST.ask(start, pages);
    REQUEST.join(&percpu::this().flushed);
    ASKED.fetch_add(1, Ordering::Relaxed);
    for c in super::others() {
        super::send(Ipi::fixed(c.apic_id(), vectors::SHOOTDOWN));
    }
    let from = cpu::rdtsc();
    for c in super::others() {
        while !REQUEST.answered(&c.flushed, number) {
            assert!(
                cpu::rdtsc().wrapping_sub(from) < PATIENCE,
                "CPU {} does not answer a TLB shootdown",
                c.index
            );
            core::hint::spin_loop();
        }
    }
    drop(asking);
}

/// Answer the request there may be. From its interrupt, and from every loop
/// that waits for another CPU.
#[inline]
pub fn answer() {
    REQUEST.answer(&percpu::this().flushed, flush_here);
}
