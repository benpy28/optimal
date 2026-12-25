//! Interrupt remapping (Phase 1c, step 1c4b3; design/drivers.md, "The
//! IOMMU, from Phase 1"): every interrupt message goes through the unit
//! that handles its sender, which lets through only what the kernel gave
//! that sender, so a device can't raise an interrupt that is not its own.
//!
//! - Intel: a unit has one table. A message names an entry, and the entry
//!   says who may use it and what it raises. Each I/O APIC pin has an entry
//!   for good, the first ones of the table; messages from devices get one
//!   when they are claimed. Messages in the old format are blocked.
//! - AMD: each source has a table of its own, with an entry per vector. The
//!   messages stay the same.
//!
//! All I/O APICs have to be covered: the firmware's table names the ID each
//! one's messages carry, and without it they would be blocked, the keyboard
//! and the timer with them. If it leaves one out, nothing is remapped, and
//! the boot log says so. A HPET it leaves out just can't send messages.
//!
//! This runs before the timer is set up, so no pin or message is in use yet
//! but NMIs the firmware wired to a pin, which are masked for a moment.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use optimal_apic::base::Mode;
use optimal_apic::ioapic::{Delivery, Redirection};
use optimal_apic::msi::{self, Message};
use optimal_apic::plan::IoApicStatus;
use optimal_apic::vectors;
use optimal_iommu::amdvi;
use optimal_iommu::cover::{self, By, Interrupter, Source};
use optimal_iommu::interrupt::{Deliver, Interrupt};
use optimal_iommu::vtd::remap as vtd;

use super::{BLOCKING, Blocked, Kind, Live, get, requesters};
use crate::irq;
use crate::sync::IrqSpinLock;

/// An I/O APIC in use.
pub struct IoApic {
    /// MADT index.
    pub index: usize,
    pub unit: usize,
    /// The ID its messages carry.
    pub source: Source,
    /// The plan's entry of each pin.
    pub pins: Vec<Redirection>,
}

/// What a pin's entry raises; `None` if nothing uses the pin.
pub fn interrupt(e: &Redirection) -> Option<Interrupt> {
    let deliver = match e.delivery {
        Delivery::Nmi => Deliver::Nmi,
        Delivery::Fixed if e.vector != vectors::UNROUTED => Deliver::Fixed(e.vector),
        _ => return None,
    };
    Some(Interrupt {
        deliver,
        level: e.level,
        apic_id: e.destination.into(),
    })
}

/// Every I/O APIC the kernel uses, or why interrupts can't be remapped.
pub fn ioapics() -> Result<Vec<IoApic>, String> {
    let Some(c) = irq::controllers() else {
        // Interrupts are off: then all of them can be blocked.
        return Ok(Vec::new());
    };
    let i = get();
    let used = |io: &&(usize, _)| {
        let (_, io): &(usize, &optimal_apic::plan::IoApicPlan) = io;
        io.status == IoApicStatus::Used
    };
    let all: Vec<_> = c.plan.ioapics.iter().enumerate().collect();
    all.iter()
        .filter(used)
        .map(|(index, io)| {
            let scope = i.cover.ioapics.iter().find(|a| a.handle == io.id);
            let a = scope.ok_or_else(|| {
                format!("the firmware's table names no unit for I/O APIC {index}")
            })?;
            let pins = c.plan.table(*index);
            for e in pins.iter().filter_map(interrupt) {
                let sender = vtd::Sender::Id(a.source.id);
                if vtd::entry(e, sender, false).is_none() {
                    return Err(format!("I/O APIC {index} can't name CPU {}", e.apic_id));
                }
            }
            Ok(IoApic {
                index: *index,
                unit: a.unit,
                source: a.source,
                pins,
            })
        })
        .collect()
}

/// Does the kernel use 32-bit APIC IDs? Only then may a unit's table hold
/// them.
pub fn x2apic() -> bool {
    irq::controllers().is_some_and(|c| c.mode == Mode::X2Apic)
}

/// Where a device's message goes through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// Straight to the CPU: nothing remaps it.
    Direct,
    /// Entry `index` of an Intel unit's table.
    Entry { unit: usize, index: u16 },
    /// The sender's own table on an AMD unit.
    Vector { unit: usize, sender: Sender },
}

/// Who sends messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sender {
    /// An HPET, by the number in its ACPI table.
    Hpet(u8),
    /// A PCI function.
    #[cfg_attr(
        not(feature = "ktest"),
        expect(dead_code, reason = "first used outside tests by PCI drivers")
    )]
    Function(Source),
}

impl Sender {
    /// The unit that handles it, `None` if none does, and on Intel what its
    /// messages have to carry.
    fn unit(self) -> Option<(usize, vtd::Sender)> {
        let cover = &get().cover;
        match self {
            Sender::Hpet(number) => {
                let h = hpets(number).next()?;
                Some((h.unit, vtd::Sender::Id(h.source.id)))
            }
            Sender::Function(source) => {
                let &(_, By::Unit(unit)) = cover.functions.iter().find(|f| f.0 == source)? else {
                    return None;
                };
                let pci = crate::pci::get();
                let segment = pci.segments.iter().find(|s| s.number == source.segment)?;
                Some((unit, cover::sender(&segment.scan.functions, source.id)))
            }
        }
    }

    /// Every ID its messages may carry.
    pub fn ids(self) -> Vec<u16> {
        match self {
            Sender::Hpet(number) => hpets(number).map(|h| h.source.id).collect(),
            Sender::Function(source) => requesters(source),
        }
    }
}

