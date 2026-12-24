//! AMD-Vi units turned on with every requester ID's DMA blocked (Phase 1c,
//! step 1c4b2; design/drivers.md, "The IOMMU, from Phase 1").
//!
//! The units of a segment share one device table with an entry for each of
//! the 65,536 IDs, because an entry left out or not valid would let DMA
//! through. Interrupt messages still pass: remapping them is step 1c4b3.
//!
//! A unit the firmware left on stays on while it is taken over. The table's
//! address can't change then, so the kernel keeps the firmware's table and
//! rewrites its entries in place. The firmware may have kept that table in
//! memory it handed over as free, though, which the kernel has been using
//! since: such a table is lost, and whatever it still lets through is
//! chance. Or the unit has something on that the kernel does not know,
//! which may split the table into parts. In both cases the unit is turned
//! off and on again with the kernel's own table and nothing unknown on,
//! with a warning.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use optimal_iommu::amdvi::build::Tables;
use optimal_iommu::amdvi::event::Event;
use optimal_iommu::amdvi::queue::{self, Command};
use optimal_iommu::amdvi::table;
use optimal_iommu::amdvi::{self, Control, Enable, Status};
use optimal_iommu::ring::{self, Commands, Log};
use optimal_mm::PAGE_SIZE;

use super::memory::{self, Pages};
use super::{Allowed, Regs, State, Unit, until};
use crate::arch::cpu;
use crate::bootinfo::BootInfo;
use crate::mm::frames::phys_to_virt;
use crate::mm::paging;

/// Entries in a page of commands or events: 256.
const ORDER: u8 = 8;

/// A unit that is on.
pub struct Live {
    regs: Regs,
    commands: u64,
    ring: Commands,
    /// Its head register, as last read.
    head: u64,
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

/// A device table the firmware left in use.
struct Inherited {
    virt: u64,
    entries: u64,
}

/// The table of a unit that is on, if the kernel can rewrite it.
fn inherited(info: &BootInfo, regs: Regs) -> Result<Inherited, String> {
    if Control::decode(regs.read64(amdvi::CONTROL)).unknown {
        return Err(
            "the unit uses features the kernel does not know, maybe a table in parts".into(),
        );
    }
    if !cpu::has_cmpxchg16b() {
        return Err("the CPU can't write half an entry at once".into());
    }
    let (phys, entries) = table::read_base_register(regs.read64(amdvi::DEVICE_TABLE));
    #[cfg(feature = "ktest")]
    if super::dirt::kept_table() == Some(phys) {
        let virt = phys_to_virt(phys);
        return Ok(Inherited { virt, entries });
    }
    // Refuses anything the memory map does not say is reserved.
    let pages = entries * table::ENTRY_BYTES / PAGE_SIZE;
    match paging::map_mmio(info, phys, pages) {
        Ok(virt) => Ok(Inherited { virt, entries }),
        Err(e) => Err(format!("{e:?}")),
    }
}

/// Turn a unit on, with the device table `table` ([`tables`]), or with that
/// table's contents if it is on already.
pub fn turn_on(
    info: &BootInfo,
    unit: &Unit,
    table: u64,
    warnings: &mut Vec<String>,
) -> Result<Live, String> {
    let Some((regs, State::AmdVi { flags, .. })) = &unit.state else {
        return Err("its registers can't be used".into());
    };
    let regs = *regs;
    let control = regs.read64(amdvi::CONTROL);
    let old = if Control::decode(control).enabled {
        inherited(info, regs)
            .map_err(|e| {
                warnings.push(format!(
                    "firmware left the unit at {:#x} on, and its device table can't be kept ({e}); it was off for a moment",
                    unit.base
                ));
            })
            .ok()
    } else {
        None
    };
    const NO_MEMORY: &str = "no memory for its queues";
    let ring = |phys| queue::base_register(phys, ORDER).ok_or("queue out of reach");
    let mut live = Live {
        regs,
        commands: memory::page().ok_or(NO_MEMORY)?,
        ring: Commands::new(PAGE_SIZE, queue::ENTRY_BYTES).ok_or(NO_MEMORY)?,
        head: 0,
        status: memory::page().ok_or(NO_MEMORY)?,
        waits: 0,
        events: memory::page().ok_or(NO_MEMORY)?,
        log: Log::new(PAGE_SIZE, queue::ENTRY_BYTES).ok_or(NO_MEMORY)?,
    };
    // Both queues off while their registers change, should firmware have
    // left one on.
    let base = match old {
        Some(_) => amdvi::queues_off(control),
        None => amdvi::fresh(*flags),
    };
    regs.write64(amdvi::CONTROL, base);
    let idle = |s: Status| !s.event_log_running && !s.commands_running;
    if !until(|| idle(Status::decode(regs.read64(amdvi::STATUS)))) {
        return Err("its queues do not stop".into());
    }
    if old.is_none() {
        regs.write64(amdvi::DEVICE_TABLE, table);
    }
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
    // Never claim protection that is not there: the unit has to say that it
    // took all of it.
    let now = (
        regs.read64(amdvi::CONTROL),
        regs.read64(amdvi::DEVICE_TABLE),
    );
    if now.0 != on || (old.is_none() && now.1 != table) {
        return Err(format!("it did not take its settings ({now:#x?})"));
    }
    // From here on DMA is blocked, by a table the unit has never read
    // before; what it might still have cached goes now.
    if old.is_none() {
        live.forget_all()?;
    }
    if let Some(old) = old {
        let beyond = live.rewrite(&old, table)?;
        if beyond > 0 {
            warnings.push(format!(
                "the device table firmware left has {} entries; {beyond} IDs beyond them stay blocked",
                old.entries
            ));
        }
    }
    Ok(live)
}

impl Live {
    /// Give the entries of the table in use the contents of `new`. Returns
    /// how many IDs `new` gives memory that the old table has no entry for:
    /// the unit refuses those everything.
    ///
    /// The unit may read an entry half by half while it changes, and an
    /// entry that is not valid would let DMA through. So the first half, a
    /// whole translation in itself, blocks before the interrupt half is
    /// written, and only then gets its new value, with the unit told to
    /// forget the entry in between (design/drivers.md, "Multi-word
    /// entries"). The few IDs with memory go first, to be without it for as
    /// short as possible.
    fn rewrite(&mut self, old: &Inherited, new: u64) -> Result<usize, String> {
        let first = |id: u64| {
            let at = phys_to_virt(table::read_base_register(new).0 + id * table::ENTRY_BYTES);
            // SAFETY: an entry of the kernel's own full table.
            unsafe { (at as *const [u64; 2]).read_volatile() }
        };
        let put = |id: u64, half: u64, value: [u64; 2]| {
            let at = old.virt + id * table::ENTRY_BYTES + half * 16;
            // SAFETY: half an entry of the table `inherited` mapped, whose
            // memory is nobody else's; it checked for the instruction.
            unsafe { cpu::store128(at as *mut [u64; 2], value) };
            memory::flush(at);
        };
        let [a, b, c, d] = table::DMA_BLOCKED;
        let (given, beyond): (Vec<u64>, Vec<u64>) = (0..table::ENTRIES)
            .filter(|id| first(*id) != [a, b])
            .partition(|id| *id < old.entries);
        let rest: Vec<u64> = (0..old.entries).filter(|id| !given.contains(id)).collect();
        for ids in [&given, &rest] {
            ids.iter().for_each(|id| put(*id, 0, [a, b]));
            self.forget_entries(ids)?;
            ids.iter().for_each(|id| put(*id, 1, [c, d]));
            self.forget_entries(ids)?;
            ids.iter().for_each(|id| put(*id, 0, first(*id)));
            self.forget_entries(ids)?;
        }
        // And every translation the firmware's tables led to.
        self.forget_all()?;
        Ok(beyond.len())
    }

