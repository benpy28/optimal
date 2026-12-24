use std::collections::BTreeSet;

use proptest::prelude::*;

use super::model::{Builder, Kind, Model, Rng};
use crate::acs::*;
use crate::addr::Bdf;
use crate::caps::{Express, port_type};
use crate::scan::{Function, scan};

fn bdf(bus: u8, dev: u8, func: u8) -> Bdf {
    Bdf::new(bus, dev, func).unwrap()
}

const ALL: u16 = 0x1F;

#[test]
fn found_in_the_extended_list() {
    let mut m = Model::new();
    m.bridge(bdf(0, 1, 0), Kind::Port(4, false), 1, 1, false);
    // AER at 100h, then ACS at 148h: capability 005Fh (all but egress
    // control), control 0002h as firmware left it.
    let s = m.funcs.get_mut(&bdf(0, 1, 0)).unwrap();
    s[0x100 / 4] = 0x1482_0001;
    s[0x148 / 4] = 0x0001_000D;
    s[0x14C / 4] = 0x0002_005F;
    let f = scan(&mut m).functions[0];
    let acs = f.acs.unwrap();
    assert_eq!((acs.offset, acs.supported), (0x148, 0x5F));
    assert_eq!(acs.register(), 0x14C);
    // Direct Translated P2P (bit 6) stays off.
    assert_eq!(acs.wanted(), ALL);
    let some = Acs {
        supported: 0xFF6D,
        ..acs
    };
    assert_eq!(some.wanted(), 0x0D);

    // Its registers would be past the end, or don't answer.
    let s = m.funcs.get_mut(&bdf(0, 1, 0)).unwrap();
    s[0x100 / 4] = 0xFFC2_0001;
    s[0xFFC / 4] = 0x0001_000D;
    assert_eq!(scan(&mut m).functions[0].acs, None);
    let s = m.funcs.get_mut(&bdf(0, 1, 0)).unwrap();
    s[0x100 / 4] = 0xFF82_0001;
    s[0xFF8 / 4] = 0x0001_000D;
    s[0xFFC / 4] = u32::MAX;
    assert_eq!(scan(&mut m).functions[0].acs, None);
    // Conventional PCI has no extended capabilities, whatever is there.
    m.bridge(bdf(0, 1, 0), Kind::Conventional, 1, 1, false);
    let s = m.funcs.get_mut(&bdf(0, 1, 0)).unwrap();
    s[0x100 / 4] = 0x0001_000D;
    s[0x104 / 4] = 0x1F;
    assert_eq!(scan(&mut m).functions[0].acs, None);
}

/// The groups the sets make: which functions belong together.
fn groups(sets: Vec<Vec<Bdf>>) -> Vec<BTreeSet<Bdf>> {
    let mut out: Vec<BTreeSet<Bdf>> = Vec::new();
    for set in sets {
        let mut all: BTreeSet<Bdf> = set.into_iter().collect();
        out.retain(|g| {
            let meets = !g.is_disjoint(&all);
            if meets {
                all.extend(g);
            }
            !meets
        });
        out.push(all);
    }
    out.sort();
    out
}

fn set(of: &[(u8, u8, u8)]) -> BTreeSet<Bdf> {
    of.iter().map(|(b, d, f)| bdf(*b, *d, *f)).collect()
}

/// Root ports 00:01.0 to bus 1 and 00:02.0 to buses 2 to 5: below the second
/// a switch, upstream 02:00.0, with ports 03:00.0 to bus 4 and 03:01.0 to
/// bus 5. An endpoint below each port, two functions on 01:00, and a
/// chipset device 00:1f with two.
fn machine() -> Vec<Function> {
    let mut m = Model::new();
    m.bridge(bdf(0, 1, 0), Kind::Port(4, false), 1, 1, false);
    m.bridge(bdf(0, 2, 0), Kind::Port(4, false), 2, 5, false);
    m.bridge(bdf(2, 0, 0), Kind::Port(5, false), 3, 5, false);
    m.bridge(bdf(3, 0, 0), Kind::Port(6, false), 4, 4, false);
    m.bridge(bdf(3, 1, 0), Kind::Port(6, false), 5, 5, false);
    for (at, many) in [
        (bdf(1, 0, 0), true),
        (bdf(1, 0, 1), true),
        (bdf(4, 0, 0), false),
        (bdf(5, 0, 0), false),
        (bdf(0, 0x1F, 0), true),
        (bdf(0, 0x1F, 2), true),
    ] {
        m.endpoint(at, 0x1234, 1, 0, many);
    }
    scan(&mut m).functions
}