/// What the firmware's table says of the HPET with this number.
fn hpets(number: u8) -> impl Iterator<Item = Interrupter> {
    let all = get().cover.hpets.iter().copied();
    #[cfg(feature = "ktest")]
    let all = all.chain(super::edu::as_hpet());
    all.filter(move |h| h.handle == number)
}

/// A unit that is on.
fn unit(n: usize) -> Option<&'static IrqSpinLock<Blocked>> {
    BLOCKING.get()?.units.get(n)?.as_ref()
}

/// Where the interrupt remapping entry of an I/O APIC's pin is, if the pin
/// has to name it (Intel).
pub fn pin_index(ioapic: usize, pin: u8) -> Option<u16> {
    let pins = &BLOCKING.get()?.pins;
    let (_, first) = pins.iter().find(|p| p.0 == ioapic)?;
    Some(first + u16::from(pin))
}

/// Let a masked I/O APIC pin raise what `to` says, and no longer what
/// `from` did.
pub fn change_pin(
    ioapic: usize,
    pin: u8,
    from: Redirection,
    to: Redirection,
) -> Result<(), String> {
    let (from, to) = (interrupt(&from), interrupt(&to));
    let Some(b) = BLOCKING.get() else {
        return Ok(());
    };
    let Some(io) = b.ioapics.iter().find(|io| io.index == ioapic) else {
        return Ok(());
    };
    let Some(unit) = unit(io.unit) else {
        return Ok(());
    };
    if from == to {
        return Ok(());
    }
    match &mut unit.lock().live {
        Live::Intel(l) => match pin_index(ioapic, pin) {
            Some(index) => l.set_interrupt(index, to, vtd::Sender::Id(io.source.id)),
            None => Ok(()),
        },
        Live::Amd(l) if l.remaps() => {
            let ids = [io.source.id];
            if let Some((vector, _)) = from.and_then(amdvi::remap::entry) {
                l.set_interrupt(&ids, vector, None)?;
            }
            match to {
                Some(i) => {
                    let (vector, entry) = amdvi::remap::entry(i).ok_or("no entry can hold it")?;
                    l.set_interrupt(&ids, vector, Some(entry))
                }
                None => Ok(()),
            }
        }
        Live::Amd(_) => Ok(()),
    }
}

/// Let `sender` raise `vector` on the CPU with this APIC ID: the message it
/// has to send, and the route to give back with [`unroute_msi`].
pub fn route_msi(sender: Sender, vector: u8, apic_id: u32) -> Result<(Message, Route), String> {
    let plain = || msi::fixed_edge(apic_id, vector).map_err(|e| format!("{e:?}"));
    let i = Interrupt {
        deliver: Deliver::Fixed(vector),
        level: false,
        apic_id,
    };
    let remapping = BLOCKING.get().is_some_and(|b| b.remapping() > 0);
    let Some((n, carries)) = sender.unit() else {
        if let (true, Sender::Hpet(number)) = (remapping, sender) {
            return Err(format!(
                "the firmware's table names no unit for HPET {number}"
            ));
        }
        // No unit sees what it sends.
        return Ok((plain()?, Route::Direct));
    };
    let Some(unit) = unit(n) else {
        return Ok((plain()?, Route::Direct));
    };
    match &mut unit.lock().live {
        Live::Intel(l) if l.remaps() => {
            let index = l.free_interrupt().ok_or("the unit's table is full")?;
            l.set_interrupt(index, Some(i), carries)?;
            Ok((msi::remappable(index), Route::Entry { unit: n, index }))
        }
        Live::Amd(l) if l.remaps() => {
            let message = plain()?;
            let (_, entry) = amdvi::remap::entry(i).ok_or("no entry can hold it")?;
            l.set_interrupt(&sender.ids(), vector, Some(entry))?;
            Ok((message, Route::Vector { unit: n, sender }))
        }
        _ => Ok((plain()?, Route::Direct)),
    }
}

/// Block it again.
pub fn unroute_msi(route: Route, vector: u8) -> Result<(), String> {
    let (Route::Entry { unit: n, .. } | Route::Vector { unit: n, .. }) = route else {
        return Ok(());
    };
    let unit = unit(n).ok_or("the unit is gone")?;
    match (&mut unit.lock().live, route) {
        (Live::Intel(l), Route::Entry { index, .. }) => {
            l.set_interrupt(index, None, vtd::Sender::Id(0))
        }
        (Live::Amd(l), Route::Vector { sender, .. }) => {
            l.set_interrupt(&sender.ids(), vector, None)
        }
        _ => Err("not this unit's".into()),
    }
}

/// After the units' own lines: what happens to interrupts.
pub fn report() {
    let (i, Some(b)) = (get(), BLOCKING.get()) else {
        return;
    };
    if i.kind == Kind::None {
        return;
    }
    let on = b.remapping();
    if on == 0 {
        crate::println!(
            "iommu: interrupts not remapped ({}), so any device can raise any interrupt",
            b.not_remapped.as_deref().unwrap_or("no unit can")
        );
        return;
    }
    let pins: usize = b
        .ioapics
        .iter()
        .filter(|io| b.remaps(io.unit))
        .map(|io| io.pins.iter().filter_map(interrupt).count())
        .sum();
    let wide = b.units.iter().flatten().any(|u| match &u.lock().live {
        Live::Intel(l) => l.wide_ids(),
        Live::Amd(_) => false,
    });
    crate::println!(
        "iommu: remapping interrupts with {on} of {} units; {pins} I/O APIC pins let through; {}-bit APIC IDs",
        b.units.len(),
        if wide { 32 } else { 8 }
    );
}
