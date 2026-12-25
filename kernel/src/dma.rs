//! Stopping devices' DMA without an IOMMU (Phase 1c, step 1c4b2): clear Bus
//! Master Enable (BME) on every bridge, nearest the CPU first, and then on
//! every other function (`optimal_pci::quiesce`; design/drivers.md, "The
//! IOMMU, from Phase 1").
//!
//! Firmware and the bootloader leave devices running: a network card may
//! still be writing packets to memory the kernel now owns. A bridge with
//! BME clear stops all that comes from below it, whatever the devices
//! there do; a function's own BME is only a request to it. So a function
//! on a root bus that ignores its BME can be stopped only by an IOMMU
//! (the next step).
//!
//! What keeps BME, with the bridges above it:
//! - an IOMMU's own function, which writes its logs by DMA;
//! - a USB controller firmware left running: firmware may be emulating a
//!   PS/2 keyboard on it, the only keyboard until there is a USB driver.
//!   Whether it really is cannot be told from configuration space for
//!   every kind, so every one with BME on is taken to be;
//! - display controllers, if the framebuffer is in RAM: reading it is DMA.
//!   Intel's integrated graphics always reads it from RAM, although the
//!   framebuffer's address is in its BAR (`Function::scans_out_of_ram`).
//!
//! Each is named in the boot log, and so is every device that a kept
//! bridge leaves with a way to memory.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "older than the rule: each is a check that stops the kernel"
)]

use alloc::string::String;
use alloc::vec::Vec;

use optimal_iommu::cover::{By, Source};
use optimal_pci::addr::Bdf;
use optimal_pci::bars::Bases;
use optimal_pci::header::{COMMAND_STATUS, command};
use optimal_pci::quiesce::{self, Plan};

use crate::bootinfo::BootInfo;
use crate::pci::{Pci, bdf_name};
use crate::sync::Once;

#[cfg_attr(
    not(feature = "ktest"),
    expect(dead_code, reason = "first used outside tests by drivers")
)]
pub mod buffer;
#[cfg_attr(
    not(feature = "ktest"),
    expect(dead_code, reason = "claims ask it, and drivers make those")
)]
pub mod ports;
#[cfg(feature = "ktest")]
pub mod swap;
#[cfg(feature = "ktest")]
mod tests;

/// Why a function keeps its BME.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    Iommu,
    Usb,
    Display,
}

/// A function that was to be cleared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cleared {
    pub bdf: Bdf,
    /// Its command register before and after.
    pub before: u16,
    pub after: u16,
}

impl Cleared {
    /// Its BME is wired to 1.
    fn stuck(&self) -> bool {
        self.after != GONE && self.after & command::BUS_MASTER != 0
    }
}

/// What a function that no longer answers reads as.
const GONE: u16 = u16::MAX;

pub struct Segment {
    pub number: u16,
    pub plan: Plan<Keep>,
    /// In the order of `plan.clear`.
    pub cleared: Vec<Cleared>,
}

impl Segment {
    /// Bridges still passing DMA up although they were told not to.
    fn stuck_bridges(&self) -> impl Iterator<Item = &Cleared> {
        self.cleared[..self.plan.bridges]
            .iter()
            .filter(|c| c.stuck())
    }
}

pub struct Dma {
    pub segments: Vec<Segment>,
    /// The framebuffer is in RAM, not in a device's memory.
    pub screen_in_ram: bool,
}

static DMA: Once<Dma> = Once::new();

/// The result of [`init`]. Panics before it.
pub fn get() -> &'static Dma {
    DMA.get().expect("DMA state read before init")
}

