//! AMD-Vi units turned on with every requester ID's DMA blocked (Phase 1c,
//! step 1c4b2; design/drivers.md, "The IOMMU, from Phase 1").
//!
//! The units of a segment share one device table with an entry for each of
//! the 65,536 IDs, because an entry left out or not valid would let DMA
//! through. Interrupt messages still pass: remapping them is step 1c4b3.
//!
//! A unit the firmware left on is left as it is, with a warning, as on
//! Intel ([`super::intel`]).

use alloc::format;
use alloc::string::String;

use optimal_iommu::amdvi::build::Tables;
use optimal_iommu::amdvi::event::Event;
use optimal_iommu::amdvi::queue::{self, Command};
use optimal_iommu::amdvi::{self, Enable, Features, Status};
use optimal_iommu::ring::{Commands, Log};
use optimal_mm::PAGE_SIZE;

use super::memory::{self, Pages};
use super::{Allowed, Regs, State, Unit, until};
use crate::mm::frames::phys_to_virt;

/// Entries in a page of commands or events: 256.
const ORDER: u8 = 8;

/// A unit that is on.
pub struct Live {
    regs: Regs,
    commands: u64,
    ring: Commands,
    /// Where the unit answers [`Command::Wait`], and the last answer asked
    /// for.
    status: u64,
    waits: u64,
    events: u64,
    log: Log,
}

/// Build a segment's device table: the value for its units' base register.
pub fn tables(allowed: &mut [Allowed]) -> Result<u64, String> {
    let mut pages = Pages;
    let mut tables = Tables::new(&mut pages).ok_or("no memory for its device table")?;
    super::allow_all(allowed, |id, ranges| tables.allow(&mut pages, id, ranges));
    tables
        .base_register()
        .ok_or_else(|| "device table out of reach".into())
}

/// Turn a unit on, with the device table `table` ([`tables`]).
pub fn turn_on(unit: &Unit, table: u64) -> Result<Live, String> {
    let Some((
        regs,
        State::AmdVi {
            control,
            features,
            flags,
        },
    )) = &unit.state
    else {
        return Err("its registers can't be used".into());
    };
    if control.enabled {
        return Err("firmware left it on, and the kernel can't take it over yet".into());
    }
    let regs = *regs;
    const NO_MEMORY: &str = "no memory for its queues";
    let ring = |phys| queue::base_register(phys, ORDER).ok_or("queue out of reach");
    let mut live = Live {
        regs,
        commands: memory::page().ok_or(NO_MEMORY)?,
        ring: Commands::new(PAGE_SIZE, queue::ENTRY_BYTES).ok_or(NO_MEMORY)?,
        status: memory::page().ok_or(NO_MEMORY)?,
        waits: 0,
        events: memory::page().ok_or(NO_MEMORY)?,
        log: Log::new(PAGE_SIZE, queue::ENTRY_BYTES).ok_or(NO_MEMORY)?,
    };
    // Both queues off while their registers change, should firmware have
    // left one on; the unit itself is off, so this lets nothing through.
    let base = control_base(regs.read64(amdvi::CONTROL), *flags);
    regs.write64(amdvi::CONTROL, base);
    let idle = |s: Status| !s.event_log_running && !s.commands_running;
    if !until(|| idle(Status::decode(regs.read64(amdvi::STATUS)))) {
        return Err("its queues do not stop".into());
    }
    regs.write64(amdvi::DEVICE_TABLE, table);
    // Writing a base register also sets that ring's head and tail to 0.
    regs.write64(amdvi::COMMAND_BUFFER, ring(live.commands)?);
    regs.write64(amdvi::EVENT_LOG, ring(live.events)?);
    for at in [
        amdvi::COMMAND_HEAD,
        amdvi::COMMAND_TAIL,
        amdvi::EVENT_HEAD,
        amdvi::EVENT_TAIL,
    ] {
        regs.write64(at, 0);
    }
    regs.write64(amdvi::STATUS, Status::CLEAR_OVERFLOW);
    let on = [Enable::EventLog, Enable::Commands, Enable::Translation]
        .into_iter()
        .fold(base, |c, e| e.with(c));
    regs.write64(amdvi::CONTROL, on);
    // From here on DMA is blocked, by tables the unit has never read
    // before; what it might still have cached goes now.
    live.forget_all(features)?;
    Ok(live)
}

/// The control register to start from: what firmware asks for in the IVHD
/// flags, and whatever it left set there itself, but no queue.
fn control_base(control: u64, flags: u8) -> u64 {
    let queues = Enable::Commands.with(Enable::EventLog.with(0));
    control & !queues | amdvi::control_from_flags(flags)
}

