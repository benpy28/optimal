//! Which unit covers what: the DMAR's device scopes and the IVRS's device
//! IDs, matched to the enumerated PCI functions.

use alloc::vec::Vec;

use crate::vtd::remap::Sender;

use optimal_acpi::dmar::{Scope, ScopeKind, Units};
use optimal_acpi::ivrs::{Ivrs, Special};
use optimal_pci::addr::Bdf;
use optimal_pci::caps::port_type;
use optimal_pci::scan::Function;

/// One PCI segment's functions.
#[derive(Clone, Copy, Debug)]
pub struct Segment<'a> {
    pub number: u16,
    pub functions: &'a [Function],
}

/// A requester: a segment and a routing ID on it ([`Bdf::routing_id`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Source {
    pub segment: u16,
    pub id: u16,
}

/// Who handles a function's DMA.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    /// The unit with this index, in the table's order.
    Unit(usize),
    /// The function is a unit's own (AMD's IOMMUs are PCI functions). Its
    /// accesses are the IOMMU's, which nothing translates.
    IsUnit(usize),
    /// No unit: its DMA can't be stopped by an IOMMU.
    None,
}

/// An I/O APIC or HPET in a unit's scope: the ID its interrupt messages
/// carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interrupter {
    /// The I/O APIC's ID or the HPET's number.
    pub handle: u8,
    pub unit: usize,
    pub source: Source,
}

/// Memory firmware says a function needs for its DMA.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reserved {
    pub source: Source,
    /// First and last byte.
    pub first: u64,
    pub last: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cover {
    /// Every function, in the order given.
    pub functions: Vec<(Source, By)>,
    /// AMD: functions whose requests carry another ID (IVRS aliases).
    pub aliases: Vec<(Source, u16)>,
    pub ioapics: Vec<Interrupter>,
    pub hpets: Vec<Interrupter>,
    pub reserved: Vec<Reserved>,
    /// Scopes naming a PCI device that is not there. Common and harmless:
    /// firmware lists devices it has turned off.
    pub absent: usize,
    /// Functions, I/O APICs and HPETs that more than one unit names, or
    /// one names under two IDs (the first in the table is used).
    pub conflicts: Vec<Source>,
}

impl Cover {
    /// Functions a unit handles, and functions that need one.
    pub fn covered(&self) -> (usize, usize) {
        let n = |f: fn(&By) -> bool| self.functions.iter().filter(|(_, by)| f(by)).count();
        (
            n(|by| matches!(by, By::Unit(_))),
            n(|by| !matches!(by, By::IsUnit(_))),
        )
    }

    fn interrupter(&mut self, hpet: bool, new: Interrupter) {
        let list = if hpet {
            &mut self.hpets
        } else {
            &mut self.ioapics
        };
        match list.iter().find(|i| i.handle == new.handle) {
            None => list.push(new),
            Some(old) if *old == new => {}
            Some(_) => self.conflicts.push(new.source),
        }
    }
}

/// Every ID requests from the function with this ID may carry on their way
/// to the unit: its own and, for each bridge above it, what the bridge may
/// put there instead. A PCI Express to PCI bridge uses its secondary bus
/// number with device and function 0, or its own ID, and a conventional
/// bridge its own ID; PCI Express ports pass IDs on as they are.
pub fn requesters(functions: &[Function], id: u16) -> Vec<u16> {
    let mut ids = alloc::vec![id];
    for f in functions.iter().filter(|f| f.leads_to((id >> 8) as u8)) {
        let own = f.bdf.routing_id();
        match (f.express, f.bridge) {
            (Some(e), Some(b)) if e.port_type == port_type::PCIE_TO_PCI => {
                ids.extend([u16::from(b.secondary) << 8, own]);
            }
            (None, _) => ids.push(own),
            _ => {}
        }
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// What the interrupt messages of the function with this ID have to carry
/// (Intel). The bridge nearest the unit that changes IDs decides: a PCI
/// Express to PCI bridge may put more than one ID there, so any on the
/// buses behind it will do, and a conventional bridge puts its own.
pub fn sender(functions: &[Function], id: u16) -> Sender {
    functions
        .iter()
        .filter(|f| f.leads_to((id >> 8) as u8))
        .filter_map(|f| match (f.express, f.bridge) {
            (Some(e), Some(b)) if e.port_type == port_type::PCIE_TO_PCI => {
                Some((b.secondary, Sender::Buses(b.secondary, b.subordinate)))
            }
            (None, Some(b)) => Some((b.secondary, Sender::Id(f.bdf.routing_id()))),
            _ => None,
        })
        // Buses are numbered downwards, so the lowest is the nearest.
        .min_by_key(|(secondary, _)| *secondary)
        .map_or(Sender::Id(id), |(_, sender)| sender)
}

/// Where a scope's path leads: each step but the last must be a bridge
/// that is there, and the next step is on its secondary bus.
fn walk(functions: &[Function], scope: &Scope) -> Option<Bdf> {
    let (&(dev, func), bridges) = scope.path.split_last()?;
    let mut bus = scope.start_bus;
    for &(dev, func) in bridges {
        let at = Bdf::new(bus, dev, func)?;
        bus = functions.iter().find(|f| f.bdf == at)?.bridge?.secondary;
    }
    Bdf::new(bus, dev, func)
}

/// Is `f` the function `named`, or below it if that is a bridge? A scope's
/// kind says whether a bridge's whole hierarchy is meant, but firmware
/// mixes the two up, and naming a bridge and not what is below it makes no
/// sense: what is below sends its requests through the bridge.
fn at_or_below(f: &Function, named: &Function) -> bool {
    f.bdf == named.bdf || named.leads_to(f.bdf.bus())
}

/// The functions `scopes` name.
fn named<'a>(functions: &'a [Function], scopes: &[Scope], absent: &mut usize) -> Vec<&'a Function> {
    let mut v = Vec::new();
    for s in scopes {
        if !matches!(s.kind, ScopeKind::Endpoint | ScopeKind::SubHierarchy) {
            continue;
        }
        match walk(functions, s).and_then(|b| functions.iter().find(|f| f.bdf == b)) {
            Some(f) => v.push(f),
            None => *absent += 1,
        }
    }
    v
}

