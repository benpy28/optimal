//! Hotplug ports on machines where no IOMMU stands between a device and
//! memory (step 1c6; design/drivers.md, "D2"). The kernel can't look into a
//! device, so it goes by when it came:
//!
//! - What was in a hotplug-capable port's slot at boot may do DMA for its
//!   driver. Once the slot's contents change, the port's Bus Master Enable
//!   (BME) goes off and stays off until the next boot, whatever is plugged
//!   in: a bridge with BME clear passes no requests up. The port remembers
//!   a change itself, so one is seen however late the kernel looks.
//! - Below an external port nothing ever may. Which ports are external only
//!   the firmware's AML says, and there is no interpreter for it yet. Until
//!   there is, every hotplug-capable port counts as external if the AML
//!   marks any port so (`optimal_acpi::external`).
//!
//! A port whose device a unit covers is left alone: the unit is what holds
//! that back.
//!
//! [`poll`] looks at the ports before and after a claim turns DMA on, and
//! whenever the idle loop wakes. Between a swap and the next look a new
//! device could use a port that is on.

use alloc::string::String;
use alloc::vec::Vec;

use optimal_iommu::cover::Source;
use optimal_pci::addr::Bdf;
use optimal_pci::scan::Function;
use optimal_pci::slot;

use super::buffer::bus_mastering;
use crate::pci::{Pci, bdf_name};
use crate::sync::{IrqSpinLock, Once, order};

/// Why nothing below a port may do DMA.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closed {
    /// It may lead out of the case.
    External,
    /// Something was removed or added since boot.
    Changed,
}

impl Closed {
    fn why(self) -> &'static str {
        match self {
            Closed::External => "it may lead out of the case",
            Closed::Changed => "its slot changed since boot",
        }
    }
}

struct Port {
    segment: u16,
    bdf: Bdf,
    /// Slot control and status.
    slot: u16,
    closed: Option<Closed>,
    /// Told to stop, and it did not.
    stuck: bool,
}

/// Locked before nothing else but configuration space.
static PORTS: Once<IrqSpinLock<Vec<Port>>> = Once::new();

impl Port {
    fn close(&mut self, why: Closed) {
        self.closed = Some(why);
        self.stuck = !bus_mastering(self.segment, self.bdf, false);
    }

    fn line(&self) -> String {
        let name = bdf_name(self.segment, self.bdf);
        let why = self.closed.map_or("", Closed::why);
        let how = if self.stuck {
            "warning: it does not turn off its bus mastering"
        } else {
            "no DMA from below it until the next boot"
        };
        alloc::format!("dma: port {name} closed: {why}; {how}")
    }
}

/// After the units are on, and before any driver.
pub fn init(pci: &Pci) {
    let external = match crate::acpi::get() {
        Ok(a) => a
            .tables
            .iter()
            .filter(|t| matches!(&t.signature, b"DSDT" | b"SSDT" | b"PSDT"))
            .any(|t| optimal_acpi::external::marked(&t.bytes)),
        // Nothing is known about any port.
        Err(_) => true,
    };
    let mut ports = Vec::new();
    for (segment, f) in pci.functions() {
        let Some(slot) = slot::hotplug(f, |o| pci.read(segment, f.bdf, o)) else {
            continue;
        };
        let source = Source {
            segment,
            id: f.bdf.routing_id(),
        };
        if !matches!(crate::iommu::domains::unit_of(source), Ok(None)) {
            continue;
        }
        let mut port = Port {
            segment,
            bdf: f.bdf,
            slot,
            closed: None,
            stuck: false,
        };
        // From here on the port remembers. What is there now has to be what
        // the scan found.
        pci.clear_slot_changes(segment, f.bdf, slot);
        let same = |(s, g): (u16, &Function)| {
            s != segment || !f.leads_to(g.bdf.bus()) || pci.is_still(segment, g)
        };
        if external {
            port.close(Closed::External);
        } else if !pci.functions().all(same) {
            port.close(Closed::Changed);
        }
        ports.push(port);
    }
    let closed = ports.iter().filter(|p| p.closed.is_some());
    for p in closed.clone() {
        crate::println!("{}", p.line());
    }
    if !ports.is_empty() {
        crate::println!(
            "dma: {} hotplug ports without an IOMMU, {} closed; the others close when what is in them changes",
            ports.len(),
            closed.count()
        );
    }
    PORTS.set(IrqSpinLock::new(order::DMA_PORTS, ports));
}

/// Close the ports whose slots changed since the last look.
pub fn poll() {
    let Some(ports) = PORTS.get() else { return };
    let pci = crate::pci::get();
    let mut news = Vec::new();
    for p in ports.lock().iter_mut().filter(|p| p.closed.is_none()) {
        // One that doesn't answer is below another that changed.
        if slot::changed(pci.read(p.segment, p.bdf, p.slot)) == Some(true) {
            p.close(Closed::Changed);
            news.push(p.line());
        }
    }
    for line in news {
        crate::println!("{line}");
    }
}

/// Why the device `bdf` may not do DMA, by the ports above it.
pub fn refused(segment: u16, bdf: Bdf) -> Option<Closed> {
    poll();
    let above: Vec<Bdf> = super::buffer::above(segment, bdf).collect();
    let ports = PORTS.get()?.lock();
    ports
        .iter()
        .filter(|p| p.segment == segment && above.contains(&p.bdf))
        .find_map(|p| p.closed)
}

/// How a claim that was [`refused`] says so.
pub fn refusal(why: Closed) -> String {
    alloc::format!("the port above it is closed: {}", why.why())
}