/// The machine's groups with ACS (supported, on) on some of its functions.
fn with(acs: &[(Bdf, u16, u16)]) -> Vec<BTreeSet<Bdf>> {
    let mut functions = machine();
    let of = |f: &Function| acs.iter().find(|a| a.0 == f.bdf);
    for f in &mut functions {
        f.acs = of(f).map(|a| Acs {
            offset: 0x100,
            supported: a.1,
        });
    }
    groups(joined(&functions, |f| of(f).map_or(0, |a| a.2)))
}

#[test]
fn hand_worked_groups() {
    let (one, two) = (bdf(0, 1, 0), bdf(0, 2, 0));
    let (left, right) = (bdf(3, 0, 0), bdf(3, 1, 0));
    let chipset = set(&[(0, 0x1F, 0), (0, 0x1F, 2)]);
    let first = set(&[(0, 1, 0), (1, 0, 0), (1, 0, 1)]);
    let second = set(&[
        (0, 2, 0),
        (2, 0, 0),
        (3, 0, 0),
        (3, 1, 0),
        (4, 0, 0),
        (5, 0, 0),
    ]);
    // Without any ACS: one group below each root port.
    assert_eq!(with(&[]), [first.clone(), second.clone(), chipset.clone()]);
    let on = |at| (at, ALL, ALL);
    // On at every port: the switch's two devices are apart, and only the
    // functions of one device are together.
    let device = set(&[(1, 0, 0), (1, 0, 1)]);
    let every = [on(one), on(two), on(left), on(right)];
    assert_eq!(with(&every), [chipset.clone(), device.clone()]);
    // One port of the switch without: what is below it reaches the other's.
    let switch = set(&[(3, 0, 0), (3, 1, 0), (4, 0, 0), (5, 0, 0)]);
    let half = with(&[on(one), on(two), on(left)]);
    assert_eq!(half, [chipset.clone(), device.clone(), switch.clone()]);
    // Each field a switch's port needs, there but not on.
    for off in [1, 4, 8, 0x10] {
        let bad = (right, ALL, ALL & !off);
        assert_eq!(with(&[on(one), on(two), on(left), bad]), half, "{off:#x}");
        // Translation Blocking is no part of it: no unit takes translated
        // requests either.
        let fine = (right, ALL, ALL & !2);
        assert_eq!(with(&[on(one), on(two), on(left), fine]).len(), 2);
    }
    // A root port needs forwarding to keep what is below it apart, but it
    // may lack the redirects.
    for (fields, whole) in [(0x13, false), (0x03, true), (0x12, true), (0x0F, true)] {
        let got = with(&[on(one), (two, fields, fields), on(left), on(right)]);
        assert_eq!(got.contains(&second), whole, "{fields:#x}");
    }
    // A device's functions: apart if each redirects, or has the capability
    // and says it passes nothing on.
    let (a, b) = (bdf(1, 0, 0), bdf(1, 0, 1));
    let functions = |x: (u16, u16), y: (u16, u16)| {
        let mut all = every.to_vec();
        all.extend([(a, x.0, x.1), (b, y.0, y.1)]);
        with(&all).contains(&device)
    };
    assert!(!functions((0x0C, 0x0C), (0x0C, 0x0C)));
    assert!(!functions((0, 0), (0x0C, 0x0C)));
    assert!(functions((0x0C, 0x04), (0x0C, 0x0C)));
    assert!(functions((0x0C, 0x0C), (0x0C, 0x08)));
}

