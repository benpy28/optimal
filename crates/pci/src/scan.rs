//! Enumeration: find every function on a segment's buses.
//!
//! Every bus in the range is scanned (brute force), not only the buses
//! reached through bridges from bus 0: without AML the kernel cannot read
//! the host bridges' `_BBN`/`_CRS`, and a second root bus (another host
//! bridge, a PCI expander) is only found this way. Buses are scanned in
//! ascending order, so a bridge is always seen before the bus it leads to
//! when firmware numbered the topology the usual way (secondary above the
//! bridge's own bus); a bridge numbered any other way is reported.
//!
//! On each bus: device numbers 0 to 31 (only 0 below a PCI Express port
//! that allows only one, see [`Express::one_device_below`]), function 0
//! first, and functions 1 to 7 only when function 0's header says it is a
//! multi-function device.

use alloc::vec::Vec;

use crate::acs::Acs;
use crate::addr::Bdf;
use crate::caps::{self, Express, WalkError};
use crate::header::{self, BusNumbers, Class, HeaderType, Id, Layout};

/// Reads one configuration dword of one function on the segment being
/// scanned. Offsets are dword aligned; a read the reader cannot make (past
/// what its mechanism reaches) must return all ones, as hardware does for
/// a function that is not there.
pub trait Space {
    fn read(&mut self, bdf: Bdf, offset: u16) -> u32;
    /// Whether this segment's configuration space reaches `bus` (an ECAM
    /// segment covers the buses of its MCFG entries; the legacy ports
    /// reach all 256). Only those buses are scanned, and a bridge leading
    /// to any other is reported.
    fn has_bus(&self, bus: u8) -> bool;
}

/// One function that answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Function {
    pub bdf: Bdf,
    pub id: Id,
    pub class: Class,
    pub header: HeaderType,
    /// Bus numbers of a PCI-to-PCI or CardBus bridge.
    pub bridge: Option<BusNumbers>,
    /// The PCI Express capability, if it has one.
    pub express: Option<Express>,
    /// Its Access Control Services, if it has them. (Only PCI Express
    /// functions do, and only ECAM reaches them.)
    pub acs: Option<Acs>,
}

impl Function {
    /// Is this Intel integrated graphics (a display controller on bus 0;
    /// Intel's discrete cards are behind a root port)? Its framebuffer is
    /// at an address in its BAR, but the memory behind that is RAM set
    /// aside for it, so it needs DMA to keep the screen on.
    pub fn scans_out_of_ram(&self) -> bool {
        self.id.vendor == 0x8086 && self.class.is_display() && self.bdf.bus() == 0
    }

