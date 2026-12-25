//! Every CPU at once: that they are all there and set up alike, that locks,
//! the heap and the clock hold between them, and that a page unmapped on one
//! is gone on all.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};

use optimal_mm::PAGE_SIZE;
use optimal_mm::paging::Flags;

use super::*;
use crate::ktest;
use crate::mm::frames;
use crate::sync::{IrqSpinLock, order};

/// Run `work` on every CPU, this one too, and wait until all are done.
fn everywhere(work: fn()) {
    let waiting: Vec<_> = others().map(|c| (c, run_on(c, work))).collect();
    work();
    wait_for(&waiting);
}

fn wait_for(waiting: &[(&PerCpu, u64)]) {
    let from = crate::clock::now_ns();
    for (c, done) in waiting {
        while c.worked.load(SeqCst) < *done {
            assert!(
                crate::clock::now_ns() - from < 20_000_000_000,
                "CPU {} is not done",
                c.index
            );
            core::hint::spin_loop();
        }
    }
}

/// Wait until every CPU has got here, for the `round`th time.
fn together(at: &AtomicU32, round: u32) {
    at.fetch_add(1, SeqCst);
    while at.load(SeqCst) < round * online() as u32 {
        core::hint::spin_loop();
    }
}

ktest!(every_cpu_the_firmware_lists_is_online, {
    let Some(r) = REPORT.get() else {
        panic!("no report")
    };
    // All but the one told to fail (cpufault=).
    let failed = fake::fault().is_some_and(|(n, _)| (n as usize) < all().len());
    let expect = r.listed - usize::from(failed);
    assert_eq!(online(), expect, "{:?}", r.warnings);
    assert_eq!(all().len(), r.listed);
    for (n, c) in all().iter().enumerate() {
        assert_eq!(c.index as usize, n);
        assert!(all().iter().filter(|d| d.apic_id() == c.apic_id()).count() == 1);
    }
});

// What each CPU says of itself, from its own registers.
ktest!(every_cpu_is_set_up_alike, {
    static SEEN: AtomicU64 = AtomicU64::new(0);
    static CR0: AtomicU64 = AtomicU64::new(0);
    static CR4: AtomicU64 = AtomicU64::new(0);
    CR0.store(cpu::read_cr0(), SeqCst);
    CR4.store(cpu::read_cr4(), SeqCst);
    everywhere(|| {
        let me = percpu::this();
        assert!(core::ptr::eq(me, all()[me.index as usize]));
        SEEN.fetch_or(1 << me.index, SeqCst);
        if let Some(c) = irq::controllers() {
            assert_eq!(c.lapic.id(), me.apic_id());
        }
        // PE, WP and PG, and no cache disabled; the protections.
        let cr0 = 1 | 1 << 16 | 1 << 29 | 1 << 30 | 1 << 31;
        assert_eq!(cpu::read_cr0() & cr0, CR0.load(SeqCst) & cr0);
        assert_eq!(cpu::read_cr0() >> 29 & 3, 0, "caches are off");
        let cr4 = 1 << 5 | 1 << 7 | 1 << 11 | 1 << 20 | 1 << 21;
        assert_eq!(cpu::read_cr4() & cr4, CR4.load(SeqCst) & cr4);
        assert_eq!(cpu::nx_enabled(), paging::layout().nx);
        assert_eq!(cpu::read_cr3(), paging::layout().root);
        if cpu::features().pat {
            assert_eq!(cpu::read_msr(cpu::MSR_PAT), optimal_mm::paging::PAT_VALUE);
        }
        // On its own stack, whose guard page isn't mapped.
        let here = &raw const me as u64;
        let stacks = me.stacks.get().expect("every CPU has stacks");
        assert!(here < stacks.top() && stacks.top() - here < 64 * 1024);
        assert!(cpu::interrupts_enabled());
    });
    let expect = others().fold(1, |seen, c| seen | 1 << c.index);
    assert_eq!(SEEN.load(SeqCst), expect);
});

