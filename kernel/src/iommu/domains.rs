//! Domains drivers' devices are in (Phase 1c; design/drivers.md, "The
//! IOMMU, from Phase 1"): what each device reaches, and under which
//! addresses.
//!
//! Devices whose requests can carry the same ID can't be told apart, and
//! those that can reach each other without passing the unit
//! (`crate::pci::acs`) can't be kept apart. Either way they are one group
//! and share one domain. A group gets its domain when its first device is put in it,
//! and keeps it for good: the tables are never freed, and a buffer that a
//! driver leaks stays its own.
//!
//! The addresses given out are those of RAM below 4 GiB, whatever is
//! mapped there. A bridge sends an address in a device's memory window
//! straight to that device, past the unit; there is no such window where
//! there is RAM. They also stay clear of the interrupt range (FEExxxxxh).

#![allow(
    clippy::indexing_slicing,
    reason = "older than the rule: each is a check that stops the kernel"
)]

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use optimal_iommu::cover::{By, Source};
use optimal_iommu::domain::Domain;
use optimal_iommu::mem::{self, Range};
use optimal_iommu::space::Space;
use optimal_mm::PAGE_SIZE;
use optimal_pci::addr::Bdf;

use super::memory::Pages;
use super::{Allowed, BLOCKING, Live, get, requesters};
use crate::sync::{IrqSpinLock, order};

/// A group's domain.
struct Shared {
    segment: u16,
    unit: usize,
    /// Every ID of the group.
    group: Vec<u16>,
    domain: Domain,
    space: Space,
    /// The IDs in the domain now, once for each device that needs them.
    inside: Vec<u16>,
}

/// Locked before any unit.
static DOMAINS: IrqSpinLock<Vec<Shared>> = IrqSpinLock::new(order::IOMMU_DOMAINS, Vec::new());

/// Which one a device is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place(usize);

/// Every ID in the group of the function `of`.
pub fn group(of: Source) -> Vec<u16> {
    let ids = |b: &Bdf| {
        requesters(Source {
            segment: of.segment,
            id: b.routing_id(),
        })
    };
    let mut all: Vec<Vec<u16>> = crate::pci::get()
        .functions()
        .filter(|(segment, _)| *segment == of.segment)
        .map(|(_, f)| ids(&f.bdf))
        .collect();
    let joined = &crate::pci::acs::get().joined;
    let here = joined.iter().filter(|(s, _)| *s == of.segment);
    all.extend(here.map(|(_, set)| set.iter().flat_map(ids).collect()));
    mem::group(&all, &requesters(of))
}

/// What a domain may give out: whole pages of RAM from 1 MiB to 4 GiB,
/// without `taken`.
fn space(end: u64, taken: &[Range]) -> Space {
    const FIRST: u64 = 1 << 20;
    let end = end.min(1 << 32);
    let mut space = Space::new(FIRST, end);
    // The map is in order, and its entries don't overlap.
    let mut hole = 0;
    let map = crate::bootinfo::get().memory_map();
    for e in map.iter().filter(|e| e.kind.is_ram() && e.len > 0) {
        if e.base > hole {
            space.reserve(hole, e.base - 1);
        }
        hole = e.base + e.len;
    }
    space.reserve(hole, end.max(hole));
    for r in taken {
        space.reserve(r.first, r.last);
    }
    space
}

/// Give each group in `allowed` its devices' ranges with `allow`, before
/// the unit is on. If that is refused, its devices are marked so.
pub fn allow_all(
    allowed: &mut [Allowed],
    mut allow: impl FnMut(&[u16], &[Range]) -> Result<Domain, mem::Refused>,
) {
    let mut left: Vec<&mut Allowed> = allowed.iter_mut().collect();
    while let Some(first) = left.first() {
        let group = first.group.clone();
        let (mut mine, rest): (Vec<_>, Vec<_>) = left.into_iter().partition(|a| a.group == group);
        left = rest;
        let ids: Vec<u16> = mine.iter().flat_map(|a| a.requesters.clone()).collect();
        let ranges: Vec<Range> = mine.iter().flat_map(|a| a.ranges.clone()).collect();
        let mut once = ids.clone();
        once.sort_unstable();
        once.dedup();
        match allow(&once, &ranges) {
            Ok(domain) => DOMAINS.lock().push(Shared {
                segment: mine[0].source.segment,
                unit: mine[0].unit,
                group,
                space: space(domain.end(), &ranges),
                domain,
                inside: ids,
            }),
            Err(why) => mine.iter_mut().for_each(|a| a.refused = Some(why)),
        }
    }
}

/// Test boots build tables of their own before the kernel's.
#[cfg(feature = "ktest")]
pub fn forget() {
    DOMAINS.lock().clear();
}

/// Run `f` on a unit that is on.
fn on_unit<T>(n: usize, f: impl FnOnce(&mut Live) -> Result<T, String>) -> Result<T, String> {
    let units = &BLOCKING.get().ok_or("the units are not on yet")?.units;
    let unit = units.get(n).and_then(|u| u.as_ref());
    f(&mut unit.ok_or("the unit is not on")?.lock().live)
}

