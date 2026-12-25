//! AMD-Vi units turned on with every requester ID's DMA blocked (Phase 1c,
//! step 1c4b2; design/drivers.md, "The IOMMU, from Phase 1").
//!
//! The units of a segment share one device table with an entry for each of
//! the 65,536 IDs, because an entry left out or not valid would let DMA
//! through. Interrupts are blocked by the same entries, but for sources with
//! an interrupt table: the I/O APICs from the start, other devices once
//! they are given an interrupt ([`Live::set_interrupt`], step 1c4b3).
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

use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use optimal_iommu::amdvi::build::{Tables, dma_half};
use optimal_iommu::amdvi::event::Event;
use optimal_iommu::amdvi::queue::{self, Command};
use optimal_iommu::amdvi::remap as entries;
use optimal_iommu::amdvi::table;
use optimal_iommu::amdvi::{self, Control, Enable, Status};
use optimal_iommu::domain::Domain;
use optimal_iommu::interrupt::Deliver;
use optimal_iommu::mem::Memory;
use optimal_iommu::ring::{self, Commands, Log};
use optimal_mm::PAGE_SIZE;

use super::memory::{self, Pages};
use super::remap::{self, IoApic};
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
    /// The device table in use, mapped.
    table: Mapped,
    /// Hands out domain IDs. A unit's own from here on: each has caches of
    /// its own.
    tables: Tables,
    /// Interrupts are blocked but for what [`Live::set_interrupt`] let
    /// through.
    interrupts: bool,
    /// Sources whose faults it no longer logs.
    silent: BTreeSet<u16>,
}

/// Build a segment's device table.
/// Interrupts of all but `ioapics` are blocked, or with `None` they pass.
pub fn tables(allowed: &mut [Allowed], ioapics: Option<&[&IoApic]>) -> Result<Tables, String> {
    const NO_MEMORY: &str = "no memory for its device table";
    let mut pages = Pages;
    let mut tables = Tables::new(&mut pages, ioapics.is_some()).ok_or(NO_MEMORY)?;
    for io in ioapics.unwrap_or_default() {
        let used = || io.pins.iter().filter_map(remap::interrupt);
        let nmi = used().any(|i| i.deliver == Deliver::Nmi);
        let table = tables
            .remap(&mut pages, io.source.id, nmi)
            .ok_or(NO_MEMORY)?;
        for (vector, entry) in used().filter_map(entries::entry) {
            entries::set(&mut pages, table, vector, entry);
        }
    }
    super::domains::allow_all(allowed, |ids, ranges| tables.allow(&mut pages, ids, ranges));
    Ok(tables)
}

/// A device table: the kernel's, or one the firmware left in use.
#[derive(Clone, Copy)]
struct Mapped {
    virt: u64,
    entries: u64,
}

impl Mapped {
    fn at(&self, id: u64, half: u64) -> u64 {
        assert!(id < self.entries);
        self.virt + id * table::ENTRY_BYTES + half * 16
    }
    fn half(&self, id: u64, half: u64) -> [u64; 2] {
        // SAFETY: half an entry of a table that is mapped for good.
        unsafe { (self.at(id, half) as *const [u64; 2]).read_volatile() }
    }
    /// Change half an entry the unit may be reading.
    fn put(&self, id: u64, half: u64, value: [u64; 2]) {
        let at = self.at(id, half);
        // SAFETY: as in `half`, and the table's memory is nobody else's.
        // The callers checked for the instruction.
        unsafe { cpu::store128(at as *mut [u64; 2], value) };
        memory::flush(at);
    }
}

/// The table of a unit that is on, if the kernel can rewrite it, with an
/// entry for each of `ioapics`.
fn inherited(info: &BootInfo, regs: Regs, ioapics: &[&IoApic]) -> Result<Mapped, String> {
    if Control::decode(regs.read64(amdvi::CONTROL)).unknown {
        return Err(
            "the unit uses features the kernel does not know, maybe a table in parts".into(),
        );
    }
    if !cpu::has_cmpxchg16b() {
        return Err("the CPU can't write half an entry at once".into());
    }
    let (phys, entries) = table::read_base_register(regs.read64(amdvi::DEVICE_TABLE));
    // The unit refuses IDs beyond the table, their interrupts too.
    if ioapics.iter().any(|io| u64::from(io.source.id) >= entries) {
        return Err("it is too short for an I/O APIC's ID".into());
    }
    #[cfg(feature = "ktest")]
    if super::dirt::kept_table() == Some(phys) {
        let virt = phys_to_virt(phys);
        return Ok(Mapped { virt, entries });
    }
    // Refuses anything the memory map does not say is reserved.
    let pages = entries * table::ENTRY_BYTES / PAGE_SIZE;
    match paging::map_mmio(info, phys, pages) {
        Ok(m) => Ok(Mapped {
            virt: m.address(),
            entries,
        }),
        Err(e) => Err(format!("{e:?}")),
    }
}

