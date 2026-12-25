//! Test builds only: `cpuskew=<ticks>` makes every CPU but the boot CPU find
//! its time-stamp counter that far ahead (or behind, if negative), as firmware
//! can leave it and QEMU can't. IA32_TSC_ADJUST puts it right, faked where the
//! CPU has none; with `cpuskew=<ticks>,stuck` nothing does.
//!
//! Only the comparison at start-up sees it (crate::cpus::setup).
//!
//! `cpufault=<index>,<fault>` spoils the start of one CPU: `silent`, it never
//! hears the call; `late`, it reaches the kernel but dawdles until it has been
//! given up; `stuck`, it never finishes setting itself up.

use core::sync::atomic::{AtomicI64, Ordering};

use optimal_cpu::start::Stage;

use super::setup::Clock;
use crate::arch::percpu::{self, PerCpu};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    Silent,
    Late,
    Stuck,
}

/// The CPU that is to fail, and how.
pub fn fault() -> Option<(u32, Fault)> {
    let words = crate::boot::arg(crate::bootinfo::get().cmdline(), "cpufault")?;
    let (index, fault) = words.split_once(',').expect("cpufault=<index>,<fault>");
    let fault = match fault {
        "silent" => Fault::Silent,
        "late" => Fault::Late,
        "stuck" => Fault::Stuck,
        _ => panic!("cpufault: {fault:?}"),
    };
    Some((index.parse().expect("cpufault=<index>"), fault))
}

/// Does `who` never hear the call?
pub fn deaf(who: &PerCpu) -> bool {
    fault() == Some((who.index, Fault::Silent))
}

/// Get to the kernel's door, but not before it is shut.
pub fn dawdle(this: &PerCpu) {
    if fault() == Some((this.index, Fault::Late)) {
        while this.progress.stage() == Stage::Called {
            core::hint::spin_loop();
        }
    }
}

/// Never finish, but keep running.
pub fn get_stuck(this: &PerCpu) {
    while fault() == Some((this.index, Fault::Stuck)) {
        core::hint::spin_loop();
    }
}

pub struct Faked {
    real: Clock,
    skew: Option<(i64, bool)>,
}

/// What the register was moved by, on the one CPU that is being set up.
static MOVED: AtomicI64 = AtomicI64::new(0);

pub fn own_clock() -> Faked {
    let words = crate::boot::arg(crate::bootinfo::get().cmdline(), "cpuskew");
    let skew = words.map(|w| {
        let (ticks, stuck) = match w.split_once(',') {
            Some((ticks, "stuck")) => (ticks, true),
            None => (w, false),
            _ => panic!("cpuskew: {w:?}"),
        };
        (ticks.parse().expect("cpuskew=<ticks>"), stuck)
    });
    MOVED.store(0, Ordering::Relaxed);
    Faked {
        real: Clock,
        skew: skew.filter(|_| percpu::this().index != 0),
    }
}

impl Faked {
    pub fn read(&self) -> u64 {
        let now = self.real.read();
        match self.skew {
            Some((by, _)) => now.wrapping_add_signed(by + MOVED.load(Ordering::Relaxed)),
            None => now,
        }
    }

    pub fn adjust(&self) -> Option<u64> {
        match self.skew {
            Some((by, _)) => Some((by + MOVED.load(Ordering::Relaxed)) as u64),
            None => self.real.adjust().or(Some(0)),
        }
    }

    pub fn set_adjust(&self, to: u64) {
        match self.skew {
            Some((by, false)) => MOVED.store(to as i64 - by, Ordering::Relaxed),
            Some((_, true)) => {}
            None => self.real.set_adjust(to),
        }
    }
}
