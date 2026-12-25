//! Intel VT-d units turned on with everything blocked (Phase 1c, step
//! 1c4b2; design/drivers.md, "The IOMMU, from Phase 1").
//!
//! Each unit gets a root table with nothing present, so every request a
//! device makes is refused and recorded, but for the devices
//! `super::allowed` names. Then its interrupts go through a table of the
//! kernel's too ([`Live::remap`], step 1c4b3).
//!
//! A unit the firmware left on stays on while it is taken over: it is
//! pointed at the kernel's root table, in the format its old one had
//! (that can't change while it is on), and then told to forget everything.
//! Interrupt remapping it left on gets the kernel's table the same way.

#![allow(
    clippy::expect_used,
    reason = "older than the rule: each is a check that stops the kernel"
)]

use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use optimal_iommu::domain::Domain;
use optimal_iommu::interrupt::Interrupt;
use optimal_iommu::ring::Commands;
use optimal_iommu::vtd::build::{self, Tables};
use optimal_iommu::vtd::fault::{self, Fault};
use optimal_iommu::vtd::queue::{self, Invalidate, Scope, Width};
use optimal_iommu::vtd::remap::{self as entries, Sender, Table};
use optimal_iommu::vtd::table::{Mode, read_root_register};
use optimal_iommu::vtd::{self, Command};
use optimal_mm::PAGE_SIZE;

use super::memory::{Pages, flush};
use super::remap::{self, IoApic};
use super::{Allowed, Regs, State, Unit, until};
use crate::irq;
use crate::mm::frames::phys_to_virt;

/// A unit that is on.
pub struct Live {
    regs: Regs,
    caps: vtd::Caps,
    tables: Tables,
    queue: Queue,
    /// Interrupts go through this.
    interrupts: Option<Table>,
    /// Sources whose faults it no longer records.
    silent: BTreeSet<u16>,
}