/// After `iommu::init` (which knows the IOMMUs' own functions). Runs once,
/// on the boot CPU, before any driver: nothing else writes a command
/// register.
pub fn init(info: &BootInfo) -> &'static Dma {
    let pci = crate::pci::get();
    let cover = &crate::iommu::get().cover;
    let screen_in_ram = info
        .framebuffer
        .as_ref()
        .is_some_and(|fb| !memory_bars(pci).holds(fb.phys));
    let segments = pci
        .segments
        .iter()
        .map(|s| {
            let command = |bdf| pci.read(s.number, bdf, COMMAND_STATUS) as u16;
            let plan = quiesce::plan(&s.scan.functions, |f| {
                let source = Source {
                    segment: s.number,
                    id: f.bdf.routing_id(),
                };
                let is_iommu =
                    |(of, by): &(Source, By)| *of == source && matches!(by, By::IsUnit(_));
                if cover.functions.iter().any(is_iommu) {
                    return Some(Keep::Iommu);
                }
                let running = command(f.bdf) & command::BUS_MASTER != 0;
                if running && f.class.is_usb_host() {
                    Some(Keep::Usb)
                } else if running
                    && info.framebuffer.is_some()
                    && f.class.is_display()
                    && (screen_in_ram || f.scans_out_of_ram())
                {
                    Some(Keep::Display)
                } else {
                    None
                }
            });
            let cleared = plan
                .clear
                .iter()
                .map(|&bdf| {
                    let before = command(bdf);
                    let after = if before == GONE || before & command::BUS_MASTER == 0 {
                        before
                    } else {
                        pci.set_command(s.number, bdf, before & !command::BUS_MASTER)
                    };
                    Cleared { bdf, before, after }
                })
                .collect();
            Segment {
                number: s.number,
                plan,
                cleared,
            }
        })
        .collect();
    DMA.set(Dma {
        segments,
        screen_in_ram,
    })
}

/// The memory BARs of every function that answers at them.
fn memory_bars(pci: &Pci) -> Bases {
    let mut bases = Bases::default();
    for (segment, f) in pci.functions() {
        let read = |o| pci.read(segment, f.bdf, o);
        if read(COMMAND_STATUS) as u16 & command::MEMORY != 0 {
            bases.add(f.header.layout, read);
        }
    }
    bases
}

/// One line for each function that can still do DMA for a reason other
/// than being on a root bus, then the summary.
pub fn report(d: &Dma) {
    let mut warnings = 0;
    let (mut functions, mut bridges, mut were_on) = (0, 0, 0);
    let (mut kept, mut kept_bridges, mut exposed) = (0, 0, 0);
    for s in &d.segments {
        let name = |b: &Bdf| bdf_name(s.number, *b);
        for (b, why) in &s.plan.kept {
            let why = match why {
                Keep::Iommu => "it is an IOMMU",
                Keep::Usb => "a USB controller firmware left running",
                Keep::Display => "a display controller, and it reads the screen from RAM",
            };
            crate::println!("dma: {} left on: {why}", name(b));
        }
        let list = |v: &[Bdf]| -> String {
            let names: Vec<String> = v.iter().map(name).collect();
            names.join(" ")
        };
        if !s.plan.kept_bridges.is_empty() {
            crate::println!(
                "dma: bridges above those left on: {}",
                list(&s.plan.kept_bridges)
            );
        }
        if !s.plan.exposed.is_empty() {
            crate::println!(
                "dma: exposed below them if they ignore bus mastering off: {}",
                list(&s.plan.exposed)
            );
        }
        for c in s.stuck_bridges() {
            warnings += 1;
            crate::println!(
                "dma: warning: bridge {} stays on: devices below it can reach memory",
                name(&c.bdf)
            );
        }
        // Not a warning: some chipset functions have it wired on, and
        // nothing relies on a function's own bit.
        let wired: Vec<Bdf> = s.cleared[s.plan.bridges..]
            .iter()
            .filter(|c| c.stuck())
            .map(|c| c.bdf)
            .collect();
        if !wired.is_empty() {
            crate::println!("dma: wired on: {}", list(&wired));
        }
        functions += s.cleared.len() - s.plan.bridges;
        bridges += s.plan.bridges;
        were_on += s
            .cleared
            .iter()
            .filter(|c| c.before != GONE && c.before & command::BUS_MASTER != 0)
            .count();
        kept += s.plan.kept.len();
        kept_bridges += s.plan.kept_bridges.len();
        exposed += s.plan.exposed.len();
    }
    let screen = if d.screen_in_ram {
        "; framebuffer in RAM"
    } else {
        ""
    };
    crate::println!(
        "dma: bus mastering off on {bridges} bridges, then {functions} functions ({were_on} were on); left on: {kept} functions, {kept_bridges} bridges above them, {exposed} exposed{screen}; {warnings} warnings"
    );
}
