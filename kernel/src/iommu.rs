//! The IOMMUs (Phase 1c, step 1c4b1): find every remapping unit the
//! firmware tables list, read what it can do and what firmware left on,
//! and work out which PCI functions, I/O APICs and HPETs it covers
//! (`optimal_iommu`).
//!
//! Nothing here writes a register yet: blocking DMA and remapping
//! interrupts are the next steps. Until then no device is held back, and
//! the boot line says so.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use optimal_acpi::dmar::{Dmar, Units};
use optimal_acpi::ivrs::Ivrs;
use optimal_iommu::cover::{self, By, Cover, Segment};
use optimal_iommu::{amdvi, vtd};
use optimal_mm::PAGE_SIZE;

use crate::bootinfo::BootInfo;
use crate::mm::paging;
use crate::sync::Once;

#[cfg(feature = "ktest")]
mod tests;

/// Which vendor's units this machine has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// No DMAR and no IVRS, or neither usable, or no unit listed.
    None,
    Vtd,
    AmdVi,
}

/// A unit's registers, mapped.
#[derive(Clone, Copy, Debug)]
pub struct Regs {
    virt: u64,
    len: u64,
}

impl Regs {
    fn at(self, offset: u64, bytes: u64) -> u64 {
        assert!(offset.is_multiple_of(bytes) && offset + bytes <= self.len);
        self.virt + offset
    }
    pub fn read32(self, offset: u64) -> u32 {
        // SAFETY: `at` checked it is an aligned register inside the unit's
        // range, which is mapped uncached for good; no IOMMU register has a
        // read side effect.
        unsafe { (self.at(offset, 4) as *const u32).read_volatile() }
    }
    pub fn read64(self, offset: u64) -> u64 {
        // SAFETY: as in read32.
        unsafe { (self.at(offset, 8) as *const u64).read_volatile() }
    }
}

/// What a unit's registers said at boot.
#[derive(Clone, Copy, Debug)]
pub enum State {
    Vtd {
        version: u32,
        caps: vtd::Caps,
        status: vtd::Status,
        protected_memory: bool,
    },
    AmdVi {
        control: amdvi::Control,
        features: amdvi::Features,
    },
}

/// One unit, at the same index as in the table.
pub struct Unit {
    pub segment: u16,
    /// Physical address of the registers.
    pub base: u64,
    /// `None` if the registers can't be used (with a warning).
    pub state: Option<(Regs, State)>,
}

pub struct Iommus {
    pub kind: Kind,
    pub units: Vec<Unit>,
    pub cover: Cover,
    /// MADT I/O APICs whose interrupts a unit can remap, of how many.
    pub ioapics: (usize, usize),
    pub warnings: Vec<String>,
}

static IOMMUS: Once<Iommus> = Once::new();

/// The result of [`init`]. Panics before it.
#[cfg_attr(
    not(feature = "ktest"),
    expect(dead_code, reason = "first user outside tests is DMA blocking (1c4b2)")
)]
pub fn get() -> &'static Iommus {
    IOMMUS.get().expect("IOMMUs read before init")
}

/// After `pci::init` (scopes are matched to the enumerated functions).
pub fn init(info: &BootInfo) -> &'static Iommus {
    let mut i = Iommus {
        kind: Kind::None,
        units: Vec::new(),
        cover: Cover::default(),
        ioapics: (0, 0),
        warnings: Vec::new(),
    };
    let Ok(acpi) = crate::acpi::get() else {
        return IOMMUS.set(i);
    };
    let pci = crate::pci::get();
    let segments: Vec<Segment> = pci
        .segments
        .iter()
        .map(|s| Segment {
            number: s.number,
            functions: &s.scan.functions,
        })
        .collect();
    let w = &mut i.warnings;
    if let Some(t) = acpi.table(b"DMAR") {
        match (Dmar::parse(&t.bytes), Units::parse(&t.bytes)) {
            (Ok(d), Ok(u)) => {
                note(w, "DMAR", "checksum wrong (used anyway)", !d.checksum_ok);
                count(w, "DMAR", u.bad, "unusable units or reserved ranges");
                count(w, "DMAR", u.bad_scopes, "malformed device scopes");
                note(w, "DMAR", "structure list truncated", u.truncated);
                i.kind = Kind::Vtd;
                i.units = u
                    .drhds
                    .iter()
                    .map(|d| vtd_unit(info, d.segment, d.base, d.len, w))
                    .collect();
                i.cover = cover::vtd(&u, &segments);
            }
            (Err(e), _) | (_, Err(e)) => w.push(format!("DMAR unusable: {e:?}")),
        }
    }
    if let Some(t) = acpi.table(b"IVRS") {
        if i.kind != Kind::None {
            w.push("IVRS as well as a DMAR; using the DMAR".into());
        } else {
            match Ivrs::parse(&t.bytes) {
                Ok(v) => {
                    note(w, "IVRS", "checksum wrong (used anyway)", !v.checksum_ok);
                    count(w, "IVRS", v.bad, "unusable units or reserved ranges");
                    count(w, "IVRS", v.bad_entries, "malformed device entries");
                    note(w, "IVRS", "block list truncated", v.truncated);
                    i.kind = Kind::AmdVi;
                    i.units = v
                        .units
                        .iter()
                        .map(|u| amdvi_unit(info, u.segment, u.base, w))
                        .collect();
                    i.cover = cover::amdvi(&v, &segments);
                }
                Err(e) => w.push(format!("IVRS unusable: {e:?}")),
            }
        }
    }
    if i.units.is_empty() {
        // A table with flags only (a DMAR can exist just to opt out of
        // x2APIC) leaves the machine without an IOMMU all the same.
        i.kind = Kind::None;
        i.cover = Cover::default();
    }
    count(
        w,
        "scopes",
        i.cover.conflicts.len(),
        "devices named by two units (first used)",
    );
    if let Some(m) = &acpi.madt {
        let scoped = |id: u8| i.cover.ioapics.iter().any(|a| a.handle == id);
        i.ioapics = (
            m.ioapics.iter().filter(|a| scoped(a.id)).count(),
            m.ioapics.len(),
        );
    }
    IOMMUS.set(i)
}