impl Live {
    /// Forget every cached entry and translation.
    fn forget_all(&mut self, features: &Features) -> Result<(), String> {
        if features.invalidate_all {
            self.submit(Command::All)?;
        } else {
            for id in 0..=u16::MAX {
                self.submit(Command::DeviceEntry(id))?;
            }
            for domain in 0..=u16::MAX {
                self.submit(Command::Domain(domain))?;
            }
        }
        self.wait()
    }

    fn submit(&mut self, c: Command) -> Result<(), String> {
        let words = c.encode().ok_or("command out of reach")?;
        let mut slot = Ok(None);
        let (ring, regs) = (&mut self.ring, self.regs);
        until(|| {
            slot = ring.push(regs.read64(amdvi::COMMAND_HEAD));
            slot != Ok(None)
        });
        let slot = slot
            .map_err(|e| format!("command head {:#x}", e.0))?
            .ok_or("command buffer stays full")?;
        let at = phys_to_virt(self.commands + slot) as *mut [u64; 2];
        // SAFETY: `slot` is a whole command inside the buffer's page, which
        // the unit does not read until the tail passes it.
        unsafe { at.write_volatile(words) };
        memory::flush(at as u64);
        self.regs.write64(amdvi::COMMAND_TAIL, self.ring.tail());
        Ok(())
    }

    /// Wait until the unit has done everything submitted.
    fn wait(&mut self) -> Result<(), String> {
        self.waits += 1;
        let value = self.waits;
        self.submit(Command::Wait {
            store: self.status,
            value,
        })?;
        let at = phys_to_virt(self.status) as *const u64;
        // SAFETY: the status page is this unit's, for good; the unit writes
        // the aligned quadword at its start.
        if until(|| unsafe { at.read_volatile() } == value) {
            Ok(())
        } else {
            let s = Status::decode(self.regs.read64(amdvi::STATUS));
            Err(format!("commands not done: {s:?}"))
        }
    }

    /// Is it still translating?
    #[cfg(feature = "ktest")]
    pub fn on(&self) -> bool {
        amdvi::Control::decode(self.regs.read64(amdvi::CONTROL)).enabled
    }

    /// Hand every logged event to `f` and free its slot. True if the unit
    /// lost some because the log was full.
    pub fn take_events(&mut self, mut f: impl FnMut(Event)) -> bool {
        let status = Status::decode(self.regs.read64(amdvi::STATUS));
        let tail = self.regs.read64(amdvi::EVENT_TAIL);
        // A tail that is no slot (the unit is gone) reads as an empty log.
        while let Ok(Some(slot)) = self.log.unread(tail) {
            let at = phys_to_virt(self.events + slot) as *mut [u64; 2];
            // The unit may move its tail before the entry is in memory; an
            // entry not written yet is all zeroes.
            let mut event = None;
            until(|| {
                memory::flush(at as u64);
                // SAFETY: `slot` is a whole entry inside the log's page,
                // which is this unit's for good.
                event = Event::decode(unsafe { at.read_volatile() });
                event.is_some()
            });
            // SAFETY: as above; the unit does not write the slot again
            // until the head passes it.
            unsafe { at.write_volatile([0, 0]) };
            memory::flush(at as u64);
            self.regs.write64(amdvi::EVENT_HEAD, self.log.release());
            if let Some(event) = event {
                f(event);
            }
        }
        if status.overflow {
            self.restart_log();
        }
        status.overflow
    }

    /// A log that filled up starts again only by going off and on.
    fn restart_log(&self) {
        let regs = self.regs;
        let control = regs.read64(amdvi::CONTROL);
        regs.write64(amdvi::CONTROL, amdvi::event_log_off(control));
        until(|| !Status::decode(regs.read64(amdvi::STATUS)).event_log_running);
        regs.write64(amdvi::STATUS, Status::CLEAR_OVERFLOW);
        regs.write64(amdvi::CONTROL, Enable::EventLog.with(control));
    }

    /// Log `event` as the unit would: QEMU 8.2's records nothing itself.
    #[cfg(feature = "ktest")]
    pub fn forge(&mut self, event: [u64; 2], restart: bool) {
        if restart {
            self.restart_log();
        }
        let tail = self.regs.read64(amdvi::EVENT_TAIL);
        assert_eq!(tail, self.regs.read64(amdvi::EVENT_HEAD), "not empty");
        let at = phys_to_virt(self.events + tail) as *mut [u64; 2];
        // SAFETY: the slot at the tail, in this unit's log page, which
        // nothing else writes: the unit's log is empty and QEMU's idle.
        unsafe { at.write_volatile(event) };
        let next = (tail + queue::ENTRY_BYTES) % PAGE_SIZE;
        self.regs.write64(amdvi::EVENT_TAIL, next);
    }
}