ktest!(stacks_of_other_cpus_have_guard_pages, {
    for c in all().iter().skip(1) {
        let s = c.stacks.get().expect("every CPU has stacks");
        for top in s.ist().into_iter().chain([s.top()]) {
            for page in 1..=4 {
                assert!(paging::translate(top - page * PAGE_SIZE).is_some());
            }
            let guard = top - 5 * PAGE_SIZE;
            assert!(paging::translate(guard).is_none());
            assert_eq!(s.guard_page_of(guard), Some("CPU's"));
        }
    }
});

// Nothing executable is left below 1 MiB, and nothing maps it.
ktest!(the_start_up_page_is_gone, {
    let usable = |a, b| {
        crate::bootinfo::get()
            .memory_map()
            .iter()
            .any(|e| e.kind == Kind::Usable && e.base <= a && b <= e.base + e.len)
    };
    if let Some([code, _]) = start::low_pages(usable) {
        assert!(paging::translate(code).is_none());
        // SAFETY: usable memory, which the direct map covers.
        let bytes =
            unsafe { core::slice::from_raw_parts(frames::phys_to_virt(code) as *const u8, 4096) };
        assert!(bytes.iter().all(|&b| b == 0));
    }
});

ktest!(a_lock_holds_between_cpus, {
    const EACH: u64 = 20_000;
    static COUNT: IrqSpinLock<u64> = IrqSpinLock::new(order::TEST, 0);
    *COUNT.lock() = 0;
    everywhere(|| {
        for _ in 0..EACH {
            *COUNT.lock() += 1;
        }
    });
    assert_eq!(*COUNT.lock(), EACH * online() as u64);
});

// A time read after another CPU's, in an order both can see, is no earlier.
ktest!(time_never_goes_back_between_cpus, {
    static LATEST: AtomicU64 = AtomicU64::new(0);
    LATEST.store(0, SeqCst);
    everywhere(|| {
        for _ in 0..5_000 {
            let before = LATEST.load(SeqCst);
            let now = crate::clock::now_ns();
            assert!(now >= before, "{now} after {before}");
            LATEST.fetch_max(now, SeqCst);
        }
    });
});

ktest!(the_heap_serves_every_cpu, {
    everywhere(|| {
        let me = u64::from(percpu::this().index);
        let mut kept: Vec<Vec<u64>> = Vec::new();
        for n in 0..400u64 {
            let len = 1 + (n * 37 + me * 11) as usize % 300;
            kept.push(alloc::vec![me << 32 | n; len]);
            if n % 3 == 0 {
                let old = kept.swap_remove((n as usize * 7) % kept.len());
                assert!(old.iter().all(|&v| v == old[0] && v >> 32 == me));
            }
        }
        for v in kept {
            assert!(v.iter().all(|&w| w == v[0] && w >> 32 == me));
        }
    });
    assert_eq!(frames::check(), Ok(()));
});

