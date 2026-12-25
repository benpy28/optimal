//! What a device that keeps being refused can do to the kernel is make it
//! busy with faults (step 1c7; design/drivers.md, "Fault storms").
//!
//! - One requester ID past 100 faults in a second (`optimal_iommu::storm`)
//!   is stopped until the next boot: bus mastering off on the devices that
//!   can carry it, blocked in the unit whatever it was given, and the unit
//!   told to record no more of its faults.
//! - A unit past 1,000 in a second, whoever they are from, raises no
//!   interrupt for them any more. The kernel looks at it every millisecond
//!   instead, until a whole second has stayed under that.
//!
//! An Intel unit raises an interrupt for a fault. It is masked by its own
//! handler and unmasked once the idle loop has read the records, so there
//! is one interrupt for each look, not for each fault. AMD units have one
//! too, not used yet, and so has any unit whose message can't name the boot
//! CPU: those are looked at once a second.

#![allow(
    clippy::indexing_slicing,
    reason = "older than the rule: each is a check that stops the kernel"
)]

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use optimal_apic::{msi, vectors};
use optimal_iommu::cover::Source;
use optimal_iommu::vtd;

use super::{BLOCKING, Blocked, LOGGED, Regs, State, get, id_name, requesters};
use crate::arch::idt::InterruptFrame;
use crate::irq;

/// How often a flooded unit is looked at, and one that raises no interrupt.
const FLOODED_NS: u64 = 1_000_000;
const SILENT_NS: u64 = 1_000_000_000;

/// The units raise interrupts.
static TELLS: AtomicBool = AtomicBool::new(false);
/// One did, since the last look.
static NEWS: AtomicBool = AtomicBool::new(false);

/// The registers of the Intel units that are on.
fn intel_units() -> impl Iterator<Item = (usize, Regs)> {
    let on = BLOCKING.get().map_or(&[][..], |b| &b.units);
    let units = get().units.iter().zip(on).enumerate();
    units.filter_map(|(n, (u, on))| match (&u.state, on) {
        (Some((regs, State::Vtd { .. })), Some(_)) => Some((n, *regs)),
        _ => None,
    })
}

fn mask(regs: Regs, masked: bool) {
    let v = if masked {
        vtd::FAULT_INTERRUPT_MASKED
    } else {
        0
    };
    regs.write32(vtd::FAULT_CONTROL, v);
}

fn interrupt(_: &mut InterruptFrame) {
    // Every unit sends the same message.
    intel_units().for_each(|(_, regs)| mask(regs, true));
    NEWS.store(true, Ordering::SeqCst);
}

/// After the units are on and their first faults are read.
pub fn init() {
    let Some(c) = irq::controllers() else { return };
    if intel_units().next().is_none() {
        return;
    }
    // It goes straight to the CPU: a unit does not remap its own.
    let message = msi::fixed_edge(c.lapic_id, vectors::IOMMU_FAULT);
    let taken = || irq::try_set_handler(vectors::IOMMU_FAULT, interrupt);
    let Some(message) = message.ok().filter(|_| taken()) else {
        crate::println!("iommu: faults raise no interrupt; looking once a second");
        return;
    };
    for (_, regs) in intel_units() {
        regs.write32(vtd::FAULT_DATA, message.data);
        regs.write32(vtd::FAULT_ADDRESS, message.address);
        regs.write32(vtd::FAULT_ADDRESS_UPPER, 0);
    }
    TELLS.store(true, Ordering::SeqCst);
    super::poll_faults();
}

/// Before the records are read: news from here on is new.
pub(super) fn looking() {
    NEWS.store(false, Ordering::SeqCst);
}

/// After unit `n`'s records are read.
pub(super) fn watch(n: usize, u: &mut Blocked, now: u64) {
    let flooded = u.meter.flooded(now);
    if flooded && !u.flooded {
        u.floods += 1;
        if u.floods <= LOGGED {
            crate::println!(
                "iommu {n}: more than 1000 faults in a second; looking every millisecond"
            );
        }
    } else if u.flooded && !flooded && u.floods <= LOGGED {
        crate::println!("iommu {n}: under 1000 faults in a second again");
    }
    u.flooded = flooded;
    if TELLS.load(Ordering::SeqCst)
        && let Some((_, regs)) = intel_units().find(|(m, _)| *m == n)
    {
        // What came since the records were read is told as soon as this is
        // written.
        mask(regs, flooded);
    }
}

/// The unit no longer records what `source` does, or `failed` to be told so.
/// Stop the devices that can carry that ID.
pub(super) fn stop(n: usize, source: u16, failed: Option<String>) {
    let segment = get().units[n].segment;
    let pci = crate::pci::get();
    let mut stopped = Vec::new();
    for (s, f) in pci.functions() {
        let id = f.bdf.routing_id();
        // A bridge has to go on for the others below it.
        if s == segment
            && f.bridge.is_none()
            && requesters(Source { segment, id }).contains(&source)
            && crate::dma::buffer::bus_mastering(s, f.bdf, false)
        {
            stopped.push(crate::pci::bdf_name(s, f.bdf));
        }
    }
    let quiet = BLOCKING.get().and_then(|b| b.units[n].as_ref()).map(|u| {
        let u = u.lock();
        let q = u.meter.quiet().find(|q| q.source == source).copied();
        (u.meter.quiet().count() as u64, q)
    });
    let Some((count, Some(q))) = quiet else {
        return;
    };
    if count > LOGGED {
        return;
    }
    let who = match &stopped[..] {
        [] => String::from("no device known to use that ID"),
        some => format!("stopped {}", some.join(" ")),
    };
    crate::println!(
        "iommu {n}: {} caused {} faults, more than 100 in a second; blocked and not recorded since {} ms; {who}",
        id_name(source),
        q.faults,
        q.since / 1_000_000
    );
    if let Some(why) = failed {
        crate::println!("iommu {n}: warning: {why}");
    }
    if count == LOGGED {
        crate::println!("iommu {n}: further ones are not named");
    }
}

/// Did `source` cause a storm in unit `n`?
pub(super) fn silenced(n: usize, source: u16) -> bool {
    let unit = BLOCKING.get().and_then(|b| b.units.get(n)?.as_ref());
    unit.is_some_and(|u| u.lock().meter.quiet().any(|q| q.source == source))
}

/// With interrupts off, before the idle loop halts: false if there are
/// faults to read. Sees to it that the CPU wakes for the next look.
pub fn rest() -> bool {
    if NEWS.load(Ordering::SeqCst) {
        return false;
    }
    let Some(b) = BLOCKING.get() else { return true };
    let mut next = None;
    for u in b.units.iter().flatten() {
        let every = if u.lock().flooded {
            FLOODED_NS
        } else if !TELLS.load(Ordering::SeqCst) {
            SILENT_NS
        } else {
            continue;
        };
        next = Some(next.map_or(every, |n: u64| n.min(every)));
    }
    if let Some(ns) = next {
        crate::timer::arm_at(crate::clock::now_ns() + ns);
    }
    true
}
