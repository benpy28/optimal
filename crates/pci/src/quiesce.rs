//! Which functions' Bus Master Enable (BME) to clear at boot, and in what
//! order (design/drivers.md, "Bring-up order").
//!
//! A bridge with BME clear passes no requests up from the buses below it,
//! whatever the devices there do. A device's own BME is only a request to
//! the device. So bridges come first, those nearest the CPU before those
//! below them, and then every other function. A function that has to keep
//! running (the caller says which) keeps its BME, and so does every bridge
//! above it; that leaves other devices below those bridges with a way up,
//! and they are named.

use alloc::vec::Vec;

use crate::addr::Bdf;
use crate::scan::Function;

/// What to do with one segment's functions. Every function is in exactly
/// one of `clear`, `kept` and `kept_bridges`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan<K> {
    /// BME to be cleared, in this order: the bridges, then the rest.
    pub clear: Vec<Bdf>,
    /// How many of `clear` are bridges.
    pub bridges: usize,
    /// Functions that keep running, and why.
    pub kept: Vec<(Bdf, K)>,
    /// Bridges above them.
    pub kept_bridges: Vec<Bdf>,
    /// Functions in `clear` that could still reach memory if they ignore
    /// their own BME: they are below a bridge, and all bridges above them
    /// are kept. (On a root bus nothing but an IOMMU ever stops a
    /// function; those are not listed.)
    pub exposed: Vec<Bdf>,
}

/// `functions` is one segment's, in scan order (a bridge on a lower bus
/// than what is below it). `keep` says why a function must keep running;
/// it is asked once for each.
pub fn plan<K>(functions: &[Function], mut keep: impl FnMut(&Function) -> Option<K>) -> Plan<K> {
    let kept: Vec<(Bdf, K)> = functions
        .iter()
        .filter_map(|f| keep(f).map(|why| (f.bdf, why)))
        .collect();
    let is_kept = |f: &Function| kept.iter().any(|(b, _)| *b == f.bdf);
    let above_kept = |f: &Function| kept.iter().any(|(b, _)| f.leads_to(b.bus()));
    let (bridges, others): (Vec<&Function>, Vec<&Function>) = functions
        .iter()
        .filter(|f| !is_kept(f) && !above_kept(f))
        .partition(|f| f.bridge.is_some());
    let clear: Vec<Bdf> = bridges.iter().chain(&others).map(|f| f.bdf).collect();
    let exposed = clear
        .iter()
        .copied()
        .filter(|b| {
            let mut above = functions.iter().filter(|f| f.leads_to(b.bus())).peekable();
            above.peek().is_some() && above.all(|f| !clear.contains(&f.bdf))
        })
        .collect();
    Plan {
        bridges: bridges.len(),
        exposed,
        kept_bridges: functions
            .iter()
            .filter(|f| above_kept(f) && !is_kept(f))
            .map(|f| f.bdf)
            .collect(),
        clear,
        kept,
    }
}