    /// Is `bus` below this function, by the range its bridge numbers
    /// claim? Only for a range below its own bus: numbers firmware left at
    /// 0, or that lead back up, lead nowhere.
    pub fn leads_to(&self, bus: u8) -> bool {
        self.bridge.is_some_and(|b| {
            b.secondary > self.bdf.bus() && (b.secondary..=b.subordinate).contains(&bus)
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Warning {
    /// A bridge's bus numbers contradict where it is: primary is not its
    /// own bus, secondary is not above it or is a bus the segment's
    /// configuration space does not reach, or
    /// subordinate is below secondary. Its secondary bus is not treated as
    /// below it.
    BusNumbers { bdf: Bdf, numbers: BusNumbers },
    /// A bridge with secondary and subordinate both 0: firmware left it
    /// unconfigured, so whatever is behind it is not reachable yet.
    Unconfigured { bdf: Bdf },
    /// Two bridges claim the same secondary bus (the first keeps it).
    SharedSecondary { first: Bdf, second: Bdf, bus: u8 },
    /// A capability list was cut short: the classic one, or the extended
    /// one if the offsets are past FFh.
    Caps { bdf: Bdf, error: WalkError },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scan {
    /// In scan order: bus, then device, then function, ascending.
    pub functions: Vec<Function>,
    pub warnings: Vec<Warning>,
}

impl Scan {
    pub fn bridges(&self) -> usize {
        self.functions.iter().filter(|f| f.bridge.is_some()).count()
    }
}

/// Scan every bus `space` reaches.
pub fn scan<S: Space>(space: &mut S) -> Scan {
    let mut out = Scan::default();
    // Per bus number: the bridge whose secondary bus it is, and whether
    // only device 0 can be there.
    let mut parent: [Option<Bdf>; 256] = [None; 256];
    let mut one_device = [false; 256];
    for bus in 0..=255 {
        if !space.has_bus(bus) {
            continue;
        }
        let devices = if one_device[usize::from(bus)] { 1 } else { 32 };
        for dev in 0..devices {
            let Some(f0) = probe(space, bus, dev, 0, &mut out.warnings) else {
                continue;
            };
            let functions = if f0.header.multifunction { 8 } else { 1 };
            let mut found = Some(f0);
            for func in 0..functions {
                if func > 0 {
                    found = probe(space, bus, dev, func, &mut out.warnings);
                }
                let Some(f) = found else { continue };
                if let Some(n) = f.bridge {
                    let reached = space.has_bus(n.secondary);
                    note_bridge(
                        &f,
                        n,
                        reached,
                        &mut parent,
                        &mut one_device,
                        &mut out.warnings,
                    );
                }
                out.functions.push(f);
            }
        }
    }
    out
}

fn note_bridge(
    f: &Function,
    n: BusNumbers,
    reached: bool,
    parent: &mut [Option<Bdf>; 256],
    one_device: &mut [bool; 256],
    warnings: &mut Vec<Warning>,
) {
    let bdf = f.bdf;
    if n.secondary == 0 && n.subordinate == 0 {
        warnings.push(Warning::Unconfigured { bdf });
        return;
    }
    if n.primary != bdf.bus() || n.secondary <= bdf.bus() || !reached || n.subordinate < n.secondary
    {
        warnings.push(Warning::BusNumbers { bdf, numbers: n });
        return;
    }
    let slot = &mut parent[usize::from(n.secondary)];
    if let Some(first) = *slot {
        warnings.push(Warning::SharedSecondary {
            first,
            second: bdf,
            bus: n.secondary,
        });
        return;
    }
    *slot = Some(bdf);
    one_device[usize::from(n.secondary)] = f.express.is_some_and(Express::one_device_below);
}

fn probe<S: Space>(
    space: &mut S,
    bus: u8,
    dev: u8,
    func: u8,
    warnings: &mut Vec<Warning>,
) -> Option<Function> {
    let bdf = Bdf::new(bus, dev, func)?;
    let id = Id::decode(space.read(bdf, header::ID))?;
    let class = Class::decode(space.read(bdf, header::CLASS));
    let header = HeaderType::decode(space.read(bdf, header::HEADER_TYPE));
    let bridge = matches!(header.layout, Layout::Bridge | Layout::CardBus)
        .then(|| BusNumbers::decode(space.read(bdf, header::BRIDGE_BUSES)));
    let (mut express, mut acs) = (None, None);
    let status = space.read(bdf, header::COMMAND_STATUS);
    if let Some(at) = header::caps_pointer_at(header.layout, status) {
        let walk = caps::walk(|o| space.read(bdf, o), at);
        if let Some(error) = walk.error {
            warnings.push(Warning::Caps { bdf, error });
        }
        if let Some(c) = walk.caps.iter().find(|c| c.id == caps::PCI_EXPRESS) {
            express = Some(Express::read(|o| space.read(bdf, o), c.offset));
            let walk = caps::walk_extended(|o| space.read(bdf, o));
            if let Some(error) = walk.error {
                warnings.push(Warning::Caps { bdf, error });
            }
            acs = Acs::find(&walk.caps, |o| space.read(bdf, o));
        }
    }
    Some(Function {
        bdf,
        id,
        class,
        header,
        bridge,
        express,
        acs,
    })
}
