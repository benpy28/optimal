use proptest::prelude::*;

use super::model::{Builder, Kind, Model, Rng};
use crate::addr::Bdf;
use crate::quiesce::plan;
use crate::scan::{Function, scan};

fn bdf(bus: u8, dev: u8, func: u8) -> Bdf {
    Bdf::new(bus, dev, func).unwrap()
}

/// 00:00.0 host bridge; 00:01.0 root port to bus 1, a switch (01:00.0 up,
/// 02:00.0 and 02:01.0 down) with an NVMe drive 03:00.0 and an xHCI
/// controller 04:00.0; 00:02.0 root port to a NIC 05:00.0; 00:1d.0 EHCI.
fn machine() -> Vec<Function> {
    let mut m = Model::new();
    m.endpoint(bdf(0, 0, 0), 0x8086, 1, 0x0600_0000, false);
    m.bridge(bdf(0, 1, 0), Kind::Port(4, false), 1, 4, false);
    m.bridge(bdf(1, 0, 0), Kind::Port(5, false), 2, 4, false);
    m.bridge(bdf(2, 0, 0), Kind::Port(6, false), 3, 3, false);
    m.bridge(bdf(2, 1, 0), Kind::Port(6, false), 4, 4, false);
    m.endpoint(bdf(3, 0, 0), 0x144D, 2, 0x0108_0200, false);
    m.endpoint(bdf(4, 0, 0), 0x1B21, 3, 0x0C03_3000, false);
    m.bridge(bdf(0, 2, 0), Kind::Port(4, false), 5, 5, false);
    m.endpoint(bdf(5, 0, 0), 0x8086, 4, 0x0200_0000, false);
    m.endpoint(bdf(0, 0x1D, 0), 0x8086, 5, 0x0C03_2000, false);
    let s = scan(&mut m);
    assert!(s.warnings.is_empty());
    s.functions
}

#[test]
fn nothing_kept() {
    let p = plan(&machine(), |_| None::<()>);
    let bridges = [
        bdf(0, 1, 0),
        bdf(0, 2, 0),
        bdf(1, 0, 0),
        bdf(2, 0, 0),
        bdf(2, 1, 0),
    ];
    let rest = [
        bdf(0, 0, 0),
        bdf(0, 0x1D, 0),
        bdf(3, 0, 0),
        bdf(4, 0, 0),
        bdf(5, 0, 0),
    ];
    assert_eq!(p.clear, [bridges, rest].concat());
    assert_eq!(p.bridges, 5);
    assert!(p.kept.is_empty() && p.kept_bridges.is_empty() && p.exposed.is_empty());
}

/// The USB controllers stay: so do the root port and the two switch ports
/// above the xHCI one. The drive is still cut off by its own switch port,
/// but that port could itself reach memory.
#[test]
fn usb_kept() {
    let p = plan(&machine(), |f| f.class.is_usb_host().then_some("usb"));
    assert_eq!(p.kept, [(bdf(0, 0x1D, 0), "usb"), (bdf(4, 0, 0), "usb")]);
    assert_eq!(p.kept_bridges, [bdf(0, 1, 0), bdf(1, 0, 0), bdf(2, 1, 0)]);
    assert_eq!(
        p.clear,
        [
            bdf(0, 2, 0),
            bdf(2, 0, 0),
            bdf(0, 0, 0),
            bdf(3, 0, 0),
            bdf(5, 0, 0)
        ]
    );
    assert_eq!(p.bridges, 2);
    assert_eq!(p.exposed, [bdf(2, 0, 0)]);
}

/// Keeping something with no bridge above it exposes nothing else.
#[test]
fn kept_on_the_root_bus() {
    let p = plan(&machine(), |f| (f.bdf == bdf(0, 0x1D, 0)).then_some(()));
    assert_eq!(p.kept.len(), 1);
    assert!(p.kept_bridges.is_empty() && p.exposed.is_empty());
    assert_eq!((p.clear.len(), p.bridges), (9, 5));
}

/// A bridge kept for its own sake is listed once, as that, and what is
/// below it is exposed.
#[test]
fn kept_bridge() {
    let p = plan(&machine(), |f| (f.bdf == bdf(0, 2, 0)).then_some(()));
    assert_eq!(p.kept, [(bdf(0, 2, 0), ())]);
    assert!(p.kept_bridges.is_empty());
    assert_eq!(p.exposed, [bdf(5, 0, 0)]);
}

proptest! {
    /// Random machines and random functions to keep, against a walk up
    /// from each function by the bridge that leads to its bus.
    #[test]
    fn plans_against_the_tree(seed: u64, percent in 0u64..30) {
        let functions = scan(&mut Builder::segment(seed)).functions;
        let mut rng = Rng(seed | 1);
        let keep: Vec<Bdf> = functions.iter().filter(|_| rng.chance(percent)).map(|f| f.bdf).collect();
        let p = plan(&functions, |f| keep.contains(&f.bdf).then_some(()));

        let above = |b: Bdf| {
            let mut v = Vec::new();
            let mut bus = b.bus();
            while let Some(up) = functions.iter().find(|f| f.bridge.is_some_and(|n| n.secondary == bus)) {
                v.push(up.bdf);
                bus = up.bdf.bus();
            }
            v
        };
        let at = |b: Bdf| p.clear.iter().position(|c| *c == b);
        let (bridges, rest) = p.clear.split_at(p.bridges);
        let is_bridge = |b: &Bdf| functions.iter().any(|f| f.bdf == *b && f.bridge.is_some());
        prop_assert!(bridges.iter().all(is_bridge) && !rest.iter().any(is_bridge));
        prop_assert_eq!(p.clear.len() + p.kept.len() + p.kept_bridges.len(), functions.len());
        for f in &functions {
            let b = f.bdf;
            let kept = keep.contains(&b);
            let needed = keep.iter().any(|k| above(*k).contains(&b));
            prop_assert_eq!(p.kept.contains(&(b, ())), kept);
            prop_assert_eq!(p.kept_bridges.contains(&b), needed && !kept);
            prop_assert_eq!(at(b).is_some(), !needed && !kept);
            // Every bridge above that is cleared at all is cleared first.
            for up in above(b) {
                if let (Some(up), Some(b)) = (at(up), at(b)) {
                    prop_assert!(up < b);
                }
            }
            let open = !above(b).is_empty() && above(b).iter().all(|up| at(*up).is_none());
            prop_assert_eq!(p.exposed.contains(&b), open && at(b).is_some());
        }
    }
}