/// The unit that is on and stands between a device and memory, if one does.
pub fn unit_of(source: Source) -> Result<Option<usize>, String> {
    let on = |n: usize| {
        let units = BLOCKING.get().map(|b| &b.units);
        units.is_some_and(|u| u.get(n).is_some_and(|u| u.is_some()))
    };
    match get().cover.functions.iter().find(|f| f.0 == source) {
        Some((_, By::Unit(n))) if on(*n) => Ok(Some(*n)),
        Some((_, By::IsUnit(_))) => Err("it is an IOMMU".into()),
        _ => Ok(None),
    }
}

/// Put a device that has no memory yet in its group's domain. `None` if no
/// unit stands between it and memory.
pub fn enter(source: Source) -> Result<Option<Place>, String> {
    let Some(unit) = unit_of(source)? else {
        return Ok(None);
    };
    let ids = requesters(source);
    if ids.iter().any(|id| super::storm::silenced(unit, *id)) {
        return Err("it was stopped for causing too many faults".into());
    }
    let group = group(source);
    let mut all = DOMAINS.lock();
    let known = |s: &Shared| s.segment == source.segment && s.group == group;
    let at = match all.iter().position(known) {
        Some(at) => at,
        None => {
            let domain = on_unit(unit, |u| match u {
                Live::Intel(l) => l.domain(),
                Live::Amd(l) => l.domain(),
            })?;
            all.push(Shared {
                segment: source.segment,
                unit,
                group,
                space: space(domain.end(), &[]),
                domain,
                inside: Vec::new(),
            });
            all.len() - 1
        }
    };
    let s = &mut all[at];
    if s.unit != unit {
        return Err("its group is behind two units".into());
    }
    for (n, id) in ids.iter().enumerate() {
        let put = |u: &mut Live| match u {
            Live::Intel(l) => l.attach(*id, &mut s.domain),
            Live::Amd(l) => l.attach(*id, &s.domain),
        };
        if !s.inside.contains(id)
            && let Err(why) = on_unit(unit, put)
        {
            s.remove(&ids[..n])?;
            return Err(why);
        }
        s.inside.push(*id);
    }
    Ok(Some(Place(at)))
}

/// Take a device out again. IDs no other device needs are blocked.
pub fn leave(source: Source, place: Place) -> Result<(), String> {
    DOMAINS.lock()[place.0].remove(&requesters(source))
}

impl Shared {
    fn remove(&mut self, ids: &[u16]) -> Result<(), String> {
        for id in ids {
            let Some(at) = self.inside.iter().position(|i| i == id) else {
                continue;
            };
            self.inside.swap_remove(at);
            if !self.inside.contains(id) {
                on_unit(self.unit, |u| match u {
                    Live::Intel(l) => l.detach(*id),
                    Live::Amd(l) => l.detach(*id),
                })?;
            }
        }
        Ok(())
    }

    /// Unmap `pages` pages from `at`, and wait until the unit has forgotten
    /// them and has finished what was under way.
    fn unmap(&mut self, at: u64, pages: u64) -> Result<(), String> {
        for n in 0..pages {
            self.domain.unmap(&mut Pages, at + n * PAGE_SIZE);
        }
        on_unit(self.unit, |u| match u {
            Live::Intel(l) => l.forget_domain(self.domain.id, false),
            Live::Amd(l) => l.forget_domain(self.domain.id),
        })
    }
}

/// Why [`map`] did not work.
pub enum Failed {
    /// Nothing reaches the memory.
    Unmapped(String),
    /// The unit did not answer, so devices may reach it.
    Unknown(String),
}

/// Let the devices of a domain reach `pages` pages of memory from `phys`:
/// the address they have to use, below `limit`. The page after them stays
/// unmapped, so a device that runs past the end is stopped.
pub fn map(place: Place, phys: u64, pages: u64, write: bool, limit: u64) -> Result<u64, Failed> {
    let s = &mut DOMAINS.lock()[place.0];
    let at = s
        .space
        .take(pages + 1, limit)
        .ok_or_else(|| Failed::Unmapped("no address the device can use is free".into()))?;
    let mapped = (0..pages).try_for_each(|n| {
        let (at, phys) = (at + n * PAGE_SIZE, phys + n * PAGE_SIZE);
        s.domain.map(&mut Pages, at, phys, write)
    });
    let told = mapped.map_err(|e| format!("{e:?}")).and_then(|()| {
        on_unit(s.unit, |u| match u {
            Live::Intel(l) => l.forget_domain(s.domain.id, true),
            Live::Amd(l) => l.forget_domain(s.domain.id),
        })
    });
    if let Err(why) = told {
        // The addresses are free again only if the unit has let them go.
        s.unmap(at, pages).map_err(Failed::Unknown)?;
        s.space.give_back(at);
        return Err(Failed::Unmapped(why));
    }
    Ok(at)
}

/// Take back what [`map`] gave. On an error the devices may still reach the
/// memory, so it must not be used for anything else.
pub fn unmap(place: Place, at: u64) -> Result<(), String> {
    let s = &mut DOMAINS.lock()[place.0];
    let pages = s.space.taken(at).ok_or("nothing was given there")?;
    s.unmap(at, pages - 1)?;
    s.space.give_back(at);
    Ok(())
}