fn note(w: &mut Vec<String>, table: &str, what: &str, if_so: bool) {
    if if_so {
        w.push(format!("{table}: {what}"));
    }
}

fn count(w: &mut Vec<String>, table: &str, n: usize, what: &str) {
    note(w, table, &format!("{n} {what}"), n > 0);
}

fn map(info: &BootInfo, base: u64, len: u64) -> Result<Regs, String> {
    paging::map_mmio(info, base, len / PAGE_SIZE)
        .map(|virt| Regs { virt, len })
        .map_err(|e| format!("{e:?}"))
}

fn vtd_unit(info: &BootInfo, segment: u16, base: u64, len: u64, w: &mut Vec<String>) -> Unit {
    let read = || {
        let r = map(info, base, len)?;
        let version = r.read32(vtd::VERSION);
        if version == u32::MAX || version == 0 {
            return Err("nothing answers there".into());
        }
        let caps = vtd::Caps::decode(
            r.read64(vtd::CAPABILITY),
            r.read64(vtd::EXTENDED_CAPABILITY),
        );
        if caps.register_bytes() > len {
            return Err(format!(
                "it has {:#x} bytes of registers, the DMAR gives it {len:#x}",
                caps.register_bytes()
            ));
        }
        let state = State::Vtd {
            version,
            caps,
            status: vtd::Status::decode(r.read32(vtd::GLOBAL_STATUS)),
            protected_memory: caps.pmr && vtd::protected_memory_on(r.read32(vtd::PROTECTED_MEMORY)),
        };
        Ok((r, state))
    };
    unit(segment, base, read(), w)
}

fn amdvi_unit(info: &BootInfo, segment: u16, base: u64, w: &mut Vec<String>) -> Unit {
    let read = || {
        let r = map(info, base, amdvi::REGISTER_BYTES)?;
        let (control, features) = (r.read64(amdvi::CONTROL), r.read64(amdvi::EXTENDED_FEATURES));
        if control == u64::MAX && features == u64::MAX {
            return Err("nothing answers there".into());
        }
        let state = State::AmdVi {
            control: amdvi::Control::decode(control),
            features: amdvi::Features::decode(features),
        };
        Ok((r, state))
    };
    unit(segment, base, read(), w)
}

fn unit(segment: u16, base: u64, r: Result<(Regs, State), String>, w: &mut Vec<String>) -> Unit {
    if let Err(e) = &r {
        w.push(format!("unit at {base:#x} unusable: {e}"));
    }
    Unit {
        segment,
        base,
        state: r.ok(),
    }
}

fn on(b: bool) -> &'static str {
    if b { "on" } else { "off" }
}

fn yes(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

/// One line per warning and per unit, then the summary.
pub fn report(i: &Iommus) {
    for w in &i.warnings {
        crate::println!("iommu: warning: {w}");
    }
    for (n, u) in i.units.iter().enumerate() {
        let Some((_, state)) = &u.state else { continue };
        let functions = i
            .cover
            .functions
            .iter()
            .filter(|f| f.1 == By::Unit(n))
            .count();
        let mut line = format!(
            "iommu {n}: at {:#x}, segment {}, {functions} functions; ",
            u.base, u.segment
        );
        let _ = match state {
            State::Vtd {
                version,
                caps: c,
                status: s,
                protected_memory,
            } => {
                let levels: Vec<&str> = [(c.levels3, "3"), (c.levels4, "4"), (c.levels5, "5")]
                    .iter()
                    .filter(|l| l.0)
                    .map(|l| l.1)
                    .collect();
                write!(
                    line,
                    "version {}.{}, {}-bit addresses, {} levels, {} mode, interrupt remapping {} (x2APIC {}), queued invalidation {}, coherent {}, caching mode {}; firmware left translation {}, interrupt remapping {}, protected memory {}",
                    version >> 4 & 15,
                    version & 15,
                    c.address_bits,
                    levels.join("/"),
                    if c.scalable { "scalable" } else { "legacy" },
                    yes(c.interrupt_remapping),
                    yes(c.x2apic),
                    yes(c.queued_invalidation),
                    yes(c.coherent),
                    yes(c.caching_mode),
                    on(s.translation),
                    on(s.interrupt_remapping),
                    on(*protected_memory)
                )
            }
            State::AmdVi {
                control,
                features: f,
            } => write!(
                line,
                "up to {} levels, x2APIC {}; firmware left it {}",
                f.levels.unwrap_or(4),
                yes(f.x2apic),
                on(control.enabled)
            ),
        };
        crate::println!("{line}");
    }
    let kind = match i.kind {
        Kind::None => {
            crate::println!(
                "iommu: none (no unit listed in a DMAR or IVRS), so nothing can stop devices' DMA; {} warnings",
                i.warnings.len()
            );
            return;
        }
        Kind::Vtd => "vt-d",
        Kind::AmdVi => "amd-vi",
    };
    let (covered, of) = i.cover.covered();
    crate::println!(
        "iommu: {kind}, {} units; cover {covered} of {of} functions, {} of {} I/O APICs, {} HPETs; {} reserved ranges, {} scopes for absent devices; not blocking DMA yet; {} warnings",
        i.units.len(),
        i.ioapics.0,
        i.ioapics.1,
        i.cover.hpets.len(),
        i.cover.reserved.len(),
        i.cover.absent,
        i.warnings.len()
    );
}
