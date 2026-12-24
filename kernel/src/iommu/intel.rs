//! Intel VT-d units turned on with everything blocked (Phase 1c, step
//! 1c4b2; design/drivers.md, "The IOMMU, from Phase 1").
//!
//! Each unit gets a root table with nothing present, so every request a
//! device makes is refused and recorded, but for the devices
//! `super::allowed` names. Interrupt messages are not DMA and still pass:
//! remapping them is step 1c4b3.
//!
//! A unit the firmware left on stays on while it is taken over: it is
//! pointed at the kernel's root table, in the format its old one had
//! (that can't change while it is on), and then told to forget everything.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use optimal_iommu::ring::Commands;
use optimal_iommu::vtd::build::{self, Tables};
use optimal_iommu::vtd::fault::{self, Fault};
use optimal_iommu::vtd::queue::{self, Invalidate, Scope, Width};
use optimal_iommu::vtd::table::{Mode, read_root_register};
use optimal_iommu::vtd::{self, Command};
use optimal_mm::PAGE_SIZE;

use super::memory::{Pages, flush};
use super::{Allowed, Regs, State, Unit, until};
use crate::mm::frames::phys_to_virt;

/// A unit that is on.
pub struct Live {
    regs: Regs,
    caps: vtd::Caps,
    #[expect(dead_code, reason = "first used when drivers map memory")]
    queue: Queue,
}

/// The invalidation queue: one page of descriptors, and a page the unit
/// writes its answers in.
struct Queue {
    phys: u64,
    status: u64,
    width: Width,
    ring: Commands,
    /// The value the last wait asked for.
    waits: u32,
}

fn command(regs: Regs, c: Command) -> Result<(), String> {
    regs.write32(
        vtd::GLOBAL_COMMAND,
        vtd::command(regs.read32(vtd::GLOBAL_STATUS), c),
    );
    if until(|| c.done(regs.read32(vtd::GLOBAL_STATUS))) {
        Ok(())
    } else {
        Err(format!("no answer to {c:?}"))
    }
}

/// Turn a unit on. On an error before the last step it is as the firmware
/// left it, translating nothing.
pub fn turn_on(unit: &Unit, allowed: &mut [Allowed]) -> Result<Live, String> {
    turn_on_in(unit, allowed, None)
}

/// The same, with tables in `mode` if the unit is off and that is given.
pub fn turn_on_in(
    unit: &Unit,
    allowed: &mut [Allowed],
    mode: Option<Mode>,
) -> Result<Live, String> {
    let Some((regs, State::Vtd { caps, .. })) = &unit.state else {
        return Err("its registers can't be used".into());
    };
    let (regs, caps) = (*regs, *caps);
    if !caps.queued_invalidation {
        return Err("it has no invalidation queue".into());
    }
    let left = vtd::Status::decode(regs.read32(vtd::GLOBAL_STATUS));
    let mode = if left.translation {
        // In abort-DMA mode it blocks everything, for good.
        read_root_register(regs.read64(vtd::ROOT_TABLE))
            .ok_or("firmware left it on in a mode without tables")?
            .1
    } else {
        mode.unwrap_or(build::mode(&caps))
    };
    const NO_MEMORY: &str = "no memory for its tables";
    let mut pages = Pages;
    let mut tables = Tables::new(&mut pages, &caps, mode).ok_or(NO_MEMORY)?;
    super::allow_all(allowed, |id, ranges| tables.allow(&mut pages, id, ranges));
    let root = tables.root_register().ok_or("root table out of reach")?;
    let width = match mode {
        Mode::Legacy => Width::Narrow,
        Mode::Scalable => Width::Wide,
    };
    let mut queue = Queue::new(width).ok_or(NO_MEMORY)?;
    let address = queue::address_register(queue.phys, 0, width).ok_or("queue out of reach")?;

    if left.queued_invalidation {
        // Its address can only change while it is off, and it goes off only
        // once it has done everything in it. (One that has stopped on an
        // error never does; then there is nothing to wait for.)
        until(|| regs.read64(vtd::QUEUE_HEAD) == regs.read64(vtd::QUEUE_TAIL));
        command(regs, Command::DisableQueue)?;
    }
    if caps.write_buffer_flush {
        command(regs, Command::FlushWriteBuffer)?;
    }
    // Faults are polled for now; what is recorded from before is not ours.
    regs.write32(vtd::FAULT_CONTROL, vtd::FAULT_INTERRUPT_MASKED);
    regs.write64(vtd::ROOT_TABLE, root);
    command(regs, Command::SetRootTable)?;
    regs.write64(vtd::QUEUE_TAIL, 0);
    regs.write64(vtd::QUEUE_ADDRESS, address);
    command(regs, Command::EnableQueue)?;
    // In this order: what each kind caches is found through the one before.
    queue.submit(regs, Invalidate::Contexts(Scope::All))?;
    if mode == Mode::Scalable {
        queue.submit(regs, Invalidate::Pasids(Scope::All))?;
    }
    queue.submit(regs, Invalidate::Translations(Scope::All))?;
    queue.wait(regs)?;
    let mut live = Live { regs, caps, queue };
    live.take_faults(|_| {});
    command(regs, Command::EnableTranslation)?;
    // The firmware's protected regions blocked DMA until now.
    if caps.pmr && vtd::protected_memory_on(regs.read32(vtd::PROTECTED_MEMORY)) {
        regs.write32(vtd::PROTECTED_MEMORY, 0);
        if !until(|| !vtd::protected_memory_on(regs.read32(vtd::PROTECTED_MEMORY))) {
            // Harmless: they block more, not less.
            crate::println!("iommu: warning: protected memory regions stay on");
        }
    }
    Ok(live)
}