// Two root ports that are functions of one device, with an endpoint each:
// apart unless one can redirect and doesn't, or doesn't validate.
#[test]
fn root_ports_of_one_device() {
    let mut m = Model::new();
    for n in 0..2 {
        m.bridge(bdf(0, 1, n), Kind::Port(4, false), n + 1, n + 1, true);
        m.endpoint(bdf(n + 1, 0, 0), 0x1234, 1, 0, false);
    }
    let mut functions = scan(&mut m).functions;
    let all = set(&[(0, 1, 0), (0, 1, 1), (1, 0, 0), (2, 0, 0)]);
    for (supported, on, apart) in [
        (0x1F, 0x1F, true),
        (0x13, 0x13, true),
        (0x1F, 0x13, false),
        (0x1F, 0x17, false),
        (0x1F, 0x1B, false),
        (0x1F, 0x1E, false),
    ] {
        for f in &mut functions {
            f.acs = f.bridge.map(|_| Acs {
                offset: 0x100,
                supported: if f.bdf.func() == 0 { ALL } else { supported },
            });
        }
        let control = |f: &Function| match (f.acs, f.bdf.func()) {
            (None, _) => 0,
            (_, 0) => ALL,
            _ => on,
        };
        let got = groups(joined(&functions, control));
        assert_eq!(got.is_empty(), apart, "{on:#x}");
        assert_eq!(got.contains(&all), !apart, "{on:#x}");
    }
}

/// Can requests from `x` arrive at `y` without having been to the root
/// complex? Follows one up from `x`: at every bridge it may turn round and
/// go down again, or pass to a function beside.
fn reaches(
    all: &[Function],
    control: &impl Fn(&Function) -> u16,
    x: &Function,
    y: &Function,
) -> bool {
    let bus_of = |f: &Function| f.bridge.map(|b| b.secondary);
    let leads = |a: &Function, to: &Function| a.bdf == to.bdf || a.leads_to(to.bdf.bus());
    let mut at = *x;
    loop {
        let has = |bits: u16| control(&at) & bits == bits;
        let kind = at.express.map(|e| e.port_type);
        // Down again.
        if at.leads_to(y.bdf.bus()) {
            let up_only = match kind {
                Some(port_type::UPSTREAM) => true,
                Some(port_type::ROOT_PORT | port_type::DOWNSTREAM) => {
                    at.acs.is_some() && has(1) && has(0x10)
                }
                _ => false,
            };
            if !up_only {
                return true;
            }
        }
        let above = all
            .iter()
            .find(|p| p.leads_to(at.bdf.bus()) && bus_of(p) == Some(at.bdf.bus()));
        // Beside.
        let one = above
            .and_then(|p| p.express)
            .is_some_and(|e| e.port_type == port_type::UPSTREAM || e.ari_forwarding);
        let beside = all.iter().any(|g| {
            g.bdf != at.bdf
                && g.bdf.bus() == at.bdf.bus()
                && (one || g.bdf.dev() == at.bdf.dev())
                && leads(g, y)
        });
        let must = match (kind, at.acs) {
            (_, None) => u16::MAX,
            (Some(port_type::DOWNSTREAM), _) => 0x1D,
            (Some(port_type::ROOT_PORT), Some(a)) => 1 | a.supported & 0xC,
            (_, Some(a)) => a.supported & 0xC,
        };
        if beside && !has(must) {
            return true;
        }
        match above {
            Some(p) => at = *p,
            None => return false,
        }
    }
}

proptest! {
    #[test]
    fn groups_are_who_reaches_whom(seed in any::<u64>()) {
        let mut functions = scan(&mut Builder::segment(seed)).functions;
        functions.truncate(50);
        let mut rng = Rng(seed.rotate_left(17) | 1);
        for f in &mut functions {
            if f.bridge.is_none() && rng.chance(70) {
                f.express = Some(Express { offset: 0x40, port_type: port_type::ENDPOINT, ari_forwarding: false });
            }
            if f.express.is_some() && rng.chance(80) {
                let supported = if rng.chance(70) { ALL } else { rng.below(0x80) as u16 };
                f.acs = Some(Acs { offset: 0x100, supported });
            }
        }
        // Mostly on as it should be, sometimes with fields that failed.
        let controls: Vec<(Bdf, u16)> = functions.iter().map(|f| {
            let on = f.acs.map_or(0, Acs::wanted);
            (f.bdf, if rng.chance(85) { on } else { on & rng.next() as u16 })
        }).collect();
        let control = |f: &Function| controls.iter().find(|c| c.0 == f.bdf).unwrap().1;
        let mut pairs = Vec::new();
        for x in &functions {
            for y in &functions {
                if x.bdf != y.bdf && reaches(&functions, &control, x, y) {
                    pairs.push(vec![x.bdf, y.bdf]);
                }
            }
        }
        prop_assert_eq!(groups(joined(&functions, control)), groups(pairs));
    }
}