fn functions_of<'a>(segments: &[Segment<'a>], number: u16) -> &'a [Function] {
    segments
        .iter()
        .find(|s| s.number == number)
        .map_or(&[], |s| s.functions)
}

/// Coverage by the DMAR's units: a function belongs to the unit whose
/// scope names it or a bridge above it, else to its segment's
/// INCLUDE_PCI_ALL unit.
pub fn vtd(units: &Units, segments: &[Segment]) -> Cover {
    let mut c = Cover::default();
    let scopes: Vec<Vec<&Function>> = units
        .drhds
        .iter()
        .map(|d| named(functions_of(segments, d.segment), &d.scopes, &mut c.absent))
        .collect();
    for s in segments {
        let all = units
            .drhds
            .iter()
            .position(|d| d.include_all && d.segment == s.number);
        for f in s.functions {
            let source = Source {
                segment: s.number,
                id: f.bdf.routing_id(),
            };
            let mut by = (0..units.drhds.len()).filter(|&i| {
                units.drhds[i].segment == s.number && scopes[i].iter().any(|n| at_or_below(f, n))
            });
            let first = by.next();
            if by.next().is_some() {
                c.conflicts.push(source);
            }
            c.functions
                .push((source, first.or(all).map_or(By::None, By::Unit)));
        }
    }
    for (unit, d) in units.drhds.iter().enumerate() {
        for s in &d.scopes {
            let hpet = match s.kind {
                ScopeKind::IoApic => false,
                ScopeKind::Hpet => true,
                _ => continue,
            };
            // These need not be PCI functions the scan can see; only the
            // bridges on the way (if any) must be.
            match walk(functions_of(segments, d.segment), s) {
                Some(b) => c.interrupter(
                    hpet,
                    Interrupter {
                        handle: s.enumeration_id,
                        unit,
                        source: Source {
                            segment: d.segment,
                            id: b.routing_id(),
                        },
                    },
                ),
                None => c.absent += 1,
            }
        }
    }
    for r in &units.rmrrs {
        let functions = functions_of(segments, r.segment);
        let names = named(functions, &r.scopes, &mut c.absent);
        for f in functions {
            if names.iter().any(|n| at_or_below(f, n)) {
                c.reserved.push(Reserved {
                    source: Source {
                        segment: r.segment,
                        id: f.bdf.routing_id(),
                    },
                    first: r.base,
                    last: r.limit,
                });
            }
        }
    }
    c
}

/// Coverage by the IVRS's units: a function belongs to the unit whose
/// device entries contain its ID.
pub fn amdvi(ivrs: &Ivrs, segments: &[Segment]) -> Cover {
    let mut c = Cover::default();
    for s in segments {
        for f in s.functions {
            let source = Source {
                segment: s.number,
                id: f.bdf.routing_id(),
            };
            let on_segment = || {
                ivrs.units
                    .iter()
                    .enumerate()
                    .filter(|(_, u)| u.segment == s.number)
            };
            if let Some((i, _)) = on_segment().find(|(_, u)| u.device == source.id) {
                c.functions.push((source, By::IsUnit(i)));
                continue;
            }
            let entries = on_segment().flat_map(|(_, u)| &u.devices);
            for alias in entries
                .filter(|d| (d.first..=d.last).contains(&source.id))
                .filter_map(|d| d.alias)
            {
                c.aliases.push((source, alias));
            }
            let mut by = on_segment().filter(|(_, u)| {
                u.devices
                    .iter()
                    .any(|d| (d.first..=d.last).contains(&source.id))
            });
            let first = by.next();
            if by.next().is_some() {
                c.conflicts.push(source);
            }
            c.functions
                .push((source, first.map_or(By::None, |(i, _)| By::Unit(i))));
        }
    }
    for (unit, u) in ivrs.units.iter().enumerate() {
        for s in &u.special {
            let (hpet, handle, id) = match *s {
                Special::IoApic { handle, device } => (false, handle, device),
                Special::Hpet { handle, device } => (true, handle, device),
            };
            c.interrupter(
                hpet,
                Interrupter {
                    handle,
                    unit,
                    source: Source {
                        segment: u.segment,
                        id,
                    },
                },
            );
        }
    }
    for m in &ivrs.reserved {
        for f in functions_of(segments, m.segment) {
            let id = f.bdf.routing_id();
            if (m.first..=m.last).contains(&id) {
                c.reserved.push(Reserved {
                    source: Source {
                        segment: m.segment,
                        id,
                    },
                    first: m.start,
                    // The length is not zero and the end fits.
                    last: m.start + (m.len - 1),
                });
            }
        }
    }
    c
}