impl Queue {
    fn new(width: Width) -> Option<Queue> {
        Some(Queue {
            phys: super::memory::page()?,
            status: super::memory::page()?,
            width,
            ring: Commands::new(PAGE_SIZE, width.bytes())?,
            waits: 0,
        })
    }

    fn submit(&mut self, regs: Regs, i: Invalidate) -> Result<(), String> {
        let words = i.encode().ok_or("descriptor out of reach")?;
        // The boot path never has more than a few in the queue.
        let slot = self
            .ring
            .push(regs.read64(vtd::QUEUE_HEAD))
            .map_err(|e| format!("queue head {:#x}", e.0))?
            .ok_or("queue full")?;
        let at = phys_to_virt(self.phys + slot) as *mut u64;
        for (n, w) in words.into_iter().enumerate() {
            // SAFETY: `slot` is a whole descriptor inside the queue's page,
            // which the unit does not read until the tail passes it.
            unsafe { at.add(n).write_volatile(w) };
        }
        if self.width == Width::Wide {
            for n in 2..4 {
                // SAFETY: as above; a wide descriptor has 4 words.
                unsafe { at.add(n).write_volatile(0) };
            }
        }
        flush(at as u64);
        regs.write64(vtd::QUEUE_TAIL, self.ring.tail());
        Ok(())
    }

    /// Wait until the unit has done everything submitted.
    fn wait(&mut self, regs: Regs) -> Result<(), String> {
        self.waits = self.waits.wrapping_add(1).max(1);
        let value = self.waits;
        self.submit(
            regs,
            Invalidate::Wait {
                status: self.status,
                value,
            },
        )?;
        let at = phys_to_virt(self.status) as *const u32;
        // SAFETY: the status page is this queue's, for good; the unit
        // writes the aligned dword at its start.
        if until(|| unsafe { at.read_volatile() } == value) {
            return Ok(());
        }
        let s = fault::Status::decode(regs.read32(vtd::FAULT_STATUS));
        Err(format!("invalidation not done: {s:?}"))
    }
}

impl Live {
    /// Is it still translating?
    #[cfg(feature = "ktest")]
    pub fn on(&self) -> bool {
        vtd::Status::decode(self.regs.read32(vtd::GLOBAL_STATUS)).translation
    }

    /// Hand every recorded fault to `f` and free its record. True if the
    /// unit lost some because all its records were in use.
    pub fn take_faults(&mut self, mut f: impl FnMut(Fault)) -> bool {
        let status = fault::Status::decode(self.regs.read32(vtd::FAULT_STATUS));
        if !status.pending && !status.overflow {
            return false;
        }
        let count = u64::from(self.caps.fault_records);
        // Once round, from the oldest.
        let records: Vec<u64> = (0..count)
            .map(|n| self.caps.fault_offset + 16 * ((u64::from(status.first) + n) % count))
            .collect();
        for at in records {
            let high = self.regs.read64(at + 8);
            if let Some(fault) = Fault::decode([self.regs.read64(at), high]) {
                self.regs.write64(at + 8, Fault::CLEAR);
                f(fault);
            }
        }
        if status.overflow {
            self.regs
                .write32(vtd::FAULT_STATUS, fault::Status::CLEAR_OVERFLOW);
        }
        status.overflow
    }
}