/// Turn a unit on, with the device table `table` ([`tables`] made
/// it: `tables`), or with that
/// table's contents if it is on already. `ioapics` as for that.
pub fn turn_on(
    info: &BootInfo,
    unit: &Unit,
    table: u64,
    tables: Tables,
    ioapics: Option<&[&IoApic]>,
    warnings: &mut Vec<String>,
) -> Result<Live, String> {
    let Some((regs, State::AmdVi { flags, .. })) = &unit.state else {
        return Err("its registers can't be used".into());
    };
    let regs = *regs;
    let control = regs.read64(amdvi::CONTROL);
    let old = if Control::decode(control).enabled {
        inherited(info, regs, ioapics.unwrap_or_default())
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
    let own = Mapped {
        virt: phys_to_virt(table::read_base_register(table).0),
        entries: table::ENTRIES,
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
        table: old.unwrap_or(own),
        tables,
        interrupts: ioapics.is_some(),
        silent: BTreeSet::new(),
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
        let beyond = live.rewrite(&old, &own)?;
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
    /// how many IDs `new` lets something through for that the old table has no entry for:
    /// the unit refuses those everything.
    ///
    /// The unit may read an entry half by half while it changes, and an
    /// entry that is not valid would let DMA through. So both halves, each
    /// whole in itself, first block, and then the interrupt half and the
    /// DMA half get their new values, with the unit told to forget the entry
    /// in between (design/drivers.md, "Multi-word entries"). The few IDs
    /// with something to let through go first, to be without it for as short
    /// as possible.
    fn rewrite(&mut self, old: &Mapped, new: &Mapped) -> Result<usize, String> {
        let dma = self.tables.blocked();
        let interrupts = Tables::other_half(self.interrupts);
        let (given, beyond): (Vec<u64>, Vec<u64>) = (0..table::ENTRIES)
            .filter(|id| (new.half(*id, 0), new.half(*id, 1)) != (dma, interrupts))
            .partition(|id| *id < old.entries);
        let rest: Vec<u64> = (0..old.entries).filter(|id| !given.contains(id)).collect();
        for ids in [&given, &rest] {
            for id in ids {
                old.put(*id, 0, dma);
                old.put(*id, 1, interrupts);
            }
            self.forget_entries(ids)?;
            for half in [1, 0] {
                ids.iter()
                    .for_each(|id| old.put(*id, half, new.half(*id, half)));
                self.forget_entries(ids)?;
            }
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

    /// Are interrupts blocked but for what the kernel let through?
    pub fn remaps(&self) -> bool {
        self.interrupts
    }

    /// Let a source raise `vector`, by the interrupt table entry `entry`, or
    /// no longer, under each of the `ids` its messages may carry. An ID gets
    /// a table when it is first given an interrupt.
    pub fn set_interrupt(
        &mut self,
        ids: &[u16],
        vector: u8,
        entry: Option<u32>,
    ) -> Result<(), String> {
        for id in ids {
            let row = u64::from(*id);
            if row >= self.table.entries {
                return Err(format!("the device table has no entry for ID {id:#x}"));
            }
            let table = match (entries::table_of(self.table.half(row, 1)), entry) {
                (Some(t), _) => t,
                (None, None) => continue,
                (None, Some(_)) => {
                    if !cpu::has_cmpxchg16b() {
                        return Err("the CPU can't write half an entry at once".into());
                    }
                    let t = Pages.page().ok_or("no memory for an interrupt table")?;
                    let half = entries::device_half(t, false).ok_or("table out of reach")?;
                    // The other half stays as it is, so this one write is
                    // the whole change.
                    self.table.put(row, 1, half);
                    self.submit(Command::DeviceEntry(*id))?;
                    t
                }
            };
            entries::set(&mut Pages, table, vector, entry.unwrap_or(0));
            self.submit(Command::Interrupts(*id))?;
        }
        self.wait()
    }

    /// Forget every cached entry and translation, one by one: there is a
    /// command for all of it, but not every unit has it, and the bit that
    /// says so is unconfirmed ([`amdvi::Features`]).
    fn forget_all(&mut self) -> Result<(), String> {
        for id in 0..=u16::MAX {
            self.submit(Command::DeviceEntry(id))?;
            self.submit(Command::Interrupts(id))?;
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

    /// Block a source for good, and log no more of its faults.
    pub fn silence(&mut self, source: u16) -> Result<(), String> {
        self.silent.insert(source);
        let [low, high] = self.tables.blocked();
        self.set_dma(source, [low, high | table::DMA_SILENT])?;
        let row = u64::from(source);
        let [low, high] = self.table.half(row, 1);
        let quiet = [low | table::INTERRUPTS_SILENT, high];
        self.table.put(row, 1, quiet);
        self.forget_entries(&[row])
    }

    /// Between blocked and one domain a single write of the entry's DMA half
    /// is the whole change.
    fn set_dma(&mut self, source: u16, half: [u64; 2]) -> Result<(), String> {
        let row = u64::from(source);
        if row >= self.table.entries {
            return Err(format!("the device table has no entry for ID {source:#x}"));
        }
        if !cpu::has_cmpxchg16b() {
            return Err("the CPU can't write half an entry at once".into());
        }
        let old = self.table.half(row, 0)[1] as u16;
        self.table.put(row, 0, half);
        self.submit(Command::DeviceEntry(source))?;
        self.submit(Command::Domain(old))?;
        self.wait()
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

/// Devices in and out of domains ([`super::domains`]).
#[cfg_attr(
    not(feature = "ktest"),
    expect(dead_code, reason = "first used outside tests by drivers")
)]
impl Live {
    pub fn domain(&mut self) -> Result<Domain, String> {
        let domain = self.tables.domain(&mut Pages);
        domain.map_err(|e| format!("no domain for it: {e:?}"))
    }

    /// Put a blocked source in a domain.
    pub fn attach(&mut self, source: u16, domain: &Domain) -> Result<(), String> {
        self.set_dma(source, dma_half(domain))
    }

    /// Block a source again.
    pub fn detach(&mut self, source: u16) -> Result<(), String> {
        if self.silent.contains(&source) {
            return Ok(());
        }
        self.set_dma(source, self.tables.blocked())
    }

    /// Forget a domain's translations, and wait for the requests using them.
    /// Also after pages were only added: some units remember that nothing
    /// was there.
    pub fn forget_domain(&mut self, domain: u16) -> Result<(), String> {
        self.submit(Command::Domain(domain))?;
        self.wait()
    }
}