    /// Forget the cached device table entries of `ids`.
    fn forget_entries(&mut self, ids: &[u64]) -> Result<(), String> {
        for id in ids {
            self.submit(Command::DeviceEntry(*id as u16))?;
        }
        self.wait()
    }

    /// Forget every cached entry and translation, one by one: there is a
    /// command for all of it, but not every unit has it, and the bit that
    /// says so is unconfirmed ([`amdvi::Features`]).
    fn forget_all(&mut self) -> Result<(), String> {
        for id in 0..=u16::MAX {
            self.submit(Command::DeviceEntry(id))?;
        }
        for domain in 0..=u16::MAX {
            self.submit(Command::Domain(domain))?;
        }
        self.wait()
    }

    /// Put a command in the buffer. The unit is told of it by the next
    /// [`Live::wait`], or with the others when the tail passes the middle
    /// of one of the buffer's quarters: often enough to never wait on a
    /// full buffer the unit was not told of, and never with tail 0, where
    /// QEMU 8.2 leaves its head register past the end of the buffer.
    fn submit(&mut self, c: Command) -> Result<(), String> {
        let words = c.encode().ok_or("command out of reach")?;
        let bad = |e: ring::BadOffset| format!("command head {:#x}", e.0);
        let mut slot = self.ring.push(self.head).map_err(bad)?;
        if slot.is_none() {
            let (ring, head, regs) = (&mut self.ring, &mut self.head, self.regs);
            let mut got = Ok(None);
            until(|| {
                *head = regs.read64(amdvi::COMMAND_HEAD);
                got = ring.push(*head);
                got != Ok(None)
            });
            slot = got.map_err(bad)?;
        }
        let slot = slot.ok_or("command buffer stays full")?;
        let at = phys_to_virt(self.commands + slot) as *mut [u64; 2];
        // SAFETY: `slot` is a whole command inside the buffer's page, which
        // the unit does not read until the tail passes it.
        unsafe { at.write_volatile(words) };
        memory::flush(at as u64);
        if self.ring.tail() % (PAGE_SIZE / 4) == PAGE_SIZE / 8 {
            self.regs.write64(amdvi::COMMAND_TAIL, self.ring.tail());
        }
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
        if self.ring.tail() == 0 {
            // See `submit`: one more, that does no harm.
            self.submit(Command::DeviceEntry(0))?;
        }
        self.regs.write64(amdvi::COMMAND_TAIL, self.ring.tail());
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
