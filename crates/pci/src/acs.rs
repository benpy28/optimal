//! Access Control Services (PCI Express 6.0 section 7.7.11 and the ECN that
//! brought them in, 11 October 2006): what a port or function does with
//! requests that could go straight to another device, and so which devices
//! can reach each other without passing an IOMMU.
//!
//! Every field is off after a reset, so nothing holds until [`Acs::wanted`]
//! is written and reads back.

use alloc::vec::Vec;

use crate::addr::Bdf;
use crate::caps::{ExtCap, port_type};
use crate::scan::Function;

/// The extended capability's ID.
pub const ID: u16 = 0x000D;

/// Fields, at the same bits in the capability and the control register.
pub mod field {
    /// Source Validation: a request from below with a bus number that is not
    /// below the port is an error.
    pub const SOURCE: u16 = 1 << 0;
    /// Translation Blocking: so is one that says its address is translated.
    pub const TRANSLATED: u16 = 1 << 1;
    /// P2P Request Redirect: requests for a peer go up to the root complex.
    pub const REQUESTS: u16 = 1 << 2;
    /// P2P Completion Redirect: so do the answers to a peer's reads.
    pub const COMPLETIONS: u16 = 1 << 3;
    /// Upstream Forwarding: and requests for what is below the port itself.
    pub const FORWARD: u16 = 1 << 4;
}
use field::{COMPLETIONS, FORWARD, REQUESTS, SOURCE, TRANSLATED};

/// A function's ACS capability.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Acs {
    pub offset: u16,
    /// The capability register: what the function can do.
    pub supported: u16,
}

impl Acs {
    pub(crate) fn find(caps: &[ExtCap], mut read: impl FnMut(u16) -> u32) -> Option<Acs> {
        let offset = caps.iter().find(|c| c.id == ID)?.offset;
        // Past the end of the space, or a function that went away.
        let registers = read(offset.checked_add(4).filter(|at| *at < 0x1000)?);
        (registers != u32::MAX).then_some(Acs {
            offset,
            supported: registers as u16,
        })
    }

    /// The dword with the control register in its upper half; the lower one,
    /// the capability register, is read-only.
    pub fn register(self) -> u16 {
        self.offset + 4
    }

    /// What the control register has to be. The other two fields stay off:
    /// Direct Translated P2P would let requests past the redirection, and
    /// Egress Control blocks by a table nobody has filled in.
    pub fn wanted(self) -> u16 {
        self.supported & (SOURCE | TRANSLATED | REQUESTS | COMPLETIONS | FORWARD)
    }
}

/// Does what `f` or anything below it sends to a function beside `f` go up
/// to the root complex first? `control` is `f`'s ACS control register.
fn redirects(f: &Function, control: u16) -> bool {
    let Some(acs) = f.acs else {
        return false;
    };
    let on = |fields| control & fields == fields;
    match f.express.map(|e| e.port_type) {
        Some(port_type::DOWNSTREAM) => on(SOURCE | REQUESTS | COMPLETIONS | FORWARD),
        // A root port or a function of a device must have the two redirects
        // if it passes requests to its peers at all. One that has the
        // capability and not these does not.
        Some(port_type::ROOT_PORT) => on(SOURCE) && on(acs.supported & (REQUESTS | COMPLETIONS)),
        _ => on(acs.supported & (REQUESTS | COMPLETIONS)),
    }
}

/// Does what is sent from below the bridge `f` to something else below it go
/// further up first, as far as `f` has a say in it?
fn keeps_apart(f: &Function, control: u16) -> bool {
    match f.express.map(|e| e.port_type) {
        Some(port_type::ROOT_PORT | port_type::DOWNSTREAM) => {
            f.acs.is_some() && control & (SOURCE | FORWARD) == SOURCE | FORWARD
        }
        // Requests turn round at the ports below it, which are asked
        // themselves.
        Some(port_type::UPSTREAM) => true,
        // Conventional PCI: everything on a bus sees everything on it.
        _ => false,
    }
}

/// Sets of functions that can reach each other, or be taken for each other,
/// without a unit in between; a function can be in several, which then
/// belong together. `functions` is one segment's; `control` reads a
/// function's ACS control register (0 without one).
///
/// What this can't know: whether a root complex passes requests between
/// root ports without ACS, or between them and its own devices. Only
/// functions of one device count as joined there.
pub fn joined(functions: &[Function], control: impl Fn(&Function) -> u16) -> Vec<Vec<Bdf>> {
    let below = |f: &Function| {
        let f = *f;
        functions.iter().filter(move |g| f.leads_to(g.bdf.bus()))
    };
    let mut sets = Vec::new();
    let mut join = |set: Vec<Bdf>| {
        if set.len() > 1 {
            sets.push(set);
        }
    };
    for f in functions {
        let control = control(f);
        if f.bridge.is_some() && !keeps_apart(f, control) {
            join([f].into_iter().chain(below(f)).map(|g| g.bdf).collect());
        }
        if redirects(f, control) {
            continue;
        }
        // The functions beside it: those of its device, or on the bus inside
        // a switch all of them. With ARI a bus holds one device, whose
        // functions fill the device numbers too.
        let bus = f.bdf.bus();
        let above = functions
            .iter()
            .filter(|p| p.bridge.is_some_and(|b| b.secondary == bus));
        let whole_bus = above
            .filter_map(|p| p.express)
            .any(|e| e.port_type == port_type::UPSTREAM || e.ari_forwarding);
        let beside: Vec<&Function> = functions
            .iter()
            .filter(|g| g.bdf.bus() == bus && (whole_bus || g.bdf.dev() == f.bdf.dev()))
            .collect();
        if beside.len() > 1 {
            let all = beside.iter().flat_map(|g| [*g].into_iter().chain(below(g)));
            join(all.map(|g| g.bdf).collect());
        }
    }
    sets
}