// Every CPU reads a page, so that all may have it in their TLBs. It is
// unmapped and other memory mapped there: all must then read the new.
ktest!(an_unmapped_page_is_gone_on_every_cpu, {
    // On a host with fewer cores than there are CPUs here, each round waits
    // for all of them to have had their turn there.
    static ROUNDS: AtomicU64 = AtomicU64::new(0);
    let rounds = if online() > 4 { 20 } else { 100 };
    ROUNDS.store(rounds, SeqCst);
    static AT: AtomicU64 = AtomicU64::new(0);
    static MEET: AtomicU32 = AtomicU32::new(0);
    MEET.store(0, SeqCst);
    // In the slot for the firmware window, which has room.
    let virt = paging::WINDOW_REGION.0 + (1 << 30);
    AT.store(virt, SeqCst);
    let pages = [frames::alloc(0).unwrap(), frames::alloc(0).unwrap()];
    let fill = |n: u64| {
        let at = frames::phys_to_virt(pages[n as usize % 2]) as *mut u64;
        // SAFETY: our own frame.
        unsafe { at.write_volatile(n) };
        paging::map_kernel_page(virt, pages[n as usize % 2], Flags::READ).unwrap();
    };
    fill(0);
    let read = || {
        // SAFETY: mapped at every moment a CPU gets here.
        unsafe { (AT.load(SeqCst) as *const u64).read_volatile() }
    };
    let asked = shootdown::ASKED.load(SeqCst);
    let waiting: Vec<_> = others()
        .map(|c| {
            let work = || {
                for n in 0..ROUNDS.load(SeqCst) {
                    // SAFETY: as in `read`.
                    let got = unsafe { (AT.load(SeqCst) as *const u64).read_volatile() };
                    assert_eq!(got, n, "CPU {}", percpu::this().index);
                    together(&MEET, 2 * n as u32 + 1);
                    // The page changes here.
                    together(&MEET, 2 * n as u32 + 2);
                }
            };
            (c, run_on(c, work))
        })
        .collect();
    for n in 0..rounds {
        assert_eq!(read(), n);
        together(&MEET, 2 * n as u32 + 1);
        assert_eq!(paging::unmap_kernel_page(virt), Ok(pages[n as usize % 2]));
        fill(n + 1);
        together(&MEET, 2 * n as u32 + 2);
    }
    wait_for(&waiting);
    paging::unmap_kernel_page(virt).unwrap();
    for p in pages {
        frames::free(p, 0).unwrap();
    }
    let asked = shootdown::ASKED.load(SeqCst) - asked;
    assert_eq!(asked, if online() > 1 { rounds + 1 } else { 0 });
});

// All at once, with a lock held around some of it: each has to answer the
// others while it waits itself.
ktest!(every_cpu_unmaps_at_once, {
    static LOCK: IrqSpinLock<u64> = IrqSpinLock::new(order::TEST, 0);
    static MEET: AtomicU32 = AtomicU32::new(0);
    MEET.store(0, SeqCst);
    everywhere(|| {
        let me = u64::from(percpu::this().index);
        let virt = paging::WINDOW_REGION.0 + (2 << 30) + me * PAGE_SIZE;
        let phys = frames::alloc(0).unwrap();
        together(&MEET, 1);
        for n in 0..(200 / online() as u64).clamp(2, 50) {
            paging::map_kernel_page(virt, phys, Flags::READ_WRITE).unwrap();
            // SAFETY: just mapped, for this CPU alone.
            unsafe { (virt as *mut u64).write_volatile(me << 32 | n) };
            let held = (n % 2 == 0).then(|| LOCK.lock());
            // SAFETY: as above.
            let got = unsafe { (virt as *const u64).read_volatile() };
            assert_eq!(got, me << 32 | n);
            assert_eq!(paging::unmap_kernel_page(virt), Ok(phys));
            drop(held);
        }
        frames::free(phys, 0).unwrap();
    });
});

// scripts/kernel-tests.sh counts the lines that came out whole.
ktest!(every_cpu_prints, {
    everywhere(|| {
        for n in 0..5 {
            let me = percpu::this().index;
            crate::println!("ktest: CPU {me} prints line {n} of 5, all of it");
        }
    });
});

// The order is checked on every CPU, each for the locks it holds itself.
ktest!(locks_held_are_known, {
    static OUTER: IrqSpinLock<()> = IrqSpinLock::new(order::TEST, ());
    static INNER: IrqSpinLock<()> = IrqSpinLock::new(order::TEST_INNER, ());
    everywhere(|| {
        let locks = &percpu::this().locks;
        assert!(locks.none());
        let outer = OUTER.lock();
        let inner = INNER.lock();
        assert!(!locks.none());
        assert!(locks.taking(order::TEST).is_err());
        assert!(locks.taking(order::TEST_INNER).is_err());
        drop(inner);
        assert!(!locks.none());
        drop(outer);
        assert!(locks.none());
    });
});