/// The interrupt table: 4,096 entries, 64 KiB. That is every pin of dozens
/// of I/O APICs, and 16 messages each for over 200 devices.
const TABLE_ORDER: u8 = 12;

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
    super::domains::allow_all(allowed, |ids, ranges| tables.allow(&mut pages, ids, ranges));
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
    let mut live = Live {
        regs,
        caps,
        tables,
        queue,
        interrupts: None,
        silent: BTreeSet::new(),
    };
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
        // SAFETY: `slot` is a whole descriptor inside the queue's page, which
        // the unit does not read until the tail passes it.
        unsafe { at.cast::<[u64; 2]>().write_volatile(words) };
        if self.width == Width::Wide {
            // SAFETY: as above; a wide descriptor has 4 words.
            unsafe {
                at.cast::<[u64; 4]>()
                    .write_volatile([words[0], words[1], 0, 0])
            };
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
    /// Send interrupts through a table that lets the pins of `ioapics`
    /// through and nothing else, with 32-bit APIC IDs if `wide` and the unit
    /// has them. Returns the first entry of each I/O APIC, by MADT index.
    ///
    /// With `None`, or if the unit can't, or on an error, interrupts pass,
    /// also if firmware had this on: its table knows none of the kernel's.
    pub fn remap(
        &mut self,
        ioapics: Option<&[&IoApic]>,
        wide: bool,
    ) -> Result<Vec<(usize, u16)>, String> {
        let c = irq::controllers();
        let Some(ioapics) = ioapics.filter(|_| self.caps.interrupt_remapping) else {
            return self.stop_remapping().map(|()| Vec::new());
        };
        let of_all = |f: &dyn Fn(&IoApic, &irq::Controllers)| {
            // Without controllers there are no I/O APICs either.
            ioapics
                .iter()
                .for_each(|io| f(io, c.expect("interrupts are on")));
        };
        of_all(&|io, c| irq::mask_pins(c, io.index));
        match self.start_remapping(ioapics, wide && self.caps.x2apic) {
            Ok(first) => {
                for (io, (_, first)) in ioapics.iter().zip(&first) {
                    irq::restore_pins(c.expect("interrupts are on"), io.index, Some(*first));
                }
                Ok(first)
            }
            Err(e) => {
                self.interrupts = None;
                let stopped = self.stop_remapping();
                of_all(&|io, c| irq::restore_pins(c, io.index, None));
                Err(match stopped {
                    Ok(()) => e,
                    Err(s) => format!("{e}; and {s}"),
                })
            }
        }
    }

    fn stop_remapping(&mut self) -> Result<(), String> {
        let now = vtd::Status::decode(self.regs.read32(vtd::GLOBAL_STATUS));
        if now.interrupt_remapping {
            command(self.regs, Command::DisableRemapping)?;
        }
        Ok(())
    }

    fn start_remapping(
        &mut self,
        ioapics: &[&IoApic],
        wide: bool,
    ) -> Result<Vec<(usize, u16)>, String> {
        let regs = self.regs;
        // Zeroed, so every entry blocks.
        let bytes = entries::ENTRY_BYTES << TABLE_ORDER;
        let phys = super::memory::zeroed((bytes / PAGE_SIZE).ilog2() as usize)
            .ok_or("no memory for its interrupt table")?;
        let count: usize = ioapics.iter().map(|io| io.pins.len()).sum();
        let table = Table::new(phys, TABLE_ORDER, wide, count as u32)
            .ok_or("its interrupt table can't hold every pin")?;
        let mut first = Vec::new();
        let mut index = 0;
        for io in ioapics {
            first.push((io.index, index));
            for pin in &io.pins {
                if let Some(i) = remap::interrupt(pin) {
                    let e = entries::entry(i, Sender::Id(io.source.id), wide)
                        .ok_or("no entry can hold a pin's interrupt")?;
                    table.fill(&mut Pages, index, e);
                }
                index += 1;
            }
        }
        let register = table.register().ok_or("interrupt table out of reach")?;
        let left = vtd::Status::decode(regs.read32(vtd::GLOBAL_STATUS));
        // Whether the format of the entries may change while they are in
        // use is not something to try out: then it is off for a moment. No
        // device can send an interrupt now (bus mastering is off).
        if left.interrupt_remapping && entries::extended(regs.read64(vtd::INTERRUPT_TABLE)) != wide
        {
            self.stop_remapping()?;
        }
        self.flush_writes()?;
        regs.write64(vtd::INTERRUPT_TABLE, register);
        command(regs, Command::SetInterruptTable)?;
        self.queue.submit(regs, Invalidate::Interrupts)?;
        self.queue.wait(regs)?;
        command(regs, Command::BlockCompatibility)?;
        command(regs, Command::EnableRemapping)?;
        // Never claim protection that is not there.
        let now = vtd::Status::decode(regs.read32(vtd::GLOBAL_STATUS));
        if !now.interrupt_remapping || now.compatibility_interrupts {
            return Err(format!("it did not take its settings ({now:?})"));
        }
        self.interrupts = Some(table);
        Ok(first)
    }

    /// Let what was written to tables reach memory.
    fn flush_writes(&self) -> Result<(), String> {
        if self.caps.write_buffer_flush {
            command(self.regs, Command::FlushWriteBuffer)?;
        }
        Ok(())
    }

    pub fn remaps(&self) -> bool {
        self.interrupts.is_some()
    }

    /// Can its interrupts go to 32-bit APIC IDs?
    pub fn wide_ids(&self) -> bool {
        self.interrupts.as_ref().is_some_and(|t| t.extended())
    }

    /// An entry no pin or message has.
    pub fn free_interrupt(&self) -> Option<u16> {
        self.interrupts.as_ref()?.free(&Pages)
    }

    /// Make entry `index` let `sender` raise `to`, or nothing. The entry is
    /// blocked, and forgotten by the unit, before it changes.
    pub fn set_interrupt(
        &mut self,
        index: u16,
        to: Option<Interrupt>,
        sender: Sender,
    ) -> Result<(), String> {
        let table = self.interrupts.as_ref().ok_or("it remaps nothing")?;
        let new = to
            .map(|i| entries::entry(i, sender, table.extended()).ok_or("no entry can hold it"))
            .transpose()?;
        table.block(&mut Pages, index);
        self.forget_interrupt(index)?;
        if let (Some(new), Some(table)) = (new, &self.interrupts) {
            table.fill(&mut Pages, index, new);
            // Units with caching mode remember blocked entries too.
            self.forget_interrupt(index)?;
        }
        Ok(())
    }

    fn forget_interrupt(&mut self, index: u16) -> Result<(), String> {
        self.flush_writes()?;
        self.queue.submit(self.regs, Invalidate::Interrupt(index))?;
        self.queue.wait(self.regs)
    }

    /// Is it still translating?
    #[cfg(feature = "ktest")]
    pub fn on(&self) -> bool {
        vtd::Status::decode(self.regs.read32(vtd::GLOBAL_STATUS)).translation
    }

    /// Forget who is in which domain. All of it: this is rare, and what a
    /// unit tags the entries it cached with depends on its mode.
    fn forget_sources(&mut self) -> Result<(), String> {
        self.flush_writes()?;
        self.queue
            .submit(self.regs, Invalidate::Contexts(Scope::All))?;
        if self.tables.mode() == Mode::Scalable {
            self.queue
                .submit(self.regs, Invalidate::Pasids(Scope::All))?;
        }
        self.queue
            .submit(self.regs, Invalidate::Translations(Scope::All))?;
        self.queue.wait(self.regs)
    }

    /// Block a source for good, and record no more of its DMA faults.
    pub fn silence(&mut self, source: u16) -> Result<(), String> {
        self.silent.insert(source);
        let done = self.tables.silence(&mut Pages, source);
        done.map_err(|e| format!("its faults are still recorded: {e:?}"))?;
        self.forget_sources()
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
    pub fn attach(&mut self, source: u16, domain: &mut Domain) -> Result<(), String> {
        let done = self.tables.attach(&mut Pages, source, domain);
        done.map_err(|e| format!("can't be put in a domain: {e:?}"))?;
        self.forget_sources()
    }

    /// Block a source again.
    pub fn detach(&mut self, source: u16) -> Result<(), String> {
        if self.silent.contains(&source) {
            return Ok(());
        }
        let done = self.tables.detach(&mut Pages, source);
        done.map_err(|e| format!("can't be blocked: {e:?}"))?;
        self.forget_sources()
    }

    /// Forget a domain's translations, and wait for the requests using them.
    /// `only_added`: pages were mapped where nothing was, which only units
    /// with caching mode remember.
    pub fn forget_domain(&mut self, domain: u16, only_added: bool) -> Result<(), String> {
        self.flush_writes()?;
        if only_added && !self.caps.caching_mode {
            return Ok(());
        }
        let scope = Scope::Domain(domain);
        self.queue
            .submit(self.regs, Invalidate::Translations(scope))?;
        self.queue.wait(self.regs)
    }
}
