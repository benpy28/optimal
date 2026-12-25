//! Access Control Services (step 1c5; design/drivers.md, "ACS"): send what
//! devices send each other up to the root complex, past the IOMMU, instead
//! of straight across a switch or a device, wherever the ports can.
//! `optimal_pci::acs` says which devices are kept apart by that.
//!
//! Done once, before the IOMMUs are set up, because devices that can't be
//! kept apart have to share a domain. It is done without an IOMMU too: a
//! root complex may still refuse requests between devices, and Source
//! Validation stops a device from using another's ID.

#![allow(
    clippy::expect_used,
    reason = "older than the rule: each is a check that stops the kernel"
)]

use alloc::string::String;
use alloc::vec::Vec;

use optimal_pci::acs::{self, Acs};
use optimal_pci::addr::Bdf;
use optimal_pci::caps::port_type;
use optimal_pci::scan::Function;

use super::{Mechanism, Pci, bdf_name, ecam};
use crate::sync::Once;

/// A function that has ACS, and its control register after [`init`].
#[derive(Clone, Copy, Debug)]
pub struct Set {
    pub segment: u16,
    pub bdf: Bdf,
    pub acs: Acs,
    pub control: u16,
}

pub struct Isolation {
    pub set: Vec<Set>,
    /// Functions that can't be kept apart, by segment: the sets of
    /// `optimal_pci::acs::joined`.
    pub joined: Vec<(u16, Vec<Bdf>)>,
}

static ISOLATION: Once<Isolation> = Once::new();

/// The result of [`init`]. Panics before it.
pub fn get() -> &'static Isolation {
    ISOLATION.get().expect("ACS read before init")
}

/// The fields the kernel decides on: all that the first version of ACS had.
/// Later ones above them stay as firmware left them.
const KNOWN: u16 = 0x7F;

/// A function's control register; 0 if it is gone.
pub fn control(p: &Pci, segment: u16, bdf: Bdf, acs: Acs) -> u16 {
    match p.read(segment, bdf, acs.register()) {
        u32::MAX => 0,
        both => (both >> 16) as u16,
    }
}

/// Write it, and read it back.
fn set(p: &Pci, segment: u16, bdf: Bdf, acs: Acs) -> u16 {
    let value = control(p, segment, bdf, acs) & !KNOWN | acs.wanted();
    let s = p.segments.iter().find(|s| s.number == segment);
    if p.mechanism == Mechanism::Ecam
        && let Some((m, at)) = s.and_then(|s| ecam(&s.windows, bdf, acs.register()))
    {
        // SAFETY: the dword of this function's ACS capability and control
        // registers. The first is read-only. The second decides which way requests between devices
        // go and which are refused, and moves nothing in the memory map.
        unsafe { m.write32(at, u32::from(value) << 16) }
    }
    control(p, segment, bdf, acs)
}

pub fn init(p: &Pci) -> &'static Isolation {
    let with = p.functions().filter_map(|(s, f)| Some((s, f, f.acs?)));
    let set: Vec<Set> = with
        .map(|(segment, f, acs)| Set {
            segment,
            bdf: f.bdf,
            acs,
            control: set(p, segment, f.bdf, acs),
        })
        .collect();
    let mut joined = Vec::new();
    for s in &p.segments {
        let control = |f: &Function| {
            let this = |x: &&Set| x.segment == s.number && x.bdf == f.bdf;
            set.iter().find(this).map_or(0, |x| x.control)
        };
        let sets = acs::joined(&s.scan.functions, control);
        joined.extend(sets.into_iter().map(|j| (s.number, j)));
    }
    ISOLATION.set(Isolation { set, joined })
}

fn is_port(f: &Function) -> bool {
    f.express
        .is_some_and(|e| matches!(e.port_type, port_type::ROOT_PORT | port_type::DOWNSTREAM))
}

pub fn report(p: &Pci, i: &Isolation) {
    let mut warnings = 0;
    for s in &i.set {
        let missing = s.acs.wanted() & !s.control;
        if missing != 0 {
            warnings += 1;
            crate::println!(
                "pci: warning: {} does not keep access control fields {missing:#04x}",
                bdf_name(s.segment, s.bdf)
            );
        }
    }
    // Each group once: sets that share a function belong together.
    let mut groups: Vec<(u16, Vec<Bdf>)> = Vec::new();
    for (segment, set) in &i.joined {
        let mut all = set.clone();
        groups.retain(|(s, g)| {
            let meets = s == segment && g.iter().any(|b| all.contains(b));
            if meets {
                all.extend(g);
            }
            !meets
        });
        all.sort_unstable();
        all.dedup();
        groups.push((*segment, all));
    }
    // A port and the one device below it are no news.
    let devices = |(segment, group): &(u16, Vec<Bdf>)| {
        let of = |(s, f): &(u16, &Function)| s == segment && group.contains(&f.bdf);
        p.functions()
            .filter(of)
            .filter(|(_, f)| f.bridge.is_none())
            .count()
    };
    groups.retain(|g| devices(g) > 1);
    for (segment, group) in &groups {
        let names: Vec<String> = group.iter().map(|b| bdf_name(*segment, *b)).collect();
        crate::println!("pci: not kept apart: {}", names.join(" "));
    }
    let ports = p.functions().filter(|(_, f)| is_port(f)).count();
    let on = p.functions().filter(|(_, f)| is_port(f) && f.acs.is_some());
    crate::println!(
        "pci: access control on {} of {ports} root and switch ports; {} groups not kept apart; {warnings} warnings",
        on.count(),
        groups.len()
    );
}
