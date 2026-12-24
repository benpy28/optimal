//! A model PCI segment for the scan tests: functions with 4 KiB
//! configuration spaces, buses where a device ignores its device number,
//! and a random topology builder that numbers buses the way firmware does
//! (depth first, secondary above the bridge, subordinate the highest bus
//! below it).

use std::collections::BTreeMap;

use crate::addr::Bdf;
use crate::scan::Space;

pub struct Model {
    pub funcs: BTreeMap<Bdf, Vec<u32>>,
    /// Buses where every device number reads device 0 (a device that
    /// ignores the device number, below a port that only forwards device
    /// 0 anyway).
    pub aliasing: [bool; 256],
    pub reads: u64,
    /// The buses the configuration space reaches.
    pub buses: core::ops::RangeInclusive<u8>,
}

impl Space for Model {
    fn read(&mut self, bdf: Bdf, offset: u16) -> u32 {
        assert!(
            offset.is_multiple_of(4) && offset < 0x1000,
            "bad read {offset:#x}"
        );
        self.reads += 1;
        let bdf = if self.aliasing[usize::from(bdf.bus())] {
            Bdf::new(bdf.bus(), 0, bdf.func()).unwrap()
        } else {
            bdf
        };
        self.funcs
            .get(&bdf)
            .map_or(u32::MAX, |s| s[usize::from(offset / 4)])
    }

    fn has_bus(&self, bus: u8) -> bool {
        self.buses.contains(&bus)
    }
}

/// What a bridge is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A conventional PCI-to-PCI bridge (no PCI Express capability).
    Conventional,
    /// A PCI Express port of this type, with or without ARI forwarding.
    Port(u8, bool),
}

impl Model {
    pub fn new() -> Model {
        Model {
            funcs: BTreeMap::new(),
            aliasing: [false; 256],
            reads: 0,
            buses: 0..=255,
        }
    }

    /// This model, reaching only `buses`.
    pub fn on(&mut self, buses: core::ops::RangeInclusive<u8>) -> &mut Model {
        self.buses = buses;
        self
    }

    pub fn endpoint(
        &mut self,
        bdf: Bdf,
        vendor: u16,
        device: u16,
        class: u32,
        multifunction: bool,
    ) {
        let mut s = vec![0; 1024];
        s[0] = u32::from(device) << 16 | u32::from(vendor);
        s[2] = class;
        s[3] = if multifunction { 0x80 << 16 } else { 0 };
        self.funcs.insert(bdf, s);
    }

    pub fn bridge(
        &mut self,
        bdf: Bdf,
        kind: Kind,
        secondary: u8,
        subordinate: u8,
        multifunction: bool,
    ) {
        let mut s = vec![0; 1024];
        s[0] = 0x1234_8086;
        s[2] = 0x0604_0000;
        s[3] = (if multifunction { 0x81 } else { 0x01 }) << 16;
        s[6] = u32::from(subordinate) << 16 | u32::from(secondary) << 8 | u32::from(bdf.bus());
        if let Kind::Port(t, ari) = kind {
            s[1] = 1 << 20;
            s[13] = 0x40;
            s[16] = (2 | u32::from(t) << 4) << 16 | 0x10;
            s[26] = u32::from(ari) << 5;
        }
        self.funcs.insert(bdf, s);
    }
}

/// A small xorshift generator so a topology is a function of its seed.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    pub fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

pub struct Builder {
    pub model: Model,
    pub rng: Rng,
    pub next_bus: u16,
}

impl Builder {
    pub fn new(seed: u64) -> Builder {
        Builder {
            model: Model::new(),
            rng: Rng(seed | 1),
            next_bus: 1,
        }
    }

    /// Fill `bus` with devices; `one` means only device 0 may be there.
    pub fn fill(&mut self, bus: u8, one: bool, depth: u32) {
        let devices: Vec<u8> = if one {
            vec![0]
        } else {
            let mut d: Vec<u8> = (0..32).filter(|_| self.rng.chance(12)).collect();
            if d.is_empty() && self.rng.chance(70) {
                d.push(self.rng.below(32) as u8);
            }
            d
        };
        for dev in devices {
            let mf = self.rng.chance(30);
            let funcs: Vec<u8> = if mf {
                core::iter::once(0)
                    .chain((1..8).filter(|_| self.rng.chance(40)))
                    .collect()
            } else {
                vec![0]
            };
            for func in funcs {
                let bdf = Bdf::new(bus, dev, func).unwrap();
                if depth < 4 && self.next_bus < 250 && self.rng.chance(25) {
                    let kind = match self.rng.below(4) {
                        0 => Kind::Conventional,
                        1 => Kind::Port(4, self.rng.chance(20)),
                        2 => Kind::Port(6, self.rng.chance(20)),
                        _ => Kind::Port(5, false),
                    };
                    let secondary = self.next_bus as u8;
                    self.next_bus += 1;
                    let limits = matches!(kind, Kind::Port(4 | 6, false));
                    if limits && self.rng.chance(50) {
                        self.model.aliasing[usize::from(secondary)] = true;
                    }
                    self.fill(secondary, limits, depth + 1);
                    let subordinate = (self.next_bus - 1) as u8;
                    self.model.bridge(bdf, kind, secondary, subordinate, mf);
                } else {
                    let r = self.rng.next();
                    self.model.endpoint(
                        bdf,
                        0x1000 | r as u16 & 0xFFF,
                        (r >> 16) as u16,
                        (r >> 32) as u32,
                        mf,
                    );
                }
            }
        }
    }

    /// A segment: bus 0's tree, then sometimes more root buses above it
    /// (other host bridges), each with its own tree.
    pub fn segment(seed: u64) -> Model {
        let mut b = Builder::new(seed);
        b.fill(0, false, 0);
        while b.next_bus < 240 && b.rng.chance(30) {
            let root = (b.next_bus + b.rng.below(8) as u16) as u8;
            b.next_bus = u16::from(root) + 1;
            b.fill(root, false, 0);
        }
        b.model
    }
}
