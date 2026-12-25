//! What each CPU has of its own, which GS points to on that CPU
//! (design/core.md, "Holding per-CPU data").
//!
//! Everything in it that changes is an atomic or behind a lock, so another
//! CPU may look. Nothing is preempted or moved to another CPU yet; when the
//! scheduler brings that, [`this`] becomes something only a token that holds
//! it off can reach.

use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use optimal_cpu::shootdown::Answered;
use optimal_cpu::start::{Progress, Stage};
use optimal_sync::order::Held;

use super::cpu;
use super::gdt::Tables;
use crate::mm::paging::Stacks;
use crate::sync::{IrqSpinLock, Once, order};

#[repr(C)]
pub struct PerCpu {
    /// Its own address, at GS:0.
    this: AtomicU64,
    /// 0 is the boot CPU; the others in the order they are started.
    pub index: u32,
    apic_id: AtomicU32,
    pub tables: Tables,
    pub stacks: Once<Stacks>,
    pub progress: Progress,
    /// Its local APIC can send.
    pub apic_on: AtomicBool,
    /// The last TLB shootdown it has answered.
    pub flushed: Answered,
    /// Stopped for good by a crash on another CPU.
    pub stopped: AtomicBool,
    /// The locks it holds, in builds that check their order.
    pub locks: Held,
    /// What it is to run when it next has nothing to do.
    pub work: IrqSpinLock<Option<fn()>>,
    /// How much of that it has finished.
    pub worked: AtomicU64,
}

static BOOT: PerCpu = PerCpu::new(0, 0, Stage::Online);
/// GS is set on the boot CPU, and on every other before it gets this far.
static READY: AtomicBool = AtomicBool::new(false);

const MSR_GS_BASE: u32 = 0xC000_0101;

impl PerCpu {
    pub const fn new(index: u32, apic_id: u32, stage: Stage) -> PerCpu {
        PerCpu {
            this: AtomicU64::new(0),
            index,
            apic_id: AtomicU32::new(apic_id),
            tables: Tables::new(),
            stacks: Once::new(),
            progress: Progress::new(stage),
            apic_on: AtomicBool::new(false),
            flushed: Answered::new(),
            stopped: AtomicBool::new(false),
            locks: Held::new(),
            work: IrqSpinLock::new(order::CPU_WORK, None),
            worked: AtomicU64::new(0),
        }
    }

    pub fn apic_id(&self) -> u32 {
        self.apic_id.load(Ordering::Relaxed)
    }

    /// The local APIC is on, and this is its ID.
    pub fn found_apic(&self, id: u32) {
        self.apic_id.store(id, Ordering::Relaxed);
        self.apic_on.store(true, Ordering::Release);
    }

    /// Make this the running CPU's.
    ///
    /// # Safety
    /// On the CPU it is for, after its GDT is loaded (which clears GS).
    pub unsafe fn install(&'static self) {
        self.this
            .store(core::ptr::from_ref(self) as u64, Ordering::Relaxed);
        // SAFETY: only `this` uses GS, and finds this there.
        unsafe { cpu::write_msr(MSR_GS_BASE, core::ptr::from_ref(self) as u64) };
        READY.store(true, Ordering::Relaxed);
    }

    /// Which of its stacks has `address` in its guard page.
    pub fn guard_page_of(&self, address: u64) -> Option<&'static str> {
        self.stacks.get()?.guard_page_of(address)
    }
}

/// The boot CPU's.
pub fn boot() -> &'static PerCpu {
    &BOOT
}

/// This CPU's.
#[inline]
pub fn this() -> &'static PerCpu {
    if !READY.load(Ordering::Relaxed) {
        return &BOOT;
    }
    let at: *const PerCpu;
    // SAFETY: GS points to this CPU's PerCpu (`install`), which begins with
    // its own address.
    unsafe { asm!("mov {}, gs:[0]", out(reg) at, options(nostack, preserves_flags, readonly)) };
    // SAFETY: as above; they are all static or never freed.
    unsafe { &*at }
}
